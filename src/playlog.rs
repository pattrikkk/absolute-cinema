// SPDX-License-Identifier: GPL-3.0-only
//! Playback log (`playback.log` in the data folder): what happened when a
//! video stalls or stutters, to find the cause of lag in long sessions.
//! Each stall is written with the buffer, network speed, download limit and
//! frame drops at that moment; a summary line follows every minute.

use std::io::Write;
use std::time::{Duration, Instant};

thread_local! {
    static T: std::cell::RefCell<State> = std::cell::RefCell::new(State::default());
    static TIMER: slint::Timer = slint::Timer::default();
}

#[derive(Default)]
struct State {
    started: Option<Instant>,
    stall_since: Option<Instant>,
    stalls: u32,
    last_drops: i64,
    last_decoder_drops: i64,
}

fn path() -> std::path::PathBuf {
    crate::store::data_dir().join("playback.log")
}

/// Starts a fresh log (the last one is kept as playback.prev.log).
pub fn start() {
    let p = path();
    let _ = std::fs::rename(&p, p.with_extension("prev.log"));
    write(&format!("AbsoluteCinema {}", env!("CARGO_PKG_VERSION")));
    TIMER.with(|t| t.start(slint::TimerMode::Repeated, Duration::from_secs(60), summary));
}

fn write(line: &str) {
    let stamp = chrono_like();
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path()) {
        let _ = writeln!(f, "{stamp} {line}");
    }
}

/// Wall clock HH:MM:SS (local time is not needed, only order and gaps).
fn chrono_like() -> String {
    let s = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    format!("{:02}:{:02}:{:02}", (s / 3600) % 24, (s / 60) % 60, s % 60)
}

fn state_line() -> String {
    let Some(p) = crate::ready_player() else { return String::new() };
    let num = |k: &str| p.get(k).and_then(|v| v.parse::<f64>().ok()).unwrap_or(-1.0);
    format!(
        "pos {:.0}s ahead {:.1}s speed {} limit {} drops {}/{} hwdec {} {}x{} cache-used {}",
        num("time-pos"),
        num("demuxer-cache-duration"),
        p.get_osd("cache-speed").unwrap_or_default(),
        match crate::store::get().download_limit {
            0 => "none".to_string(),
            1 => format!("save({} kB/s)", crate::throttle::current_rate() / 1000),
            _ => format!("{} kB/s", crate::throttle::current_rate() / 1000),
        },
        num("frame-drop-count"),
        num("decoder-frame-drop-count"),
        p.get("hwdec-current").unwrap_or_default(),
        p.get("video-params/w").unwrap_or_default(),
        p.get("video-params/h").unwrap_or_default(),
        p.get_osd("demuxer-cache-state/total-bytes").unwrap_or_default(),
    )
}

pub fn note(line: &str) {
    write(line);
}

pub fn file_started(url: &str) {
    T.with(|t| *t.borrow_mut() = State { started: Some(Instant::now()), ..Default::default() });
    // Only the host: stream paths can carry access tokens.
    let host = url.split("://").nth(1).and_then(|r| r.split('/').next()).unwrap_or("");
    write(&format!("play {host} hdr-display {}", crate::hdr::is_on()));
}

pub fn buffering(on: bool) {
    let line = state_line();
    let msg = T.with(|t| {
        let mut t = t.borrow_mut();
        t.started?;
        if on {
            t.stall_since = Some(Instant::now());
            t.stalls += 1;
            Some(format!("STALL #{} {line}", t.stalls))
        } else {
            let d = t.stall_since.take().map(|s| s.elapsed().as_secs_f64()).unwrap_or(0.0);
            Some(format!("resumed after {d:.1}s {line}"))
        }
    });
    if let Some(m) = msg {
        write(&m);
    }
}

fn summary() {
    let Some(p) = crate::ready_player() else { return };
    if p.get("idle-active").as_deref() == Some("yes") {
        return;
    }
    let drops = p.get("frame-drop-count").and_then(|v| v.parse().ok()).unwrap_or(0i64);
    let dec = p.get("decoder-frame-drop-count").and_then(|v| v.parse().ok()).unwrap_or(0i64);
    let line = state_line();
    let msg = T.with(|t| {
        let mut t = t.borrow_mut();
        let started = t.started?;
        let m = format!(
            "minute {:.0} new-drops {}/{} stalls {} rss {} MB {line}",
            started.elapsed().as_secs_f64() / 60.0,
            drops - t.last_drops,
            dec - t.last_decoder_drops,
            t.stalls,
            crate::perf::memory().0,
        );
        t.last_drops = drops;
        t.last_decoder_drops = dec;
        Some(m)
    });
    if let Some(m) = msg {
        write(&m);
    }
}
