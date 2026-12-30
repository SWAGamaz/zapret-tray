use std::fs;
use std::path::{Path, PathBuf};

use crate::config::{AppConfig, GameFilterMode, IpSetMode};
use crate::updater;

const WARDOGS_GENERAL_START: &str = "# --- WARDOGS PRESET START ---";
const WARDOGS_GENERAL_END: &str = "# --- WARDOGS PRESET END ---";
const WARDOGS_EXCLUDE_START: &str = "# --- WARDOGS ANTICHEAT EXCLUDE START ---";
const WARDOGS_EXCLUDE_END: &str = "# --- WARDOGS ANTICHEAT EXCLUDE END ---";
const IPSET_NONE_PLACEHOLDER: &str = "203.0.113.113/32";

const WARDOGS_BYPASS_DOMAINS: &[&str] = &[
    "api.epicgames.dev",
    "live.wardogs.bulkhead.pragmaengine.com",
    "pragmaengine.com",
    "firstlook.gg",
    "wardogs.com",
    "community.wardogs.com",
    "bulkhead.com",
    "team17.com",
    "ns.photonengine.io",
    "photonengine.io",
    "photonengine.com",
    "exitgamescloud.com",
    "exitgames.com",
    "embark.games",
    "embark.net",
    "embark-studios.com",
    "embarkstudios.com",
    "arcraiders.com",
    "roblox.com",
    "rbxcdn.com",
    "facepunch.com",
    "escapefromtarkov.com",
    "cloudflare.com",
    "cloudflare.net",
    "cloudflare.tv",
    "cloudflare-dns.com",
    "cloudflare-quic.com",
    "cloudflare-gateway.com",
    "cloudflare-esni.com",
    "workers.dev",
    "pages.dev",
    "one.one.one.one",
    "amazonaws.com",
    "s3.amazonaws.com",
    "awsstatic.com",
    "signin.aws.amazon.com",
    "console.aws.a2z.com",
    "awsapps.com",
    "sso.amazonaws.com",
];

// Official Unity/Vivox V5 voice subnets (WARDOGS, PUBG, THE FINALS, Valorant, etc.)
// Handled by dedicated ALT10-style non-split Vivox profiles in strategy.rs so voice works on ANY strategy.
const VIVOX_SUBNETS: &[&str] = &[
    "85.236.96.0/21",
    "85.236.104.0/23",
    "188.42.95.0/24",
    "188.42.147.0/24",
    "63.251.140.0/24",
    "69.251.124.0/23",
    "70.42.8.0/24",
    "70.42.198.0/23",
    "74.201.102.0/23",
    "74.201.106.0/23",
    "74.201.105.108/30",
    "216.52.53.0/24",
];

const EPIC_EXCLUDE_COMMENT: &str = "# epicgames.dev (unexcluded for api.epicgames.dev)";

const WARDOGS_ANTICHEAT_EXCLUDE: &[&str] = &[
    "codefusion.technology",
    "ac-upd.codefusion.technology",
    "ac-trg.codefusion.technology",
    "ac-rep.codefusion.technology",
    "ac-fileshare.codefusion.technology",
    "ac-knock.codefusion.technology",
    "ac-prp-ap.codefusion.technology",
    "ac-survey.codefusion.technology",
    "ac-fallback.codefusion.technology",
];

#[derive(Clone)]
pub struct ListManager {
    core_dir: PathBuf,
}

impl ListManager {
    pub fn new(core_dir: PathBuf) -> Self {
        Self { core_dir }
    }

    pub fn lists_dir(&self) -> PathBuf {
        self.core_dir.join("lists")
    }

    pub fn utils_dir(&self) -> PathBuf {
        self.core_dir.join("utils")
    }

    pub fn user_general_path(&self) -> PathBuf {
        self.lists_dir().join("list-general-user.txt")
    }

    pub fn user_exclude_path(&self) -> PathBuf {
        self.lists_dir().join("list-exclude-user.txt")
    }

    pub fn user_ipset_exclude_path(&self) -> PathBuf {
        self.lists_dir().join("ipset-exclude-user.txt")
    }

    pub fn ipset_all_path(&self) -> PathBuf {
        self.lists_dir().join("ipset-all.txt")
    }

    pub fn ipset_backup_path(&self) -> PathBuf {
        self.lists_dir().join("ipset-all.txt.backup")
    }

    pub fn ipset_vivox_path(&self) -> PathBuf {
        self.lists_dir().join("ipset-vivox.txt")
    }

