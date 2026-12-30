use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::{AppConfig, GameFilterMode, YoutubeWsMode};

pub const AUTO_MIX_NAME: &str = "general (AUTO-MIX)";

#[derive(Debug, Clone)]
pub struct StrategyInfo {
    pub name: String,
    pub file_path: PathBuf,
    pub display_name: String,
}

pub fn is_not_recommended_strategy(bat_path: &Path) -> bool {
    fs::read_to_string(bat_path)
        .map(|c| {
            c.lines()
                .take(8)
                .any(|l| l.to_ascii_uppercase().contains("NOT RECOMMENDED"))
        })
        .unwrap_or(false)
}

pub fn discover_strategies(core_dir: &Path) -> Vec<StrategyInfo> {
    let Ok(entries) = fs::read_dir(core_dir) else {
        return Vec::new();
    };

    let mut list: Vec<StrategyInfo> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("bat"))
        })
        .filter_map(|p| {
            let stem = p.file_stem()?.to_str()?.to_string();
            if stem.to_ascii_lowercase().starts_with("service") {
                return None;
            }
            let display = if stem.eq_ignore_ascii_case(AUTO_MIX_NAME) {
                "Авто-микс (YouTube + Сеть)".to_string()
            } else if stem.eq_ignore_ascii_case("general") {
                "general (базовая)".to_string()
            } else {
                stem.clone()
            };
            Some(StrategyInfo {
                name: stem,
                file_path: p,
                display_name: display,
            })
        })
        .collect();

    list.sort_by_key(|s| natural_sort_key(&s.name));
    list
}

/// Parses a Flowseal v2.0.0 .bat strategy into the exact Windows command-line string for winws2.exe,
/// dynamically reading YoutubeWSOptions & YoutubeWSProfile from core\service.bat.
pub fn build_arguments(bat_path: &Path, config: &AppConfig) -> Result<String, String> {
    let content = fs::read_to_string(bat_path)
        .map_err(|e| format!("Не удалось прочитать стратегию: {e}"))?;
    let core_dir = bat_path.parent().unwrap_or_else(|| Path::new("."));

    let (gf_all, gf_tcp, gf_udp) = resolve_game_filter_ports(config);
    let (yt_options, yt_profile) = resolve_youtube_ws(core_dir, config.youtube_ws);

    let mut parts: Vec<String> = Vec::new();
    let mut capture = 0u8;

    for raw in content.lines() {
        let mut line = raw.trim().to_string();
        if line.is_empty() {
            continue;
        }

        if capture == 0 {
            if line.len() >= 6 && line[..6].eq_ignore_ascii_case("start ") {
                let lower = line.to_ascii_lowercase();
                if let Some(idx) = lower.find("winws2.exe\"") {
                    line = line[idx + "winws2.exe\"".len()..].trim().to_string();
                    capture = 1;
                } else if let Some(idx) = lower.find("winws.exe\"") {
                    line = line[idx + "winws.exe\"".len()..].trim().to_string();
                    capture = 1;
                }
            }
        }

        if capture == 1 {
            let continues = line.ends_with('^');
            if continues {
                line.pop();
                line = line.trim().to_string();
            } else {
                capture = 2;
            }

            if line.is_empty() {
                continue;
            }

            let mut expanded = replace_ignore_case(&line, "%BIN%", ".\\");
            expanded = replace_ignore_case(&expanded, "%LISTS%", "..\\lists\\");
            expanded = replace_ignore_case(&expanded, "%LUA%", "..\\lua\\");
            expanded = replace_ignore_case(&expanded, "%GameFilterTCP%", &gf_tcp);
            expanded = replace_ignore_case(&expanded, "%GameFilterUDP%", &gf_udp);
            expanded = replace_ignore_case(&expanded, "%GameFilter%", &gf_all);
            expanded = replace_ignore_case(&expanded, "%YoutubeWSOptions%", &yt_options);
            expanded = replace_ignore_case(&expanded, "%YoutubeWSProfile%", &yt_profile);
            let expanded = expanded.trim().to_string();

            if !expanded.is_empty() {
                parts.push(expanded);
            }

            if capture == 2 {
                break;
            }
        }
    }

    if capture != 2 || parts.is_empty() {
        return Err(format!(
            "Не удалось разобрать команду winws2 в {}",
            bat_path.file_name().and_then(|n| n.to_str()).unwrap_or("")
        ));
    }

    if config.wardogs_domains_enabled {
        inject_vivox_voice_profiles(&mut parts, core_dir, &gf_tcp, &gf_udp);
    }

    Ok(parts.join(" "))
}

