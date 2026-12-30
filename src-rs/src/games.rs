use std::collections::BTreeMap;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};

use crate::config::{GameFilterMode, GameProfile, IpSetMode};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameBackend {
    /// Default / EOS + Cloudflare (Dead by Daylight, Helldivers 2, Apex, Rust, Tarkov, Fortnite, Fall Guys)
    EosCloudflare,
    /// WARDOGS (Pragma Engine + Epic Online Services + Unity Vivox + Cloudflare)
    Wardogs,
    /// Photon Cloud / ExitGames (Phasmophobia, R.E.P.O., Lethal Company, Content Warning, PEAK, Among Us, VRChat)
    Photon,
    /// Embark Studios + Unity Vivox + Cloudflare (THE FINALS, ARC Raiders)
    Embark,
    /// Roblox API + Web + Cloudflare
    Roblox,
}

impl GameBackend {
    pub fn short_label(self) -> &'static str {
        match self {
            Self::EosCloudflare => "CF/EOS",
            Self::Wardogs => "WARDOGS",
            Self::Photon => "Photon",
            Self::Embark => "Embark",
            Self::Roblox => "Roblox",
        }
    }

    pub fn hint_label(self) -> &'static str {
        match self {
            Self::EosCloudflare => "EOS/CF",
            Self::Wardogs => "EOS/Vivox",
            Self::Photon => "Photon",
            Self::Embark => "Embark",
            Self::Roblox => "Roblox",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedGame {
    pub id: String,
    pub display_name: String,
    pub backend: GameBackend,
}

#[derive(Debug, Clone, Copy)]
pub struct KnownGame {
    pub id: &'static str,
    pub display_name: &'static str,
    pub backend: GameBackend,
    pub recommended_filter: GameFilterMode,
    pub recommended_ipset: IpSetMode,
    pub exe_patterns: &'static [&'static str],
}

