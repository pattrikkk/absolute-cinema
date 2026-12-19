// SPDX-License-Identifier: GPL-3.0-only
//! Skip buttons (intro, recap, credits) and the next-episode card in the
//! player.
//!
//! While a skippable segment plays, a button jumps past it. For a series,
//! once the credits start (or in the last 30 s when their time is unknown)
//! a card offers the next episode with a 10 s countdown; it then looks for
//! a stream for that episode, preferring the same source and quality as the
//! current one, and plays it. With no stream found, the episode's page opens.

use crate::addons::Stream;
use crate::history::Entry;
use crate::skip::{self, Kind, Segment};
use crate::{images, loader, with_ui};
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const COUNTDOWN: Duration = Duration::from_secs(10);
/// Without credit times, the card shows this long before the end.
const TAIL: f64 = 30.0;
/// How long to wait for sources before picking from what has come in.
const SEARCH_LIMIT: Duration = Duration::from_secs(12);

#[derive(Default)]
struct State {
    generation: u64,
    chapters: Vec<Segment>,
    api: Vec<Segment>,
    segments: Vec<Segment>,
    duration: f64,
    next: Option<Entry>,
    /// The user closed the card for this video ("Watch credits").
    dismissed: bool,
    countdown_from: Option<Instant>,
    cancel: Option<Arc<AtomicBool>>,
}

thread_local! {
    static S: RefCell<State> = RefCell::new(State::default());
    static TICK: slint::Timer = slint::Timer::default();
}

pub fn install(ui: &crate::AppWindow) {
    ui.on_skip_pressed(skip);
    ui.on_next_play(play_next);
    ui.on_next_dismiss(|| {
        S.with(|s| {
            let mut s = s.borrow_mut();
            s.dismissed = true;
            s.countdown_from = None;
        });
        TICK.with(|t| t.stop());
        with_ui(|ui| ui.set_next_visible(false));
    });
}

/// A new video starts: forget the old segments, look up the new ones and
/// the episode after it.
pub fn start(playing: Option<Entry>) {
    stop();
    let generation = S.with(|s| {
        let mut s = s.borrow_mut();
        let generation = s.generation + 1;
        *s = State { generation, ..Default::default() };
        generation
    });
    let Some(e) = playing else { return };
    let video_id = e.video_id.clone();
    std::thread::spawn(move || {
        let api = skip::fetch(&video_id);
        if crate::smoke() || std::env::var_os("ACINEMA_SKIP_LOG").is_some() {
            eprintln!("[skip] IntroDB {video_id}: {api:?}");
        }
        let _ = slint::invoke_from_event_loop(move || {
            S.with(|s| {
                let mut s = s.borrow_mut();
                if s.generation == generation {
                    s.api = api;
                    s.segments = skip::merge(&s.chapters, &s.api);
                }
            })
        });
    });
    if e.kind != "series" || e.season.is_none() {
        return;
    }
    if let Some(next) = crate::details::next_after(&e) {
        set_next(generation, next);
        return;
    }
    let addons = crate::store::snapshot().addons;
    std::thread::spawn(move || {
        let next = crate::addons::detail(&addons, &e.kind, &e.meta_id)
            .ok()
            .and_then(|d| crate::details::next_in(&d.episodes, &e.video_id, &e));
        if let Some(next) = next {
            let _ = slint::invoke_from_event_loop(move || set_next(generation, next));
        }
    });
}

fn set_next(generation: u64, next: Entry) {
    let current = S.with(|s| s.borrow().generation == generation);
    if !current {
        return;
    }
    with_ui(|ui| {
        ui.set_next_title(crate::continue_watching::episode_label(&next).into());
        ui.set_next_image(slint::Image::default());
    });
    let mut urls: Vec<String> = vec![next.thumbnail.clone()];
    if let (true, Some(season), Some(episode)) = (next.meta_id.starts_with("tt"), next.season, next.episode) {
        urls.push(format!("https://episodes.metahub.space/{}/{season}/{episode}/w780.jpg", next.meta_id));
    }
    urls.extend(next.background.clone());
    let url = urls.into_iter().filter(|u| !u.is_empty()).collect::<Vec<_>>().join("\n");
    if !url.is_empty() {
        loader().request(images::Job { key: crate::image_key(crate::IMG_NEXT, 0, 0), url, width: 320, height: 180, generation });
    }
    S.with(|s| s.borrow_mut().next = Some(next));
}

