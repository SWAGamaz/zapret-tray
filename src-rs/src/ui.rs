use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontFamily, FontId, Frame, Id, Layout, Mesh, Pos2,
    Rect, RichText, ScrollArea, Sense, Shape, Stroke, StrokeKind, Vec2, ViewportCommand,
};

use crate::autostart;
use crate::config::{AppConfig, GameFilterMode, GameProfile, IpSetMode, StrategyScore, YoutubeWsMode};
use crate::diagnostics::{self, DiagSeverity, DiagnosticItem};
use crate::dns;
use crate::dot_matrix::{paint_dot_matrix, paint_phosphor_led};
use crate::engine::{EngineState, ZapretEngine};
use crate::games::{self, DetectedGame, GameBackend};
use crate::lists::ListManager;
use crate::strategy::{self, StrategyInfo};
use crate::tester;
use crate::tray::{TrayEvent, TrayHandle};
use crate::updater::{self, GitHubUpdater, ReleaseCheckResult};
use crate::winutil::{
    copy_to_clipboard, find_current_thread_window_by_title, get_work_area, hide_window_sync,
    monotonic_ms, open_notepad_and_select_hosts, open_with_shell, show_and_focus_window,
};

// Exact DarkTheme.xaml palette — strictly pure carbon / obsidian (zero blue/slate tints)
const BG_CANVAS: Color32 = Color32::from_rgb(0x09, 0x0A, 0x0A);
const BG_MODULE: Color32 = Color32::from_rgb(0x14, 0x14, 0x16);
const BG_CHAMBER: Color32 = Color32::from_rgb(0x1D, 0x1D, 0x1F);
const BG_PILL: Color32 = Color32::from_rgb(0x26, 0x26, 0x29);
const BG_PILL_HOVER: Color32 = Color32::from_rgb(0x32, 0x32, 0x36);

// Exact sRGB Porter-Duff premultiplied color (matches WPF Color.FromArgb 1-to-1 without egui gamma boost)
#[inline]
const fn srgba(r: u8, g: u8, b: u8, a: u8) -> Color32 {
    let pr = ((r as u16 * a as u16 + 127) / 255) as u8;
    let pg = ((g as u16 * a as u16 + 127) / 255) as u8;
    let pb = ((b as u16 * a as u16 + 127) / 255) as u8;
    Color32::from_rgba_premultiplied(pr, pg, pb, a)
}

// Exact subtle translucent hairline borders matching WPF #16FFFFFF / #22FFFFFF / #26FFFFFF
const BORDER_HAIRLINE: Color32 = srgba(0xFF, 0xFF, 0xFF, 0x16);
const BORDER_OUTER: Color32 = srgba(0xFF, 0xFF, 0xFF, 0x22);
const BORDER_STRONG: Color32 = srgba(0xFF, 0xFF, 0xFF, 0x26);
const SPECULAR_TOP: Color32 = srgba(0xFF, 0xFF, 0xFF, 0x28);

const TEXT_PRIMARY: Color32 = Color32::from_rgb(0xF5, 0xF5, 0xF7);
const TEXT_SECONDARY: Color32 = Color32::from_rgb(0x8E, 0x8E, 0x93);
const TEXT_MUTED: Color32 = Color32::from_rgb(0x6E, 0x6E, 0x73);

const EMERALD: Color32 = Color32::from_rgb(0x22, 0xC5, 0x5E);
const AMBER: Color32 = Color32::from_rgb(0xF5, 0x9E, 0x0B);
const CRIMSON: Color32 = Color32::from_rgb(0xDC, 0x26, 0x26);
const TERRACOTTA: Color32 = Color32::from_rgb(0xEA, 0x58, 0x0C);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveTab {
    Main,
    Settings,
    Network,
    Log,
}

#[derive(Debug, Clone)]
pub struct PreviewCapture {
    pub output_path: PathBuf,
    pub mode: String,
    pub frames_rendered: u32,
    pub requested: bool,
}

#[derive(Debug, Clone)]
struct BaseProfileSnapshot {
    strategy: String,
    game_filter: GameFilterMode,
    ip_set: IpSetMode,
    was_running: bool,
}

enum BgMessage {
    AutostartSynced(bool),
    DiagnosticsReady(Vec<DiagnosticItem>, bool),
    MaintenanceResult(String),
    HostsChecked(String, Option<PathBuf>),
    ProbeFinished(String, Option<(String, StrategyScore)>),
    StrategyScored(String, StrategyScore),
    AutoPickProgress(String, usize, usize),
    AutoPickFinished(Option<String>, String),
    GameStateChanged {
        game: Option<DetectedGame>,
        apply_override: Option<(String, GameFilterMode, IpSetMode)>,
    },
    UpdatesChecked {
        core_res: ReleaseCheckResult,
        app_res: Option<ReleaseCheckResult>,
        silent: bool,
    },
    UpdateProgress(u8, String),
    CoreInstallFinished(bool, String, bool),
    AppSelfUpdateStarted(bool, String),
}

pub struct ZapretApp {
    base_dir: PathBuf,
    core_dir: PathBuf,
    config: AppConfig,
    shared_config: Arc<Mutex<AppConfig>>,
    shared_base_snapshot: Arc<Mutex<Option<BaseProfileSnapshot>>>,
    shared_busy: Arc<AtomicBool>,
    active_game: Option<DetectedGame>,
    scan_target_game: Option<DetectedGame>,
    list_manager: ListManager,
    engine: ZapretEngine,
    updater: Arc<GitHubUpdater>,
    strategies: Vec<StrategyInfo>,
    shared_strategies: Arc<Mutex<Vec<StrategyInfo>>>,
    tray: Option<Arc<TrayHandle>>,
    tray_ui_rx: Receiver<TrayEvent>,
    wake_rx: Receiver<()>,
    main_hwnd: Arc<AtomicUsize>,
    last_blur_hide_ms: Arc<AtomicU64>,
    last_show_ms: Arc<AtomicU64>,

    bg_tx: Sender<BgMessage>,
    bg_rx: Receiver<BgMessage>,

    tab: ActiveTab,
    is_visible: bool,
    is_pinned: bool,
    positioned_once: bool,
    was_focused: bool,
    ignore_blur_until: Instant,
    pending_startup_hide: u8,
    is_exiting: bool,

    is_auto_picking: bool,
    auto_pick_cancel: Arc<AtomicBool>,
    auto_pick_status: String,

    is_probing: bool,
    probe_text: String,

    is_updating: bool,
    is_checking_updates: bool,
    last_update_check_at: Instant,
    update_pct: u8,
    update_status: String,
    available_core_ver: Option<String>,
    pending_app_update: Option<ReleaseCheckResult>,
    core_version: String,
    core_installed: bool,

    diagnostics: Vec<DiagnosticItem>,
    doh_active: bool,
    diag_busy: bool,
    maintenance_note: String,

    preview: Option<PreviewCapture>,
    preview_force_active: bool,
}