    pub fn ensure_base_user_lists(&self) {
        let _ = fs::create_dir_all(self.lists_dir());
        let _ = fs::create_dir_all(self.utils_dir());

        ensure_bom_free_file(
            &self.user_ipset_exclude_path(),
            &format!("{IPSET_NONE_PLACEHOLDER}\n"),
        );
        ensure_bom_free_file(
            &self.user_general_path(),
            "# Never leave this file empty\ndomain.example.abc\n",
        );
        ensure_bom_free_file(&self.user_exclude_path(), "domain.example.abc\n");

        let backup = self.ipset_backup_path();
        let all = self.ipset_all_path();
        if !backup.exists() {
            if let Ok(meta) = fs::metadata(&all) {
                if meta.len() > 100 {
                    let _ = fs::copy(&all, &backup);
                }
            }
        }
    }

    pub fn sync_for_config(&self, config: &AppConfig) {
        self.ensure_base_user_lists();
        self.apply_ipset_mode(config.ip_set);

        update_marker_block(
            &self.user_general_path(),
            WARDOGS_GENERAL_START,
            WARDOGS_GENERAL_END,
            if config.wardogs_domains_enabled {
                Some(WARDOGS_BYPASS_DOMAINS)
            } else {
                None
            },
            "domain.example.abc",
        );

        let excl_ac = config.wardogs_domains_enabled && config.wardogs_exclude_anticheat;
        update_marker_block(
            &self.user_exclude_path(),
            WARDOGS_EXCLUDE_START,
            WARDOGS_EXCLUDE_END,
            if excl_ac {
                Some(WARDOGS_ANTICHEAT_EXCLUDE)
            } else {
                None
            },
            "domain.example.abc",
        );

        // Flowseal's built-in list-exclude.txt includes "epicgames.dev", which overrides list-general-user.txt
        // and blocks bypassing api.epicgames.dev (EOS / WARDOGS). Toggle it cleanly with wardogs_domains_enabled.
        self.sync_base_exclude_epic_dev(config.wardogs_domains_enabled);

        // Dedicated BOM-free Vivox V5 IP list for in-game voice (WARDOGS, etc.)
        let mut vivox_txt = VIVOX_SUBNETS.join("\n");
        vivox_txt.push('\n');
        write_if_changed(&self.ipset_vivox_path(), vivox_txt.as_bytes());

        self.sync_flowseal_flags(config);
    }

    fn sync_base_exclude_epic_dev(&self, allow_epic_dev_bypass: bool) {
        let base_exclude = self.lists_dir().join("list-exclude.txt");
        let Ok(raw) = fs::read_to_string(&base_exclude) else {
            return;
        };
        let mut changed = false;
        let mut out_lines: Vec<String> = Vec::new();

        for line in raw.lines() {
            let trimmed = line.trim().trim_start_matches('\u{feff}');
            if allow_epic_dev_bypass && trimmed.eq_ignore_ascii_case("epicgames.dev") {
                out_lines.push(EPIC_EXCLUDE_COMMENT.to_string());
                changed = true;
            } else if !allow_epic_dev_bypass && trimmed == EPIC_EXCLUDE_COMMENT {
                out_lines.push("epicgames.dev".to_string());
                changed = true;
            } else {
                out_lines.push(line.trim_start_matches('\u{feff}').to_string());
            }
        }

        if changed {
            let mut out = out_lines.join("\n");
            out.push('\n');
            write_if_changed(&base_exclude, out.as_bytes());
        }
    }