/// Injects dedicated ALT10-style (non-split `tcp_ts=-600000` + `ACTIVE_GAME:repeats=12`) profiles
/// for Vivox in-game voice chat (WARDOGS, THE FINALS, PUBG, etc.) right BEFORE the strategy's
/// generic profiles so `multisplit`-based strategies (like ALT4/ALT11) never break Vivox voice.
fn inject_vivox_voice_profiles(
    parts: &mut Vec<String>,
    core_dir: &Path,
    gf_tcp: &str,
    gf_udp: &str,
) {
    let has_template_i = parts
        .iter()
        .any(|p| p.eq_ignore_ascii_case("--template=i"));
    if !has_template_i {
        return;
    }

    let has_vivox_ipset = core_dir.join("lists").join("ipset-vivox.txt").is_file();

    // 1. Vivox QUIC (UDP 443) — pure fake without udplen
    if !parts.iter().any(|p| p.eq_ignore_ascii_case("--name=\"Vivox Quic\"")) {
        if let Some(pos) = parts
            .iter()
            .position(|p| p.eq_ignore_ascii_case("--name=\"Domain Quic\""))
        {
            parts.insert(
                pos,
                "--name=\"Vivox Quic\" --filter-udp=443 --hostlist-domains=vivox.com,services.api.unity.com --import=i --payload=quic_initial --lua-desync=fake:blob=quic_google:repeats=6 --new".to_string(),
            );
        }
    }

    // 2. Vivox TLS/HTTPS signaling (TCP 80, 443, 8443) — exact ALT10 rule (no multisplit!)
    if !parts.iter().any(|p| p.eq_ignore_ascii_case("--name=\"Vivox Voice\"")) {
        if let Some(pos) = parts
            .iter()
            .position(|p| p.eq_ignore_ascii_case("--name=\"Domain TLS\""))
        {
            let mut block = String::from(
                "--name=\"Vivox Voice\" --filter-tcp=80,443,8443 --hostlist-domains=vivox.com,services.api.unity.com --import=i --payload=tls_client_hello --lua-desync=fake:blob=stun:tcp_ts=-600000:repeats=6 --lua-desync=fake:blob=tls_4pda:tcp_ts=-600000:repeats=6 --payload=http_req --lua-desync=fake:blob=tls_sferum:tcp_ts=-600000:repeats=6 --new",
            );
            if has_vivox_ipset {
                block.push_str(
                    " --name=\"Vivox IP TLS\" --filter-tcp=80,443,8443 --ipset=\"..\\lists\\ipset-vivox.txt\" --import=i --payload=tls_client_hello --lua-desync=fake:blob=stun:tcp_ts=-600000:repeats=6 --lua-desync=fake:blob=tls_4pda:tcp_ts=-600000:repeats=6 --payload=http_req --lua-desync=fake:blob=tls_sferum:tcp_ts=-600000:repeats=6 --new",
                );
            }
            parts.insert(pos, block);
        }
    }

    // 3. Vivox SIP/control TCP (when GameFilter TCP is enabled) — ALT10 non-split rule
    if has_vivox_ipset
        && gf_tcp != "12"
        && !parts
            .iter()
            .any(|p| p.eq_ignore_ascii_case("--name=\"Vivox SIP TCP\""))
    {
        if let Some(pos) = parts
            .iter()
            .position(|p| p.eq_ignore_ascii_case("--name=\"GameFilter TCP\""))
        {
            parts.insert(
                pos,
                format!(
                    "--name=\"Vivox SIP TCP\" --filter-tcp={gf_tcp} --ipset=\"..\\lists\\ipset-vivox.txt\" --import=i --out-range=-n3 --payload=tls_client_hello --lua-desync=fake:blob=stun:tcp_ts=-600000:repeats=6 --lua-desync=fake:blob=tls_4pda:tcp_ts=-600000:repeats=6 --payload=http_req --lua-desync=fake:blob=tls_sferum:tcp_ts=-600000:repeats=6 --payload=unknown --lua-desync=fake:blob=stun:tcp_ts=-600000:repeats=6:payload=all --lua-desync=fake:blob=tls_4pda:tcp_ts=-600000:repeats=6:payload=all --new"
                ),
            );
        }
    }

    // 4. Vivox RTP/STUN UDP media (when GameFilter UDP is enabled) — ALT10 repeats=12 across all Vivox V5 subnets
    if has_vivox_ipset
        && gf_udp != "12"
        && !parts
            .iter()
            .any(|p| p.eq_ignore_ascii_case("--name=\"Vivox UDP\""))
    {
        if let Some(pos) = parts
            .iter()
            .position(|p| p.eq_ignore_ascii_case("--name=\"GameFilter UDP\""))
        {
            parts.insert(
                pos,
                format!(
                    "--name=\"Vivox UDP\" --filter-udp={gf_udp} --ipset=\"..\\lists\\ipset-vivox.txt\" --import=i --out-range=-n2 --payload=all --lua-desync=fake:blob=ACTIVE_GAME:repeats=12:payload=all --new"
                ),
            );
        }
    }
}