impl ZapretApp {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        base_dir: PathBuf,
        core_dir: PathBuf,
        start_minimized: bool,
        wake_rx: Receiver<()>,
        main_hwnd: Arc<AtomicUsize>,
        last_blur_hide_ms: Arc<AtomicU64>,
        last_show_ms: Arc<AtomicU64>,
        preview_capture: Option<(PathBuf, String)>,
    ) -> Self {
        configure_fonts_and_style(&cc.egui_ctx);

        let is_preview = preview_capture.is_some();
        if !is_preview {
            let detected = find_current_thread_window_by_title("Zapret Tray");
            if detected != 0 {
                main_hwnd.store(detected, Ordering::Relaxed);
            }
        }

        let mut config = AppConfig::load(&base_dir);
        let list_manager = ListManager::new(core_dir.clone());
        let updater = Arc::new(GitHubUpdater::new(core_dir.clone(), list_manager.clone()));
        let core_installed = updater.is_core_installed();
        if core_installed && !is_preview {
            list_manager.ensure_base_user_lists();
        }

        let engine = ZapretEngine::new(core_dir.clone(), list_manager.clone());
        let strategies = strategy::discover_strategies(&core_dir);
        let core_version = updater.local_core_version();

        if !strategies.is_empty()
            && !strategies
                .iter()
                .any(|s| s.name.eq_ignore_ascii_case(&config.selected_strategy))
        {
            if let Some(alt11) = strategies
                .iter()
                .find(|s| s.name.eq_ignore_ascii_case("general (ALT11)"))
                .or_else(|| strategies.first())
            {
                config.selected_strategy = alt11.name.clone();
            }
        }

        let shared_config = Arc::new(Mutex::new(config.clone()));
        let shared_strategies = Arc::new(Mutex::new(strategies.clone()));
        let shared_base_snapshot: Arc<Mutex<Option<BaseProfileSnapshot>>> = Arc::new(Mutex::new(None));
        let shared_busy = Arc::new(AtomicBool::new(false));
        let (tray_ui_tx, tray_ui_rx) = mpsc::channel::<TrayEvent>();

        let tray = if is_preview {
            None
        } else {
            let repaint_ctx = cc.egui_ctx.clone();
            let (t, raw_tray_rx) = TrayHandle::spawn(
                main_hwnd.clone(),
                last_blur_hide_ms.clone(),
                last_show_ms.clone(),
                move || {
                    repaint_ctx.request_repaint();
                },
            );
            let t = Arc::new(t);
            let tray_for_eng = t.clone();
            let eng_for_cb = engine.clone();
            let ctx_for_eng = cc.egui_ctx.clone();
            engine.set_state_listener(move |st| {
                let snap = eng_for_cb.snapshot();
                tray_for_eng.update_status(st, snap.active_strategy.as_deref());
                ctx_for_eng.request_repaint();
            });

            // Dedicated background dispatcher so tray actions (Toggle, Sleep Resume, Exit)
            // work immediately even while the eframe window is hidden (SW_HIDE)!
            let eng_bg = engine.clone();
            let cfg_bg = shared_config.clone();
            let strats_bg = shared_strategies.clone();
            let tray_bg = t.clone();
            let ctx_bg = cc.egui_ctx.clone();
            std::thread::spawn(move || {
                while let Ok(ev) = raw_tray_rx.recv() {
                    match ev {
                        TrayEvent::SystemResume => {
                            let e = eng_bg.clone();
                            std::thread::spawn(move || e.on_system_resume());
                        }
                        TrayEvent::Exit => {
                            tray_bg.shutdown();
                            eng_bg.shutdown_clean();
                            std::process::exit(0);
                        }
                        TrayEvent::ToggleBypass => {
                            let st = eng_bg.snapshot().state;
                            if matches!(st, EngineState::Starting | EngineState::Stopping | EngineState::Testing) {
                                continue;
                            }
                            let cfg = cfg_bg.lock().unwrap().clone();
                            let strat = {
                                let list = strats_bg.lock().unwrap();
                                list.iter()
                                    .find(|s| s.name.eq_ignore_ascii_case(&cfg.selected_strategy))
                                    .cloned()
                                    .or_else(|| list.first().cloned())
                            };
                            let e = eng_bg.clone();
                            let c = ctx_bg.clone();
                            std::thread::spawn(move || {
                                if st == EngineState::Running {
                                    e.stop(cfg.unload_win_divert_on_stop);
                                } else if let Some(s) = strat {
                                    let _ = e.start(&s, &cfg, false);
                                }
                                c.request_repaint();
                            });
                        }
                        other => {
                            let _ = tray_ui_tx.send(other);
                            ctx_bg.request_repaint();
                        }
                    }
                }
            });

            Some(t)
        };

        let (bg_tx, bg_rx) = mpsc::channel();

        let probe_text = if strategies.is_empty() {
            "Нажмите «Скачать» ниже".to_string()
        } else {
            format!("{} стратегии · готово", strategies.len())
        };

        let mut app = Self {
            base_dir: base_dir.clone(),
            core_dir: core_dir.clone(),
            config,
            shared_config,
            shared_base_snapshot,
            shared_busy,
            active_game: None,
            scan_target_game: None,
            list_manager,
            engine,
            updater,
            strategies,
            shared_strategies,
            tray,
            tray_ui_rx,
            wake_rx,
            main_hwnd,
            last_blur_hide_ms,
            last_show_ms,
            bg_tx,
            bg_rx,
            tab: ActiveTab::Main,
            is_visible: is_preview || !start_minimized || !core_installed,
            is_pinned: false,
            positioned_once: is_preview,
            was_focused: false,
            ignore_blur_until: Instant::now() + Duration::from_millis(450),
            pending_startup_hide: if !is_preview && start_minimized && core_installed { 2 } else { 0 },
            is_exiting: false,
            is_auto_picking: false,
            auto_pick_cancel: Arc::new(AtomicBool::new(false)),
            auto_pick_status: String::new(),
            is_probing: false,
            probe_text,
            is_updating: false,
            is_checking_updates: false,
            last_update_check_at: Instant::now(),
            update_pct: 0,
            update_status: format!("Версия {} · актуальна", updater::APP_VERSION),
            available_core_ver: None,
            pending_app_update: None,
            core_version,
            core_installed,
            diagnostics: Vec::new(),
            doh_active: dns::is_windows_doh_enabled() || dns::has_backup(&base_dir),
            diag_busy: false,
            maintenance_note: String::new(),
            preview: preview_capture.map(|(p, m)| PreviewCapture {
                output_path: p,
                mode: m,
                frames_rendered: 0,
                requested: false,
            }),
            preview_force_active: false,
        };

        if let Some(prev) = app.preview.clone() {
            match prev.mode.as_str() {
                "active" => {
                    app.preview_force_active = true;
                    app.probe_text = "Discord 3/3 · YouTube 2/2 · 84 ms".to_string();
                }
                "update" => {
                    app.pending_app_update = Some(ReleaseCheckResult {
                        success: true,
                        local_version: updater::APP_VERSION.to_string(),
                        latest_version: Some("v2.0.5".to_string()),
                        update_available: true,
                        asset_url: Some("https://example.invalid/ZapretTray.exe".to_string()),
                        asset_name: Some("ZapretTray.exe".to_string()),
                        expected_size: 0,
                        expected_sha256: None,
                        message: "Доступна версия 2.0.5".to_string(),
                    });
                    app.update_status = "Доступна версия 2.0.5".to_string();
                }
                "ranked" => {
                    app.config.selected_strategy = "general (ALT4)".to_string();
                    app.config.strategy_scores.insert(
                        "general (ALT4)".to_string(),
                        StrategyScore { passed: 8, total: 8, discord_ok: 3, youtube_ok: 2, game_cf_ok: 3, latency_ms: 192 },
                    );
                    app.config.strategy_scores.insert(
                        "general (FAKE TLS AUTO ALT2)".to_string(),
                        StrategyScore { passed: 8, total: 8, discord_ok: 3, youtube_ok: 2, game_cf_ok: 3, latency_ms: 224 },
                    );
                    app.config.strategy_scores.insert(
                        "general (ALT11)".to_string(),
                        StrategyScore { passed: 6, total: 8, discord_ok: 3, youtube_ok: 2, game_cf_ok: 1, latency_ms: 268 },
                    );
                    app.config.strategy_scores.insert(
                        "general (ALT2)".to_string(),
                        StrategyScore { passed: 3, total: 8, discord_ok: 1, youtube_ok: 1, game_cf_ok: 1, latency_ms: 410 },
                    );
                    app.probe_text = "Рабочих 8/8: 2 · лучшая ALT4".to_string();
                    cc.egui_ctx.memory_mut(|m| m.open_popup(Id::new("strategy_obsidian_combo").with("popup")));
                }
                "game" => {
                    app.preview_force_active = true;
                    app.config.selected_game_id = Some("wardogs".to_string());
                    app.config.selected_strategy = "general (ALT4)".to_string();
                    app.config.game_profiles.insert(
                        "wardogs".to_string(),
                        GameProfile {
                            display_name: "WARDOGS".to_string(),
                            strategy: "general (ALT4)".to_string(),
                            game_filter: GameFilterMode::Udp,
                            ip_set: IpSetMode::Loaded,
                            enabled: true,
                            strategy_scores: Default::default(),
                        },
                    );
                    app.probe_text = "DC 3/3 · YT 2/2 · WARDOGS 4/4 · 164 ms".to_string();
                }
                "games_popup" => {
                    app.preview_force_active = true;
                    app.config.selected_game_id = Some("wardogs".to_string());
                    app.config.selected_strategy = "general (ALT4)".to_string();
                    app.config.game_profiles.insert(
                        "wardogs".to_string(),
                        GameProfile {
                            display_name: "WARDOGS".to_string(),
                            strategy: "general (ALT4)".to_string(),
                            game_filter: GameFilterMode::Udp,
                            ip_set: IpSetMode::Loaded,
                            enabled: true,
                            strategy_scores: Default::default(),
                        },
                    );
                    app.config.game_profiles.insert(
                        "phasmophobia".to_string(),
                        GameProfile {
                            display_name: "Phasmophobia".to_string(),
                            strategy: "general (ALT11)".to_string(),
                            game_filter: GameFilterMode::Udp,
                            ip_set: IpSetMode::Loaded,
                            enabled: true,
                            strategy_scores: Default::default(),
                        },
                    );
                    app.probe_text = "DC 3/3 · YT 2/2 · WARDOGS 4/4 · 164 ms".to_string();
                    cc.egui_ctx
                        .memory_mut(|m| m.open_popup(Id::new("game_footer_combo").with("popup")));
                }
                "settings" => app.tab = ActiveTab::Settings,
                "diag" => {
                    app.tab = ActiveTab::Network;
                    app.diagnostics = diagnostics::run_all(&core_dir);
                }
                "log" => app.tab = ActiveTab::Log,
                _ => {}
            }
            return app;
        }

        // Background: sync Task Scheduler autostart status
        let tx_auto = app.bg_tx.clone();
        let ctx_auto = cc.egui_ctx.clone();
        std::thread::spawn(move || {
            let enabled = autostart::is_enabled();
            let _ = tx_auto.send(BgMessage::AutostartSynced(enabled));
            ctx_auto.request_repaint();
        });

        if app.config.check_updates_on_startup {
            app.spawn_github_check(&cc.egui_ctx, true);
        }

        if app.config.auto_enable_on_startup && app.core_installed {
            app.spawn_start_selected(&cc.egui_ctx);
        }

        // Background Win32 game process watcher (runs even while tray window is hidden!)
        if !is_preview {
            let eng_w = app.engine.clone();
            let cfg_w = app.shared_config.clone();
            let strats_w = app.shared_strategies.clone();
            let base_w = app.shared_base_snapshot.clone();
            let busy_w = app.shared_busy.clone();
            let tx_w = app.bg_tx.clone();
            let ctx_w = cc.egui_ctx.clone();
            std::thread::spawn(move || {
                let mut current_game_id: Option<String> = None;
                std::thread::sleep(Duration::from_secs(2));
                loop {
                    std::thread::sleep(Duration::from_secs(3));
                    if busy_w.load(Ordering::Relaxed) {
                        continue;
                    }

                    let cfg_snap = cfg_w.lock().unwrap().clone();
                    if cfg_snap.selected_game_id.is_some() {
                        current_game_id = None;
                        continue;
                    }
                    if !cfg_snap.auto_game_profiles {
                        if current_game_id.is_some() {
                            current_game_id = None;
                            *base_w.lock().unwrap() = None;
                            let _ = tx_w.send(BgMessage::GameStateChanged {
                                game: None,
                                apply_override: None,
                            });
                            ctx_w.request_repaint();
                        }
                        continue;
                    }

                    let detected = games::detect_active_game(&cfg_snap.game_profiles);
                    let next_id = detected.as_ref().map(|g| g.id.clone());
                    if next_id == current_game_id {
                        continue;
                    }
                    current_game_id = next_id;

                    match detected {
                        Some(game) => {
                            let eng_snap = eng_w.snapshot();
                            let is_running = matches!(
                                eng_snap.state,
                                EngineState::Running | EngineState::Starting
                            );
                            {
                                let mut bg = base_w.lock().unwrap();
                                if bg.is_none() {
                                    *bg = Some(BaseProfileSnapshot {
                                        strategy: cfg_snap.selected_strategy.clone(),
                                        game_filter: cfg_snap.game_filter,
                                        ip_set: cfg_snap.ip_set,
                                        was_running: is_running,
                                    });
                                }
                            }

                            if let Some(prof) = cfg_snap.game_profiles.get(&game.id).cloned() {
                                let mut runtime_cfg = cfg_snap.clone();
                                runtime_cfg.selected_strategy = prof.strategy.clone();
                                runtime_cfg.game_filter = prof.game_filter;
                                runtime_cfg.ip_set = prof.ip_set;
                                *cfg_w.lock().unwrap() = runtime_cfg.clone();

                                if !prof.enabled {
                                    if is_running {
                                        eng_w.append_log(&format!(
                                            "[автопрофиль] Игра {} → обход отключён",
                                            game.display_name
                                        ));
                                        eng_w.stop(cfg_snap.unload_win_divert_on_stop);
                                    }
                                } else {
                                    let needs_switch = !is_running
                                        || !cfg_snap.selected_strategy.eq_ignore_ascii_case(&prof.strategy)
                                        || cfg_snap.game_filter != prof.game_filter
                                        || cfg_snap.ip_set != prof.ip_set;
                                    if needs_switch {
                                        let strat = {
                                            let list = strats_w.lock().unwrap();
                                            list.iter()
                                                .find(|s| s.name.eq_ignore_ascii_case(&prof.strategy))
                                                .cloned()
                                        };
                                        if let Some(s) = strat {
                                            eng_w.append_log(&format!(
                                                "[автопрофиль] Игра {} → {} [GF={}, IPSet={}]",
                                                game.display_name,
                                                s.name,
                                                prof.game_filter.short_label(),
                                                prof.ip_set.short_label()
                                            ));
                                            let _ = eng_w.start(&s, &runtime_cfg, false);
                                        }
                                    }
                                }

                                let _ = tx_w.send(BgMessage::GameStateChanged {
                                    game: Some(game),
                                    apply_override: Some((
                                        prof.strategy,
                                        prof.game_filter,
                                        prof.ip_set,
                                    )),
                                });
                            } else {
                                let _ = tx_w.send(BgMessage::GameStateChanged {
                                    game: Some(game),
                                    apply_override: None,
                                });
                            }
                            ctx_w.request_repaint();
                        }
                        None => {
                            let saved_base = base_w.lock().unwrap().take();
                            if let Some(base) = saved_base {
                                let eng_snap = eng_w.snapshot();
                                let is_running = matches!(
                                    eng_snap.state,
                                    EngineState::Running | EngineState::Starting
                                );
                                let mut restored_cfg = cfg_snap.clone();
                                restored_cfg.selected_strategy = base.strategy.clone();
                                restored_cfg.game_filter = base.game_filter;
                                restored_cfg.ip_set = base.ip_set;
                                *cfg_w.lock().unwrap() = restored_cfg.clone();

                                let differs = !cfg_snap.selected_strategy.eq_ignore_ascii_case(&base.strategy)
                                    || cfg_snap.game_filter != base.game_filter
                                    || cfg_snap.ip_set != base.ip_set
                                    || is_running != base.was_running;

                                if differs {
                                    eng_w.append_log(&format!(
                                        "[автопрофиль] Игра закрыта → возврат на {}",
                                        base.strategy
                                    ));
                                    if base.was_running {
                                        let strat = {
                                            let list = strats_w.lock().unwrap();
                                            list.iter()
                                                .find(|s| s.name.eq_ignore_ascii_case(&base.strategy))
                                                .cloned()
                                        };
                                        if let Some(s) = strat {
                                            let _ = eng_w.start(&s, &restored_cfg, false);
                                        }
                                    } else if is_running {
                                        eng_w.stop(cfg_snap.unload_win_divert_on_stop);
                                    }
                                }

                                let _ = tx_w.send(BgMessage::GameStateChanged {
                                    game: None,
                                    apply_override: Some((
                                        base.strategy,
                                        base.game_filter,
                                        base.ip_set,
                                    )),
                                });
                            } else {
                                let _ = tx_w.send(BgMessage::GameStateChanged {
                                    game: None,
                                    apply_override: None,
                                });
                            }
                            ctx_w.request_repaint();
                        }
                    }
                }
            });
        }

        if !app.is_visible {
            let h = app.main_hwnd.load(Ordering::Relaxed);
            if h != 0 {
                hide_window_sync(h);
            }
            cc.egui_ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        }

        app
    }

    fn save_config(&self) {
        let mut to_disk = self.config.clone();
        // While an auto-detected (unpinned) game override is active, keep the user's desktop defaults on disk
        if self.config.selected_game_id.is_none()
            && self.active_game.is_some()
            && self.config.auto_game_profiles
        {
            if let Ok(g) = self.shared_base_snapshot.lock() {
                if let Some(base) = g.as_ref() {
                    to_disk.selected_strategy = base.strategy.clone();
                    to_disk.game_filter = base.game_filter;
                    to_disk.ip_set = base.ip_set;
                }
            }
        }
        to_disk.save(&self.base_dir);
        if let Ok(mut g) = self.shared_config.lock() {
            *g = self.config.clone();
        }
    }

    fn target_game(&self) -> Option<DetectedGame> {
        if let Some(id) = self.config.selected_game_id.as_deref() {
            if let Some(g) = games::find_game_by_id(id, &self.config.game_profiles) {
                return Some(g);
            }
        }
        if self.config.auto_game_profiles {
            return self.active_game.clone();
        }
        None
    }

    fn active_backend(&self) -> GameBackend {
        self.target_game()
            .map(|g| g.backend)
            .unwrap_or(GameBackend::EosCloudflare)
    }

    fn current_strategy_scores(&self) -> &std::collections::BTreeMap<String, StrategyScore> {
        if let Some(game) = self.target_game() {
            if let Some(prof) = self.config.game_profiles.get(&game.id) {
                if !prof.strategy_scores.is_empty() {
                    return &prof.strategy_scores;
                }
            }
        }
        &self.config.strategy_scores
    }

    fn select_target_game(&mut self, ctx: &egui::Context, next_id: Option<String>) {
        if self.config.selected_game_id == next_id {
            return;
        }
        let is_running = matches!(
            self.engine.snapshot().state,
            EngineState::Running | EngineState::Starting
        );

        match next_id {
            Some(id) => {
                // Snapshot desktop defaults once when moving from Auto -> Pinned game
                if self.config.selected_game_id.is_none() {
                    let mut bg = self.shared_base_snapshot.lock().unwrap();
                    if bg.is_none() {
                        *bg = Some(BaseProfileSnapshot {
                            strategy: self.config.selected_strategy.clone(),
                            game_filter: self.config.game_filter,
                            ip_set: self.config.ip_set,
                            was_running: is_running,
                        });
                    }
                }

                self.config.selected_game_id = Some(id.clone());
                let game_name = games::find_game_by_id(&id, &self.config.game_profiles)
                    .map(|g| g.display_name)
                    .unwrap_or_else(|| id.clone());

                if let Some(prof) = self.config.game_profiles.get(&id).cloned() {
                    let changed = !self.config.selected_strategy.eq_ignore_ascii_case(&prof.strategy)
                        || self.config.game_filter != prof.game_filter
                        || self.config.ip_set != prof.ip_set;
                    self.config.selected_strategy = prof.strategy.clone();
                    self.config.game_filter = prof.game_filter;
                    self.config.ip_set = prof.ip_set;
                    self.probe_text = format!(
                        "{} · {}",
                        game_name,
                        games::compact_strategy_tag(&prof.strategy)
                    );
                    self.save_config();
                    if !prof.enabled {
                        if is_running {
                            let eng = self.engine.clone();
                            let unload = self.config.unload_win_divert_on_stop;
                            let c = ctx.clone();
                            std::thread::spawn(move || {
                                eng.stop(unload);
                                c.request_repaint();
                            });
                        }
                    } else if changed && is_running {
                        self.spawn_start_selected(ctx);
                    }
                } else {
                    let (rec_gf, rec_ip) = games::recommended_filters_for(&id);
                    let changed = self.config.game_filter != rec_gf || self.config.ip_set != rec_ip;
                    self.config.game_filter = rec_gf;
                    self.config.ip_set = rec_ip;
                    self.probe_text = format!("{game_name} · нажмите «Подбор»");
                    self.save_config();
                    if changed && is_running {
                        self.spawn_start_selected(ctx);
                    }
                }
                self.engine.append_log(&format!("[профиль] Выбрана игра: {game_name}"));
            }
            None => {
                self.config.selected_game_id = None;
                let saved_base = self.shared_base_snapshot.lock().unwrap().take();
                if let Some(base) = saved_base {
                    let changed = !self.config.selected_strategy.eq_ignore_ascii_case(&base.strategy)
                        || self.config.game_filter != base.game_filter
                        || self.config.ip_set != base.ip_set;
                    self.config.selected_strategy = base.strategy;
                    self.config.game_filter = base.game_filter;
                    self.config.ip_set = base.ip_set;
                    self.save_config();
                    if changed && is_running {
                        self.spawn_start_selected(ctx);
                    }
                } else {
                    self.save_config();
                }
                self.probe_text = format!("{} стратегии · Авто", self.strategies.len());
                self.engine.append_log("[профиль] Режим: Авто (по запущенной игре)");
            }
        }
    }

    fn remember_current_for_active_game(&mut self, enabled_override: Option<bool>) {
        let Some(game) = self.target_game() else {
            return;
        };
        if self.config.selected_game_id.is_none() && !self.config.auto_game_profiles {
            return;
        }
        let is_on = enabled_override.unwrap_or_else(|| {
            matches!(
                self.engine.snapshot().state,
                EngineState::Running | EngineState::Starting | EngineState::Testing
            )
        });
        let existing_scores = self
            .config
            .game_profiles
            .get(&game.id)
            .map(|p| p.strategy_scores.clone())
            .unwrap_or_default();
        let prof = GameProfile {
            display_name: game.display_name.clone(),
            strategy: self.config.selected_strategy.clone(),
            game_filter: self.config.game_filter,
            ip_set: self.config.ip_set,
            enabled: is_on,
            strategy_scores: existing_scores,
        };
        self.config.game_profiles.insert(game.id, prof);
        self.engine.append_log(&format!(
            "[автопрофиль] Запомнил для {}: {} [GF={}, IPSet={}]",
            game.display_name,
            if is_on {
                self.config.selected_strategy.as_str()
            } else {
                "обход выкл"
            },
            self.config.game_filter.short_label(),
            self.config.ip_set.short_label()
        ));
        self.save_config();
    }

    fn clear_active_game_profile(&mut self, ctx: &egui::Context) {
        let Some(game) = self.target_game() else {
            return;
        };
        self.config.game_profiles.remove(&game.id);
        let base_opt = self.shared_base_snapshot.lock().unwrap().clone();
        if self.config.selected_game_id.is_none() {
            if let Some(base) = base_opt {
                self.config.selected_strategy = base.strategy;
                self.config.game_filter = base.game_filter;
                self.config.ip_set = base.ip_set;
                self.save_config();
                if base.was_running {
                    self.spawn_start_selected(ctx);
                } else {
                    let eng = self.engine.clone();
                    let unload = self.config.unload_win_divert_on_stop;
                    let c = ctx.clone();
                    std::thread::spawn(move || {
                        eng.stop(unload);
                        c.request_repaint();
                    });
                }
            } else {
                self.save_config();
            }
        } else {
            self.probe_text = format!("{} · профиль сброшен", game.display_name);
            self.save_config();
        }
        self.engine.append_log(&format!(
            "[автопрофиль] Сброшен профиль для {}",
            game.display_name
        ));
    }

    fn selected_strategy(&self) -> Option<StrategyInfo> {
        self.strategies
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(&self.config.selected_strategy))
            .cloned()
            .or_else(|| self.strategies.first().cloned())
    }

    fn position_near_tray(&self, ctx: &egui::Context) {
        let (_, _, work_r, work_b) = get_work_area();
        let ppp = ctx.pixels_per_point().max(1.0);
        let x = ((work_r as f32 / ppp) - 380.0 - 10.0).max(8.0);
        let y = ((work_b as f32 / ppp) - 372.0 - 10.0).max(8.0);
        ctx.send_viewport_cmd(ViewportCommand::OuterPosition(Pos2::new(x, y)));
    }

    fn show_window(&mut self, ctx: &egui::Context) {
        self.pending_startup_hide = 0;
        self.is_visible = true;
        self.was_focused = false;
        self.ignore_blur_until = Instant::now() + Duration::from_millis(450);
        self.last_show_ms.store(monotonic_ms(), Ordering::Relaxed);
        self.last_blur_hide_ms.store(0, Ordering::Relaxed);
        let hwnd = self.main_hwnd.load(Ordering::Relaxed);
        if hwnd != 0 {
            show_and_focus_window(hwnd);
        }
        self.position_near_tray(ctx);
        ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(ViewportCommand::Focus);
        ctx.request_repaint();
    }

    fn hide_window(&mut self, ctx: &egui::Context, from_blur: bool) {
        self.is_visible = false;
        self.was_focused = false;
        if from_blur {
            self.last_blur_hide_ms.store(monotonic_ms(), Ordering::Relaxed);
        } else {
            self.last_blur_hide_ms.store(0, Ordering::Relaxed);
        }
        let hwnd = self.main_hwnd.load(Ordering::Relaxed);
        if hwnd != 0 {
            hide_window_sync(hwnd);
        }
        ctx.send_viewport_cmd(ViewportCommand::Visible(false));
    }

    fn spawn_start_selected(&self, ctx: &egui::Context) {
        let Some(strat) = self.selected_strategy() else { return };
        let eng = self.engine.clone();
        let cfg = self.config.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = eng.start(&strat, &cfg, false);
            ctx.request_repaint();
        });
    }

    fn spawn_toggle_bypass(&mut self, ctx: &egui::Context) {
        if self.is_auto_picking || self.is_updating || !self.core_installed {
            return;
        }
        let st = self.engine.snapshot().state;
        let next_on = !matches!(st, EngineState::Running | EngineState::Starting);
        if self.target_game().is_some() {
            self.remember_current_for_active_game(Some(next_on));
        }
        let eng = self.engine.clone();
        let cfg = self.config.clone();
        let strat = self.selected_strategy();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            if !next_on {
                eng.stop(cfg.unload_win_divert_on_stop);
            } else if let Some(s) = strat {
                let _ = eng.start(&s, &cfg, false);
            }
            ctx.request_repaint();
        });
    }

    fn spawn_hot_reload_if_running(&self, ctx: &egui::Context) {
        if self.engine.snapshot().state == EngineState::Running {
            self.spawn_start_selected(ctx);
        }
    }

    fn spawn_quick_probe(&mut self, ctx: &egui::Context) {
        if self.is_probing || self.is_auto_picking || self.is_updating {
            return;
        }
        self.is_probing = true;
        let backend = self.active_backend();
        self.probe_text = format!("Проверка Discord, YouTube, {}…", backend.short_label());
        let active_name = self
            .engine
            .snapshot()
            .active_strategy
            .unwrap_or_else(|| self.config.selected_strategy.clone());
        let is_running = self.engine.snapshot().state == EngineState::Running;
        let tx = self.bg_tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let cancel = AtomicBool::new(false);
            let res = tester::probe_current(&cancel, backend);
            let ping = if res.avg_latency_ms > 0 {
                format!(" · {} ms", res.avg_latency_ms)
            } else {
                String::new()
            };
            let text = format!(
                "DC {}/{} · YT {}/{} · {} {}/{}{}",
                res.discord_passed,
                res.discord_total,
                res.youtube_passed,
                res.youtube_total,
                backend.short_label(),
                res.game_passed,
                res.game_total,
                ping
            );
            let scored = is_running.then(|| (active_name, res.to_score()));
            let _ = tx.send(BgMessage::ProbeFinished(text, scored));
            ctx.request_repaint();
        });
    }

    fn start_or_stop_auto_pick(&mut self, ctx: &egui::Context) {
        if !self.core_installed || self.is_updating {
            return;
        }
        if self.is_auto_picking {
            self.auto_pick_cancel.store(true, Ordering::Relaxed);
            return;
        }

        self.tab = ActiveTab::Main;
        self.is_auto_picking = true;
        self.shared_busy.store(true, Ordering::Relaxed);
        self.auto_pick_cancel.store(false, Ordering::Relaxed);
        let target = self.target_game();
        let backend = target
            .as_ref()
            .map(|g| g.backend)
            .unwrap_or(GameBackend::EosCloudflare);
        self.scan_target_game = target.clone();
        self.auto_pick_status = match &target {
            Some(g) => format!("Подбор для {}…", g.display_name),
            None => "Полный тест стратегий…".to_string(),
        };
        self.probe_text = match &target {
            Some(g) => format!("Подбор для {}…", g.display_name),
            None => "Проверка всех стратегий…".to_string(),
        };
        if let Some(g) = &target {
            if let Some(prof) = self.config.game_profiles.get_mut(&g.id) {
                prof.strategy_scores.clear();
            }
        } else {
            self.config.strategy_scores.clear();
        }

        let eng = self.engine.clone();
        let core_dir = self.core_dir.clone();
        let strats = self.strategies.clone();
        let cfg = self.config.clone();
        let cancel = self.auto_pick_cancel.clone();
        let tx = self.bg_tx.clone();
        let ctx_p = ctx.clone();

        std::thread::spawn(move || {
            let tx_prog = tx.clone();
            let ctx_prog = ctx_p.clone();
            let tx_score = tx.clone();
            let ctx_score = ctx_p.clone();
            let summary = tester::auto_pick(
                &eng,
                &core_dir,
                &strats,
                &cfg,
                backend,
                &cancel,
                |name, idx, total| {
                    let _ = tx_prog.send(BgMessage::AutoPickProgress(name.to_string(), idx, total));
                    ctx_prog.request_repaint();
                },
                |name, score| {
                    let _ = tx_score.send(BgMessage::StrategyScored(name.to_string(), score));
                    ctx_score.request_repaint();
                },
            );

            if let (Some(w), Some(res)) = (summary.winner, summary.probe) {
                let ping = if res.avg_latency_ms > 0 {
                    format!(" · {} ms", res.avg_latency_ms)
                } else {
                    String::new()
                };
                let msg = if summary.used_auto_mix {
                    format!("Авто-микс ({}/{}{})", res.total_score(), res.total_checks(), ping)
                } else if summary.full_pass_count > 1 {
                    format!(
                        "Рабочих {}/{}: {} · {} ({} ms)",
                        res.total_checks(),
                        res.total_checks(),
                        summary.full_pass_count,
                        games::compact_strategy_tag(&w.name),
                        res.avg_latency_ms
                    )
                } else if summary.cancelled {
                    format!("Остановлено · лучшая: {} ({}/{})", w.name, res.total_score(), res.total_checks())
                } else {
                    format!("Лучшая: {} ({}/{}{})", w.name, res.total_score(), res.total_checks(), ping)
                };
                let _ = tx.send(BgMessage::AutoPickFinished(Some(w.name), msg));
            } else if summary.cancelled {
                let _ = tx.send(BgMessage::AutoPickFinished(None, "Подбор остановлен".to_string()));
            } else {
                let _ = tx.send(BgMessage::AutoPickFinished(
                    None,
                    "Не найдена · откройте вкладку «Сеть»".to_string(),
                ));
            }
            ctx_p.request_repaint();
        });
    }

    fn spawn_github_check(&mut self, ctx: &egui::Context, silent: bool) {
        if self.is_updating || self.is_checking_updates {
            return;
        }
        self.is_checking_updates = true;
        self.last_update_check_at = Instant::now();
        if !silent {
            self.update_status = "Проверка обновлений…".to_string();
        }
        let upd = self.updater.clone();
        let core_repo = self.config.core_git_hub_repo.clone();
        let app_repo = self.config.app_git_hub_repo.clone();
        let tx = self.bg_tx.clone();
        let ctx = ctx.clone();

        std::thread::spawn(move || {
            let app_res = if !app_repo.trim().is_empty() {
                Some(upd.check_app_update(&app_repo))
            } else {
                None
            };
            let core_res = upd.check_core_update(&core_repo);
            let _ = tx.send(BgMessage::UpdatesChecked {
                core_res,
                app_res,
                silent,
            });
            ctx.request_repaint();
        });
    }

    fn spawn_apply_update(&mut self, ctx: &egui::Context) {
        if self.pending_app_update.is_some() {
            self.spawn_app_self_update(ctx);
        } else {
            self.spawn_core_update(ctx);
        }
    }

    fn spawn_core_update(&mut self, ctx: &egui::Context) {
        if self.is_updating || self.is_auto_picking {
            return;
        }
        self.tab = ActiveTab::Main;
        self.is_updating = true;
        self.shared_busy.store(true, Ordering::Relaxed);
        self.update_pct = 0;
        self.update_status = "Загрузка обновления…".to_string();

        let was_running = self.engine.snapshot().state == EngineState::Running;
        let upd = self.updater.clone();
        let cfg = self.config.clone();
        let eng = self.engine.clone();
        let tx = self.bg_tx.clone();
        let ctx = ctx.clone();

        std::thread::spawn(move || {
            let tx_p = tx.clone();
            let ctx_p = ctx.clone();
            let (ok, msg) = upd.download_and_install_core(&cfg, &eng, |pct, st| {
                let _ = tx_p.send(BgMessage::UpdateProgress(pct, st.to_string()));
                ctx_p.request_repaint();
            });
            let _ = tx.send(BgMessage::CoreInstallFinished(ok, msg, was_running));
            ctx.request_repaint();
        });
    }

    fn spawn_app_self_update(&mut self, ctx: &egui::Context) {
        let Some(rel) = self.pending_app_update.clone() else { return };
        if self.is_updating {
            return;
        }
        self.tab = ActiveTab::Main;
        self.is_updating = true;
        self.shared_busy.store(true, Ordering::Relaxed);
        self.update_pct = 10;
        self.update_status = "Загрузка обновления…".to_string();

        let upd = self.updater.clone();
        let eng = self.engine.clone();
        let tx = self.bg_tx.clone();
        let ctx = ctx.clone();

        std::thread::spawn(move || {
            let tx_p = tx.clone();
            let ctx_p = ctx.clone();
            let (ok, msg) = upd.apply_app_self_update(&rel, &eng, |pct, st| {
                let _ = tx_p.send(BgMessage::UpdateProgress(pct, st.to_string()));
                ctx_p.request_repaint();
            });
            let _ = tx.send(BgMessage::AppSelfUpdateStarted(ok, msg));
            ctx.request_repaint();
        });
    }

    fn spawn_diagnostics(&mut self, ctx: &egui::Context) {
        if self.diag_busy {
            return;
        }
        self.diag_busy = true;
        let core = self.core_dir.clone();
        let base = self.base_dir.clone();
        let tx = self.bg_tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let list = diagnostics::run_all(&core);
            let doh = dns::is_windows_doh_enabled() || dns::has_backup(&base);
            let _ = tx.send(BgMessage::DiagnosticsReady(list, doh));
            ctx.request_repaint();
        });
    }

    fn graceful_exit(&mut self, ctx: &egui::Context) {
        self.is_exiting = true;
        self.auto_pick_cancel.store(true, Ordering::Relaxed);
        if let Some(t) = &self.tray {
            t.shutdown();
        }
        self.engine.shutdown_clean();
        ctx.send_viewport_cmd(ViewportCommand::Close);
        std::process::exit(0);
    }

    fn drain_events(&mut self, ctx: &egui::Context) {
        while self.wake_rx.try_recv().is_ok() {
            self.show_window(ctx);
        }

        while let Ok(ev) = self.tray_ui_rx.try_recv() {
            match ev {
                TrayEvent::ShowWindow => self.show_window(ctx),
                TrayEvent::HideWindow => self.hide_window(ctx, false),
                TrayEvent::AutoPick => {
                    self.show_window(ctx);
                    self.start_or_stop_auto_pick(ctx);
                }
                TrayEvent::CheckUpdates => {
                    self.show_window(ctx);
                    if self.pending_app_update.is_some() || self.available_core_ver.is_some() {
                        self.tab = ActiveTab::Main;
                    } else {
                        self.tab = ActiveTab::Settings;
                        self.spawn_github_check(ctx, false);
                    }
                }
                _ => {}
            }
        }

        while let Ok(msg) = self.bg_rx.try_recv() {
            match msg {
                BgMessage::AutostartSynced(on) => self.config.auto_start_with_windows = on,
                BgMessage::DiagnosticsReady(items, doh) => {
                    self.diagnostics = items;
                    self.doh_active = doh;
                    self.diag_busy = false;
                }
                BgMessage::MaintenanceResult(note) => {
                    self.maintenance_note = note;
                    self.diag_busy = false;
                    self.spawn_diagnostics(ctx);
                }
                BgMessage::HostsChecked(note, temp_path) => {
                    self.maintenance_note = note;
                    self.diag_busy = false;
                    if let Some(p) = temp_path {
                        open_notepad_and_select_hosts(&p);
                    }
                }
                BgMessage::ProbeFinished(text, scored) => {
                    self.is_probing = false;
                    self.probe_text = text;
                    if let Some((name, sc)) = scored {
                        if let Some(g) = self.target_game() {
                            let entry = self
                                .config
                                .game_profiles
                                .entry(g.id)
                                .or_insert_with(|| GameProfile {
                                    display_name: g.display_name,
                                    strategy: self.config.selected_strategy.clone(),
                                    game_filter: self.config.game_filter,
                                    ip_set: self.config.ip_set,
                                    enabled: true,
                                    strategy_scores: Default::default(),
                                });
                            entry.strategy_scores.insert(name, sc);
                        } else {
                            self.config.strategy_scores.insert(name, sc);
                        }
                        self.save_config();
                    }
                }
                BgMessage::StrategyScored(name, sc) => {
                    if let Some(g) = self.scan_target_game.clone() {
                        let entry = self
                            .config
                            .game_profiles
                            .entry(g.id)
                            .or_insert_with(|| GameProfile {
                                display_name: g.display_name,
                                strategy: self.config.selected_strategy.clone(),
                                game_filter: self.config.game_filter,
                                ip_set: self.config.ip_set,
                                enabled: true,
                                strategy_scores: Default::default(),
                            });
                        entry.strategy_scores.insert(name, sc);
                    } else {
                        self.config.strategy_scores.insert(name, sc);
                    }
                }
                BgMessage::AutoPickProgress(name, idx, total) => {
                    self.auto_pick_status = format!("Тест {idx}/{total} · {name}");
                    self.probe_text = format!("Проверка {idx}/{total}: {name}…");
                }
                BgMessage::AutoPickFinished(winner, text) => {
                    self.is_auto_picking = false;
                    self.shared_busy.store(false, Ordering::Relaxed);
                    self.probe_text = text;
                    self.strategies = strategy::discover_strategies(&self.core_dir);
                    if let Ok(mut g) = self.shared_strategies.lock() {
                        *g = self.strategies.clone();
                    }
                    let scan_target = self.scan_target_game.take();
                    if let Some(w) = winner {
                        self.config.selected_strategy = w.clone();
                        if let Some(g) = scan_target {
                            let existing_scores = self
                                .config
                                .game_profiles
                                .get(&g.id)
                                .map(|p| p.strategy_scores.clone())
                                .unwrap_or_default();
                            self.config.game_profiles.insert(
                                g.id,
                                GameProfile {
                                    display_name: g.display_name.clone(),
                                    strategy: w.clone(),
                                    game_filter: self.config.game_filter,
                                    ip_set: self.config.ip_set,
                                    enabled: true,
                                    strategy_scores: existing_scores,
                                },
                            );
                            self.engine.append_log(&format!(
                                "[профиль] Сохранено для {}: {}",
                                g.display_name, w
                            ));
                            self.save_config();
                        } else {
                            self.save_config();
                        }
                    } else {
                        self.save_config();
                    }
                }
                BgMessage::GameStateChanged {
                    game,
                    apply_override,
                } => {
                    self.active_game = game;
                    if let Some((strat, gf, ip)) = apply_override {
                        self.config.selected_strategy = strat;
                        self.config.game_filter = gf;
                        self.config.ip_set = ip;
                        if let Ok(mut g) = self.shared_config.lock() {
                            *g = self.config.clone();
                        }
                    }
                }
                BgMessage::UpdatesChecked {
                    core_res,
                    app_res,
                    silent,
                } => {
                    self.is_checking_updates = false;
                    let app_ok = app_res.as_ref().is_some_and(|r| r.success);
                    if let Some(app_upd) = app_res.filter(|r| r.success && r.update_available) {
                        let clean = app_upd
                            .latest_version
                            .as_deref()
                            .unwrap_or("")
                            .trim_start_matches(['v', 'V']);
                        self.update_status = format!("Доступна версия {clean}");
                        self.pending_app_update = Some(app_upd);
                    } else {
                        self.pending_app_update = None;
                    }

                    if core_res.success && core_res.update_available {
                        self.available_core_ver = core_res.latest_version.clone();
                        if self.pending_app_update.is_none() {
                            let clean = core_res
                                .latest_version
                                .as_deref()
                                .unwrap_or("")
                                .trim_start_matches(['v', 'V']);
                            self.update_status = format!("Доступно обновление {clean}");
                        }
                    } else {
                        if core_res.success {
                            self.available_core_ver = None;
                        }
                        if self.pending_app_update.is_none() {
                            if app_ok || core_res.success {
                                self.update_status =
                                    format!("Версия {} · актуальна", updater::APP_VERSION);
                            } else if !silent {
                                self.update_status = "Не удалось проверить обновления".to_string();
                            }
                        }
                    }
                }
                BgMessage::UpdateProgress(pct, st) => {
                    self.update_pct = pct;
                    self.update_status = st;
                }
                BgMessage::CoreInstallFinished(ok, msg, was_running) => {
                    self.is_updating = false;
                    self.shared_busy.store(false, Ordering::Relaxed);
                    self.update_status = msg;
                    if ok {
                        self.available_core_ver = None;
                        self.core_installed = self.updater.is_core_installed();
                        self.core_version = self.updater.local_core_version();
                        self.strategies = strategy::discover_strategies(&self.core_dir);
                        if let Ok(mut g) = self.shared_strategies.lock() {
                            *g = self.strategies.clone();
                        }
                        if !self
                            .strategies
                            .iter()
                            .any(|s| s.name.eq_ignore_ascii_case(&self.config.selected_strategy))
                        {
                            if let Some(alt11) = self
                                .strategies
                                .iter()
                                .find(|s| s.name.eq_ignore_ascii_case("general (ALT11)"))
                                .or_else(|| self.strategies.first())
                            {
                                self.config.selected_strategy = alt11.name.clone();
                                self.save_config();
                            }
                        }
                        self.probe_text = format!("{} стратегии · готово", self.strategies.len());
                        if was_running {
                            self.spawn_start_selected(ctx);
                        }
                    }
                }
                BgMessage::AppSelfUpdateStarted(ok, msg) => {
                    self.is_updating = false;
                    self.shared_busy.store(false, Ordering::Relaxed);
                    self.update_status = msg;
                    if ok {
                        self.graceful_exit(ctx);
                    }
                }
            }
        }
    }

    fn handle_preview_screenshot(&mut self, ctx: &egui::Context) {
        let Some(prev) = self.preview.as_mut() else { return };

        let captured = ctx.input(|i| {
            i.events.iter().find_map(|ev| {
                if let egui::Event::Screenshot { image, .. } = ev {
                    Some(image.clone())
                } else {
                    None
                }
            })
        });

        if let Some(img) = captured {
            save_color_image_png(&prev.output_path, &img);
            ctx.send_viewport_cmd(ViewportCommand::Close);
            std::process::exit(0);
        }

        prev.frames_rendered += 1;
        if prev.frames_rendered >= 4 && !prev.requested {
            prev.requested = true;
            ctx.send_viewport_cmd(ViewportCommand::Screenshot(Default::default()));
        }
        ctx.request_repaint();
    }
}