pub const KNOWN_GAMES: &[KnownGame] = &[
    KnownGame {
        id: "wardogs",
        display_name: "WARDOGS",
        backend: GameBackend::Wardogs,
        recommended_filter: GameFilterMode::Udp,
        recommended_ipset: IpSetMode::Loaded,
        exe_patterns: &["wardogs", "wardogs-win64-shipping.exe", "wardogsplaytest"],
    },
    KnownGame {
        id: "phasmophobia",
        display_name: "Phasmophobia",
        backend: GameBackend::Photon,
        recommended_filter: GameFilterMode::Udp,
        recommended_ipset: IpSetMode::Loaded,
        exe_patterns: &["phasmophobia.exe"],
    },
    KnownGame {
        id: "repo",
        display_name: "R.E.P.O.",
        backend: GameBackend::Photon,
        recommended_filter: GameFilterMode::Udp,
        recommended_ipset: IpSetMode::Loaded,
        exe_patterns: &["repo.exe", "r.e.p.o.exe"],
    },
    KnownGame {
        id: "lethal_company",
        display_name: "Lethal Company",
        backend: GameBackend::Photon,
        recommended_filter: GameFilterMode::Udp,
        recommended_ipset: IpSetMode::Loaded,
        exe_patterns: &["lethal company.exe"],
    },
    KnownGame {
        id: "the_finals",
        display_name: "THE FINALS",
        backend: GameBackend::Embark,
        recommended_filter: GameFilterMode::Udp,
        recommended_ipset: IpSetMode::Loaded,
        exe_patterns: &["discovery.exe"],
    },
    KnownGame {
        id: "arc_raiders",
        display_name: "ARC Raiders",
        backend: GameBackend::Embark,
        recommended_filter: GameFilterMode::Udp,
        recommended_ipset: IpSetMode::Loaded,
        exe_patterns: &["pioneergame.exe", "arcraiders"],
    },
    KnownGame {
        id: "roblox",
        display_name: "Roblox",
        backend: GameBackend::Roblox,
        recommended_filter: GameFilterMode::Udp,
        recommended_ipset: IpSetMode::Loaded,
        exe_patterns: &["robloxplayerbeta.exe", "robloxstudiobeta.exe"],
    },
    KnownGame {
        id: "dead_by_daylight",
        display_name: "Dead by Daylight",
        backend: GameBackend::EosCloudflare,
        recommended_filter: GameFilterMode::Udp,
        recommended_ipset: IpSetMode::Loaded,
        exe_patterns: &["deadbydaylight-win64-shipping.exe", "deadbydaylight.exe"],
    },
    KnownGame {
        id: "helldivers2",
        display_name: "Helldivers 2",
        backend: GameBackend::EosCloudflare,
        recommended_filter: GameFilterMode::Udp,
        recommended_ipset: IpSetMode::Loaded,
        exe_patterns: &["helldivers2.exe"],
    },
    KnownGame {
        id: "apex",
        display_name: "Apex Legends",
        backend: GameBackend::EosCloudflare,
        recommended_filter: GameFilterMode::Udp,
        recommended_ipset: IpSetMode::Loaded,
        exe_patterns: &["r5apex.exe", "r5apex_dx12.exe"],
    },
    KnownGame {
        id: "rust",
        display_name: "Rust",
        backend: GameBackend::EosCloudflare,
        recommended_filter: GameFilterMode::Udp,
        recommended_ipset: IpSetMode::Loaded,
        exe_patterns: &["rustclient.exe"],
    },
    KnownGame {
        id: "tarkov",
        display_name: "Escape from Tarkov",
        backend: GameBackend::EosCloudflare,
        recommended_filter: GameFilterMode::Udp,
        recommended_ipset: IpSetMode::Loaded,
        exe_patterns: &["escapefromtarkov.exe"],
    },
    KnownGame {
        id: "fortnite",
        display_name: "Fortnite",
        backend: GameBackend::EosCloudflare,
        recommended_filter: GameFilterMode::Udp,
        recommended_ipset: IpSetMode::Loaded,
        exe_patterns: &["fortniteclient-win64-shipping.exe"],
    },
    KnownGame {
        id: "peak",
        display_name: "PEAK",
        backend: GameBackend::Photon,
        recommended_filter: GameFilterMode::Udp,
        recommended_ipset: IpSetMode::Loaded,
        exe_patterns: &["peak.exe"],
    },
    KnownGame {
        id: "content_warning",
        display_name: "Content Warning",
        backend: GameBackend::Photon,
        recommended_filter: GameFilterMode::Udp,
        recommended_ipset: IpSetMode::Loaded,
        exe_patterns: &["content warning.exe"],
    },
    KnownGame {
        id: "vrchat",
        display_name: "VRChat",
        backend: GameBackend::Photon,
        recommended_filter: GameFilterMode::Udp,
        recommended_ipset: IpSetMode::Loaded,
        exe_patterns: &["vrchat.exe"],
    },
    KnownGame {
        id: "fall_guys",
        display_name: "Fall Guys",
        backend: GameBackend::EosCloudflare,
        recommended_filter: GameFilterMode::Udp,
        recommended_ipset: IpSetMode::Loaded,
        exe_patterns: &["fallguys_client_game.exe"],
    },
    KnownGame {
        id: "among_us",
        display_name: "Among Us",
        backend: GameBackend::Photon,
        recommended_filter: GameFilterMode::Udp,
        recommended_ipset: IpSetMode::Loaded,
        exe_patterns: &["among us.exe"],
    },
];

/// Resolves a game ID (built-in or custom `.exe` key) to a `DetectedGame`.
pub fn find_game_by_id(
    id: &str,
    custom_profiles: &BTreeMap<String, GameProfile>,
) -> Option<DetectedGame> {
    if let Some(g) = KNOWN_GAMES.iter().find(|g| g.id.eq_ignore_ascii_case(id)) {
        return Some(DetectedGame {
            id: g.id.to_string(),
            display_name: g.display_name.to_string(),
            backend: g.backend,
        });
    }
    for (key, prof) in custom_profiles {
        if key.eq_ignore_ascii_case(id) {
            return Some(DetectedGame {
                id: key.clone(),
                display_name: if prof.display_name.trim().is_empty() {
                    key.clone()
                } else {
                    prof.display_name.clone()
                },
                backend: GameBackend::EosCloudflare,
            });
        }
    }
    None
}

/// Returns recommended `(GameFilterMode, IpSetMode)` for a built-in game ID.
pub fn recommended_filters_for(id: &str) -> (GameFilterMode, IpSetMode) {
    KNOWN_GAMES
        .iter()
        .find(|g| g.id.eq_ignore_ascii_case(id))
        .map(|g| (g.recommended_filter, g.recommended_ipset))
        .unwrap_or((GameFilterMode::Udp, IpSetMode::Loaded))
}