pub fn is_valid_port_range(input: &str) -> bool {
    let clean: String = input.chars().filter(|c| !c.is_whitespace()).collect();
    if clean.is_empty() {
        return false;
    }
    for token in clean.split(',') {
        if token.is_empty() {
            return false;
        }
        let mut bounds = token.split('-');
        let Some(a_str) = bounds.next() else { return false };
        let Ok(start) = a_str.parse::<u32>() else { return false };
        if start == 0 || start > 65535 {
            return false;
        }
        if let Some(b_str) = bounds.next() {
            if bounds.next().is_some() {
                return false;
            }
            let Ok(end) = b_str.parse::<u32>() else { return false };
            if end == 0 || end > 65535 || start > end {
                return false;
            }
        }
    }
    true
}

fn resolve_game_filter_ports(config: &AppConfig) -> (String, String, String) {
    let tcp = if is_valid_port_range(&config.game_filter_tcp_range) {
        config.game_filter_tcp_range.replace(' ', "")
    } else {
        "1024-65535".to_string()
    };
    let udp = if is_valid_port_range(&config.game_filter_udp_range) {
        config.game_filter_udp_range.replace(' ', "")
    } else {
        "1024-65535".to_string()
    };

    match config.game_filter {
        GameFilterMode::All => (tcp.clone(), tcp, udp),
        GameFilterMode::Tcp => (tcp.clone(), tcp, "12".to_string()),
        GameFilterMode::Udp => (udp.clone(), "12".to_string(), udp),
        GameFilterMode::Disabled => ("12".to_string(), "12".to_string(), "12".to_string()),
    }
}