impl eframe::App for ZapretApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.preview.is_none() && self.main_hwnd.load(Ordering::Relaxed) == 0 {
            let detected = find_current_thread_window_by_title("Zapret Tray");
            if detected != 0 {
                self.main_hwnd.store(detected, Ordering::Relaxed);
            }
        }

        if self.preview.is_none()
            && ctx.input(|i| i.viewport().close_requested())
            && !self.is_exiting
        {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.hide_window(ctx, false);
        }

        self.drain_events(ctx);

        // Periodic silent update re-check every 6 hours when enabled
        if self.preview.is_none()
            && self.config.check_updates_on_startup
            && !self.is_updating
            && !self.is_checking_updates
            && self.last_update_check_at.elapsed() >= Duration::from_secs(6 * 3600)
        {
            self.spawn_github_check(ctx, true);
        }

        if self.pending_startup_hide > 0 {
            self.pending_startup_hide -= 1;
            if self.pending_startup_hide == 0 && !self.is_visible {
                self.hide_window(ctx, false);
            } else {
                ctx.request_repaint();
            }
        }

        if !self.positioned_once && self.is_visible {
            self.position_near_tray(ctx);
            self.positioned_once = true;
        }

        if self.preview.is_none() && self.is_visible {
            let focused = ctx.input(|i| i.focused);
            if focused {
                self.was_focused = true;
            } else if self.was_focused
                && Instant::now() >= self.ignore_blur_until
                && !self.is_pinned
                && !self.is_auto_picking
                && !self.is_updating
                && !ctx.memory(|m| m.any_popup_open())
            {
                self.hide_window(ctx, true);
            }

            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) && !self.is_pinned {
                self.hide_window(ctx, false);
            }
        }

        let mut snap = self.engine.snapshot();
        if self.preview_force_active {
            snap.state = EngineState::Running;
            snap.active_strategy = Some("general (ALT11)".to_string());
        }

        let is_animating = matches!(
            snap.state,
            EngineState::Starting | EngineState::Stopping | EngineState::Testing
        ) || self.is_updating;

        if self.preview.is_some() {
            ctx.request_repaint();
        } else if is_animating {
            ctx.request_repaint_after(Duration::from_millis(85));
        } else if snap.state == EngineState::Running && self.is_visible {
            ctx.request_repaint_after(Duration::from_secs(1));
        } else {
            ctx.request_repaint_after(Duration::from_millis(350));
        }

        let time_secs = ctx.input(|i| i.time);

        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(Color32::TRANSPARENT))
            .show(ctx, |ui| {
                // Exact 8px outer margin matching MainFlyoutWindow.xaml + soft ambient shadow
                let shell_rect = ui.max_rect().shrink(8.0);
                let painter = ui.painter();

                // Smooth Gaussian-like multi-layer drop shadow matching WPF DropShadowEffect (BlurRadius=20, Depth=5)
                for (spread, y_off, alpha) in [
                    (7.5f32, 2.5f32, 6u8),
                    (6.0, 2.2, 8),
                    (4.8, 2.0, 11),
                    (3.6, 1.8, 14),
                    (2.4, 1.4, 18),
                    (1.4, 1.0, 22),
                    (0.5, 0.5, 26),
                ] {
                    let s_rect = shell_rect.expand(spread).translate(Vec2::new(0.0, y_off));
                    painter.rect_filled(
                        s_rect,
                        CornerRadius::same(22 + spread.round() as u8),
                        Color32::from_rgba_premultiplied(0, 0, 0, alpha),
                    );
                }

                // Pure matte obsidian shell (#090A0A, 22px rounded, #22FFFFFF hairline border)
                painter.rect(
                    shell_rect,
                    CornerRadius::same(22),
                    BG_CANVAS,
                    Stroke::new(1.0_f32, BORDER_OUTER),
                    StrokeKind::Inside,
                );
                // Subtle 1px top specular highlight
                painter.line_segment(
                    [
                        Pos2::new(shell_rect.left() + 26.0, shell_rect.top() + 1.0),
                        Pos2::new(shell_rect.right() - 26.0, shell_rect.top() + 1.0),
                    ],
                    Stroke::new(1.0_f32, SPECULAR_TOP),
                );

                // Exact WPF inner grid: 14px horizontal, 12px vertical padding (336x332 inner)
                let content_rect = shell_rect.shrink2(Vec2::new(14.0, 12.0));
                let header_rect = Rect::from_min_size(content_rect.min, Vec2::new(content_rect.width(), 26.0));
                let tab_rect = Rect::from_min_size(
                    Pos2::new(content_rect.left(), header_rect.bottom() + 10.0),
                    Vec2::new(content_rect.width(), 258.0),
                );
                let nav_rect = Rect::from_min_size(
                    Pos2::new(content_rect.left(), tab_rect.bottom() + 10.0),
                    Vec2::new(content_rect.width(), 28.0),
                );

                ui.scope_builder(egui::UiBuilder::new().max_rect(header_rect), |ui| {
                    self.render_header(ui, ctx, &snap, time_secs);
                });

                ui.scope_builder(egui::UiBuilder::new().max_rect(tab_rect), |ui| {
                    ui.set_clip_rect(tab_rect);
                    match self.tab {
                        ActiveTab::Main => self.render_tab_main(ui, ctx, &snap),
                        ActiveTab::Settings => self.render_tab_settings(ui, ctx),
                        ActiveTab::Network => self.render_tab_network(ui, ctx),
                        ActiveTab::Log => self.render_tab_log(ui),
                    }
                });

                ui.scope_builder(egui::UiBuilder::new().max_rect(nav_rect), |ui| {
                    self.render_bottom_nav(ui, ctx);
                });
            });

        self.handle_preview_screenshot(ctx);
    }
}

