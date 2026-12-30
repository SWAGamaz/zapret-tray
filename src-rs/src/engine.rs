use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};

use crate::config::AppConfig;
use crate::lists::ListManager;
use crate::strategy::{self, StrategyInfo};
use crate::winutil::{now_hms, run_hidden_command, CREATE_NO_WINDOW};

const MAX_LOG_LINES: usize = 250;
const MAX_AUTO_RESTARTS: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineState {
    Stopped,
    Starting,
    Running,
    Stopping,
    Testing,
    Error,
}

#[derive(Debug, Clone)]
pub struct EngineSnapshot {
    pub state: EngineState,
    pub started_at: Option<Instant>,
    pub active_strategy: Option<String>,
    pub last_error: Option<String>,
}

struct JobGuard(HANDLE);
unsafe impl Send for JobGuard {}
unsafe impl Sync for JobGuard {}

impl JobGuard {
    fn new() -> Self {
        unsafe {
            let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if !h.is_null() {
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                SetInformationJobObject(
                    h,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const _,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
            }
            Self(h)
        }
    }

    fn assign(&self, child: &Child) {
        if self.0.is_null() {
            return;
        }
        unsafe {
            AssignProcessToJobObject(self.0, child.as_raw_handle() as HANDLE);
        }
    }
}

impl Drop for JobGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CloseHandle(self.0) };
        }
    }
}

struct EngineInner {
    state: EngineState,
    started_at: Option<Instant>,
    active_strategy: Option<String>,
    last_error: Option<String>,
    child: Option<Child>,
    child_generation: u64,
    intentional_stop: bool,
    ever_started: bool,
    is_test_mode: bool,
    consecutive_restarts: u32,
    last_restart_at: Option<Instant>,
    last_strategy: Option<StrategyInfo>,
    last_config: Option<AppConfig>,
    logs: VecDeque<String>,
}

#[derive(Clone)]
pub struct ZapretEngine {
    core_dir: PathBuf,
    list_manager: ListManager,
    job: Arc<JobGuard>,
    op_lock: Arc<Mutex<()>>,
    inner: Arc<Mutex<EngineInner>>,
    on_state_changed: Arc<Mutex<Option<Box<dyn Fn(EngineState) + Send + Sync>>>>,
}

impl ZapretEngine {
    pub fn new(core_dir: PathBuf, list_manager: ListManager) -> Self {
        Self {
            core_dir,
            list_manager,
            job: Arc::new(JobGuard::new()),
            op_lock: Arc::new(Mutex::new(())),
            inner: Arc::new(Mutex::new(EngineInner {
                state: EngineState::Stopped,
                started_at: None,
                active_strategy: None,
                last_error: None,
                child: None,
                child_generation: 0,
                intentional_stop: true,
                ever_started: false,
                is_test_mode: false,
                consecutive_restarts: 0,
                last_restart_at: None,
                last_strategy: None,
                last_config: None,
                logs: VecDeque::with_capacity(MAX_LOG_LINES),
            })),
            on_state_changed: Arc::new(Mutex::new(None)),
        }
    }

    pub fn set_state_listener(&self, cb: impl Fn(EngineState) + Send + Sync + 'static) {
        if let Ok(mut guard) = self.on_state_changed.lock() {
            *guard = Some(Box::new(cb));
        }
    }

    pub fn snapshot(&self) -> EngineSnapshot {
        let g = self.inner.lock().unwrap();
        EngineSnapshot {
            state: g.state,
            started_at: g.started_at,
            active_strategy: g.active_strategy.clone(),
            last_error: g.last_error.clone(),
        }
    }

    pub fn logs_text(&self) -> String {
        let g = self.inner.lock().unwrap();
        let mut out = String::new();
        for line in &g.logs {
            out.push_str(line);
            out.push('\n');
        }
        out
    }