/// Reads YoutubeWSOptions, YoutubeWSProfile, and :youtube_ws_mode lines straight from core\service.bat
/// so Lua changes across Flowseal releases (e.g. wssize_compensate vs wssize_fixer) work automatically.
fn resolve_youtube_ws(core_dir: &Path, mode: YoutubeWsMode) -> (String, String) {
    if mode == YoutubeWsMode::Disabled {
        return (String::new(), String::new());
    }

    let mut modes: HashMap<String, (String, String)> = HashMap::new();
    modes.insert(
        "ws-fake".to_string(),
        (
            "--lua-desync=fake:blob=gz:tcp_seq=-10000:tcp_ack=-66000:ip_id=zero:repeats=5 --lua-desync=multidisorder:pos=1,midsld:ip_id=zero".to_string(),
            "--blob=gz:0x00000000".to_string(),
        ),
    );
    modes.insert(
        "ws-disorder".to_string(),
        (
            "--lua-desync=multidisorder:pos=1,midsld-1:ip_id=zero".to_string(),
            String::new(),
        ),
    );
    modes.insert(
        "ws-disorder2".to_string(),
        (
            "--lua-desync=multidisorder:pos=1,sld+2,midsld+2,endhost-3:ip_id=zero".to_string(),
            String::new(),
        ),
    );

    let mut options_tpl = "--wf-tcp-empty=1 --ipcache-hostname=1 --lua-init=@\"..\\lua\\wssize-compensate.lua\" --lua-init=@\"..\\lua\\wssize-retry.lua\"".to_string();
    let mut profile_tpl = "--name=GooglevideoWS --filter-tcp=443 --hostlist-domains=googlevideo.com --payload=all --in-range=-s1 --lua-desync=wssize_first_retry --lua-desync=wssize_compensate --in-range=x --lua-desync=wssize:wsize=1:scale=1 --payload=tls_client_hello %YoutubeWSActions% --new".to_string();

    if let Ok(bat) = fs::read_to_string(core_dir.join("service.bat")) {
        for raw in bat.lines() {
            let trimmed = raw.trim();
            let lower = trimmed.to_ascii_lowercase();

            if lower.starts_with("call :youtube_ws_mode ") {
                let rest = trimmed["call :youtube_ws_mode ".len()..].trim();
                let mut iter = rest.splitn(2, char::is_whitespace);
                if let Some(name) = iter.next() {
                    let name_lc = name.trim().to_ascii_lowercase();
                    if name_lc != "disabled" {
                        let quoted = extract_quoted_args(iter.next().unwrap_or(""));
                        let act = quoted.first().cloned().unwrap_or_default();
                        let ext = quoted.get(1).cloned().unwrap_or_default();
                        modes.insert(name_lc, (act, ext));
                    }
                }
            } else if lower.starts_with("set \"youtubewsoptions=") && trimmed.ends_with('"') {
                let val = &trimmed["set \"YoutubeWSOptions=".len()..trimmed.len() - 1];
                if !val.is_empty() && !val.starts_with('%') {
                    options_tpl = val.to_string();
                }
            } else if lower.starts_with("set \"youtubewsprofile=") && trimmed.ends_with('"') {
                let val = &trimmed["set \"YoutubeWSProfile=".len()..trimmed.len() - 1];
                if !val.is_empty() {
                    profile_tpl = val.to_string();
                }
            }
        }
    }

    let chosen = modes
        .get(mode.service_key())
        .or_else(|| modes.get("ws-disorder"))
        .cloned()
        .unwrap_or_default();

    let options = if chosen.1.is_empty() {
        options_tpl
    } else {
        format!("{options_tpl} {}", chosen.1)
    };
    let profile = replace_ignore_case(&profile_tpl, "%YoutubeWSActions%", &chosen.0)
        .trim()
        .to_string();

    (options, profile)
}

fn extract_quoted_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_quotes = false;
    let mut cur = String::new();
    for ch in s.chars() {
        if ch == '"' {
            if in_quotes {
                out.push(std::mem::take(&mut cur));
                in_quotes = false;
            } else {
                in_quotes = true;
            }
        } else if in_quotes {
            cur.push(ch);
        }
    }
    out
}

fn replace_ignore_case(src: &str, needle: &str, replacement: &str) -> String {
    let src_lc = src.to_ascii_lowercase();
    let needle_lc = needle.to_ascii_lowercase();
    if !src_lc.contains(&needle_lc) {
        return src.to_string();
    }
    let mut out = String::with_capacity(src.len());
    let mut pos = 0;
    while let Some(rel) = src_lc[pos..].find(&needle_lc) {
        let idx = pos + rel;
        out.push_str(&src[pos..idx]);
        out.push_str(replacement);
        pos = idx + needle.len();
    }
    out.push_str(&src[pos..]);
    out
}

fn natural_sort_key(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 16);
    let mut digits = String::new();
    for ch in name.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
        } else {
            if !digits.is_empty() {
                for _ in digits.len()..8 {
                    out.push('0');
                }
                out.push_str(&digits);
                digits.clear();
            }
            out.push(ch.to_ascii_lowercase());
        }
    }
    if !digits.is_empty() {
        for _ in digits.len()..8 {
            out.push('0');
        }
        out.push_str(&digits);
    }
    out
}

/// Removes previously generated hybrid Auto-Mix file when a single native strategy works cleanly.
pub fn remove_auto_mix(core_dir: &Path) {
    let p = core_dir.join(format!("{AUTO_MIX_NAME}.bat"));
    let _ = fs::remove_file(p);
}

struct ParsedBat {
    preamble: Vec<String>,
    start_line: String,
    header_flags: Vec<String>,
    blobs: Vec<(String, String)>,
    templates: Vec<Vec<String>>,
    has_yt_ws_profile: bool,
    profiles: Vec<(String, Vec<String>)>,
}