impl ZapretApp {
    fn render_header(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        snap: &crate::engine::EngineSnapshot,
        time_secs: f64,
    ) {
        let led_state = if self.is_updating {
            EngineState::Starting
        } else {
            snap.state
        };

        let row_rect = ui.max_rect();
        let drag_resp = ui.interact(row_rect, ui.id().with("hdr_drag"), Sense::drag());
        if drag_resp.drag_started() {
            self.is_pinned = true;
            ctx.send_viewport_cmd(ViewportCommand::StartDrag);
        }

        ui.horizontal_centered(|ui| {
            ui.add_space(2.0);
            paint_phosphor_led(ui, led_state, time_secs);
            ui.add_space(5.0);
            ui.label(
                RichText::new("zapret")
                    .color(TEXT_PRIMARY)
                    .font(semibold(15.5)),
            );
            ui.add_space(2.0);
            let ver_tag = if self.core_installed {
                updater::APP_VERSION
            } else {
                "setup"
            };
            ui.label(
                RichText::new(ver_tag)
                    .color(TEXT_MUTED)
                    .font(regular(11.0)),
            );

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(2.0);
                if close_icon_button(ui).clicked() {
                    self.hide_window(ctx, false);
                }
                ui.add_space(2.0);
                let pin_label = if self.is_pinned { "Открепить" } else { "Закрепить" };
                if subtle_pill(ui, pin_label, self.is_pinned, 11.0).clicked() {
                    self.is_pinned = !self.is_pinned;
                }
            });
        });
    }

    fn render_tab_main(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        snap: &crate::engine::EngineSnapshot,
    ) {
        let area = ui.max_rect();
        let w = area.width();

        // Exact vertical slots matching WPF Grid: 102 + 10 + 96 + 10 + 40 = 258px
        let hero_rect = Rect::from_min_size(area.min, Vec2::new(w, 102.0));
        let strat_rect = Rect::from_min_size(Pos2::new(area.left(), hero_rect.bottom() + 10.0), Vec2::new(w, 96.0));
        let foot_rect = Rect::from_min_size(Pos2::new(area.left(), strat_rect.bottom() + 10.0), Vec2::new(w, 40.0));

        // 1. HERO POWER CARD
        let (dot_text, dot_color, status_line, status_color, glow_rgb, border_col) =
            if self.is_updating {
                (
                    format!("{}%", self.update_pct),
                    AMBER,
                    self.update_status.clone(),
                    TEXT_SECONDARY,
                    Some((0x24u8, 0x16u8, 0x09u8)),
                    srgba(0xF5, 0x9E, 0x0B, 0x44),
                )
            } else {
                match snap.state {
                    EngineState::Running => {
                        let uptime = if self.preview_force_active {
                            "04:18".to_string()
                        } else {
                            let elapsed = snap.started_at.map(|t| t.elapsed().as_secs()).unwrap_or(0);
                            if elapsed >= 3600 {
                                format!("{:02}:{:02}", elapsed / 3600, (elapsed % 3600) / 60)
                            } else {
                                format!("{:02}:{:02}", elapsed / 60, elapsed % 60)
                            }
                        };
                        (
                            uptime,
                            EMERALD,
                            format!(
                                "Активен · {}",
                                snap.active_strategy.as_deref().unwrap_or(&self.config.selected_strategy)
                            ),
                            TEXT_SECONDARY,
                            Some((0x0F, 0x2E, 0x1C)),
                            srgba(0x22, 0xC5, 0x5E, 0x45),
                        )
                    }
                    EngineState::Starting => (
                        "WAIT".to_string(),
                        AMBER,
                        "Запуск winws2.exe…".to_string(),
                        TEXT_SECONDARY,
                        Some((0x24, 0x16, 0x09)),
                        srgba(0xF5, 0x9E, 0x0B, 0x44),
                    ),
                    EngineState::Testing => (
                        "SCAN".to_string(),
                        AMBER,
                        self.auto_pick_status.clone(),
                        TEXT_SECONDARY,
                        Some((0x24, 0x16, 0x09)),
                        srgba(0xF5, 0x9E, 0x0B, 0x44),
                    ),
                    EngineState::Stopping => (
                        "STOP".to_string(),
                        TEXT_SECONDARY,
                        "Остановка и выгрузка WinDivert…".to_string(),
                        TEXT_SECONDARY,
                        None,
                        BORDER_HAIRLINE,
                    ),
                    EngineState::Error => (
                        "ERR".to_string(),
                        CRIMSON,
                        snap.last_error
                            .clone()
                            .unwrap_or_else(|| "Ошибка запуска · см. «Лог»".to_string()),
                        Color32::from_rgb(0xF8, 0x71, 0x71),
                        Some((0x2E, 0x0B, 0x0D)),
                        srgba(0xDC, 0x26, 0x26, 0x55),
                    ),
                    EngineState::Stopped => (
                        "OFF".to_string(),
                        TEXT_PRIMARY,
                        "Отключён · сеть чистая".to_string(),
                        TEXT_SECONDARY,
                        None,
                        BORDER_HAIRLINE,
                    ),
                }
            };

        let painter = ui.painter();
        painter.rect_filled(hero_rect, CornerRadius::same(18), BG_MODULE);

        // Smooth GPU mesh radial glow strictly inside the 18px rounded card (zero banding, zero corner bleed!)
        if let Some((gr, gg, gb)) = glow_rgb {
            paint_smooth_rounded_radial_glow(
                painter,
                hero_rect.shrink(0.5),
                17.5,
                Pos2::new(hero_rect.left() + hero_rect.width() * 0.08, hero_rect.center().y),
                hero_rect.width() * 0.72,
                hero_rect.height() * 1.15,
                Color32::from_rgb(gr, gg, gb),
            );
        }

        painter.rect_stroke(
            hero_rect,
            CornerRadius::same(18),
            Stroke::new(1.0_f32, border_col),
            StrokeKind::Inside,
        );

        let hero_inner = hero_rect.shrink2(Vec2::new(16.0, 14.0));
        ui.scope_builder(egui::UiBuilder::new().max_rect(hero_inner), |ui| {
            ui.horizontal_centered(|ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.add_space(8.0);
                    paint_dot_matrix(ui, &dot_text, dot_color, 3.2, 1.6, 5.0);
                    ui.add_space(7.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(status_line)
                                .color(status_color)
                                .font(regular(12.0)),
                        )
                        .truncate(),
                    );
                });

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let is_on = matches!(snap.state, EngineState::Running | EngineState::Starting);
                    let enabled = !matches!(snap.state, EngineState::Starting | EngineState::Stopping)
                        && !self.is_auto_picking
                        && !self.is_updating
                        && self.core_installed;
                    if hero_power_switch(ui, is_on, enabled).clicked() && enabled {
                        self.spawn_toggle_bypass(ctx);
                    }
                });
            });
        });

        // 2. STRATEGY CARD (98px — exact WPF ObsidianComboBox + PrimaryPillButton)
        ui.painter().rect(
            strat_rect,
            CornerRadius::same(18),
            BG_MODULE,
            Stroke::new(1.0_f32, BORDER_HAIRLINE),
            StrokeKind::Inside,
        );

        let strat_inner = strat_rect.shrink2(Vec2::new(12.0, 12.0));
        ui.scope_builder(egui::UiBuilder::new().max_rect(strat_inner), |ui| {
            // Top row: 34px custom obsidian ComboBox + 34px primary white pill "Подбор"
            let top_row = Rect::from_min_size(strat_inner.min, Vec2::new(strat_inner.width(), 34.0));
            let btn_w = 84.0f32;
            let combo_w = (top_row.width() - btn_w - 8.0).max(160.0);
            let combo_rect = Rect::from_min_size(top_row.min, Vec2::new(combo_w, 34.0));
            let pick_rect = Rect::from_min_size(
                Pos2::new(combo_rect.right() + 8.0, top_row.top()),
                Vec2::new(btn_w, 34.0),
            );

            let combo_enabled = self.core_installed && !self.is_auto_picking && !self.is_updating;
            let selected_display = self
                .selected_strategy()
                .map(|s| s.display_name)
                .unwrap_or_else(|| "—".to_string());

            let active_scores = self.current_strategy_scores().clone();
            let selected_dot = active_scores
                .get(&self.config.selected_strategy)
                .map(score_dot_color);

            // Rank dropdown: tested strategies first (highest score + lowest latency), then untested
            let mut ranked_items: Vec<(Option<StrategyScore>, StrategyInfo)> = self
                .strategies
                .iter()
                .map(|s| (active_scores.get(&s.name).cloned(), s.clone()))
                .collect();
            ranked_items.sort_by(|(sa, ia), (sb, ib)| match (sa, sb) {
                (Some(a), Some(b)) => b.rank_key().cmp(&a.rank_key()),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => {
                    let na = strategy::is_not_recommended_strategy(&ia.file_path);
                    let nb = strategy::is_not_recommended_strategy(&ib.file_path);
                    na.cmp(&nb)
                }
            });

            let items: Vec<ScoredComboItem> = ranked_items
                .into_iter()
                .map(|(sc, s)| ScoredComboItem {
                    key: s.name,
                    label: s.display_name,
                    dot_color: sc.as_ref().map(score_dot_color),
                    meta: sc.map(|v| v.compact_label()),
                })
                .collect();

            if let Some(next_name) = obsidian_strategy_combo(
                ui,
                Id::new("strategy_obsidian_combo"),
                combo_rect,
                &selected_display,
                &self.config.selected_strategy,
                selected_dot,
                &items,
                combo_enabled,
                12.5,
            ) {
                if !next_name.eq_ignore_ascii_case(&self.config.selected_strategy) {
                    self.config.selected_strategy = next_name;
                    if self.target_game().is_some() {
                        self.remember_current_for_active_game(None);
                    } else {
                        self.save_config();
                    }
                    self.spawn_hot_reload_if_running(ctx);
                }
            }

            let pick_enabled = self.core_installed && !self.is_updating;
            ui.scope_builder(egui::UiBuilder::new().max_rect(pick_rect), |ui| {
                ui.add_enabled_ui(pick_enabled, |ui| {
                    let resp = if self.is_auto_picking {
                        dark_pill_button(ui, "Стоп", pick_rect.size(), 12.5)
                    } else {
                        primary_pill_button(ui, "Подбор", pick_rect.size(), 12.5)
                    };
                    if resp.clicked() {
                        self.start_or_stop_auto_pick(ctx);
                    }
                });
            });

            // Bottom row: quiet status + "Тест"
            let bot_row = Rect::from_min_size(
                Pos2::new(strat_inner.left() + 4.0, strat_inner.bottom() - 22.0),
                Vec2::new(strat_inner.width() - 6.0, 22.0),
            );
            ui.scope_builder(egui::UiBuilder::new().max_rect(bot_row), |ui| {
                ui.horizontal_centered(|ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(&self.probe_text)
                                .color(TEXT_MUTED)
                                .font(regular(11.5)),
                        )
                        .truncate(),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let can_probe = self.core_installed
                            && !self.is_probing
                            && !self.is_auto_picking
                            && !self.is_updating;
                        ui.add_enabled_ui(can_probe, |ui| {
                            if subtle_pill(ui, "Тест", false, 11.0).clicked() {
                                self.spawn_quick_probe(ctx);
                            }
                        });
                    });
                });
            });
        });

        // 3. FIXED FOOTER STRIP (40px): Update banner (when needed) OR Game Profile Selector
        let urgent_update: Option<(Color32, String, &'static str)> = if !self.core_installed {
            Some((
                srgba(0xF5, 0x9E, 0x0B, 0x45),
                "Требуется загрузка файлов".to_string(),
                "Скачать",
            ))
        } else if let Some(app_upd) = &self.pending_app_update {
            let ver = app_upd
                .latest_version
                .as_deref()
                .unwrap_or("")
                .trim_start_matches(['v', 'V']);
            Some((
                BORDER_STRONG,
                format!("Доступна новая версия {ver}"),
                "Обновить",
            ))
        } else if let Some(ver) = &self.available_core_ver {
            let clean = ver.trim_start_matches(['v', 'V']);
            Some((
                BORDER_STRONG,
                format!("Доступно обновление {clean}"),
                "Обновить",
            ))
        } else {
            None
        };

        if let Some((foot_border, foot_text, btn_label)) = urgent_update {
            ui.painter().rect(
                foot_rect,
                CornerRadius::same(14),
                BG_MODULE,
                Stroke::new(1.0_f32, foot_border),
                StrokeKind::Inside,
            );
            let foot_inner = foot_rect.shrink2(Vec2::new(12.0, 0.0));
            ui.scope_builder(egui::UiBuilder::new().max_rect(foot_inner), |ui| {
                ui.horizontal_centered(|ui| {
                    let text_w = (foot_inner.width() - 90.0).max(100.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(text_w, foot_inner.height()),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(foot_text)
                                        .color(TEXT_PRIMARY)
                                        .font(regular(11.5)),
                                )
                                .truncate(),
                            );
                        },
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add_enabled_ui(!self.is_updating, |ui| {
                            if primary_pill_button(ui, btn_label, Vec2::new(82.0, 24.0), 11.0).clicked() {
                                self.spawn_apply_update(ctx);
                            }
                        });
                    });
                });
            });
        } else {
            let target = self.target_game();
            let is_pinned_game = self.config.selected_game_id.is_some();
            let has_saved_prof = target
                .as_ref()
                .is_some_and(|g| self.config.game_profiles.contains_key(&g.id));

            let foot_border = if has_saved_prof {
                srgba(0x22, 0xC5, 0x5E, 0x3A)
            } else {
                BORDER_HAIRLINE
            };

            ui.painter().rect(
                foot_rect,
                CornerRadius::same(14),
                BG_MODULE,
                Stroke::new(1.0_f32, foot_border),
                StrokeKind::Inside,
            );

            let (trigger_label, trigger_dot) = match (&target, is_pinned_game) {
                (Some(g), true) => {
                    let dot = if has_saved_prof { EMERALD } else { AMBER };
                    (format!("Игра: {}", g.display_name), Some(dot))
                }
                (Some(g), false) => {
                    let dot = if has_saved_prof { EMERALD } else { TEXT_SECONDARY };
                    (format!("Авто · {}", g.display_name), Some(dot))
                }
                (None, _) => ("Профиль: Авто".to_string(), None),
            };

            // Build sorted game picker list: Auto first, then saved profiles (emerald dot), then catalog
            let mut selectable = games::all_selectable_games(&self.config.game_profiles);
            selectable.sort_by(|a, b| {
                let sa = self.config.game_profiles.contains_key(&a.id);
                let sb = self.config.game_profiles.contains_key(&b.id);
                sb.cmp(&sa)
            });

            let mut game_items: Vec<ScoredComboItem> = Vec::with_capacity(selectable.len() + 1);
            game_items.push(ScoredComboItem {
                key: "__auto__".to_string(),
                label: "Авто (по запущенной игре)".to_string(),
                dot_color: None,
                meta: Some("авто".to_string()),
            });
            for g in &selectable {
                if let Some(prof) = self.config.game_profiles.get(&g.id) {
                    let meta = if prof.enabled {
                        games::compact_strategy_tag(&prof.strategy)
                    } else {
                        "выкл".to_string()
                    };
                    game_items.push(ScoredComboItem {
                        key: g.id.clone(),
                        label: g.display_name.clone(),
                        dot_color: Some(if prof.enabled { EMERALD } else { TEXT_MUTED }),
                        meta: Some(meta),
                    });
                } else {
                    game_items.push(ScoredComboItem {
                        key: g.id.clone(),
                        label: g.display_name.clone(),
                        dot_color: None,
                        meta: Some(g.backend.hint_label().to_string()),
                    });
                }
            }

            let selected_game_key = self
                .config
                .selected_game_id
                .as_deref()
                .unwrap_or("__auto__");

            let right_w = if is_pinned_game {
                54.0
            } else if has_saved_prof {
                58.0
            } else {
                84.0
            };

            let foot_inner = foot_rect.shrink2(Vec2::new(6.0, 5.0));
            let combo_rect = Rect::from_min_size(
                foot_inner.min,
                Vec2::new((foot_inner.width() - right_w - 6.0).max(160.0), foot_inner.height()),
            );
            let right_rect = Rect::from_min_max(
                Pos2::new(combo_rect.right() + 6.0, foot_inner.top()),
                foot_inner.max,
            );

            let game_combo_enabled = self.core_installed && !self.is_auto_picking && !self.is_updating;
            if let Some(picked) = obsidian_game_combo_upward(
                ui,
                Id::new("game_footer_combo"),
                combo_rect,
                foot_rect.left() + 12.0,
                &trigger_label,
                selected_game_key,
                trigger_dot,
                &game_items,
                game_combo_enabled,
            ) {
                let next = if picked == "__auto__" {
                    None
                } else {
                    Some(picked)
                };
                self.select_target_game(ctx, next);
            }

            ui.scope_builder(egui::UiBuilder::new().max_rect(right_rect), |ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if is_pinned_game {
                        if subtle_pill_muted(ui, "Авто", 10.5).clicked() && game_combo_enabled {
                            self.select_target_game(ctx, None);
                        }
                    } else if has_saved_prof {
                        if subtle_pill_muted(ui, "Сброс", 10.5).clicked() && game_combo_enabled {
                            self.clear_active_game_profile(ctx);
                        }
                    } else {
                        let status = format!(
                            "{} · {}",
                            self.config.game_filter.short_label(),
                            self.config.ip_set.short_label()
                        );
                        let col = if self.config.ip_set == IpSetMode::Any {
                            TERRACOTTA
                        } else {
                            TEXT_MUTED
                        };
                        ui.add_space(4.0);
                        ui.add(
                            egui::Label::new(RichText::new(status).color(col).font(regular(10.5)))
                                .truncate(),
                        );
                    }
                });
            });
        }
    }

    fn render_tab_settings(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let rect = ui.max_rect();
        ui.painter().rect(
            rect,
            CornerRadius::same(18),
            BG_MODULE,
            Stroke::new(1.0_f32, BORDER_HAIRLINE),
            StrokeKind::Inside,
        );

        let inner = rect.shrink2(Vec2::new(13.0, 11.0));
        ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
            ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let row_w = inner.width() - 10.0;
                    ui.set_width(row_w);
                    ui.spacing_mut().item_spacing.y = 0.0;

                    section_label(ui, "Запуск");

                    let mut auto_start = self.config.auto_start_with_windows;
                    if toggle_row(
                        ui,
                        row_w,
                        "Автозапуск с Windows",
                        Some("Планировщик задач · без окна UAC"),
                        &mut auto_start,
                    ) {
                        let exe = std::env::current_exe().unwrap_or_else(|_| self.base_dir.join("ZapretTray.exe"));
                        if autostart::set_enabled(auto_start, &exe).is_ok() {
                            self.config.auto_start_with_windows = auto_start;
                            self.save_config();
                        }
                    }

                    if toggle_row(
                        ui,
                        row_w,
                        "Включать обход при запуске",
                        None,
                        &mut self.config.auto_enable_on_startup,
                    ) {
                        self.save_config();
                    }

                    if toggle_row(
                        ui,
                        row_w,
                        "Выгружать WinDivert при выкл.",
                        Some("Сеть и античиты полностью чистые"),
                        &mut self.config.unload_win_divert_on_stop,
                    ) {
                        self.save_config();
                    }

                    hairline_divider(ui, row_w);
                    section_label(ui, "Фильтры zapret2");

                    let mut filters_changed = false;

                    // Game Filter
                    let gf_items: Vec<(String, String)> = GameFilterMode::ALL
                        .iter()
                        .map(|m| (format!("{m:?}"), m.label().to_string()))
                        .collect();
                    if let Some(sel) = filter_combo_row(
                        ui,
                        row_w,
                        "Game Filter",
                        Id::new("gf_obsidian_combo"),
                        self.config.game_filter.label(),
                        &format!("{:?}", self.config.game_filter),
                        &gf_items,
                    ) {
                        for m in GameFilterMode::ALL {
                            if format!("{m:?}") == sel && self.config.game_filter != m {
                                self.config.game_filter = m;
                                filters_changed = true;
                            }
                        }
                    }

                    // IPSet
                    let ip_items: Vec<(String, String)> = IpSetMode::ALL
                        .iter()
                        .map(|m| (format!("{m:?}"), m.label().to_string()))
                        .collect();
                    if let Some(sel) = filter_combo_row(
                        ui,
                        row_w,
                        "IPSet",
                        Id::new("ipset_obsidian_combo"),
                        self.config.ip_set.label(),
                        &format!("{:?}", self.config.ip_set),
                        &ip_items,
                    ) {
                        for m in IpSetMode::ALL {
                            if format!("{m:?}") == sel && self.config.ip_set != m {
                                self.config.ip_set = m;
                                filters_changed = true;
                            }
                        }
                    }

                    // YouTube WS
                    let yt_items: Vec<(String, String)> = YoutubeWsMode::ALL
                        .iter()
                        .map(|m| (format!("{m:?}"), m.label().to_string()))
                        .collect();
                    if let Some(sel) = filter_combo_row(
                        ui,
                        row_w,
                        "YouTube WS",
                        Id::new("ytws_obsidian_combo"),
                        self.config.youtube_ws.label(),
                        &format!("{:?}", self.config.youtube_ws),
                        &yt_items,
                    ) {
                        for m in YoutubeWsMode::ALL {
                            if format!("{m:?}") == sel && self.config.youtube_ws != m {
                                self.config.youtube_ws = m;
                                filters_changed = true;
                            }
                        }
                    }

                    ui.add_space(4.0);
                    if toggle_row(
                        ui,
                        row_w,
                        "Домены игр и Cloudflare",
                        Some("WARDOGS, EOS, Photon, CF · античит искл."),
                        &mut self.config.wardogs_domains_enabled,
                    ) {
                        filters_changed = true;
                    }

                    let gp_count = self.config.game_profiles.len();
                    let gp_sub = if gp_count > 0 {
                        format!("Запомнено игр: {gp_count} · автопереключение")
                    } else {
                        "Запоминает стратегию для каждой игры".to_string()
                    };
                    if toggle_row(
                        ui,
                        row_w,
                        "Автопрофиль по играм",
                        Some(&gp_sub),
                        &mut self.config.auto_game_profiles,
                    ) {
                        self.save_config();
                    }

                    if gp_count > 0 {
                        let (rr, _) = ui.allocate_exact_size(Vec2::new(row_w, 24.0), Sense::hover());
                        ui.scope_builder(egui::UiBuilder::new().max_rect(rr), |ui| {
                            ui.horizontal_centered(|ui| {
                                ui.label(
                                    RichText::new(format!("Сохранённые профили игр ({gp_count})"))
                                        .color(TEXT_MUTED)
                                        .font(regular(10.5)),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if subtle_pill_muted(ui, "Сбросить", 10.5).clicked() {
                                        self.config.game_profiles.clear();
                                        self.config.selected_game_id = None;
                                        self.save_config();
                                        self.engine.append_log("[автопрофиль] Все профили игр сброшены.");
                                    }
                                });
                            });
                        });
                        ui.add_space(6.0);
                    }

                    if filters_changed {
                        if self.target_game().is_some() {
                            self.remember_current_for_active_game(None);
                        } else {
                            self.save_config();
                        }
                        self.spawn_hot_reload_if_running(ctx);
                    }

                    ui.add_space(2.0);
                    let bw3 = (row_w - 10.0) / 3.0;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        if dark_pill_button(ui, "Мои домены", Vec2::new(bw3, 26.0), 10.5).clicked() {
                            self.list_manager.ensure_base_user_lists();
                            open_with_shell(&self.list_manager.user_general_path());
                        }
                        if dark_pill_button(ui, "Исключения", Vec2::new(bw3, 26.0), 10.5).clicked() {
                            self.list_manager.ensure_base_user_lists();
                            open_with_shell(&self.list_manager.user_exclude_path());
                        }
                        if dark_pill_button(ui, "Папка core", Vec2::new(bw3, 26.0), 10.5).clicked() {
                            open_with_shell(&self.core_dir);
                        }
                    });

                    hairline_divider(ui, row_w);
                    section_label(ui, "Обновления");

                    if toggle_row(
                        ui,
                        row_w,
                        "Проверять обновления",
                        Some(&self.update_status.clone()),
                        &mut self.config.check_updates_on_startup,
                    ) {
                        self.save_config();
                    }

                    let has_update = !self.core_installed
                        || self.pending_app_update.is_some()
                        || self.available_core_ver.is_some();

                    ui.add_enabled_ui(!self.is_updating && !self.is_checking_updates, |ui| {
                        if has_update {
                            let bw2 = (row_w - 6.0) / 2.0;
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                if dark_pill_button(ui, "Проверить", Vec2::new(bw2, 28.0), 11.0).clicked() {
                                    self.spawn_github_check(ctx, false);
                                }
                                let action_lbl = if !self.core_installed { "Скачать" } else { "Обновить" };
                                if primary_pill_button(ui, action_lbl, Vec2::new(bw2, 28.0), 11.0).clicked() {
                                    self.spawn_apply_update(ctx);
                                }
                            });
                        } else {
                            let check_lbl = if self.is_checking_updates {
                                "Проверка…"
                            } else {
                                "Проверить обновления"
                            };
                            if dark_pill_button(ui, check_lbl, Vec2::new(row_w, 28.0), 11.0).clicked() {
                                self.spawn_github_check(ctx, false);
                            }
                        }
                    });
                    ui.add_space(4.0);
                });
        });
    }

    fn render_tab_network(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let rect = ui.max_rect();
        ui.painter().rect(
            rect,
            CornerRadius::same(18),
            BG_MODULE,
            Stroke::new(1.0_f32, BORDER_HAIRLINE),
            StrokeKind::Inside,
        );

        let inner = rect.shrink2(Vec2::new(13.0, 11.0));
        let top_rect = Rect::from_min_size(inner.min, Vec2::new(inner.width(), 22.0));
        let btns_h = 64.0f32; // 29 + 6 + 29
        let note_h = if self.maintenance_note.is_empty() { 0.0 } else { 18.0 };
        let btns_rect = Rect::from_min_size(
            Pos2::new(inner.left(), inner.bottom() - btns_h),
            Vec2::new(inner.width(), btns_h),
        );
        let note_rect = Rect::from_min_size(
            Pos2::new(inner.left() + 2.0, btns_rect.top() - note_h - if note_h > 0.0 { 5.0 } else { 0.0 }),
            Vec2::new(inner.width() - 4.0, note_h),
        );
        let list_bottom = if note_h > 0.0 { note_rect.top() - 5.0 } else { btns_rect.top() - 10.0 };
        let list_rect = Rect::from_min_max(
            Pos2::new(inner.left(), top_rect.bottom() + 6.0),
            Pos2::new(inner.right(), list_bottom),
        );

        // Top bar
        ui.scope_builder(egui::UiBuilder::new().max_rect(top_rect), |ui| {
            ui.horizontal_centered(|ui| {
                ui.label(RichText::new("Диагностика сети").color(TEXT_MUTED).font(regular(11.0)));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_enabled_ui(!self.diag_busy, |ui| {
                        if subtle_pill(ui, "Обновить", false, 11.0).clicked() {
                            self.spawn_diagnostics(ctx);
                        }
                        if subtle_pill(ui, "Hosts", false, 11.0).clicked() {
                            self.diag_busy = true;
                            self.maintenance_note = "Проверка hosts…".to_string();
                            let lm = self.list_manager.clone();
                            let tx = self.bg_tx.clone();
                            let c = ctx.clone();
                            std::thread::spawn(move || {
                                let (_, msg, path) = lm.check_discord_hosts();
                                let _ = tx.send(BgMessage::HostsChecked(msg, path));
                                c.request_repaint();
                            });
                        }
                    });
                });
            });
        });

        // Scrollable diagnostics checklist
        ui.scope_builder(egui::UiBuilder::new().max_rect(list_rect), |ui| {
            ui.set_clip_rect(list_rect);
            ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.set_width(list_rect.width() - 10.0);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    if self.diagnostics.is_empty() {
                        ui.label(RichText::new("Проверка состояния сети…").color(TEXT_MUTED).font(regular(11.5)));
                    }
                    for item in &self.diagnostics {
                        ui.horizontal_top(|ui| {
                            let dot_col = match item.severity {
                                DiagSeverity::Ok => EMERALD,
                                DiagSeverity::Warning => AMBER,
                                DiagSeverity::Error => CRIMSON,
                            };
                            let (dot_rect, _) = ui.allocate_exact_size(Vec2::new(11.0, 14.0), Sense::hover());
                            ui.painter().circle_filled(
                                Pos2::new(dot_rect.left() + 4.0, dot_rect.top() + 7.5),
                                3.0,
                                dot_col,
                            );
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 1.0;
                                ui.label(RichText::new(&item.title).color(TEXT_PRIMARY).font(regular(11.5)));
                                ui.label(RichText::new(&item.detail).color(TEXT_MUTED).font(regular(10.5)));
                            });
                        });
                        ui.add_space(7.0);
                    }
                });
        });

        // Maintenance feedback note (when present)
        if note_h > 0.0 {
            ui.scope_builder(egui::UiBuilder::new().max_rect(note_rect), |ui| {
                ui.add(
                    egui::Label::new(
                        RichText::new(&self.maintenance_note)
                            .color(TEXT_SECONDARY)
                            .font(regular(10.5)),
                    )
                    .truncate(),
                );
            });
        }

        // Exact 2x2 tactile pill grid anchored at bottom
        ui.scope_builder(egui::UiBuilder::new().max_rect(btns_rect), |ui| {
            let bw = (btns_rect.width() - 6.0) * 0.5;
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 6.0;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.add_enabled_ui(!self.diag_busy, |ui| {
                        if dark_pill_button(ui, "Сбросить WinHTTP", Vec2::new(bw, 29.0), 10.5).clicked() {
                            self.diag_busy = true;
                            self.maintenance_note = "Сброс WinHTTP прокси…".to_string();
                            let tx = self.bg_tx.clone();
                            let c = ctx.clone();
                            std::thread::spawn(move || {
                                let (_, msg) = diagnostics::reset_winhttp_proxy();
                                let _ = tx.send(BgMessage::MaintenanceResult(msg));
                                c.request_repaint();
                            });
                        }
                        if dark_pill_button(ui, "Обновить IPSet", Vec2::new(bw, 29.0), 10.5).clicked() {
                            self.diag_busy = true;
                            self.maintenance_note = "Загрузка свежего IPSet…".to_string();
                            let lm = self.list_manager.clone();
                            let cfg = self.config.clone();
                            let tx = self.bg_tx.clone();
                            let c = ctx.clone();
                            std::thread::spawn(move || {
                                let (_, msg) = lm.update_ipset_from_github(&cfg);
                                let _ = tx.send(BgMessage::MaintenanceResult(msg));
                                c.request_repaint();
                            });
                        }
                    });
                });
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.add_enabled_ui(!self.diag_busy, |ui| {
                        let doh_label = if self.doh_active { "Откатить DoH" } else { "Включить DoH" };
                        if dark_pill_button(ui, doh_label, Vec2::new(bw, 29.0), 10.5).clicked() {
                            self.diag_busy = true;
                            let restore = self.doh_active;
                            self.maintenance_note = if restore {
                                "Откат DNS к исходным настройкам…".to_string()
                            } else {
                                "Включение Google DoH (Windows 11)…".to_string()
                            };
                            let base = self.base_dir.clone();
                            let tx = self.bg_tx.clone();
                            let c = ctx.clone();
                            std::thread::spawn(move || {
                                let (_, msg) = if restore {
                                    dns::restore_dns(&base)
                                } else {
                                    dns::enable_windows11_doh(&base)
                                };
                                let _ = tx.send(BgMessage::MaintenanceResult(msg));
                                c.request_repaint();
                            });
                        }
                        if dark_pill_button(ui, "Очистить службы", Vec2::new(bw, 29.0), 10.5).clicked() {
                            self.diag_busy = true;
                            self.maintenance_note = "Очистка служб WinDivert…".to_string();
                            let eng = self.engine.clone();
                            let tx = self.bg_tx.clone();
                            let c = ctx.clone();
                            std::thread::spawn(move || {
                                eng.stop(true);
                                let msg = diagnostics::clean_conflicting_services();
                                let _ = tx.send(BgMessage::MaintenanceResult(msg));
                                c.request_repaint();
                            });
                        }
                    });
                });
            });
        });
    }

    fn render_tab_log(&mut self, ui: &mut egui::Ui) {
        let rect = ui.max_rect();
        ui.painter().rect(
            rect,
            CornerRadius::same(18),
            BG_MODULE,
            Stroke::new(1.0_f32, BORDER_HAIRLINE),
            StrokeKind::Inside,
        );

        let inner = rect.shrink2(Vec2::new(12.0, 11.0));
        let top_rect = Rect::from_min_size(inner.min, Vec2::new(inner.width(), 22.0));
        let console_rect = Rect::from_min_max(
            Pos2::new(inner.left(), top_rect.bottom() + 6.0),
            inner.max,
        );

        let log_text = self.engine.logs_text();

        ui.scope_builder(egui::UiBuilder::new().max_rect(top_rect), |ui| {
            ui.horizontal_centered(|ui| {
                ui.add_space(2.0);
                ui.label(RichText::new("Журнал winws2.exe").color(TEXT_MUTED).font(regular(11.0)));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if subtle_pill(ui, "Очистить", false, 11.0).clicked() {
                        self.engine.clear_logs();
                    }
                    if subtle_pill(ui, "Копировать", false, 11.0).clicked() && !log_text.is_empty() {
                        copy_to_clipboard(&log_text);
                    }
                });
            });
        });

        ui.painter().rect(
            console_rect,
            CornerRadius::same(12),
            BG_CHAMBER,
            Stroke::new(1.0_f32, BORDER_HAIRLINE),
            StrokeKind::Inside,
        );

        let console_inner = console_rect.shrink(8.0);
        ui.scope_builder(egui::UiBuilder::new().max_rect(console_inner), |ui| {
            ui.set_clip_rect(console_inner);
            ScrollArea::vertical()
                .stick_to_bottom(true)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.set_width(console_inner.width() - 6.0);
                    if !log_text.is_empty() {
                        ui.label(
                            RichText::new(log_text)
                                .color(Color32::from_rgb(0xA1, 0xA1, 0xAA))
                                .font(FontId::monospace(10.8)),
                        );
                    }
                });
        });
    }

    fn render_bottom_nav(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 3.0;

            if subtle_pill(ui, "Главная", self.tab == ActiveTab::Main, 11.5).clicked() {
                self.tab = ActiveTab::Main;
            }
            if subtle_pill(ui, "Настройки", self.tab == ActiveTab::Settings, 11.5).clicked() {
                self.tab = ActiveTab::Settings;
            }
            if subtle_pill(ui, "Сеть", self.tab == ActiveTab::Network, 11.5).clicked() {
                self.tab = ActiveTab::Network;
                self.spawn_diagnostics(ctx);
            }
            if subtle_pill(ui, "Лог", self.tab == ActiveTab::Log, 11.5).clicked() {
                self.tab = ActiveTab::Log;
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if subtle_pill_muted(ui, "Выход", 11.5).clicked() {
                    self.graceful_exit(ctx);
                }
            });
        });
    }
}