    fn apply_ipset_mode(&self, mode: IpSetMode) {
        let all = self.ipset_all_path();
        let backup = self.ipset_backup_path();
        match mode {
            IpSetMode::None => {
                write_if_changed(&all, format!("{IPSET_NONE_PLACEHOLDER}\n").as_bytes());
            }
            IpSetMode::Any => {
                write_if_changed(&all, b"");
            }
            IpSetMode::Loaded => {
                let has_backup = fs::metadata(&backup).is_ok_and(|m| m.len() > 100);
                if has_backup {
                    if let Ok(mut bytes) = fs::read(&backup) {
                        if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
                            bytes.drain(..3);
                        }
                        write_if_changed(&all, &bytes);
                    }
                } else {
                    write_if_changed(&all, format!("{IPSET_NONE_PLACEHOLDER}\n").as_bytes());
                }
            }
        }
    }

    fn sync_flowseal_flags(&self, config: &AppConfig) {
        let gf_mode = match config.game_filter {
            GameFilterMode::All => "all",
            GameFilterMode::Tcp => "tcp",
            GameFilterMode::Udp => "udp",
            GameFilterMode::Disabled => "disabled",
        };
        let gf_txt = format!(
            "mode={gf_mode}\ntcp={}\nudp={}\n",
            config.game_filter_tcp_range, config.game_filter_udp_range
        );
        let _ = fs::write(self.utils_dir().join("game_filter.enabled"), gf_txt.as_bytes());

        let yt_txt = format!("mode={}\n", config.youtube_ws.service_key());
        let _ = fs::write(self.utils_dir().join("youtube_ws.enabled"), yt_txt.as_bytes());
    }

    pub fn update_ipset_from_github(&self, config: &AppConfig) -> (bool, String) {
        const URL: &str = "https://raw.githubusercontent.com/Flowseal/zapret-discord-youtube/refs/heads/main/.service/ipset-service.txt";
        match updater::download_string_with_proxy_fallback(URL, 15) {
            Ok(content) => {
                let clean = content.trim_start_matches('\u{feff}');
                if clean.len() < 1000 {
                    return (false, "Получен некорректный список IPSet.".to_string());
                }
                let _ = fs::create_dir_all(self.lists_dir());
                if let Err(e) = fs::write(self.ipset_backup_path(), clean.as_bytes()) {
                    return (false, format!("Ошибка записи IPSet: {e}"));
                }
                if config.ip_set == IpSetMode::Loaded {
                    let _ = fs::write(self.ipset_all_path(), clean.as_bytes());
                }
                let count = clean.lines().filter(|l| !l.trim().is_empty()).count();
                (true, format!("IPSet обновлён ({count} записей)."))
            }
            Err(e) => (false, format!("Ошибка обновления IPSet: {e}")),
        }
    }

    pub fn check_discord_hosts(&self) -> (bool, String, Option<PathBuf>) {
        const URL: &str = "https://raw.githubusercontent.com/Flowseal/zapret-discord-youtube/refs/heads/main/.service/hosts";
        let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
        let hosts_file = Path::new(&system_root).join("System32\\drivers\\etc\\hosts");

        let remote = match updater::download_string_with_proxy_fallback(URL, 10) {
            Ok(s) => s,
            Err(e) => return (false, format!("Не удалось проверить hosts: {e}"), None),
        };

        let remote_lines: Vec<&str> = remote
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect();
        if remote_lines.is_empty() {
            return (true, "Удалённый список hosts пуст.".to_string(), None);
        }

        let local = fs::read_to_string(&hosts_file).unwrap_or_default().to_ascii_lowercase();
        let has_first = local.contains(&remote_lines[0].to_ascii_lowercase());
        let has_last = local.contains(&remote_lines[remote_lines.len() - 1].to_ascii_lowercase());

        if has_first && has_last {
            return (true, "Файл hosts уже содержит актуальные записи Discord.".to_string(), None);
        }

        let temp_path = std::env::temp_dir().join("zapret_hosts.txt");
        let _ = fs::write(&temp_path, remote.trim_start_matches('\u{feff}').as_bytes());
        (false, "Найдены новые записи hosts для голоса Discord.".to_string(), Some(temp_path))
    }
}

fn ensure_bom_free_file(path: &Path, default_content: &str) {
    let needs_default = fs::metadata(path).map(|m| m.len() == 0).unwrap_or(true);
    if needs_default {
        let _ = fs::write(path, default_content.as_bytes());
    } else {
        strip_utf8_bom(path);
    }
}

fn strip_utf8_bom(path: &Path) {
    if let Ok(bytes) = fs::read(path) {
        if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
            let _ = fs::write(path, &bytes[3..]);
        }
    }
}

fn update_marker_block(
    path: &Path,
    start_marker: &str,
    end_marker: &str,
    entries: Option<&[&str]>,
    fallback_line: &str,
) {
    let raw = fs::read_to_string(path).unwrap_or_default();
    let mut cleaned: Vec<String> = Vec::new();
    let mut inside = false;

    for line in raw.lines() {
        let trimmed = line.trim().trim_start_matches('\u{feff}');
        if trimmed == start_marker {
            inside = true;
            continue;
        }
        if trimmed == end_marker {
            inside = false;
            continue;
        }
        if !inside {
            cleaned.push(line.trim_start_matches('\u{feff}').to_string());
        }
    }

    while cleaned.last().is_some_and(|l| l.trim().is_empty()) {
        cleaned.pop();
    }

    if let Some(items) = entries {
        if !items.is_empty() {
            if !cleaned.is_empty() {
                cleaned.push(String::new());
            }
            cleaned.push(start_marker.to_string());
            for item in items {
                cleaned.push((*item).to_string());
            }
            cleaned.push(end_marker.to_string());
        }
    }

    let has_active_domain = cleaned
        .iter()
        .any(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'));
    if !has_active_domain {
        cleaned.push(fallback_line.to_string());
    }

    let mut out = cleaned.join("\n");
    out.push('\n');
    write_if_changed(path, out.as_bytes());
}

fn write_if_changed(path: &Path, desired: &[u8]) {
    if let Ok(existing) = fs::read(path) {
        if existing == desired {
            return;
        }
    }
    let _ = fs::write(path, desired);
}
