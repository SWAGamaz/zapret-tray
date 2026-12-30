#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod config;
mod diagnostics;
mod dns;
mod dot_matrix;
mod engine;
mod games;
mod lists;
mod strategy;
mod tester;
mod tray;
mod ui;
mod updater;
mod winutil;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};

use eframe::egui;
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE,
    INFINITE,
};

use crate::winutil::{allow_any_foreground, monotonic_ms, show_and_focus_window, to_wide_null};

const MUTEX_NAME: &str = "Local\\ZapretTray_SingleInstance_v2";
const WAKE_EVENT_NAME: &str = "Local\\ZapretTray_WakeEvent_v2";

struct SingleInstanceGuard {
    mutex: HANDLE,
    wake_event: HANDLE,
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        unsafe {
            if !self.wake_event.is_null() {
                CloseHandle(self.wake_event);
            }
            if !self.mutex.is_null() {
                CloseHandle(self.mutex);
            }
        }
    }
}

fn acquire_single_instance() -> Option<SingleInstanceGuard> {
    unsafe {
        let m_name = to_wide_null(MUTEX_NAME);
        let mutex = CreateMutexW(std::ptr::null(), 1, m_name.as_ptr());
        if !mutex.is_null() && GetLastError() == ERROR_ALREADY_EXISTS {
            allow_any_foreground();
            let e_name = to_wide_null(WAKE_EVENT_NAME);
            let existing = OpenEventW(EVENT_MODIFY_STATE, 0, e_name.as_ptr());
            if !existing.is_null() {
                SetEvent(existing);
                CloseHandle(existing);
            }
            CloseHandle(mutex);
            return None;
        }

        let e_name = to_wide_null(WAKE_EVENT_NAME);
        let wake_event = CreateEventW(std::ptr::null(), 0, 0, e_name.as_ptr());
        Some(SingleInstanceGuard { mutex, wake_event })
    }
}

fn resolve_base_dir() -> PathBuf {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."));

    // 1. Prefer existing 'core' next to the executable (or up the tree during dev)
    let mut cur = Some(exe_dir.as_path());
    while let Some(d) = cur {
        if d.join("core").is_dir() {
            return d.to_path_buf();
        }
        cur = d.parent();
    }

    // 2. Clean PC: store config.json and download 'core' directly next to ZapretTray.exe
    exe_dir
}