// =========================================================================
// Custom Tactile Minimalist Controls — Pixel-Matched to WPF DarkTheme.xaml
// =========================================================================

fn regular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("semibold".into()))
}

/// GPU-interpolated smooth radial gradient strictly conforming to a rounded rectangle (zero banding, zero bleed).
fn paint_smooth_rounded_radial_glow(
    painter: &egui::Painter,
    rect: Rect,
    corner_radius: f32,
    origin: Pos2,
    rx: f32,
    ry: f32,
    inner_rgb: Color32,
) {
    let r = corner_radius.min(rect.width() * 0.5).min(rect.height() * 0.5);
    let mut perimeter = Vec::with_capacity(64);
    const ARC_SEGS: usize = 10;

    let corners = [
        (Pos2::new(rect.right() - r, rect.top() + r), -std::f32::consts::FRAC_PI_2, 0.0f32),
        (Pos2::new(rect.right() - r, rect.bottom() - r), 0.0, std::f32::consts::FRAC_PI_2),
        (Pos2::new(rect.left() + r, rect.bottom() - r), std::f32::consts::FRAC_PI_2, std::f32::consts::PI),
        (Pos2::new(rect.left() + r, rect.top() + r), std::f32::consts::PI, 1.5 * std::f32::consts::PI),
    ];

    for (cc, a0, a1) in corners {
        for i in 0..=ARC_SEGS {
            let t = i as f32 / ARC_SEGS as f32;
            let ang = a0 + (a1 - a0) * t;
            perimeter.push(Pos2::new(cc.x + r * ang.cos(), cc.y + r * ang.sin()));
        }
    }

    let sample_color = |p: Pos2| -> Color32 {
        let dx = (p.x - origin.x) / rx.max(1.0);
        let dy = (p.y - origin.y) / ry.max(1.0);
        let d = (dx * dx + dy * dy).sqrt().clamp(0.0, 1.0);
        let strength = (1.0 - d).powf(1.25);
        let a = (strength * 242.0).round().clamp(0.0, 255.0) as u8;
        srgba(inner_rgb.r(), inner_rgb.g(), inner_rgb.b(), a)
    };

    const RINGS: usize = 8;
    let n = perimeter.len();
    let mut mesh = Mesh::default();

    // Center vertex at index 0
    let c_pos = origin.clamp(rect.min, rect.max);
    mesh.colored_vertex(c_pos, sample_color(c_pos));

    // Concentric rings interpolating from center to exact rounded perimeter
    for ring in 1..=RINGS {
        let frac = ring as f32 / RINGS as f32;
        for &bp in &perimeter {
            let p = Pos2::new(
                c_pos.x + (bp.x - c_pos.x) * frac,
                c_pos.y + (bp.y - c_pos.y) * frac,
            );
            mesh.colored_vertex(p, sample_color(p));
        }
    }

    // Inner fan triangles
    for i in 0..n {
        let next = (i + 1) % n;
        mesh.add_triangle(0, (1 + i) as u32, (1 + next) as u32);
    }

    // Ring quads
    for ring in 1..RINGS {
        let base0 = 1 + (ring - 1) * n;
        let base1 = 1 + ring * n;
        for i in 0..n {
            let next = (i + 1) % n;
            let a = (base0 + i) as u32;
            let b = (base0 + next) as u32;
            let c = (base1 + next) as u32;
            let d = (base1 + i) as u32;
            mesh.add_triangle(a, b, c);
            mesh.add_triangle(a, c, d);
        }
    }

    painter.add(Shape::mesh(mesh));
}

