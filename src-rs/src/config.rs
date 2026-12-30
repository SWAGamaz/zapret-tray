use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "PascalCase")]
pub struct StrategyScore {
    pub passed: u8,
    pub total: u8,
    pub discord_ok: u8,
    pub youtube_ok: u8,
    pub game_cf_ok: u8,
    pub latency_ms: u64,
}

impl StrategyScore {
    pub fn is_full_pass(&self) -> bool {
        self.total > 0 && self.passed >= self.total
    }

    pub fn is_partial_pass(&self) -> bool {
        self.passed >= 5 && self.passed < self.total
    }

    pub fn rank_key(&self) -> (u8, u8, u8, u8, std::cmp::Reverse<u64>) {
        (
            self.passed,
            self.game_cf_ok,
            self.discord_ok,
            self.youtube_ok,
            std::cmp::Reverse(if self.latency_ms == 0 { u64::MAX } else { self.latency_ms }),
        )
    }

    pub fn compact_label(&self) -> String {
        if self.latency_ms > 0 && self.passed >= 5 {
            format!("{}/{} · {}ms", self.passed, self.total, self.latency_ms)
        } else {
            format!("{}/{}", self.passed, self.total)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GameFilterMode {
    Disabled,
    Udp,
    Tcp,
    All,
}

impl GameFilterMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Disabled => "Выкл",
            Self::Udp => "UDP (игры)",
            Self::Tcp => "TCP",
            Self::All => "TCP + UDP",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Disabled => "GF выкл",
            Self::Udp => "UDP",
            Self::Tcp => "TCP",
            Self::All => "TCP+UDP",
        }
    }

    pub const ALL: [Self; 4] = [Self::Disabled, Self::Udp, Self::Tcp, Self::All];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IpSetMode {
    None,
    Loaded,
    Any,
}

impl IpSetMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "none · только домены",
            Self::Loaded => "loaded · список Flowseal",
            Self::Any => "any · весь трафик",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Loaded => "loaded",
            Self::Any => "any",
        }
    }

    pub const ALL: [Self; 3] = [Self::None, Self::Loaded, Self::Any];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum YoutubeWsMode {
    Disabled,
    WsDisorder,
    WsDisorder2,
    WsFake,
}

impl YoutubeWsMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::WsDisorder => "ws-disorder (авто)",
            Self::WsDisorder2 => "ws-disorder2",
            Self::WsFake => "ws-fake",
            Self::Disabled => "Выкл",
        }
    }

    pub fn service_key(self) -> &'static str {
        match self {
            Self::WsDisorder => "ws-disorder",
            Self::WsDisorder2 => "ws-disorder2",
            Self::WsFake => "ws-fake",
            Self::Disabled => "disabled",
        }
    }

    pub const ALL: [Self; 4] = [
        Self::WsDisorder,
        Self::WsDisorder2,
        Self::WsFake,
        Self::Disabled,
    ];
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "PascalCase")]
pub struct GameProfile {
    pub display_name: String,
    pub strategy: String,
    pub game_filter: GameFilterMode,
    pub ip_set: IpSetMode,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub strategy_scores: BTreeMap<String, StrategyScore>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct AppConfig {
    pub selected_strategy: String,
    pub game_filter: GameFilterMode,
    pub game_filter_tcp_range: String,
    pub game_filter_udp_range: String,
    pub ip_set: IpSetMode,
    pub youtube_ws: YoutubeWsMode,
    pub wardogs_domains_enabled: bool,
    pub wardogs_exclude_anticheat: bool,
    pub auto_game_profiles: bool,
    pub selected_game_id: Option<String>,
    pub auto_start_with_windows: bool,
    pub auto_enable_on_startup: bool,
    pub unload_win_divert_on_stop: bool,
    pub core_git_hub_repo: String,
    pub app_git_hub_repo: String,
    pub check_updates_on_startup: bool,
    pub strategy_scores: BTreeMap<String, StrategyScore>,
    pub game_profiles: BTreeMap<String, GameProfile>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            selected_strategy: "general (ALT11)".to_string(),
            game_filter: GameFilterMode::Udp,
            game_filter_tcp_range: "1024-65535".to_string(),
            game_filter_udp_range: "1024-65535".to_string(),
            ip_set: IpSetMode::Loaded,
            youtube_ws: YoutubeWsMode::WsDisorder,
            wardogs_domains_enabled: true,
            wardogs_exclude_anticheat: true,
            auto_game_profiles: true,
            selected_game_id: None,
            auto_start_with_windows: false,
            auto_enable_on_startup: true,
            unload_win_divert_on_stop: true,
            core_git_hub_repo: "Flowseal/zapret-discord-youtube".to_string(),
            app_git_hub_repo: "SWAGamaz/zapret-tray".to_string(),
            check_updates_on_startup: true,
            strategy_scores: BTreeMap::new(),
            game_profiles: BTreeMap::new(),
        }
    }
}

impl AppConfig {
    pub fn config_path(base_dir: &Path) -> PathBuf {
        base_dir.join("config.json")
    }

    pub fn load(base_dir: &Path) -> Self {
        let path = Self::config_path(base_dir);
        if let Ok(raw) = fs::read_to_string(&path) {
            let clean = raw.trim_start_matches('\u{feff}');
            if let Ok(mut cfg) = serde_json::from_str::<AppConfig>(clean) {
                if cfg.selected_strategy.trim().is_empty() {
                    cfg.selected_strategy = "general (ALT11)".to_string();
                }
                if cfg.core_git_hub_repo.trim().is_empty() {
                    cfg.core_git_hub_repo = "Flowseal/zapret-discord-youtube".to_string();
                }
                if cfg.app_git_hub_repo.trim().is_empty() {
                    cfg.app_git_hub_repo = "SWAGamaz/zapret-tray".to_string();
                }
                return cfg;
            }
        }
        Self::default()
    }

    pub fn save(&self, base_dir: &Path) {
        let path = Self::config_path(base_dir);
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = fs::write(path, json.as_bytes());
        }
    }
}