/// Returns all selectable games (built-in curated list + any custom `.exe` profiles).
pub fn all_selectable_games(custom_profiles: &BTreeMap<String, GameProfile>) -> Vec<DetectedGame> {
    let mut out: Vec<DetectedGame> = KNOWN_GAMES
        .iter()
        .map(|g| DetectedGame {
            id: g.id.to_string(),
            display_name: g.display_name.to_string(),
            backend: g.backend,
        })
        .collect();

    for (key, prof) in custom_profiles {
        if out.iter().any(|g| g.id.eq_ignore_ascii_case(key)) {
            continue;
        }
        out.push(DetectedGame {
            id: key.clone(),
            display_name: if prof.display_name.trim().is_empty() {
                key.clone()
            } else {
                prof.display_name.clone()
            },
            backend: GameBackend::EosCloudflare,
        });
    }
    out
}

/// Short clean label for a strategy name inside compact UI pills (e.g. `general (ALT4)` -> `ALT4`).
pub fn compact_strategy_tag(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.eq_ignore_ascii_case("general (AUTO-MIX)") {
        return "Микс".to_string();
    }
    if trimmed.eq_ignore_ascii_case("general") {
        return "base".to_string();
    }
    if let Some(rest) = trimmed.strip_prefix("general (").and_then(|s| s.strip_suffix(')')) {
        return rest
            .replace("FAKE TLS AUTO", "FTA")
            .replace("SIMPLE FAKE", "SF");
    }
    trimmed.to_string()
}

/// Matches a list of lowercase process exe names against built-in and custom saved game profiles.
pub fn match_running_game(
    running_exes: &[String],
    custom_profiles: &BTreeMap<String, GameProfile>,
) -> Option<DetectedGame> {
    // 1. Built-in curated multiplayer games
    for g in KNOWN_GAMES {
        for exe in running_exes {
            let matched = g.exe_patterns.iter().any(|pat| {
                if pat.ends_with(".exe") {
                    exe == pat
                } else {
                    exe.starts_with(pat) && exe.ends_with(".exe")
                }
            });
            if matched {
                return Some(DetectedGame {
                    id: g.id.to_string(),
                    display_name: g.display_name.to_string(),
                    backend: g.backend,
                });
            }
        }
    }

    // 2. Any custom `.exe` profile added by the user in config.json -> GameProfiles
    for (key, prof) in custom_profiles {
        let key_lc = key.to_ascii_lowercase();
        if !key_lc.ends_with(".exe") {
            continue;
        }
        if running_exes.iter().any(|e| e == &key_lc) {
            return Some(DetectedGame {
                id: key_lc,
                display_name: if prof.display_name.trim().is_empty() {
                    key.clone()
                } else {
                    prof.display_name.clone()
                },
                backend: GameBackend::EosCloudflare,
            });
        }
    }

    None
}

/// Fast zero-console Win32 process snapshot (~0.05 ms) returning lowercase `.exe` names.
pub fn detect_active_game(custom_profiles: &BTreeMap<String, GameProfile>) -> Option<DetectedGame> {
    let exes = list_running_exes();
    match_running_game(&exes, custom_profiles)
}

pub fn list_running_exes() -> Vec<String> {
    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    const MAX_PATH: usize = 260;

    #[repr(C)]
    struct ProcessEntry32W {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        th32_default_heap_id: usize,
        th32_module_id: u32,
        cnt_threads: u32,
        th32_parent_process_id: u32,
        pc_pri_class_base: i32,
        dw_flags: u32,
        sz_exe_file: [u16; MAX_PATH],
    }

    extern "system" {
        fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> HANDLE;
        fn Process32FirstW(h_snapshot: HANDLE, lppe: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(h_snapshot: HANDLE, lppe: *mut ProcessEntry32W) -> i32;
    }

    let mut out = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap.is_null() || snap == INVALID_HANDLE_VALUE {
            return out;
        }

        let mut entry: ProcessEntry32W = std::mem::zeroed();
        entry.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;

        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                let len = entry
                    .sz_exe_file
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(MAX_PATH);
                if len > 0 {
                    let name = String::from_utf16_lossy(&entry.sz_exe_file[..len])
                        .to_ascii_lowercase();
                    out.push(name);
                }
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
    }
    out
}