struct ScoredComboItem {
    key: String,
    label: String,
    dot_color: Option<Color32>,
    meta: Option<String>,
}

fn score_dot_color(sc: &StrategyScore) -> Color32 {
    if sc.is_full_pass() {
        EMERALD
    } else if sc.is_partial_pass() {
        AMBER
    } else {
        Color32::from_rgb(0x52, 0x52, 0x5B)
    }
}

/// Ranked matte-obsidian dropdown for strategies with surgical status dots & right-aligned score/ping.
#[allow(clippy::too_many_arguments)]
fn obsidian_strategy_combo(
    ui: &mut egui::Ui,
    id: Id,
    rect: Rect,
    selected_label: &str,
    selected_key: &str,
    selected_dot: Option<Color32>,
    items: &[ScoredComboItem],
    enabled: bool,
    font_size: f32,
) -> Option<String> {
    let popup_id = id.with("popup");
    let is_open = ui.memory(|m| m.is_popup_open(popup_id));
    let resp = ui.interact(rect, id, if enabled { Sense::click() } else { Sense::hover() });

    if enabled && resp.clicked() {
        ui.memory_mut(|m| m.toggle_popup(popup_id));
    }

    let alpha = if enabled { 1.0 } else { 0.45 };
    let fade = |c: Color32| c.gamma_multiply(alpha);

    let border = if is_open {
        srgba(0xFF, 0xFF, 0xFF, 0x40)
    } else if enabled && resp.hovered() {
        BORDER_STRONG
    } else {
        BORDER_HAIRLINE
    };

    let painter = ui.painter();
    painter.rect(
        rect,
        CornerRadius::same(12),
        fade(BG_CHAMBER),
        Stroke::new(1.0_f32, fade(border)),
        StrokeKind::Inside,
    );

    let mut text_left = rect.left() + 12.0;
    if let Some(dc) = selected_dot {
        painter.circle_filled(Pos2::new(rect.left() + 13.0, rect.center().y), 3.0, fade(dc));
        text_left = rect.left() + 23.0;
    }

    let text_clip = Rect::from_min_max(
        Pos2::new(text_left, rect.top()),
        Pos2::new(rect.right() - 26.0, rect.bottom()),
    );
    painter.with_clip_rect(text_clip).text(
        Pos2::new(text_clip.left(), rect.center().y),
        Align2::LEFT_CENTER,
        selected_label,
        regular(font_size),
        fade(TEXT_PRIMARY),
    );

    let cx = rect.right() - 15.0;
    let cy = rect.center().y;
    painter.add(Shape::convex_polygon(
        vec![
            Pos2::new(cx - 4.0, cy - 2.0),
            Pos2::new(cx + 4.0, cy - 2.0),
            Pos2::new(cx, cy + 2.5),
        ],
        fade(TEXT_SECONDARY),
        Stroke::NONE,
    ));

    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    let mut picked: Option<String> = None;
    if is_open && enabled {
        let popup_w = rect.width().max(312.0).min(312.0);
        let popup_pos = Pos2::new(rect.left(), rect.bottom() + 4.0);
        let area_resp = egui::Area::new(popup_id)
            .order(egui::Order::Foreground)
            .fixed_pos(popup_pos)
            .show(ui.ctx(), |ui| {
                Frame::NONE
                    .fill(BG_MODULE)
                    .stroke(Stroke::new(1.0_f32, srgba(0xFF, 0xFF, 0xFF, 0x2C)))
                    .corner_radius(CornerRadius::same(14))
                    .inner_margin(egui::Margin::symmetric(4, 5))
                    .show(ui, |ui| {
                        ui.set_min_width(popup_w - 8.0);
                        ui.set_max_width(popup_w - 8.0);
                        ScrollArea::vertical()
                            .max_height(136.0)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                for item in items {
                                    let is_sel = item.key.eq_ignore_ascii_case(selected_key);
                                    let (ir, r) = ui.allocate_exact_size(
                                        Vec2::new(ui.available_width(), 27.0),
                                        Sense::click(),
                                    );
                                    let bg = if r.hovered() {
                                        Color32::from_rgb(0x2A, 0x2A, 0x2D)
                                    } else if is_sel {
                                        Color32::from_rgb(0x24, 0x24, 0x27)
                                    } else {
                                        Color32::TRANSPARENT
                                    };
                                    ui.painter().rect_filled(ir, CornerRadius::same(8), bg);

                                    let mut left_x = ir.left() + 9.0;
                                    if let Some(dc) = item.dot_color {
                                        ui.painter().circle_filled(
                                            Pos2::new(ir.left() + 11.0, ir.center().y),
                                            2.8,
                                            dc,
                                        );
                                        left_x = ir.left() + 21.0;
                                    }

                                    let mut right_limit = ir.right() - 8.0;
                                    if let Some(meta) = &item.meta {
                                        let galley = ui.painter().layout_no_wrap(
                                            meta.clone(),
                                            regular(10.5),
                                            TEXT_MUTED,
                                        );
                                        let meta_w = galley.size().x;
                                        ui.painter().galley(
                                            Pos2::new(
                                                ir.right() - 8.0 - meta_w,
                                                ir.center().y - galley.size().y * 0.5,
                                            ),
                                            galley,
                                            TEXT_MUTED,
                                        );
                                        right_limit = (ir.right() - 14.0 - meta_w).max(left_x + 40.0);
                                    }

                                    let clip = Rect::from_min_max(
                                        Pos2::new(left_x, ir.top()),
                                        Pos2::new(right_limit, ir.bottom()),
                                    );
                                    ui.painter().with_clip_rect(clip).text(
                                        Pos2::new(left_x, ir.center().y),
                                        Align2::LEFT_CENTER,
                                        &item.label,
                                        regular(11.8),
                                        if is_sel { Color32::WHITE } else { TEXT_PRIMARY },
                                    );

                                    if r.hovered() {
                                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                    }
                                    if r.clicked() {
                                        picked = Some(item.key.clone());
                                        ui.memory_mut(|m| m.close_popup());
                                    }
                                }
                            });
                    });
            });

        if ui.input(|i| i.pointer.any_pressed()) {
            if let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
                if !rect.contains(pos) && !area_resp.response.rect.contains(pos) {
                    ui.memory_mut(|m| m.close_popup());
                }
            }
        }
    }

    picked
}

