use std::collections::BTreeMap;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};

use crate::config::GameProfile;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameBackend {
    /// Default + Epic Online Services / Pragma / Cloudflare (WARDOGS, DBD, Helldivers, Rust, etc.)
    EosCloudflare,
    /// Photon Cloud / ExitGames + Vivox (Phasmophobia, R.E.P.O., Lethal Company, Content Warning, PEAK, etc.)
    Photon,
}

impl GameBackend {
    pub fn short_label(self) -> &'static str {
        match self {
            Self::EosCloudflare => "CF/EOS",
            Self::Photon => "Photon",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedGame {
    pub id: String,
    pub display_name: String,
    pub backend: GameBackend,
}

struct KnownGame {
    id: &'static str,
    display_name: &'static str,
    backend: GameBackend,
    exe_patterns: &'static [&'static str],
}

const KNOWN_GAMES: &[KnownGame] = &[
    KnownGame {
        id: "wardogs",
        display_name: "WARDOGS",
        backend: GameBackend::EosCloudflare,
        exe_patterns: &["wardogs", "wardogs-win64-shipping.exe", "wardogsplaytest"],
    },
    KnownGame {
        id: "phasmophobia",
        display_name: "Phasmophobia",
        backend: GameBackend::Photon,
        exe_patterns: &["phasmophobia.exe"],
    },
    KnownGame {
        id: "repo",
        display_name: "R.E.P.O.",
        backend: GameBackend::Photon,
        exe_patterns: &["repo.exe", "r.e.p.o.exe"],
    },
    KnownGame {
        id: "lethal_company",
        display_name: "Lethal Company",
        backend: GameBackend::Photon,
        exe_patterns: &["lethal company.exe"],
    },
    KnownGame {
        id: "content_warning",
        display_name: "Content Warning",
        backend: GameBackend::Photon,
        exe_patterns: &["content warning.exe"],
    },
    KnownGame {
        id: "peak",
        display_name: "PEAK",
        backend: GameBackend::Photon,
        exe_patterns: &["peak.exe"],
    },
    KnownGame {
        id: "among_us",
        display_name: "Among Us",
        backend: GameBackend::Photon,
        exe_patterns: &["among us.exe"],
    },
    KnownGame {
        id: "vrchat",
        display_name: "VRChat",
        backend: GameBackend::Photon,
        exe_patterns: &["vrchat.exe"],
    },
    KnownGame {
        id: "dead_by_daylight",
        display_name: "Dead by Daylight",
        backend: GameBackend::EosCloudflare,
        exe_patterns: &["deadbydaylight-win64-shipping.exe", "deadbydaylight.exe"],
    },
    KnownGame {
        id: "helldivers2",
        display_name: "Helldivers 2",
        backend: GameBackend::EosCloudflare,
        exe_patterns: &["helldivers2.exe"],
    },
    KnownGame {
        id: "apex",
        display_name: "Apex Legends",
        backend: GameBackend::EosCloudflare,
        exe_patterns: &["r5apex.exe", "r5apex_dx12.exe"],
    },
    KnownGame {
        id: "rust",
        display_name: "Rust",
        backend: GameBackend::EosCloudflare,
        exe_patterns: &["rustclient.exe"],
    },
    KnownGame {
        id: "tarkov",
        display_name: "Escape from Tarkov",
        backend: GameBackend::EosCloudflare,
        exe_patterns: &["escapefromtarkov.exe"],
    },
    KnownGame {
        id: "fall_guys",
        display_name: "Fall Guys",
        backend: GameBackend::EosCloudflare,
        exe_patterns: &["fallguys_client_game.exe"],
    },
    KnownGame {
        id: "fortnite",
        display_name: "Fortnite",
        backend: GameBackend::EosCloudflare,
        exe_patterns: &["fortniteclient-win64-shipping.exe"],
    },
    KnownGame {
        id: "the_finals",
        display_name: "THE FINALS",
        backend: GameBackend::EosCloudflare,
        exe_patterns: &["discovery.exe"],
    },
    KnownGame {
        id: "arc_raiders",
        display_name: "ARC Raiders",
        backend: GameBackend::EosCloudflare,
        exe_patterns: &["pioneergame.exe", "arcraiders"],
    },
];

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