pub fn on_image(generation: u64, image: slint::Image) {
    if S.with(|s| s.borrow().generation == generation) {
        with_ui(|ui| ui.set_next_image(image));
    }
}

/// mpv's chapter list (JSON) for the current file.
pub fn set_chapters(json: &str) {
    S.with(|s| {
        let mut s = s.borrow_mut();
        s.chapters = skip::from_chapters(json, s.duration);
        s.segments = skip::merge(&s.chapters, &s.api);
    });
}

pub fn set_duration(d: f64) {
    S.with(|s| s.borrow_mut().duration = d);
}

fn label(kind: Kind) -> String {
    match kind {
        Kind::Intro => crate::i18n::t("Preskočiť úvod"),
        Kind::Recap => crate::i18n::t("Preskočiť zhrnutie"),
        Kind::Outro => crate::i18n::t("Preskočiť titulky"),
    }
}

/// Called with each position update: shows or hides the skip button and
/// the next-episode card.
pub fn on_time(t: f64) {
    if std::env::var_os("ACINEMA_SKIP_LOG").is_some() && (t as i64) % 10 == 0 {
        S.with(|s| {
            let s = s.borrow();
            eprintln!("[skip] t={t:.0} duration={:.0} next={:?} dismissed={}", s.duration, s.next.as_ref().map(|n| &n.video_id), s.dismissed);
        });
    }
    let (seg, show_next) = S.with(|s| {
        let s = s.borrow();
        let seg = skip::active(&s.segments, t);
        // Credit times past the end belong to another cut of the episode.
        let has_outro = s.segments.iter().any(|x| x.kind == Kind::Outro && (s.duration <= 0.0 || x.start < s.duration));
        let in_outro = seg.is_some_and(|x| x.kind == Kind::Outro) || s.segments.iter().any(|x| x.kind == Kind::Outro && t >= x.end - 1.0);
        let tail = !has_outro && s.duration > 120.0 && t >= s.duration - TAIL;
        (seg, s.next.is_some() && !s.dismissed && (in_outro || tail))
    });
    let skip_text = match seg {
        // The card replaces "Skip credits" when there is a next episode.
        Some(x) if !(show_next && x.kind == Kind::Outro) => label(x.kind),
        _ => String::new(),
    };
    with_ui(|ui| {
        if ui.get_skip_label().as_str() != skip_text {
            ui.set_skip_label(skip_text.as_str().into());
        }
    });
    if show_next {
        let first = S.with(|s| {
            let mut s = s.borrow_mut();
            let first = s.countdown_from.is_none();
            if first {
                s.countdown_from = Some(Instant::now());
            }
            first
        });
        if first {
            with_ui(|ui| {
                ui.set_next_progress(0.0);
                ui.set_next_visible(true);
            });
            TICK.with(|timer| timer.start(slint::TimerMode::Repeated, Duration::from_millis(100), tick));
        }
    }
}

fn tick() {
    let Some(from) = S.with(|s| s.borrow().countdown_from) else {
        TICK.with(|t| t.stop());
        return;
    };
    // The countdown waits while the video is paused.
    let paused = crate::with_ui_get(|ui| ui.get_paused()).unwrap_or(false);
    if paused {
        S.with(|s| s.borrow_mut().countdown_from = Some(from + Duration::from_millis(100)));
        return;
    }
    let p = (from.elapsed().as_secs_f64() / COUNTDOWN.as_secs_f64()).min(1.0);
    with_ui(|ui| ui.set_next_progress(p as f32));
    if p >= 1.0 {
        TICK.with(|t| t.stop());
        play_next();
    }
}

/// Jumps past the segment playing now.
fn skip() {
    let seg = S.with(|s| skip::active(&s.borrow().segments, crate::with_ui_get(|ui| ui.get_position() as f64).unwrap_or(0.0)));
    if let Some(seg) = seg {
        crate::seek_to(seg.end);
    }
}

/// The video played to its end: start the next episode if there is one and
/// the card was not dismissed. Returns whether it did.
pub fn on_ended() -> bool {
    let go = S.with(|s| {
        let s = s.borrow();
        s.next.is_some() && !s.dismissed
    });
    if go {
        play_next();
    }
    go
}

/// Leaving the player: stop any countdown or stream search.
pub fn stop() {
    TICK.with(|t| t.stop());
    S.with(|s| {
        let mut s = s.borrow_mut();
        s.countdown_from = None;
        if let Some(c) = s.cancel.take() {
            c.store(true, Ordering::Relaxed);
        }
    });
    with_ui(|ui| {
        ui.set_next_visible(false);
        ui.set_skip_label("".into());
    });
}

