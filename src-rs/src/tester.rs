use std::collections::HashSet;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::config::{AppConfig, StrategyScore};
use crate::engine::ZapretEngine;
use crate::games::GameBackend;
use crate::strategy::{self, StrategyInfo, AUTO_MIX_NAME};

// Endpoints with min_bytes > 0 use GET and must transfer >= 24 KB to catch the 16 KB DPI stall.
const DISCORD_PROBES: &[(&str, usize)] = &[
    ("https://discord.com/", 24 * 1024),
    ("https://gateway.discord.gg/", 0),
    ("https://cdn.discordapp.com/", 0),
];

const YOUTUBE_PROBES: &[(&str, usize)] = &[
    ("https://www.youtube.com/", 24 * 1024),
    ("https://i.ytimg.com/", 0),
];

const GAME_CF_PROBES: &[(&str, usize)] = &[
    ("https://api.epicgames.dev/sdk/v1/default", 0),
    ("https://live.wardogs.bulkhead.pragmaengine.com/", 0),
    ("https://speed.cloudflare.com/__down?bytes=32768", 24 * 1024),
];

const WARDOGS_PROBES: &[(&str, usize)] = &[
    ("https://api.epicgames.dev/sdk/v1/default", 0),
    ("https://live.wardogs.bulkhead.pragmaengine.com/", 0),
    ("https://vivox.services.api.unity.com/", 0),
    ("https://speed.cloudflare.com/__down?bytes=32768", 24 * 1024),
];

const PHOTON_CF_PROBES: &[(&str, usize)] = &[
    ("https://ns.photonengine.io/", 0),
    ("https://dashboard.photonengine.com/", 0),
    ("https://speed.cloudflare.com/__down?bytes=32768", 24 * 1024),
];

const EMBARK_PROBES: &[(&str, usize)] = &[
    ("https://id.embark.games/", 0),
    ("https://vivox.services.api.unity.com/", 0),
    ("https://speed.cloudflare.com/__down?bytes=32768", 24 * 1024),
];

const ROBLOX_PROBES: &[(&str, usize)] = &[
    ("https://apis.roblox.com/", 0),
    ("https://www.roblox.com/", 0),
    ("https://speed.cloudflare.com/__down?bytes=32768", 24 * 1024),
];

fn game_probes_for(backend: GameBackend) -> &'static [(&'static str, usize)] {
    match backend {
        GameBackend::EosCloudflare => GAME_CF_PROBES,
        GameBackend::Wardogs => WARDOGS_PROBES,
        GameBackend::Photon => PHOTON_CF_PROBES,
        GameBackend::Embark => EMBARK_PROBES,
        GameBackend::Roblox => ROBLOX_PROBES,
    }
}

const PREFERRED_ORDER: &[&str] = &[
    "general (ALT11)",
    "general (ALT4)",
    "general (FAKE TLS AUTO ALT4)",
    "general (FAKE TLS AUTO ALT2)",
    "general (ALT14)",
    "general (ALT13)",
    "general (ALT)",
    "general (ALT2)",
    "general (FAKE TLS AUTO)",
    "general",
];

#[derive(Debug, Clone)]
pub struct ProbeResult {
    pub discord_passed: usize,
    pub discord_total: usize,
    pub youtube_passed: usize,
    pub youtube_total: usize,
    pub game_passed: usize,
    pub game_total: usize,
    pub avg_latency_ms: u64,
}

impl ProbeResult {
    pub fn total_score(&self) -> usize {
        self.discord_passed + self.youtube_passed + self.game_passed
    }

    pub fn total_checks(&self) -> usize {
        self.discord_total + self.youtube_total + self.game_total
    }

    /// Requires ALL service pillars to pass: Discord (incl. 24KB), YouTube (incl. 24KB),
    /// and EOS/WARDOGS/Cloudflare (incl. 32KB Cloudflare payload).
    pub fn is_full_pass(&self) -> bool {
        self.discord_passed == self.discord_total
            && self.youtube_passed == self.youtube_total
            && self.game_passed == self.game_total
    }

    pub fn to_score(&self) -> StrategyScore {
        StrategyScore {
            passed: self.total_score() as u8,
            total: self.total_checks() as u8,
            discord_ok: self.discord_passed as u8,
            youtube_ok: self.youtube_passed as u8,
            game_cf_ok: self.game_passed as u8,
            latency_ms: self.avg_latency_ms,
        }
    }