/// Compact upward-opening matte-obsidian selector for per-game profiles inside the 40px footer.
#[allow(clippy::too_many_arguments)]
fn obsidian_game_combo_upward(
    ui: &mut egui::Ui,
    id: Id,
    rect: Rect,
    popup_left: f32,
    selected_label: &str,
    selected_key: &str,
    selected_dot: Option<Color32>,
    items: &[ScoredComboItem],
    enabled: bool,
) -> Option<String> {
    let popup_id = id.with("popup");
    let is_open = ui.memory(|m| m.is_popup_open(popup_id));
    let resp = ui.interact(rect, id, if enabled { Sense::click() } else { Sense::hover() });

    if enabled && resp.clicked() {
        ui.memory_mut(|m| m.toggle_popup(popup_id));
    }

    let alpha = if enabled { 1.0 } else { 0.45 };
    let fade = |c: Color32| c.gamma_multiply(alpha);

    let bg = if is_open || (enabled && resp.hovered()) {
        BG_CHAMBER
    } else {
        Color32::TRANSPARENT
    };
    let border = if is_open {
        srgba(0xFF, 0xFF, 0xFF, 0x36)
    } else if enabled && resp.hovered() {
        BORDER_HAIRLINE
    } else {
        Color32::TRANSPARENT
    };

    let painter = ui.painter();
    if bg != Color32::TRANSPARENT || border != Color32::TRANSPARENT {
        painter.rect(
            rect,
            CornerRadius::same(10),
            fade(bg),
            Stroke::new(1.0_f32, fade(border)),
            StrokeKind::Inside,
        );
    }

    let mut text_left = rect.left() + 8.0;
    if let Some(dc) = selected_dot {
        painter.circle_filled(Pos2::new(rect.left() + 10.0, rect.center().y), 3.0, fade(dc));
        text_left = rect.left() + 19.0;
    }

    let text_col = if selected_dot.is_some() {
        TEXT_PRIMARY
    } else {
        TEXT_SECONDARY
    };
    let text_clip = Rect::from_min_max(
        Pos2::new(text_left, rect.top()),
        Pos2::new(rect.right() - 22.0, rect.bottom()),
    );
    painter.with_clip_rect(text_clip).text(
        Pos2::new(text_clip.left(), rect.center().y),
        Align2::LEFT_CENTER,
        selected_label,
        regular(11.5),
        fade(text_col),
    );

    // Subtle upward chevron ▴ (indicates menu opens cleanly upward inside fixed window)
    let cx = rect.right() - 12.0;
    let cy = rect.center().y;
    painter.add(Shape::convex_polygon(
        vec![
            Pos2::new(cx - 3.5, cy + 1.8),
            Pos2::new(cx + 3.5, cy + 1.8),
            Pos2::new(cx, cy - 2.2),
        ],
        fade(TEXT_MUTED),
        Stroke::NONE,
    ));

    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    let mut picked: Option<String> = None;
    if is_open && enabled {
        let popup_w = 312.0f32;
        let max_scroll_h = 186.0f32;
        let popup_total_h = max_scroll_h + 12.0;
        let popup_pos = Pos2::new(popup_left, (rect.top() - popup_total_h - 6.0).max(52.0));

        let area_resp = egui::Area::new(popup_id)
            .order(egui::Order::Foreground)
            .fixed_pos(popup_pos)
            .show(ui.ctx(), |ui| {
                Frame::NONE
                    .fill(BG_MODULE)
                    .stroke(Stroke::new(1.0_f32, srgba(0xFF, 0xFF, 0xFF, 0x2C)))
                    .corner_radius(CornerRadius::same(14))
                    .inner_margin(egui::Margin::symmetric(4, 5))
                    .show(ui, |ui| {
                        ui.set_min_width(popup_w - 8.0);
                        ui.set_max_width(popup_w - 8.0);
                        ScrollArea::vertical()
                            .max_height(max_scroll_h)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                for (idx, item) in items.iter().enumerate() {
                                    if idx == 1 {
                                        let (hr, _) = ui.allocate_exact_size(
                                            Vec2::new(ui.available_width(), 5.0),
                                            Sense::hover(),
                                        );
                                        ui.painter().line_segment(
                                            [
                                                Pos2::new(hr.left() + 8.0, hr.center().y),
                                                Pos2::new(hr.right() - 8.0, hr.center().y),
                                            ],
                                            Stroke::new(1.0_f32, BORDER_HAIRLINE),
                                        );
                                    }

                                    let is_sel = item.key.eq_ignore_ascii_case(selected_key);
                                    let (ir, r) = ui.allocate_exact_size(
                                        Vec2::new(ui.available_width(), 27.0),
                                        Sense::click(),
                                    );
                                    let row_bg = if r.hovered() {
                                        Color32::from_rgb(0x2A, 0x2A, 0x2D)
                                    } else if is_sel {
                                        Color32::from_rgb(0x24, 0x24, 0x27)
                                    } else {
                                        Color32::TRANSPARENT
                                    };
                                    ui.painter().rect_filled(ir, CornerRadius::same(8), row_bg);

                                    let mut left_x = ir.left() + 9.0;
                                    if let Some(dc) = item.dot_color {
                                        ui.painter().circle_filled(
                                            Pos2::new(ir.left() + 11.0, ir.center().y),
                                            2.8,
                                            dc,
                                        );
                                        left_x = ir.left() + 21.0;
                                    }

                                    let mut right_limit = ir.right() - 8.0;
                                    if let Some(meta) = &item.meta {
                                        let meta_col = if item.dot_color == Some(EMERALD) {
                                            TEXT_SECONDARY
                                        } else {
                                            TEXT_MUTED
                                        };
                                        let galley = ui.painter().layout_no_wrap(
                                            meta.clone(),
                                            regular(10.5),
                                            meta_col,
                                        );
                                        let meta_w = galley.size().x;
                                        ui.painter().galley(
                                            Pos2::new(
                                                ir.right() - 8.0 - meta_w,
                                                ir.center().y - galley.size().y * 0.5,
                                            ),
                                            galley,
                                            meta_col,
                                        );
                                        right_limit = (ir.right() - 14.0 - meta_w).max(left_x + 40.0);
                                    }

                                    let clip = Rect::from_min_max(
                                        Pos2::new(left_x, ir.top()),
                                        Pos2::new(right_limit, ir.bottom()),
                                    );
                                    ui.painter().with_clip_rect(clip).text(
                                        Pos2::new(left_x, ir.center().y),
                                        Align2::LEFT_CENTER,
                                        &item.label,
                                        regular(11.8),
                                        if is_sel { Color32::WHITE } else { TEXT_PRIMARY },
                                    );

                                    if r.hovered() {
                                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                    }
                                    if r.clicked() {
                                        picked = Some(item.key.clone());
                                        ui.memory_mut(|m| m.close_popup());
                                    }
                                }
                            });
                    });
            });

        if ui.input(|i| i.pointer.any_pressed()) {
            if let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
                if !rect.contains(pos) && !area_resp.response.rect.contains(pos) {
                    ui.memory_mut(|m| m.close_popup());
                }
            }
        }
    }

    picked
}