fn parse_flowseal_bat(content: &str) -> Result<ParsedBat, String> {
    let mut preamble = Vec::new();
    let mut start_line = String::new();
    let mut cmd_lines: Vec<String> = Vec::new();
    let mut in_cmd = false;

    for raw in content.lines() {
        let trimmed = raw.trim();
        if !in_cmd {
            if trimmed.len() >= 6
                && trimmed[..6].eq_ignore_ascii_case("start ")
                && trimmed.to_ascii_lowercase().contains("winws")
            {
                in_cmd = true;
                start_line = trimmed.trim_end_matches('^').trim().to_string();
            } else {
                preamble.push(raw.trim_end_matches('\r').to_string());
            }
        } else {
            let continues = trimmed.ends_with('^');
            let clean = trimmed.trim_end_matches('^').trim().to_string();
            if !clean.is_empty() {
                cmd_lines.push(clean);
            }
            if !continues && !trimmed.is_empty() {
                break;
            }
        }
    }

    if start_line.is_empty() || cmd_lines.is_empty() {
        return Err("Нестандартный формат .bat стратегии".to_string());
    }

    let mut header_flags = Vec::new();
    let mut blobs = Vec::new();
    let mut templates: Vec<Vec<String>> = Vec::new();
    let mut has_yt_ws_profile = false;
    let mut profiles: Vec<(String, Vec<String>)> = Vec::new();

    let mut cur_block: Vec<String> = Vec::new();
    let mut blocks: Vec<Vec<String>> = Vec::new();
    for line in cmd_lines {
        if line.eq_ignore_ascii_case("--new") {
            if !cur_block.is_empty() {
                blocks.push(std::mem::take(&mut cur_block));
            }
        } else {
            cur_block.push(line);
        }
    }
    if !cur_block.is_empty() {
        blocks.push(cur_block);
    }

    for block in blocks {
        let mut is_template = false;
        let mut profile_name: Option<String> = None;
        let mut filtered = Vec::new();

        for line in block {
            let lc = line.to_ascii_lowercase();
            if lc.starts_with("--blob=") {
                if let Some((k, v)) = line["--blob=".len()..].split_once(':') {
                    blobs.push((k.trim().to_string(), v.trim().to_string()));
                }
                continue;
            }
            if lc.starts_with("--lua-init=") || lc.starts_with("--ipcache-") {
                header_flags.push(line);
                continue;
            }
            if lc.starts_with("--template=") {
                is_template = true;
            }
            if lc.starts_with("%youtubewsprofile%") {
                has_yt_ws_profile = true;
                continue;
            }
            if let Some(rest) = line.strip_prefix("--name=") {
                profile_name = Some(rest.trim_matches('"').to_string());
            }
            filtered.push(line);
        }

        if filtered.is_empty() {
            continue;
        }
        if is_template {
            templates.push(filtered);
        } else if let Some(name) = profile_name {
            profiles.push((name, filtered));
        } else {
            profiles.push(("Profile".to_string(), filtered));
        }
    }

    Ok(ParsedBat {
        preamble,
        start_line,
        header_flags,
        blobs,
        templates,
        has_yt_ws_profile,
        profiles,
    })
}

fn is_youtube_profile_name(name: &str) -> bool {
    name.eq_ignore_ascii_case("Youtube") || name.eq_ignore_ascii_case("Googlevideo")
}