fn main() {
    let args: Vec<String> = std::env::args().collect();

    // Fast CLI self-test mode (no GUI window, for automated CI/local verification)
    if args.iter().any(|a| a == "--self-test") {
        run_cli_self_test();
        return;
    }

    // Optional screenshot preview mode (used for 1-to-1 visual QA)
    let preview_capture = if args.len() >= 3 && args[1].eq_ignore_ascii_case("--screenshot") {
        let out = PathBuf::from(&args[2]);
        let mode = args.get(3).cloned().unwrap_or_default();
        Some((out, mode))
    } else {
        None
    };

    let instance = if preview_capture.is_none() {
        let Some(inst) = acquire_single_instance() else {
            return;
        };
        Some(inst)
    } else {
        None
    };

    let start_minimized = args.iter().any(|a| a.eq_ignore_ascii_case("--minimized"));
    let base_dir = resolve_base_dir();
    let core_dir = base_dir.join("core");

    let main_hwnd = Arc::new(AtomicUsize::new(0));
    let last_blur_hide_ms = Arc::new(AtomicU64::new(0));
    let last_show_ms = Arc::new(AtomicU64::new(0));
    let egui_ctx_slot: Arc<Mutex<Option<egui::Context>>> = Arc::new(Mutex::new(None));

    let (wake_tx, wake_rx) = mpsc::channel();
    let wake_handle_raw = instance.as_ref().map(|i| i.wake_event as usize).unwrap_or(0);
    if wake_handle_raw != 0 {
        let hwnd_w = main_hwnd.clone();
        let blur_w = last_blur_hide_ms.clone();
        let show_w = last_show_ms.clone();
        let ctx_w = egui_ctx_slot.clone();
        std::thread::spawn(move || loop {
            unsafe {
                if WaitForSingleObject(wake_handle_raw as HANDLE, INFINITE) == 0 {
                    show_w.store(monotonic_ms(), Ordering::Relaxed);
                    blur_w.store(0, Ordering::Relaxed);
                    if wake_tx.send(()).is_err() {
                        break;
                    }
                    let h = hwnd_w.load(Ordering::Relaxed);
                    if h != 0 {
                        show_and_focus_window(h);
                    }
                    if let Ok(g) = ctx_w.lock() {
                        if let Some(c) = g.as_ref() {
                            c.request_repaint();
                        }
                    }
                } else {
                    break;
                }
            }
        });
    }

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Zapret Tray")
        .with_decorations(false)
        .with_transparent(true)
        .with_inner_size([380.0, 372.0])
        .with_min_inner_size([380.0, 372.0])
        .with_max_inner_size([380.0, 372.0])
        .with_resizable(false)
        .with_always_on_top()
        .with_taskbar(false);

    if preview_capture.is_some() {
        viewport = viewport.with_position([-2000.0, 100.0]);
    } else if start_minimized {
        viewport = viewport.with_position([-3000.0, -3000.0]);
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    let _ = eframe::run_native(
        "Zapret Tray",
        options,
        Box::new(move |cc| {
            if let Ok(mut g) = egui_ctx_slot.lock() {
                *g = Some(cc.egui_ctx.clone());
            }
            Ok(Box::new(ui::ZapretApp::new(
                cc,
                base_dir,
                core_dir,
                start_minimized,
                wake_rx,
                main_hwnd,
                last_blur_hide_ms,
                last_show_ms,
                preview_capture,
            )))
        }),
    );

    drop(instance);
}

fn run_cli_self_test() {
    let base_dir = resolve_base_dir();
    let core_dir = base_dir.join("core");
    let strategies = strategy::discover_strategies(&core_dir);
    assert_eq!(strategies.len(), 24, "Expected 24 strategies");

    let lm = lists::ListManager::new(core_dir.clone());
    lm.sync_for_config(&config::AppConfig::default());

    let mut combos = 0usize;
    for s in &strategies {
        for yt in config::YoutubeWsMode::ALL {
            let cfg = config::AppConfig {
                youtube_ws: yt,
                ..Default::default()
            };
            let cmd = strategy::build_arguments(&s.file_path, &cfg).expect("parse strategy");
            assert!(!cmd.contains("%GameFilter"), "Unexpanded var in {}", s.name);
            assert!(!cmd.contains("wssize_fixer"), "Stale wssize_fixer in {}", s.name);
            if yt != config::YoutubeWsMode::Disabled {
                assert!(cmd.contains("wssize-compensate.lua"), "Missing v2.0.0 lua");
                assert!(cmd.contains("wssize_compensate"), "Missing v2.0.0 fn");
            }
            // Verify ALT10-style Vivox voice profiles are injected BEFORE Domain TLS / GameFilter UDP
            let vivox_pos = cmd.find("--name=\"Vivox Voice\"").expect("Missing Vivox Voice profile");
            let dom_tls_pos = cmd.find("--name=\"Domain TLS\"").expect("Missing Domain TLS profile");
            assert!(vivox_pos < dom_tls_pos, "Vivox Voice must precede Domain TLS in {}", s.name);
            assert!(cmd.contains("--name=\"Vivox IP TLS\""), "Missing Vivox IP TLS in {}", s.name);
            assert!(cmd.contains("--name=\"Vivox Quic\""), "Missing Vivox Quic in {}", s.name);
            assert!(cmd.contains("--name=\"Vivox UDP\""), "Missing Vivox UDP in {}", s.name);
            combos += 1;
        }
    }

    // Verify disabling game preset omits Vivox injection cleanly
    let s_alt4 = strategies.iter().find(|s| s.name == "general (ALT4)").expect("ALT4");
    let cmd_no_preset = strategy::build_arguments(
        &s_alt4.file_path,
        &config::AppConfig {
            wardogs_domains_enabled: false,
            ..Default::default()
        },
    )
    .expect("parse ALT4 without preset");
    assert!(!cmd_no_preset.contains("Vivox Voice"), "Vivox should be off when preset disabled");

    // Verify dynamic hybrid Auto-Mix synthesis (including conflicting zero4 blob names!)
    let s_alt13 = strategies.iter().find(|s| s.name == "general (ALT13)").expect("ALT13");
    let s_fta3 = strategies.iter().find(|s| s.name == "general (FAKE TLS AUTO ALT3)").expect("FTA3");
    let s_alt11 = strategies.iter().find(|s| s.name == "general (ALT11)").expect("ALT11");
    for (yt_s, net_s) in [(s_alt13, s_alt4), (s_fta3, s_alt11)] {
        let mix = strategy::synthesize_auto_mix(&core_dir, yt_s, net_s).expect("synthesize auto-mix");
        let cmd = strategy::build_arguments(&mix.file_path, &config::AppConfig::default()).expect("parse auto-mix");
        assert!(cmd.contains("--name=\"Youtube\""), "auto-mix missing Youtube profile");
        assert!(cmd.contains("--name=\"Vivox Voice\""), "auto-mix missing Vivox Voice profile");
        assert!(cmd.contains("--name=\"Domain TLS\""), "auto-mix missing Domain TLS profile");
        assert!(!cmd.contains("%GameFilter"), "unexpanded var in auto-mix");
    }
    strategy::remove_auto_mix(&core_dir);

    let user_gen_txt = std::fs::read_to_string(lm.user_general_path()).expect("read user general");
    assert!(user_gen_txt.contains("api.epicgames.dev"), "Missing api.epicgames.dev");
    assert!(user_gen_txt.contains("ns.photonengine.io"), "Missing ns.photonengine.io");
    assert!(user_gen_txt.contains("embark.games"), "Missing embark.games");
    assert!(user_gen_txt.contains("roblox.com"), "Missing roblox.com");
    assert!(
        !user_gen_txt.lines().any(|l| l.trim().eq_ignore_ascii_case("vivox.com")),
        "vivox.com must be routed via dedicated Vivox Voice profile, not generic Domain TLS"
    );
    let vivox_ipset = std::fs::read_to_string(lm.ipset_vivox_path()).expect("read ipset-vivox");
    assert!(vivox_ipset.contains("85.236.96.0/21"), "Missing Vivox subnet 85.236.96.0/21");
    assert!(vivox_ipset.contains("85.236.104.0/23"), "Missing Vivox subnet 85.236.104.0/23");
    let base_excl_txt = std::fs::read_to_string(core_dir.join("lists\\list-exclude.txt")).expect("read base exclude");
    assert!(
        !base_excl_txt.lines().any(|l| l.trim().eq_ignore_ascii_case("epicgames.dev")),
        "epicgames.dev must be unexcluded when wardogs_domains_enabled=true"
    );

    // Verify curated game catalog, backend routing, and Win32 process matching
    let empty_gp = std::collections::BTreeMap::new();
    assert!(games::KNOWN_GAMES.len() >= 18, "Expected >= 18 built-in games");
    let g_phasmo = games::match_running_game(&["explorer.exe".into(), "phasmophobia.exe".into()], &empty_gp)
        .expect("match Phasmophobia");
    assert_eq!(g_phasmo.id, "phasmophobia");
    assert_eq!(g_phasmo.backend, games::GameBackend::Photon);
    let g_repo = games::match_running_game(&["repo.exe".into()], &empty_gp).expect("match R.E.P.O.");
    assert_eq!(g_repo.id, "repo");
    assert_eq!(g_repo.backend, games::GameBackend::Photon);
    let g_wd = games::match_running_game(&["wardogs-win64-shipping.exe".into()], &empty_gp)
        .expect("match WARDOGS");
    assert_eq!(g_wd.id, "wardogs");
    assert_eq!(g_wd.backend, games::GameBackend::Wardogs);
    let g_finals = games::find_game_by_id("the_finals", &empty_gp).expect("find THE FINALS");
    assert_eq!(g_finals.backend, games::GameBackend::Embark);
    let g_roblox = games::find_game_by_id("roblox", &empty_gp).expect("find Roblox");
    assert_eq!(g_roblox.backend, games::GameBackend::Roblox);
    assert_eq!(games::compact_strategy_tag("general (ALT4)"), "ALT4");
    assert_eq!(games::compact_strategy_tag("general (AUTO-MIX)"), "Микс");
    assert!(!games::list_running_exes().is_empty(), "Win32 process snapshot must return processes");
    for p in [
        lm.user_ipset_exclude_path(),
        lm.user_general_path(),
        lm.user_exclude_path(),
        lm.ipset_all_path(),
        lm.ipset_vivox_path(),
    ] {
        let bytes = std::fs::read(&p).expect("read list");
        assert!(!bytes.starts_with(&[0xEF, 0xBB, 0xBF]), "BOM in {:?}", p);
    }

    assert!(updater::is_newer_version("2.0.10", "2.0.2"));
    assert!(!updater::is_newer_version("v2.0.0", "2.0.0"));
    assert!(!updater::is_newer_version("2.0.0", "2.0.1"));

    // Live GitHub check + ETag 304 + clean-PC SHA-256 install + in-place upgrade preserving user domains
    let clean_base = std::env::temp_dir().join(format!("zapret_rs_test_{}", std::process::id()));
    let clean_core = clean_base.join("core");
    let clean_lm = lists::ListManager::new(clean_core.clone());
    let upd = updater::GitHubUpdater::new(clean_core.clone(), clean_lm.clone());
    let eng = engine::ZapretEngine::new(clean_core.clone(), clean_lm.clone());
    let chk = upd.check_core_update("");
    assert!(chk.success && chk.asset_url.is_some(), "GitHub check failed: {}", chk.message);
    let chk_cached = upd.check_core_update("");
    assert!(chk_cached.success && chk_cached.latest_version == chk.latest_version, "ETag 304 check failed");
    let (ok, msg) = upd.download_and_install_core(&config::AppConfig::default(), &eng, |_, _| {});
    assert!(ok, "GitHub clean-PC install failed: {msg}");

    // Verify upgrading an existing core folder preserves custom user domains verbatim
    let custom_marker = "my-custom-domain.example\n";
    let user_list = clean_lm.user_general_path();
    let existing = std::fs::read_to_string(&user_list).unwrap_or_default();
    std::fs::write(&user_list, format!("{existing}\n{custom_marker}")).expect("write custom domain");
    let (ok2, msg2) = upd.download_and_install_core(&config::AppConfig::default(), &eng, |_, _| {});
    let after_upgrade = std::fs::read_to_string(&user_list).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&clean_base);
    assert!(ok2, "GitHub in-place upgrade failed: {msg2}");
    assert!(after_upgrade.contains("my-custom-domain.example"), "User domains lost on upgrade");

    let chk_app = upd.check_app_update("SWAGamaz/zapret-tray");
    assert!(chk_app.success && chk_app.asset_url.is_some(), "App update check failed: {}", chk_app.message);

    let diags = diagnostics::run_all(&core_dir);
    assert!(diags.len() >= 8);

    // Write test marker file so Windows subsystem executable can report PASS reliably
    if let Some(out_path) = std::env::args().nth(2) {
        let summary = format!(
            "PASS\nstrategies={}\ncombos={}\ngithub_tag={}\ngithub_sha256={}\ninstall_msg={}\ndiags={}\n",
            strategies.len(),
            combos,
            chk.latest_version.unwrap_or_default(),
            chk.expected_sha256.unwrap_or_default(),
            msg,
            diags.len()
        );
        let _ = std::fs::write(out_path, summary);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_end_to_end_verification() {
        run_cli_self_test();
    }
}
