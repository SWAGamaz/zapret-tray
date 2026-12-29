use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::config::AppConfig;
use crate::engine::ZapretEngine;
use crate::strategy::StrategyInfo;

const DISCORD_URLS: &[&str] = &[
    "https://discord.com/",
    "https://gateway.discord.gg/",
    "https://cdn.discordapp.com/",
];

const YOUTUBE_URLS: &[&str] = &["https://www.youtube.com/", "https://i.ytimg.com/"];

const PREFERRED_ORDER: &[&str] = &[
    "general (ALT11)",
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
    pub avg_latency_ms: u64,
}

impl ProbeResult {
    pub fn total_score(&self) -> usize {
        self.discord_passed + self.youtube_passed
    }

    pub fn is_full_pass(&self) -> bool {
        self.discord_passed == self.discord_total && self.youtube_passed >= 1
    }
}

pub fn probe_current(cancel: &AtomicBool) -> ProbeResult {
    let mut discord_ok = 0usize;
    let mut yt_ok = 0usize;
    let mut latencies: Vec<u64> = Vec::new();

    if let Some(ms) = probe_url(DISCORD_URLS[0], cancel) {
        discord_ok += 1;
        latencies.push(ms);

        // Probe remaining endpoints in parallel threads
        let c1 = cancel.load(Ordering::Relaxed);
        if !c1 {
            let h1 = std::thread::spawn(|| probe_url_simple(DISCORD_URLS[1]));
            let h2 = std::thread::spawn(|| probe_url_simple(DISCORD_URLS[2]));
            let h3 = std::thread::spawn(|| probe_url_simple(YOUTUBE_URLS[0]));
            let h4 = std::thread::spawn(|| probe_url_simple(YOUTUBE_URLS[1]));

            if let Ok(Some(ms)) = h1.join() {
                discord_ok += 1;
                latencies.push(ms);
            }
            if let Ok(Some(ms)) = h2.join() {
                discord_ok += 1;
                latencies.push(ms);
            }
            if let Ok(Some(ms)) = h3.join() {
                yt_ok += 1;
                latencies.push(ms);
            }
            if let Ok(Some(ms)) = h4.join() {
                yt_ok += 1;
                latencies.push(ms);
            }
        }
    } else if !cancel.load(Ordering::Relaxed) {
        if let Some(ms) = probe_url(YOUTUBE_URLS[0], cancel) {
            yt_ok += 1;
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
        discord_total: DISCORD_URLS.len(),
        youtube_passed: yt_ok,
        youtube_total: YOUTUBE_URLS.len(),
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
        for _ in 0..17 {
            if cancel.load(Ordering::Relaxed) {
                engine.stop(config.unload_win_divert_on_stop);
                return (None, None);
            }
            std::thread::sleep(Duration::from_millis(100));
        }

        let probe = probe_current(cancel);
        if best_res
            .as_ref()
            .is_none_or(|b| probe.total_score() > b.total_score())
        {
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
    let mut seen = HashSet::new();

    let mut try_add = |name: &str| {
        if let Some(found) = all.iter().find(|s| s.name.eq_ignore_ascii_case(name)) {
            if seen.insert(found.name.to_ascii_lowercase()) {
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
            out.push(s.clone());
        }
    }
    out
}

fn probe_url(url: &str, cancel: &AtomicBool) -> Option<u64> {
    for attempt in 0..2 {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        if let Some(ms) = probe_once(url, if attempt == 0 { 4 } else { 3 }) {
            return Some(ms);
        }
        if attempt == 0 {
            std::thread::sleep(Duration::from_millis(350));
        }
    }
    None
}

fn probe_url_simple(url: &str) -> Option<u64> {
    probe_once(url, 4).or_else(|| {
        std::thread::sleep(Duration::from_millis(300));
        probe_once(url, 3)
    })
}

fn probe_once(url: &str, timeout_secs: u64) -> Option<u64> {
    let sw = Instant::now();
    // Proxy-isolated direct TLS probe (any HTTP status confirms TLS handshake passed DPI)
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(timeout_secs))
        .redirects(0)
        .user_agent("Mozilla/5.0")
        .build();

    match agent.head(url).call() {
        Ok(_) | Err(ureq::Error::Status(_, _)) => Some(sw.elapsed().as_millis() as u64),
        Err(ureq::Error::Transport(_)) => None,
    }
}