/// Custom matte-obsidian dropdown matching WPF ObsidianComboBox 1-to-1.
#[allow(clippy::too_many_arguments)]
fn obsidian_combo(
    ui: &mut egui::Ui,
    id: Id,
    rect: Rect,
    selected_label: &str,
    selected_key: &str,
    items: &[(String, String)],
    enabled: bool,
    font_size: f32,
) -> Option<String> {
    let popup_id = id.with("popup");
    let is_open = ui.memory(|m| m.is_popup_open(popup_id));
    let resp = ui.interact(rect, id, if enabled { Sense::click() } else { Sense::hover() });

    if enabled && resp.clicked() {
        ui.memory_mut(|m| m.toggle_popup(popup_id));
    }

    let alpha = if enabled { 1.0 } else { 0.45 };
    let fade = |c: Color32| c.gamma_multiply(alpha);

    let border = if is_open {
        srgba(0xFF, 0xFF, 0xFF, 0x40)
    } else if enabled && resp.hovered() {
        BORDER_STRONG
    } else {
        BORDER_HAIRLINE
    };

    let painter = ui.painter();
    painter.rect(
        rect,
        CornerRadius::same(12),
        fade(BG_CHAMBER),
        Stroke::new(1.0_f32, fade(border)),
        StrokeKind::Inside,
    );

    // Clipped label area leaving generous 26px room before the chevron
    let text_clip = Rect::from_min_max(
        Pos2::new(rect.left() + 12.0, rect.top()),
        Pos2::new(rect.right() - 26.0, rect.bottom()),
    );
    painter.with_clip_rect(text_clip).text(
        Pos2::new(text_clip.left(), rect.center().y),
        Align2::LEFT_CENTER,
        selected_label,
        regular(font_size),
        fade(TEXT_PRIMARY),
    );

    // Crisp vector chevron ▾ (8x4px, #8E8E93)
    let cx = rect.right() - 15.0;
    let cy = rect.center().y;
    painter.add(Shape::convex_polygon(
        vec![
            Pos2::new(cx - 4.0, cy - 2.0),
            Pos2::new(cx + 4.0, cy - 2.0),
            Pos2::new(cx, cy + 2.5),
        ],
        fade(TEXT_SECONDARY),
        Stroke::NONE,
    ));

    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    let mut picked: Option<String> = None;
    if is_open && enabled {
        let popup_pos = Pos2::new(rect.left(), rect.bottom() + 4.0);
        let area_resp = egui::Area::new(popup_id)
            .order(egui::Order::Foreground)
            .fixed_pos(popup_pos)
            .show(ui.ctx(), |ui| {
                Frame::NONE
                    .fill(BG_MODULE)
                    .stroke(Stroke::new(1.0_f32, srgba(0xFF, 0xFF, 0xFF, 0x2C)))
                    .corner_radius(CornerRadius::same(14))
                    .inner_margin(egui::Margin::symmetric(4, 5))
                    .show(ui, |ui| {
                        ui.set_min_width(rect.width() - 8.0);
                        ui.set_max_width(rect.width() - 8.0);
                        ScrollArea::vertical()
                            .max_height(210.0)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                for (key, label) in items {
                                    let is_sel = key.eq_ignore_ascii_case(selected_key);
                                    let (ir, r) = ui.allocate_exact_size(
                                        Vec2::new(ui.available_width(), 27.0),
                                        Sense::click(),
                                    );
                                    let bg = if r.hovered() {
                                        Color32::from_rgb(0x2A, 0x2A, 0x2D)
                                    } else if is_sel {
                                        Color32::from_rgb(0x24, 0x24, 0x27)
                                    } else {
                                        Color32::TRANSPARENT
                                    };
                                    ui.painter().rect_filled(ir, CornerRadius::same(8), bg);
                                    ui.painter()
                                        .with_clip_rect(ir.shrink2(Vec2::new(9.0, 0.0)))
                                        .text(
                                            Pos2::new(ir.left() + 9.0, ir.center().y),
                                            Align2::LEFT_CENTER,
                                            label,
                                            regular(12.0),
                                            if is_sel { Color32::WHITE } else { TEXT_PRIMARY },
                                        );
                                    if r.hovered() {
                                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                    }
                                    if r.clicked() {
                                        picked = Some(key.clone());
                                        ui.memory_mut(|m| m.close_popup());
                                    }
                                }
                            });
                    });
            });

        // Close popup if clicked anywhere outside the trigger & popup
        if ui.input(|i| i.pointer.any_pressed()) {
            if let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
                if !rect.contains(pos) && !area_resp.response.rect.contains(pos) {
                    ui.memory_mut(|m| m.close_popup());
                }
            }
        }
    }

    picked
}

#[allow(clippy::too_many_arguments)]
fn filter_combo_row(
    ui: &mut egui::Ui,
    row_w: f32,
    label: &str,
    id: Id,
    selected_label: &str,
    selected_key: &str,
    items: &[(String, String)],
) -> Option<String> {
    let (row_rect, _) = ui.allocate_exact_size(Vec2::new(row_w, 29.0), Sense::hover());
    ui.painter().text(
        Pos2::new(row_rect.left(), row_rect.center().y),
        Align2::LEFT_CENTER,
        label,
        regular(12.0),
        TEXT_SECONDARY,
    );
    let combo_rect = Rect::from_min_max(
        Pos2::new(row_rect.left() + 96.0, row_rect.top()),
        row_rect.max,
    );
    let res = obsidian_combo(ui, id, combo_rect, selected_label, selected_key, items, true, 12.0);
    ui.add_space(7.0);
    res
}

fn hero_power_switch(ui: &mut egui::Ui, is_on: bool, enabled: bool) -> egui::Response {
    let size = Vec2::new(64.0, 34.0);
    let (rect, resp) = ui.allocate_exact_size(size, if enabled { Sense::click() } else { Sense::hover() });
    let painter = ui.painter();

    let (track_bg, border, thumb_col) = if is_on {
        (
            Color32::from_rgb(0x14, 0x3D, 0x24),
            srgba(0x22, 0xC5, 0x5E, 0x66),
            EMERALD,
        )
    } else {
        (
            BG_PILL,
            if resp.hovered() && enabled {
                srgba(0xFF, 0xFF, 0xFF, 0x34)
            } else {
                srgba(0xFF, 0xFF, 0xFF, 0x22)
            },
            TEXT_SECONDARY,
        )
    };

    let alpha = if enabled { 1.0 } else { 0.45 };
    let fade = |c: Color32| c.gamma_multiply(alpha);

    painter.rect(
        rect,
        CornerRadius::same(17),
        fade(track_bg),
        Stroke::new(1.0_f32, fade(border)),
        StrokeKind::Inside,
    );

    let cx = if is_on {
        rect.right() - 17.0
    } else {
        rect.left() + 17.0
    };
    painter.circle_filled(Pos2::new(cx, rect.center().y), 13.0, fade(thumb_col));

    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

fn tactile_switch(ui: &mut egui::Ui, value: &mut bool) -> bool {
    let size = Vec2::new(40.0, 22.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let mut changed = false;
    if resp.clicked() {
        *value = !*value;
        changed = true;
    }

    let painter = ui.painter();
    let (bg, border, thumb) = if *value {
        (TEXT_PRIMARY, TEXT_PRIMARY, BG_CANVAS)
    } else {
        (BG_PILL, BORDER_OUTER, TEXT_SECONDARY)
    };

    painter.rect(
        rect,
        CornerRadius::same(11),
        bg,
        Stroke::new(1.0_f32, border),
        StrokeKind::Inside,
    );
    let cx = if *value {
        rect.right() - 11.0
    } else {
        rect.left() + 11.0
    };
    painter.circle_filled(Pos2::new(cx, rect.center().y), 8.0, thumb);

    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    changed
}

fn toggle_row(
    ui: &mut egui::Ui,
    row_w: f32,
    title: &str,
    subtitle: Option<&str>,
    value: &mut bool,
) -> bool {
    let mut changed = false;
    let h = if subtitle.is_some() { 29.0 } else { 22.0 };
    let (row_rect, _) = ui.allocate_exact_size(Vec2::new(row_w, h), Sense::hover());

    ui.scope_builder(egui::UiBuilder::new().max_rect(row_rect), |ui| {
        ui.horizontal_centered(|ui| {
            ui.vertical(|ui| {
                ui.set_max_width((row_w - 48.0).max(80.0));
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.add(
                    egui::Label::new(RichText::new(title).color(TEXT_PRIMARY).font(regular(12.0)))
                        .truncate(),
                );
                if let Some(sub) = subtitle {
                    ui.add(
                        egui::Label::new(RichText::new(sub).color(TEXT_MUTED).font(regular(10.5)))
                            .truncate(),
                    );
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                changed = tactile_switch(ui, value);
            });
        });
    });

    ui.add_space(9.0);
    changed
}

/// Crisp vector close button (`×`) matching WPF SubtlePillButton without font glyph dependency.
fn close_icon_button(ui: &mut egui::Ui) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(26.0, 24.0), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(rect, CornerRadius::same(12), BG_CHAMBER);
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let fg = if resp.hovered() { TEXT_PRIMARY } else { TEXT_SECONDARY };
    let c = rect.center();
    let d = 4.0f32;
    let stroke = Stroke::new(1.15_f32, fg);
    ui.painter().line_segment([Pos2::new(c.x - d, c.y - d), Pos2::new(c.x + d, c.y + d)], stroke);
    ui.painter().line_segment([Pos2::new(c.x + d, c.y - d), Pos2::new(c.x - d, c.y + d)], stroke);
    resp
}

fn primary_pill_button(ui: &mut egui::Ui, text: &str, size: Vec2, font_size: f32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let bg = if !ui.is_enabled() {
        Color32::from_rgb(0x6E, 0x6E, 0x73)
    } else if resp.is_pointer_button_down_on() {
        Color32::from_rgb(0xD4, 0xD4, 0xD8)
    } else if resp.hovered() {
        Color32::WHITE
    } else {
        TEXT_PRIMARY
    };
    let r = (size.y * 0.5).round() as u8;
    ui.painter().rect_filled(rect, CornerRadius::same(r), bg);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        semibold(font_size),
        BG_CANVAS,
    );
    if ui.is_enabled() && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

fn dark_pill_button(ui: &mut egui::Ui, text: &str, size: Vec2, font_size: f32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let bg = if resp.is_pointer_button_down_on() {
        BG_CHAMBER
    } else if resp.hovered() && ui.is_enabled() {
        BG_PILL_HOVER
    } else {
        BG_PILL
    };
    let border = if resp.hovered() && ui.is_enabled() {
        BORDER_STRONG
    } else {
        BORDER_HAIRLINE
    };
    let r = (size.y * 0.5).round() as u8;
    ui.painter().rect(
        rect,
        CornerRadius::same(r),
        bg,
        Stroke::new(1.0_f32, border),
        StrokeKind::Inside,
    );
    let fg = if ui.is_enabled() { TEXT_PRIMARY } else { TEXT_MUTED };
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        semibold(font_size),
        fg,
    );
    if ui.is_enabled() && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

fn subtle_pill(ui: &mut egui::Ui, text: &str, active: bool, font_size: f32) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(
        text.to_string(),
        regular(font_size),
        if active { TEXT_PRIMARY } else { TEXT_SECONDARY },
    );
    let size = Vec2::new(galley.size().x + 18.0, 26.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());

    let bg = if active {
        BG_PILL
    } else if resp.hovered() && ui.is_enabled() {
        BG_CHAMBER
    } else {
        Color32::TRANSPARENT
    };
    let fg = if active || (resp.hovered() && ui.is_enabled()) {
        TEXT_PRIMARY
    } else {
        TEXT_SECONDARY
    };

    if bg != Color32::TRANSPARENT {
        ui.painter().rect_filled(rect, CornerRadius::same(13), bg);
    }
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, text, regular(font_size), fg);
    if ui.is_enabled() && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

fn subtle_pill_muted(ui: &mut egui::Ui, text: &str, font_size: f32) -> egui::Response {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), regular(font_size), TEXT_MUTED);
    let size = Vec2::new(galley.size().x + 16.0, 26.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());

    if resp.hovered() {
        ui.painter().rect_filled(rect, CornerRadius::same(13), BG_CHAMBER);
    }
    let fg = if resp.hovered() { TEXT_PRIMARY } else { TEXT_MUTED };
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, text, regular(font_size), fg);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

fn section_label(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).color(TEXT_MUTED).font(regular(11.0)));
    ui.add_space(7.0);
}

fn hairline_divider(ui: &mut egui::Ui, row_w: f32) {
    ui.add_space(2.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(row_w, 1.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::ZERO, BORDER_HAIRLINE);
    ui.add_space(10.0);
}

fn save_color_image_png(path: &PathBuf, img: &egui::ColorImage) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(file) = std::fs::File::create(path) {
        let mut enc = png::Encoder::new(file, img.size[0] as u32, img.size[1] as u32);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        if let Ok(mut writer) = enc.write_header() {
            let bytes: Vec<u8> = img
                .pixels
                .iter()
                .flat_map(|c| c.to_srgba_unmultiplied())
                .collect();
            let _ = writer.write_image_data(&bytes);
        }
    }
}

fn configure_fonts_and_style(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();

    // Load native Windows Segoe UI Regular + Semibold + Consolas for 1-to-1 WPF typography
    if let Ok(segoe) = std::fs::read(r"C:\Windows\Fonts\segoeui.ttf") {
        fonts
            .font_data
            .insert("segoe".to_owned(), egui::FontData::from_owned(segoe).into());
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "segoe".to_owned());
    }

    let sb_bytes = std::fs::read(r"C:\Windows\Fonts\seguisb.ttf")
        .or_else(|_| std::fs::read(r"C:\Windows\Fonts\segoeuib.ttf"));
    if let Ok(sb) = sb_bytes {
        fonts
            .font_data
            .insert("segoe_sb".to_owned(), egui::FontData::from_owned(sb).into());
        fonts.families.insert(
            FontFamily::Name("semibold".into()),
            vec!["segoe_sb".to_owned(), "segoe".to_owned()],
        );
    } else {
        fonts.families.insert(
            FontFamily::Name("semibold".into()),
            vec!["segoe".to_owned()],
        );
    }

    if let Ok(consola) = std::fs::read(r"C:\Windows\Fonts\consola.ttf") {
        fonts
            .font_data
            .insert("consola".to_owned(), egui::FontData::from_owned(consola).into());
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .insert(0, "consola".to_owned());
    }

    ctx.set_fonts(fonts);

    let mut style = (*ctx.style()).clone();
    style.visuals = egui::Visuals::dark();
    style.visuals.window_fill = BG_MODULE;
    style.visuals.panel_fill = Color32::TRANSPARENT;
    style.visuals.faint_bg_color = BG_CHAMBER;
    style.visuals.extreme_bg_color = BG_CHAMBER;
    style.visuals.window_stroke = Stroke::new(1.0_f32, BORDER_STRONG);
    style.visuals.window_corner_radius = CornerRadius::same(14);
    style.visuals.popup_shadow = egui::epaint::Shadow::NONE;
    style.visuals.selection.bg_fill = BG_PILL_HOVER;
    style.visuals.selection.stroke = Stroke::new(1.0_f32, BORDER_STRONG);
    style.visuals.widgets.inactive.bg_fill = srgba(0xFF, 0xFF, 0xFF, 0x26);
    style.visuals.widgets.hovered.bg_fill = srgba(0xFF, 0xFF, 0xFF, 0x3A);
    style.visuals.widgets.active.bg_fill = srgba(0xFF, 0xFF, 0xFF, 0x4E);

    style.spacing.scroll.bar_width = 4.0;
    style.spacing.scroll.floating = true;
    style.spacing.scroll.handle_min_length = 24.0;
    style.spacing.scroll.bar_outer_margin = 0.0;
    style.spacing.scroll.bar_inner_margin = 2.0;

    ctx.set_style(style);
}