    fn is_better_than(&self, other: &Self) -> bool {
        self.to_score().rank_key() > other.to_score().rank_key()
    }
}

pub struct AutoPickSummary {
    pub winner: Option<StrategyInfo>,
    pub probe: Option<ProbeResult>,
    pub full_pass_count: usize,
    pub used_auto_mix: bool,
    pub cancelled: bool,
}

pub fn probe_current(cancel: &AtomicBool, backend: GameBackend) -> ProbeResult {
    probe_all_services(cancel, backend, 4, true)
}

fn probe_all_services(
    cancel: &AtomicBool,
    backend: GameBackend,
    timeout_secs: u64,
    allow_retry: bool,
) -> ProbeResult {
    let game_specs = game_probes_for(backend);
    if cancel.load(Ordering::Relaxed) {
        return ProbeResult {
            discord_passed: 0,
            discord_total: DISCORD_PROBES.len(),
            youtube_passed: 0,
            youtube_total: YOUTUBE_PROBES.len(),
            game_passed: 0,
            game_total: game_specs.len(),
            avg_latency_ms: 0,
        };
    }

    // Run all 8 checks concurrently across Discord, YouTube, and active Game Backend / Cloudflare
    let spawn_group = |specs: &'static [(&'static str, usize)]| {
        specs
            .iter()
            .map(|&(url, min_bytes)| {
                std::thread::spawn(move || {
                    if let Some(ms) = probe_once(url, min_bytes, timeout_secs) {
                        return Some(ms);
                    }
                    if allow_retry {
                        std::thread::sleep(Duration::from_millis(250));
                        return probe_once(url, min_bytes, timeout_secs.saturating_sub(1).max(2));
                    }
                    None
                })
            })
            .collect::<Vec<_>>()
    };

    let dc_handles = spawn_group(DISCORD_PROBES);
    let yt_handles = spawn_group(YOUTUBE_PROBES);
    let gm_handles = spawn_group(game_specs);

    let mut discord_ok = 0usize;
    let mut yt_ok = 0usize;
    let mut game_ok = 0usize;
    let mut latencies: Vec<u64> = Vec::new();

    for h in dc_handles {
        if let Ok(Some(ms)) = h.join() {
            discord_ok += 1;
            latencies.push(ms);
        }
    }
    for h in yt_handles {
        if let Ok(Some(ms)) = h.join() {
            yt_ok += 1;
            latencies.push(ms);
        }
    }
    for h in gm_handles {
        if let Ok(Some(ms)) = h.join() {
            game_ok += 1;
            latencies.push(ms);
        }
    }

    let avg = if latencies.is_empty() {
        0
    } else {
        latencies.iter().sum::<u64>() / latencies.len() as u64
    };

    ProbeResult {
        discord_passed: discord_ok,
        discord_total: DISCORD_PROBES.len(),
        youtube_passed: yt_ok,
        youtube_total: YOUTUBE_PROBES.len(),
        game_passed: game_ok,
        game_total: game_specs.len(),
        avg_latency_ms: avg,
    }
}