    pub fn clear_logs(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.logs.clear();
        }
    }

    pub fn append_log(&self, msg: &str) {
        let line = format!("[{}] {}", now_hms(), msg);
        if let Ok(mut g) = self.inner.lock() {
            if g.logs.len() >= MAX_LOG_LINES {
                g.logs.pop_front();
            }
            g.logs.push_back(line);
        }
    }

    fn set_state(&self, state: EngineState, error: Option<String>) {
        {
            let mut g = self.inner.lock().unwrap();
            g.state = state;
            g.last_error = error;
        }
        if let Ok(cb) = self.on_state_changed.lock() {
            if let Some(f) = cb.as_ref() {
                f(state);
            }
        }
    }

    pub fn start(&self, strat: &StrategyInfo, cfg: &AppConfig, is_test_run: bool) -> Result<(), String> {
        let _op = self.op_lock.lock().unwrap();
        self.start_locked(strat, cfg, is_test_run, !is_test_run)
    }

    pub fn stop(&self, unload_windivert: bool) {
        let _op = self.op_lock.lock().unwrap();
        self.stop_locked(unload_windivert, EngineState::Stopped);
    }

    /// Promotes a verified auto-pick test run directly to Running without killing/restarting winws2.exe.
    pub fn promote_test_to_running(&self) -> bool {
        let _op = self.op_lock.lock().unwrap();
        let promoted = {
            let mut g = self.inner.lock().unwrap();
            let alive = g
                .child
                .as_mut()
                .is_some_and(|c| matches!(c.try_wait(), Ok(None)));
            if alive {
                g.is_test_mode = false;
                g.consecutive_restarts = 0;
                true
            } else {
                false
            }
        };
        if promoted {
            self.set_state(EngineState::Running, None);
        }
        promoted
    }

    /// Called when Windows wakes from Sleep/Hibernate (WM_POWERBROADCAST -> PBT_APMRESUMEAUTOMATIC).
    pub fn on_system_resume(&self) {
        let (was_running, strat, cfg) = {
            let g = self.inner.lock().unwrap();
            (
                g.state == EngineState::Running && !g.is_test_mode,
                g.last_strategy.clone(),
                g.last_config.clone(),
            )
        };

        if !was_running {
            return;
        }
        let (Some(strat), Some(cfg)) = (strat, cfg) else {
            return;
        };

        let eng = self.clone();
        eng.append_log("Выход Windows из сна — переподключаю WinDivert…");
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(3500));
            let _op = eng.op_lock.lock().unwrap();
            let still_wanted = {
                let g = eng.inner.lock().unwrap();
                !g.intentional_stop && g.state == EngineState::Running
            };
            if still_wanted {
                let _ = eng.start_locked(&strat, &cfg, false, true);
            }
        });
    }

    pub fn shutdown_clean(&self) {
        let _op = self.op_lock.lock().unwrap();
        let unload = {
            let g = self.inner.lock().unwrap();
            g.ever_started
        };
        self.stop_locked(unload, EngineState::Stopped);
    }

    fn start_locked(
        &self,
        strat: &StrategyInfo,
        cfg: &AppConfig,
        is_test_run: bool,
        reset_watchdog: bool,
    ) -> Result<(), String> {
        let bin_dir = self.core_dir.join("bin");
        let winws = bin_dir.join("winws2.exe");
        let driver = bin_dir.join("WinDivert64.sys");

        if !winws.is_file() {
            let err = "Не найден core\\bin\\winws2.exe.".to_string();
            self.set_state(EngineState::Error, Some(err.clone()));
            return Err(err);
        }
        if !driver.is_file() {
            let err = "Не найден WinDivert64.sys (добавьте папку в исключения антивируса).".to_string();
            self.set_state(EngineState::Error, Some(err.clone()));
            return Err(err);
        }

        {
            let mut g = self.inner.lock().unwrap();
            g.is_test_mode = is_test_run;
            if reset_watchdog {
                g.consecutive_restarts = 0;
            }
        }

        self.set_state(
            if is_test_run {
                EngineState::Testing
            } else {
                EngineState::Starting
            },
            None,
        );
        self.append_log(&format!(
            "Запуск стратегии: {} [GF={}, IPSet={}, YTWS={}{}]",
            strat.name,
            cfg.game_filter.short_label(),
            cfg.ip_set.short_label(),
            cfg.youtube_ws.service_key(),
            if cfg.wardogs_domains_enabled { ", Vivox" } else { "" }
        ));

        // 1. Sync BOM-free lists & flags, build exact arguments from strategy + service.bat
        self.list_manager.sync_for_config(cfg);
        let arguments = match strategy::build_arguments(&strat.file_path, cfg) {
            Ok(a) => a,
            Err(e) => {
                if !is_test_run {
                    self.set_state(EngineState::Error, Some(e.clone()));
                }
                self.append_log(&format!("Ошибка парсинга стратегии: {e}"));
                return Err(e);
            }
        };

        // 2. Stop previous winws2.exe FIRST so its named filter mutex is released BEFORE --dry-run!
        //    (winws2.exe checks "A copy of winws2 is already running with the same filter" even in --dry-run!)
        self.stop_locked(
            false,
            if is_test_run {
                EngineState::Testing
            } else {
                EngineState::Starting
            },
        );
        self.ensure_no_conflicting_zapret_service();
        std::thread::sleep(Duration::from_millis(60));

        // 3. Fast --dry-run preflight validation (~50ms, without touching WinDivert!)
        if let Err(dry_err) = self.dry_run_validate(&winws, &bin_dir, &arguments) {
            if !is_test_run {
                self.set_state(EngineState::Error, Some(dry_err.clone()));
            }
            self.append_log(&format!("[dry-run] Отклонено: {dry_err}"));
            return Err(dry_err);
        }

        let _ = run_hidden_command("netsh.exe", &["interface", "tcp", "set", "global", "timestamps=enabled"], 3000);

        // 4. Spawn winws2.exe hidden with raw_arg (preserves Flowseal quoting verbatim)
        let mut cmd = Command::new(&winws);
        cmd.raw_arg(&arguments)
            .current_dir(&bin_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW);

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                let err = format!("Ошибка запуска winws2.exe: {e}");
                self.set_state(EngineState::Error, Some(err.clone()));
                self.append_log(&err);
                return Err(err);
            }
        };

        let pid = child.id();
        self.job.assign(&child);

        // Stream stdout & stderr asynchronously into the ring buffer
        if let Some(out) = child.stdout.take() {
            let eng = self.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(out).lines().map_while(Result::ok) {
                    if !line.trim().is_empty() {
                        eng.append_log(&line);
                    }
                }
            });
        }
        if let Some(err_stream) = child.stderr.take() {
            let eng = self.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(err_stream).lines().map_while(Result::ok) {
                    if !line.trim().is_empty() {
                        eng.append_log(&format!("[stderr] {line}"));
                    }
                }
            });
        }

        let gen = {
            let mut g = self.inner.lock().unwrap();
            g.intentional_stop = false;
            g.ever_started = true;
            g.child_generation = g.child_generation.wrapping_add(1);
            g.child = Some(child);
            g.last_strategy = Some(strat.clone());
            g.last_config = Some(cfg.clone());
            g.child_generation
        };

        // 5. Startup stability check (catch immediate exit)
        std::thread::sleep(Duration::from_millis(450));
        let exited_early = {
            let mut g = self.inner.lock().unwrap();
            if let Some(c) = g.child.as_mut() {
                match c.try_wait() {
                    Ok(Some(status)) => Some(status.code().unwrap_or(-1)),
                    _ => None,
                }
            } else {
                Some(-1)
            }
        };

        if let Some(code) = exited_early {
            let err = format!("winws2.exe завершился (код {code}) · см. «Лог».");
            if !is_test_run {
                self.set_state(EngineState::Error, Some(err.clone()));
            }
            return Err(err);
        }

        {
            let mut g = self.inner.lock().unwrap();
            g.active_strategy = Some(strat.name.clone());
            g.started_at = Some(Instant::now());
        }
        self.set_state(
            if is_test_run {
                EngineState::Testing
            } else {
                EngineState::Running
            },
            None,
        );
        self.append_log(&format!("winws2.exe запущен (PID {pid})."));

        // 6. Lightweight crash monitor + Watchdog (max 2 auto-restarts)
        let eng = self.clone();
        std::thread::spawn(move || eng.monitor_loop(gen));

        Ok(())
    }

    fn monitor_loop(&self, expected_gen: u64) {
        loop {
            std::thread::sleep(Duration::from_millis(800));
            let exited_code = {
                let mut g = self.inner.lock().unwrap();
                if g.child_generation != expected_gen || g.intentional_stop {
                    return;
                }
                if let Some(c) = g.child.as_mut() {
                    match c.try_wait() {
                        Ok(Some(status)) => Some(status.code().unwrap_or(-1)),
                        Ok(None) => None,
                        Err(_) => Some(-1),
                    }
                } else {
                    return;
                }
            };

            if let Some(code) = exited_code {
                self.append_log(&format!("winws2.exe неожиданно завершился (код {code})."));

                let should_restart = {
                    let mut g = self.inner.lock().unwrap();
                    if g.child_generation != expected_gen || g.intentional_stop {
                        return;
                    }
                    let was_stable = g.started_at.is_some_and(|t| t.elapsed() >= Duration::from_secs(60));
                    if was_stable {
                        g.consecutive_restarts = 0;
                    }
                    g.started_at = None;
                    let cooldown_ok = g
                        .last_restart_at
                        .is_none_or(|t| t.elapsed() >= Duration::from_secs(3));

                    if !g.is_test_mode
                        && code != 87
                        && g.consecutive_restarts < MAX_AUTO_RESTARTS
                        && cooldown_ok
                        && g.last_strategy.is_some()
                        && g.last_config.is_some()
                    {
                        g.consecutive_restarts += 1;
                        g.last_restart_at = Some(Instant::now());
                        Some((
                            g.consecutive_restarts,
                            g.last_strategy.clone().unwrap(),
                            g.last_config.clone().unwrap(),
                        ))
                    } else {
                        None
                    }
                };

                if let Some((attempt, strat, cfg)) = should_restart {
                    self.append_log(&format!(
                        "Watchdog: автовосстановление {attempt}/{MAX_AUTO_RESTARTS} через 2 с…"
                    ));
                    std::thread::sleep(Duration::from_secs(2));
                    let _op = self.op_lock.lock().unwrap();
                    let still_ok = {
                        let g = self.inner.lock().unwrap();
                        !g.intentional_stop && g.child_generation == expected_gen
                    };
                    if still_ok {
                        let _ = self.start_locked(&strat, &cfg, false, false);
                    }
                } else {
                    self.set_state(
                        EngineState::Error,
                        Some(format!("winws2.exe завершился (код {code}) · см. «Лог».")),
                    );
                }
                return;
            }
        }
    }

    fn dry_run_validate(&self, winws: &PathBuf, bin_dir: &PathBuf, arguments: &str) -> Result<(), String> {
        for attempt in 0..2 {
            let mut cmd = Command::new(winws);
            cmd.raw_arg(format!("--dry-run {arguments}"))
                .current_dir(bin_dir)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .creation_flags(CREATE_NO_WINDOW);

            let Ok(mut child) = cmd.spawn() else {
                return Ok(());
            };

            let deadline = Instant::now() + Duration::from_secs(4);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) => {
                        if Instant::now() >= deadline {
                            let _ = child.kill();
                            let _ = child.wait();
                            return Ok(());
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Err(_) => return Ok(()),
                }
            }

            let Ok(out) = child.wait_with_output() else {
                return Ok(());
            };
            if out.status.success() {
                return Ok(());
            }

            let err_text = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let out_text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let lower = format!("{err_text}\n{out_text}").to_ascii_lowercase();

            if lower.contains("dry-run") {
                return Ok(());
            }
            if lower.contains("already running with the same filter") {
                if attempt == 0 {
                    let _ = run_hidden_command("taskkill.exe", &["/F", "/IM", "winws2.exe"], 1500);
                    std::thread::sleep(Duration::from_millis(180));
                    continue;
                }
                return Ok(());
            }

            let first = err_text
                .lines()
                .chain(out_text.lines().rev())
                .find(|l| !l.trim().is_empty())
                .unwrap_or("Ошибка конфигурации winws2");
            return Err(first.to_string());
        }
        Ok(())
    }

    fn stop_locked(&self, unload_windivert: bool, target_state: EngineState) {
        if target_state == EngineState::Stopped {
            self.set_state(EngineState::Stopping, None);
        }

        let child = {
            let mut g = self.inner.lock().unwrap();
            g.intentional_stop = true;
            g.started_at = None;
            g.child.take()
        };

        if let Some(mut c) = child {
            let _ = c.kill();
            let _ = c.wait();
        }

        // Clean any stray winws / winws2 processes
        let _ = run_hidden_command("taskkill.exe", &["/F", "/IM", "winws2.exe"], 2000);
        let _ = run_hidden_command("taskkill.exe", &["/F", "/IM", "winws.exe"], 2000);

        if unload_windivert {
            for drv in ["WinDivert", "WinDivert14"] {
                let _ = run_hidden_command("sc.exe", &["stop", drv], 2500);
                let _ = run_hidden_command("sc.exe", &["delete", drv], 2500);
            }
        }

        if target_state == EngineState::Stopped {
            self.append_log(if unload_windivert {
                "Обход остановлен, драйвер WinDivert выгружен — сеть чистая."
            } else {
                "Обход остановлен."
            });
            self.set_state(EngineState::Stopped, None);
        }
    }

    fn ensure_no_conflicting_zapret_service(&self) {
        let (code, out) = run_hidden_command("sc.exe", &["query", "zapret"], 2500);
        if code == 0 && out.to_ascii_uppercase().contains("RUNNING") {
            self.append_log("Обнаружена служба Windows 'zapret' — останавливаю…");
            let _ = run_hidden_command("sc.exe", &["stop", "zapret"], 4000);
        }
    }
}
