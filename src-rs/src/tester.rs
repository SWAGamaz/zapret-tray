use std::collections::HashSet;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::config::AppConfig;
use crate::engine::ZapretEngine;
use crate::strategy::StrategyInfo;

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
    ("https://api.epicgames.dev/", 0),
    ("https://live.wardogs.bulkhead.pragmaengine.com/", 0),
    ("https://speed.cloudflare.com/__down?bytes=32768", 24 * 1024),
];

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

    fn is_better_than(&self, other: &Self) -> bool {
        let a = (
            self.total_score(),
            self.game_passed,
            self.discord_passed,
            self.youtube_passed,
            std::cmp::Reverse(if self.avg_latency_ms == 0 { u64::MAX } else { self.avg_latency_ms }),
        );
        let b = (
            other.total_score(),
            other.game_passed,
            other.discord_passed,
            other.youtube_passed,
            std::cmp::Reverse(if other.avg_latency_ms == 0 { u64::MAX } else { other.avg_latency_ms }),
        );
        a > b
    }
}

pub fn probe_current(cancel: &AtomicBool) -> ProbeResult {
    probe_all_services(cancel, 4, true)
}

fn probe_all_services(cancel: &AtomicBool, timeout_secs: u64, allow_retry: bool) -> ProbeResult {
    if cancel.load(Ordering::Relaxed) {
        return ProbeResult {
            discord_passed: 0,
            discord_total: DISCORD_PROBES.len(),
            youtube_passed: 0,
            youtube_total: YOUTUBE_PROBES.len(),
            game_passed: 0,
            game_total: GAME_CF_PROBES.len(),
            avg_latency_ms: 0,
        };
    }

    // Run all 8 checks concurrently across Discord, YouTube, and EOS/WARDOGS/Cloudflare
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
    let gm_handles = spawn_group(GAME_CF_PROBES);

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
        game_total: GAME_CF_PROBES.len(),
        avg_latency_ms: avg,
    }
}

pub fn auto_pick(
    engine: &ZapretEngine,
    all_strategies: &[StrategyInfo],
    config: &AppConfig,
    cancel: &Arc<AtomicBool>,
    mut on_progress: impl FnMut(&str, usize, usize),
) -> (Option<StrategyInfo>, Option<ProbeResult>) {
    let ordered = order_strategies(all_strategies, &config.selected_strategy);
    let total = ordered.len();

    let mut best_strat: Option<StrategyInfo> = None;
    let mut best_res: Option<ProbeResult> = None;

    for (idx, candidate) in ordered.into_iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            engine.stop(config.unload_win_divert_on_stop);
            return (None, None);
        }

        on_progress(&candidate.name, idx + 1, total);

        if engine.start(&candidate, config, true).is_err() {
            continue;
        }

        // Let WinDivert filter attach cleanly before probing
        for _ in 0..16 {
            if cancel.load(Ordering::Relaxed) {
                engine.stop(config.unload_win_divert_on_stop);
                return (None, None);
            }
            std::thread::sleep(Duration::from_millis(100));
        }

        let probe = probe_all_services(cancel, 4, false);
        let verdict = if probe.is_full_pass() {
            "подходит!"
        } else {
            "не все сервисы"
        };
        engine.append_log(&format!(
            "[подбор] {}: DC {}/{} · YT {}/{} · EOS/CF {}/{} ({} ms) — {}",
            candidate.name,
            probe.discord_passed,
            probe.discord_total,
            probe.youtube_passed,
            probe.youtube_total,
            probe.game_passed,
            probe.game_total,
            probe.avg_latency_ms,
            verdict
        ));

        if best_res.as_ref().is_none_or(|b| probe.is_better_than(b)) {
            best_strat = Some(candidate.clone());
            best_res = Some(probe.clone());
        }

        if probe.is_full_pass() {
            if !engine.promote_test_to_running() {
                let _ = engine.start(&candidate, config, false);
            }
            return (Some(candidate), Some(probe));
        }
    }

    if let (Some(best), Some(res)) = (best_strat, best_res) {
        if res.total_score() > 0 {
            let _ = engine.start(&best, config, false);
            return (Some(best), Some(res));
        }
        engine.stop(config.unload_win_divert_on_stop);
        return (None, Some(res));
    }

    engine.stop(config.unload_win_divert_on_stop);
    (None, None)
}

fn order_strategies(all: &[StrategyInfo], selected: &str) -> Vec<StrategyInfo> {
    let mut out = Vec::with_capacity(all.len());
    let mut deferred = Vec::new();
    let mut seen = HashSet::new();

    let is_not_recommended = |s: &StrategyInfo| -> bool {
        std::fs::read_to_string(&s.file_path)
            .map(|c| {
                c.lines()
                    .take(8)
                    .any(|l| l.to_ascii_uppercase().contains("NOT RECOMMENDED"))
            })
            .unwrap_or(false)
    };

    let mut try_add = |name: &str| {
        if let Some(found) = all.iter().find(|s| s.name.eq_ignore_ascii_case(name)) {
            if !is_not_recommended(found) && seen.insert(found.name.to_ascii_lowercase()) {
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
        if seen.insert(s.name.to_ascii_lowercase()) {
            if is_not_recommended(s) {
                deferred.push(s.clone());
            } else {
                out.push(s.clone());
            }
        }
    }
    out.extend(deferred);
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