/// Full-scan auto-picker:
/// 1. Tests ALL recommended strategies across Discord, YouTube, and active Game Backend (EOS/WARDOGS or Photon) + Cloudflare (24KB).
/// 2. Records live per-strategy scores so ALL working strategies are ranked & marked in the dropdown.
/// 3. If no single strategy passes 8/8, dynamically synthesizes & tests a hybrid `Авто-микс`
///    combining the best YouTube profile with the best Discord/Game/Cloudflare profile.
#[allow(clippy::too_many_arguments)]
pub fn auto_pick(
    engine: &ZapretEngine,
    core_dir: &std::path::Path,
    all_strategies: &[StrategyInfo],
    config: &AppConfig,
    backend: GameBackend,
    cancel: &Arc<AtomicBool>,
    mut on_progress: impl FnMut(&str, usize, usize),
    mut on_score: impl FnMut(&str, StrategyScore),
) -> AutoPickSummary {
    let ordered = order_strategies_for_full_scan(all_strategies, &config.selected_strategy);
    let total = ordered.len();

    let mut best_strat: Option<StrategyInfo> = None;
    let mut best_res: Option<ProbeResult> = None;
    let mut best_yt: Option<(StrategyInfo, ProbeResult)> = None;
    let mut best_net: Option<(StrategyInfo, ProbeResult)> = None;
    let mut full_pass_count = 0usize;
    let mut cancelled = false;

    for (idx, candidate) in ordered.into_iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            cancelled = true;
            break;
        }

        on_progress(&candidate.name, idx + 1, total);

        if engine.start(&candidate, config, true).is_err() {
            continue;
        }

        // Let WinDivert filter attach cleanly before probing
        for _ in 0..12 {
            if cancel.load(Ordering::Relaxed) {
                cancelled = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if cancelled {
            break;
        }

        let probe = probe_all_services(cancel, backend, 3, false);
        if cancel.load(Ordering::Relaxed) {
            cancelled = true;
            break;
        }

        let score = probe.to_score();
        on_score(&candidate.name, score);

        if probe.is_full_pass() {
            full_pass_count += 1;
        }

        let tag = if probe.is_full_pass() {
            "OK"
        } else if probe.total_score() >= 5 {
            "частично"
        } else {
            "слабо"
        };
        engine.append_log(&format!(
            "[подбор {}/{}] {}: DC {}/{} · YT {}/{} · {} {}/{} ({} ms) — {}",
            idx + 1,
            total,
            candidate.name,
            probe.discord_passed,
            probe.discord_total,
            probe.youtube_passed,
            probe.youtube_total,
            backend.short_label(),
            probe.game_passed,
            probe.game_total,
            probe.avg_latency_ms,
            tag
        ));

        if best_res.as_ref().is_none_or(|b| probe.is_better_than(b)) {
            best_strat = Some(candidate.clone());
            best_res = Some(probe.clone());
        }

        // Track best YouTube specialist and best Discord/CF/EOS/Game specialist for hybrid Auto-Mix
        let yt_key = (
            probe.youtube_passed,
            probe.total_score(),
            std::cmp::Reverse(if probe.avg_latency_ms == 0 { u64::MAX } else { probe.avg_latency_ms }),
        );
        if best_yt.as_ref().is_none_or(|(_, b)| {
            yt_key
                > (
                    b.youtube_passed,
                    b.total_score(),
                    std::cmp::Reverse(if b.avg_latency_ms == 0 { u64::MAX } else { b.avg_latency_ms }),
                )
        }) {
            best_yt = Some((candidate.clone(), probe.clone()));
        }

        let net_key = (
            probe.discord_passed + probe.game_passed,
            probe.game_passed,
            std::cmp::Reverse(if probe.avg_latency_ms == 0 { u64::MAX } else { probe.avg_latency_ms }),
        );
        if best_net.as_ref().is_none_or(|(_, b)| {
            net_key
                > (
                    b.discord_passed + b.game_passed,
                    b.game_passed,
                    std::cmp::Reverse(if b.avg_latency_ms == 0 { u64::MAX } else { b.avg_latency_ms }),
                )
        }) {
            best_net = Some((candidate.clone(), probe.clone()));
        }
    }

    // Dynamic hybrid synthesis: if no single strategy achieved 8/8, combine best YouTube + best Net/Games!
    let mut used_auto_mix = false;
    let best_is_full = best_res.as_ref().is_some_and(ProbeResult::is_full_pass);

    if !cancelled && !best_is_full {
        if let (Some((yt_s, yt_r)), Some((net_s, net_r))) = (best_yt, best_net) {
            let best_single_score = best_res.as_ref().map_or(0, ProbeResult::total_score);
            let combined_potential = yt_r.youtube_passed + net_r.discord_passed + net_r.game_passed;

            if !yt_s.name.eq_ignore_ascii_case(&net_s.name)
                && yt_r.youtube_passed > 0
                && (net_r.discord_passed + net_r.game_passed) > 0
                && combined_potential > best_single_score
            {
                on_progress("Авто-микс (сборка…)", total, total);
                engine.append_log(&format!(
                    "[авто-микс] Сборка гибрида: YouTube из {} + Сеть/Игры из {}…",
                    yt_s.name, net_s.name
                ));

                if let Ok(mix_info) = strategy::synthesize_auto_mix(core_dir, &yt_s, &net_s) {
                    if engine.start(&mix_info, config, true).is_ok() {
                        std::thread::sleep(Duration::from_millis(1200));
                        let mix_probe = probe_all_services(cancel, backend, 4, true);
                        engine.append_log(&format!(
                            "[авто-микс] Результат: DC {}/{} · YT {}/{} · {} {}/{} ({} ms)",
                            mix_probe.discord_passed,
                            mix_probe.discord_total,
                            mix_probe.youtube_passed,
                            mix_probe.youtube_total,
                            backend.short_label(),
                            mix_probe.game_passed,
                            mix_probe.game_total,
                            mix_probe.avg_latency_ms
                        ));
                        if best_res.as_ref().is_none_or(|b| mix_probe.is_better_than(b)) {
                            on_score(&mix_info.name, mix_probe.to_score());
                            if mix_probe.is_full_pass() {
                                full_pass_count += 1;
                            }
                            if !engine.promote_test_to_running() {
                                let _ = engine.start(&mix_info, config, false);
                            }
                            best_strat = Some(mix_info);
                            best_res = Some(mix_probe);
                            used_auto_mix = true;
                        } else {
                            strategy::remove_auto_mix(core_dir);
                        }
                    } else {
                        strategy::remove_auto_mix(core_dir);
                    }
                }
            }
        }
    } else if !cancelled && best_is_full {
        // A clean native strategy hit 8/8 — remove any stale Auto-Mix file
        strategy::remove_auto_mix(core_dir);
    }

    if used_auto_mix {
        return AutoPickSummary {
            winner: best_strat,
            probe: best_res,
            full_pass_count,
            used_auto_mix: true,
            cancelled: false,
        };
    }

    if let (Some(best), Some(res)) = (best_strat, best_res) {
        if res.total_score() > 0 {
            let _ = engine.start(&best, config, false);
            return AutoPickSummary {
                winner: Some(best),
                probe: Some(res),
                full_pass_count,
                used_auto_mix: false,
                cancelled,
            };
        }
        engine.stop(config.unload_win_divert_on_stop);
        return AutoPickSummary {
            winner: None,
            probe: Some(res),
            full_pass_count,
            used_auto_mix: false,
            cancelled,
        };
    }

    engine.stop(config.unload_win_divert_on_stop);
    AutoPickSummary {
        winner: None,
        probe: None,
        full_pass_count,
        used_auto_mix: false,
        cancelled,
    }
}