/// How well a stream matches the one that played: same source first, then
/// the same quality.
fn score(s: &Stream, current: Option<&Stream>) -> i32 {
    let Some(c) = current else { return 0 };
    let q = |x: &Stream| crate::stream_info::parse(&x.title, &x.detail).bucket;
    let mut score = 0;
    if !c.source.is_empty() && s.source == c.source {
        score += 2;
    }
    if q(s) == q(c) {
        score += 1;
    }
    score
}

/// Picks the best of the streams found (first found wins a tie).
pub fn pick(found: &[Stream], current: Option<&Stream>) -> Option<Stream> {
    let mut best: Option<(&Stream, i32)> = None;
    for s in found {
        let sc = score(s, current);
        if best.is_none_or(|(_, b)| sc > b) {
            best = Some((s, sc));
        }
    }
    best.map(|(s, _)| s.clone())
}

fn play_next() {
    TICK.with(|t| t.stop());
    let Some(next) = S.with(|s| {
        let mut s = s.borrow_mut();
        s.countdown_from = None;
        s.next.take()
    }) else {
        return;
    };
    let current = crate::playing_stream();
    with_ui(|ui| {
        ui.set_next_visible(false);
        ui.set_skip_label("".into());
        ui.set_player_title(crate::continue_watching::player_title(&next).into());
        ui.set_loading(true);
    });
    crate::finish_for_next();
    let cancel = Arc::new(AtomicBool::new(false));
    S.with(|s| s.borrow_mut().cancel = Some(cancel.clone()));
    let target = crate::sources::Target {
        kind: "series".into(),
        video_id: next.video_id.clone(),
        tmdb_id: crate::details::tmdb_for(&next.meta_id),
        season: next.season,
        episode: next.episode,
    };
    let settings = crate::store::snapshot();
    let found: Arc<Mutex<(Vec<Stream>, usize)>> = Arc::new(Mutex::new((Vec::new(), 0)));
    let f2 = found.clone();
    let (total, _) = crate::sources::search(&settings, target, cancel.clone(), move |ev| {
        let mut f = f2.lock().unwrap();
        f.1 += 1;
        if let crate::sources::Event::Found { streams, .. } = ev {
            f.0.extend(streams);
        }
    });
    std::thread::spawn(move || {
        let started = Instant::now();
        // Until every source answered, a perfect match came, or time is up.
        loop {
            std::thread::sleep(Duration::from_millis(150));
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let f = found.lock().unwrap();
            let perfect = current.is_some() && f.0.iter().any(|s| score(s, current.as_ref()) == 3);
            if f.1 >= total || perfect || started.elapsed() > SEARCH_LIMIT {
                break;
            }
        }
        let streams = found.lock().unwrap().0.clone();
        let choice = pick(&streams, current.as_ref());
        if crate::smoke() || std::env::var_os("ACINEMA_SKIP_LOG").is_some() {
            eprintln!("[next] {} streams for {}, picked {:?}", streams.len(), next.video_id, choice.as_ref().map(|s| (&s.source, &s.title)));
        }
        let _ = slint::invoke_from_event_loop(move || {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            match choice {
                Some(stream) => {
                    let title = crate::continue_watching::player_title(&next);
                    crate::set_playing(Some(next));
                    crate::play(stream, title);
                }
                None => {
                    // Nothing playable found: let the user pick on the page.
                    crate::leave_player();
                    crate::details::open_at(crate::continue_watching::meta_of(&next), Some(next.video_id.clone()));
                }
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(source: &str, title: &str) -> Stream {
        Stream { source: source.into(), title: title.into(), url: "https://x".into(), ..Default::default() }
    }

    #[test]
    fn picks_same_source_and_quality() {
        let current = s("Torrentio", "Show S01E01 1080p WEB-DL");
        let found = vec![s("Other", "Show S01E02 2160p"), s("Torrentio", "Show S01E02 2160p"), s("Torrentio", "Show S01E02 1080p")];
        assert_eq!(pick(&found, Some(&current)).unwrap().title, "Show S01E02 1080p");
        // Without a current stream the first one wins.
        assert_eq!(pick(&found, None).unwrap().source, "Other");
        assert!(pick(&[], Some(&current)).is_none());
    }
}