/// Synthesizes a single valid Flowseal v2.0.0 strategy (`general (AUTO-MIX).bat`) by combining:
/// - YouTube / Googlevideo profiles from `yt_src` (with namespaced blobs to avoid collisions)
/// - Discord / Cloudflare / EOS / WARDOGS / GameFilter profiles from `net_src`
pub fn synthesize_auto_mix(
    core_dir: &Path,
    yt_src: &StrategyInfo,
    net_src: &StrategyInfo,
) -> Result<StrategyInfo, String> {
    let yt_raw = fs::read_to_string(&yt_src.file_path).map_err(|e| e.to_string())?;
    let net_raw = fs::read_to_string(&net_src.file_path).map_err(|e| e.to_string())?;
    let yt_parsed = parse_flowseal_bat(&yt_raw)?;
    let net_parsed = parse_flowseal_bat(&net_raw)?;

    let mut yt_blocks: Vec<Vec<String>> = yt_parsed
        .profiles
        .iter()
        .filter(|(name, _)| is_youtube_profile_name(name))
        .map(|(_, lines)| lines.clone())
        .collect();
    if yt_blocks.is_empty() {
        return Err("В выбранной стратегии нет выделенного профиля Youtube".to_string());
    }

    // Namespace any custom --blob=<name>:<val> from yt_src to yt_<name> so there is never a clash
    let mut merged_blobs = net_parsed.blobs.clone();
    for (k, v) in &yt_parsed.blobs {
        let new_k = format!("yt_{k}");
        if !merged_blobs.iter().any(|(ek, _)| ek.eq_ignore_ascii_case(&new_k)) {
            merged_blobs.push((new_k.clone(), v.clone()));
        }
        for block in &mut yt_blocks {
            for line in block.iter_mut() {
                *line = line.replace(&format!("blob={k}:"), &format!("blob={new_k}:"));
                *line = line.replace(&format!("blob={k} "), &format!("blob={new_k} "));
                if line.ends_with(&format!("blob={k}")) {
                    let prefix_len = line.len() - k.len();
                    line.truncate(prefix_len);
                    line.push_str(&new_k);
                }
                *line = line.replace(
                    &format!("seqovl_pattern={k}:"),
                    &format!("seqovl_pattern={new_k}:"),
                );
                if line.ends_with(&format!("seqovl_pattern={k}")) {
                    let prefix_len = line.len() - k.len();
                    line.truncate(prefix_len);
                    line.push_str(&new_k);
                }
            }
        }
    }

    // Combine net_src profiles, replacing its Youtube/Googlevideo section in-place with yt_blocks
    let mut final_profiles: Vec<Vec<String>> = Vec::new();
    let mut yt_inserted = false;
    for (name, lines) in &net_parsed.profiles {
        if is_youtube_profile_name(name) {
            if !yt_inserted {
                final_profiles.extend(yt_blocks.iter().cloned());
                yt_inserted = true;
            }
        } else {
            final_profiles.push(lines.clone());
        }
    }
    if !yt_inserted {
        final_profiles.extend(yt_blocks);
    }

    let mut cmd_lines: Vec<String> = Vec::new();
    cmd_lines.push(net_parsed.start_line.clone());
    for (k, v) in &merged_blobs {
        cmd_lines.push(format!("--blob={k}:{v}"));
    }
    for flag in &net_parsed.header_flags {
        cmd_lines.push(flag.clone());
    }
    for tpl in &net_parsed.templates {
        cmd_lines.extend(tpl.iter().cloned());
        cmd_lines.push("--new".to_string());
    }
    if net_parsed.has_yt_ws_profile {
        cmd_lines.push("%YoutubeWSProfile%".to_string());
    }
    for (idx, prof) in final_profiles.iter().enumerate() {
        cmd_lines.extend(prof.iter().cloned());
        if idx + 1 < final_profiles.len() {
            cmd_lines.push("--new".to_string());
        }
    }

    let mut out = String::new();
    out.push_str("@echo off\r\n");
    out.push_str("chcp 65001 > nul\r\n");
    out.push_str(&format!(
        ":: AUTO-MIX: YouTube={} + Net/Games={}\r\n",
        yt_src.name, net_src.name
    ));
    for line in &net_parsed.preamble {
        let lc = line.trim().to_ascii_lowercase();
        if lc.starts_with("@echo off") || lc.starts_with("chcp ") || lc.starts_with(":: auto-mix") {
            continue;
        }
        out.push_str(line);
        out.push_str("\r\n");
    }

    let last_idx = cmd_lines.len().saturating_sub(1);
    for (i, line) in cmd_lines.iter().enumerate() {
        out.push_str(line);
        if i < last_idx {
            out.push_str(" ^\r\n");
        } else {
            out.push_str("\r\n");
        }
    }

    let out_path = core_dir.join(format!("{AUTO_MIX_NAME}.bat"));
    fs::write(&out_path, out.as_bytes())
        .map_err(|e| format!("Не удалось записать Авто-микс: {e}"))?;

    Ok(StrategyInfo {
        name: AUTO_MIX_NAME.to_string(),
        file_path: out_path,
        display_name: "Авто-микс (YouTube + Сеть)".to_string(),
    })
}