fn order_strategies_for_full_scan(all: &[StrategyInfo], selected: &str) -> Vec<StrategyInfo> {
    let mut out = Vec::with_capacity(all.len());
    let mut seen = HashSet::new();

    let is_skip = |s: &StrategyInfo| -> bool {
        s.name.eq_ignore_ascii_case(AUTO_MIX_NAME)
            || strategy::is_not_recommended_strategy(&s.file_path)
    };

    let mut try_add = |name: &str| {
        if let Some(found) = all.iter().find(|s| s.name.eq_ignore_ascii_case(name)) {
            if !is_skip(found) && seen.insert(found.name.to_ascii_lowercase()) {
                out.push(found.clone());
            }
        }
    };

    for pref in PREFERRED_ORDER {
        try_add(pref);
    }
    if !selected.trim().is_empty() {
        try_add(selected);
    }
    for s in all {
        if !is_skip(s) && seen.insert(s.name.to_ascii_lowercase()) {
            out.push(s.clone());
        }
    }

    // Fallback if somehow every strategy was marked not recommended
    if out.is_empty() {
        for s in all {
            if !s.name.eq_ignore_ascii_case(AUTO_MIX_NAME) {
                out.push(s.clone());
            }
        }
    }
    out
}

fn probe_once(url: &str, min_bytes: usize, timeout_secs: u64) -> Option<u64> {
    let sw = Instant::now();
    let deadline = sw + Duration::from_secs(timeout_secs);
    // Proxy-isolated direct TLS/HTTP probe (detects both handshake drops and 16KB DPI stalls)
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(timeout_secs.min(3)))
        .timeout_read(Duration::from_secs(timeout_secs))
        .timeout(Duration::from_secs(timeout_secs))
        .redirects(0)
        .user_agent("Mozilla/5.0")
        .build();

    if min_bytes == 0 {
        return match agent.head(url).call() {
            Ok(_) | Err(ureq::Error::Status(_, _)) => Some(sw.elapsed().as_millis() as u64),
            Err(ureq::Error::Transport(_)) => None,
        };
    }

    let resp = match agent.get(url).call() {
        Ok(r) => r,
        Err(ureq::Error::Status(_, r)) => r,
        Err(ureq::Error::Transport(_)) => return None,
    };

    let mut reader = resp.into_reader();
    let mut buf = [0u8; 4096];
    let mut total = 0usize;
    while total < min_bytes {
        if Instant::now() >= deadline {
            return None;
        }
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(_) => return None,
        }
    }

    if total >= min_bytes {
        Some(sw.elapsed().as_millis() as u64)
    } else {
        None
    }
}
