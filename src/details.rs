// SPDX-License-Identifier: GPL-3.0-only
//! Title page: metadata, seasons and episodes, and the list of streams that
//! addons and plugins return, filled in as each source answers.

use crate::addons::{self, Detail, Episode, Meta, Stream};
use crate::sources::{self, Event, Target};
use crate::{EpisodeItem, LangChip, SeasonItem, StreamItem, images, loader, store, with_ui};
use slint::{ModelRc, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Default)]
struct DetailState {
    generation: u64,
    search_generation: u64,
    meta: Meta,
    detail: Option<Detail>,
    season: u32,
    season_episodes: Vec<Episode>,
    selected: Option<usize>,
    streams: Vec<Stream>,
    /// Quality bucket of each stream (see stream_info::QUALITIES).
    buckets: Vec<usize>,
    /// Shown quality filter: 0 = all, else a bucket.
    filter: usize,
    /// Audio languages of each stream (see stream_info::Info::langs; none
    /// named counts as English, like the quality menu does).
    langs: Vec<Vec<&'static str>>,

    /// Subtitle languages each stream names (often none: most descriptions
    /// leave subtitles out).
    subs: Vec<Vec<&'static str>>,
    /// Shown subtitle language ("" = all); remembered in the settings.
    sub: String,
    /// Show streams in other languages too, although some are in the
    /// preferred ones (this title only).
    others: bool,
    streams_model: Rc<VecModel<StreamItem>>,
    episodes_model: Rc<VecModel<EpisodeItem>>,
    cancel: Option<Arc<AtomicBool>>,
    total: usize,
    answered: usize,
    unsupported: usize,
    failed: Vec<String>,
    note: Option<String>,
    seasons: Vec<u32>,
    /// What the current source search is for, so it can be re-run after the
    /// user adds sources in Settings.
    last_target: Option<Target>,
    /// Episode to select once the episode list arrives (Continue watching).
    pending_video: Option<String>,
}

thread_local! {
    static DETAIL: RefCell<DetailState> = RefCell::new(DetailState::default());
}

pub fn install(ui: &crate::AppWindow) {
    DETAIL.with(|d| {
        let d = d.borrow();
        ui.set_streams(ModelRc::from(d.streams_model.clone()));
        ui.set_episodes(ModelRc::from(d.episodes_model.clone()));
    });
    ui.on_select_season(|n| select_season(n.max(0) as u32));
    ui.on_filter_streams(|f| {
        DETAIL.with(|d| {
            let mut d = d.borrow_mut();
            d.filter = f.clamp(0, 4) as usize;
            refilter(&d);
        });
        update_counts();
    });
    ui.on_filter_sub(|code| {
        let code = code.to_string();
        store::update(|s| s.stream_sub = code.clone());
        DETAIL.with(|d| {
            let mut d = d.borrow_mut();
            d.sub = code;
            refilter(&d);
        });
        update_status();
    });
    ui.on_streams_toggle_others(|| {
        DETAIL.with(|d| {
            let mut d = d.borrow_mut();
            d.others = !d.others;
            refilter(&d);
        });
        update_status();
    });
    ui.on_streams_clear_filters(|| {
        store::update(|s| s.stream_sub.clear());
        DETAIL.with(|d| {
            let mut d = d.borrow_mut();
            d.sub.clear();
            refilter(&d);
        });
        update_status();
    });
    ui.on_select_episode(|i| select_episode(i.max(0) as usize));
    ui.on_play_stream(|i| {
        let picked = DETAIL.with(|d| {
            let d = d.borrow();
            let stream = d.streams.get(i as usize)?.clone();
            Some((stream, player_title(&d)))
        });
        if let Some((stream, title)) = picked {
            crate::set_playing(DETAIL.with(|d| playing_entry(&d.borrow())));
            crate::play(stream, title);
        }
    });
}

/// The streams the details page found for `video_id`, once its search is done.
pub fn streams_for(video_id: &str) -> Option<Vec<Stream>> {
    DETAIL.with(|d| {
        let d = d.borrow();
        let same = d.last_target.as_ref().is_some_and(|t| t.video_id == video_id);
        (same && d.answered >= d.total && !d.streams.is_empty()).then(|| d.streams.clone())
    })
}

/// History entry for what is about to play: the movie or selected episode.
fn playing_entry(d: &DetailState) -> Option<crate::history::Entry> {
    let m = &d.meta;
    if m.id.is_empty() {
        return None;
    }
    let mut e = crate::history::Entry {
        meta_id: m.id.clone(),
        kind: if m.kind.is_empty() { "movie".into() } else { m.kind.clone() },
        name: m.name.clone(),
        poster: m.poster.clone(),
        background: m.background.clone(),
        video_id: m.id.clone(),
        ..Default::default()
    };
    if let Some(ep) = d.selected.and_then(|i| d.season_episodes.get(i)) {
        e.kind = "series".into();
        e.video_id = ep.id.clone();
        e.season = Some(ep.season);
        e.episode = Some(ep.episode);
        e.episode_title = ep.title.clone();
        e.thumbnail = ep.thumbnail.clone();
    } else if d.detail.as_ref().is_some_and(|x| !x.episodes.is_empty()) {
        // A series with no episode picked: nothing to resume.
        return None;
    }
    Some(e)
}

/// Episodes in watching order: seasons 1.. first, specials (0) last.
fn ordered(episodes: &[Episode]) -> Vec<&Episode> {
    let mut v: Vec<&Episode> = episodes.iter().collect();
    v.sort_by_key(|e| (if e.season == 0 { u32::MAX } else { e.season }, e.episode));
    v
}

/// The episode after `video_id`, as a history entry based on `base`.
pub fn next_in(episodes: &[Episode], video_id: &str, base: &crate::history::Entry) -> Option<crate::history::Entry> {
    let list = ordered(episodes);
    let i = list.iter().position(|e| e.id == video_id)?;
    let n = list.get(i + 1)?;
    if n.season == 0 {
        return None;
    }
    Some(crate::history::Entry {
        video_id: n.id.clone(),
        season: Some(n.season),
        episode: Some(n.episode),
        episode_title: n.title.clone(),
        thumbnail: n.thumbnail.clone(),
        position: 0.0,
        duration: 0.0,
        ..base.clone()
    })
}

/// The TMDB id of the title, when it is the one open in the details page.
pub fn tmdb_for(meta_id: &str) -> Option<String> {
    DETAIL.with(|d| {
        let d = d.borrow();
        if d.meta.id != meta_id {
            return None;
        }
        d.detail.as_ref().and_then(|x| x.tmdb_id.clone())
    })
}

/// The episode after the one that just played, if this title is open.
pub fn next_after(entry: &crate::history::Entry) -> Option<crate::history::Entry> {
    DETAIL.with(|d| {
        let d = d.borrow();
        if d.meta.id != entry.meta_id {
            return None;
        }
        next_in(&d.detail.as_ref()?.episodes, &entry.video_id, entry)
    })
}

/// Updates the episodes' progress bars and watched marks in place.
pub fn refresh_progress() {
    DETAIL.with(|d| {
        let d = d.borrow();
        for (i, ep) in d.season_episodes.iter().enumerate() {
            if let Some(mut item) = slint::Model::row_data(&*d.episodes_model, i) {
                let (progress, watched) = crate::history::progress(&ep.id);
                if item.progress != progress || item.watched != watched {
                    item.progress = progress;
                    item.watched = watched;
                    slint::Model::set_row_data(&*d.episodes_model, i, item);
                }
            }
        }
    });
}

fn player_title(d: &DetailState) -> String {
    match d.selected.and_then(|i| d.season_episodes.get(i)) {
        Some(ep) if ep.title.is_empty() => format!("{} — S{}E{}", d.meta.name, ep.season, ep.episode),
        Some(ep) => format!("{} — S{}E{} {}", d.meta.name, ep.season, ep.episode, ep.title),
        None => d.meta.name.clone(),
    }
}

pub fn title() -> String {
    DETAIL.with(|d| player_title(&d.borrow()))
}

fn meta_line(m: &Meta) -> String {
    let mut parts = vec![];
    if !m.year.is_empty() {
        parts.push(m.year.clone());
    }
    if !m.runtime.is_empty() {
        parts.push(m.runtime.clone());
    }
    if !m.rating.is_empty() {
        parts.push(format!("IMDb {}", m.rating));
    }
    if !m.genres.is_empty() {
        parts.push(m.genres.join(", "));
    }
    parts.join("   ·   ")
}

pub fn open(meta: Meta, poster: Option<slint::Image>) {
    open_with(meta, poster, None);
}

/// Opens a title; for a series with `video`, that episode gets selected.
pub fn open_at(meta: Meta, video: Option<String>) {
    open_with(meta, None, video);
}

fn open_with(meta: Meta, poster: Option<slint::Image>, video: Option<String>) {
    cancel_search();
    let generation = DETAIL.with(|d| {
        let mut d = d.borrow_mut();
        d.generation += 1;
        d.meta = meta.clone();
        d.detail = None;
        d.season = 0;
        d.season_episodes.clear();
        d.selected = None;
        d.streams.clear();
        d.buckets.clear();
        d.langs.clear();
        d.subs.clear();
        d.sub = store::get().stream_sub.clone();
        d.others = false;
        d.filter = 0;
        d.streams_model.set_vec(vec![]);
        d.episodes_model.set_vec(vec![]);
        d.seasons.clear();
        d.last_target = None;
        d.pending_video = video;
        d.generation
    });
    let is_series = meta.kind == "series";
    with_ui(|ui| {
        ui.set_detail_title(meta.name.as_str().into());
        ui.set_detail_meta(meta_line(&meta).into());
        ui.set_detail_desc(meta.description.as_str().into());
        ui.set_detail_poster(poster.clone().unwrap_or_default());
        ui.set_detail_backdrop(slint::Image::default());
        ui.set_detail_is_series(is_series);
        ui.set_detail_status(crate::i18n::t("Načítavam…").into());
        ui.set_seasons(ModelRc::default());
        ui.set_streams_status("".into());
        ui.set_streams_busy(false);
        ui.set_streams_none(false);
        ui.set_url_input("".into());
        ui.set_episode_reveal(-1);
        ui.set_page(1);
    });
    update_counts();
    request_images(&meta, poster.is_none(), generation);

    let addons = store::snapshot().addons;
    let (kind, id) = (meta.kind.clone(), meta.id.clone());
    std::thread::spawn(move || {
        let result = addons::detail(&addons, &kind, &id);
        let _ = slint::invoke_from_event_loop(move || on_detail(generation, result));
    });
}

fn request_images(meta: &Meta, poster: bool, generation: u64) {
    if let Some(url) = meta.background.clone() {
        loader().request(images::Job { key: crate::image_key(crate::IMG_DETAIL_BACKDROP, 0, 0), url, width: 1920, height: 1080, generation });
    }
    if poster {
        if let Some(url) = meta.poster.clone() {
            let url = url.replace("/poster/small/", "/poster/medium/");
            loader().request(images::Job { key: crate::image_key(crate::IMG_DETAIL_POSTER, 0, 0), url, width: 320, height: 480, generation });
        }
    }
}

fn on_detail(generation: u64, result: Result<Detail, String>) {
    let current = DETAIL.with(|d| d.borrow().generation == generation);
    if !current {
        return;
    }
    match result {
        Ok(detail) => {
            let meta = detail.meta.clone();
            let had_backdrop = DETAIL.with(|d| d.borrow().meta.background.is_some());
            with_ui(|ui| {
                ui.set_detail_title(meta.name.as_str().into());
                ui.set_detail_meta(meta_line(&meta).into());
                if !meta.description.is_empty() {
                    ui.set_detail_desc(meta.description.as_str().into());
                }
                ui.set_detail_status("".into());
            });
            if !had_backdrop {
                request_images(&meta, false, generation);
            }
            let is_series = !detail.episodes.is_empty();
            let mut seasons: Vec<u32> = detail.episodes.iter().map(|e| e.season).collect();
            seasons.dedup();
            seasons.sort_by_key(|s| if *s == 0 { u32::MAX } else { *s });
            seasons.dedup();
            DETAIL.with(|d| {
                let mut d = d.borrow_mut();
                d.meta.name = meta.name.clone();
                d.detail = Some(detail);
                d.seasons = seasons.clone();
            });
            if is_series {
                with_ui(|ui| {
                    ui.set_detail_is_series(true);
                    let items: Vec<SeasonItem> = seasons
                        .iter()
                        .map(|&n| SeasonItem {
                            number: n as i32,
                            label: if n == 0 { crate::i18n::t("Špeciály").into() } else { crate::i18n::tf("{}. séria", &[&n]).into() },
                        })
                        .collect();
                    ui.set_seasons(ModelRc::from(Rc::new(VecModel::from(items))));
                    ui.set_streams_status(crate::i18n::t("Vyber epizódu.").into());
                });
                // Continue watching: open on the episode the user is on.
                let pending = DETAIL.with(|d| {
                    let mut d = d.borrow_mut();
                    let video = d.pending_video.take()?;
                    let ep = d.detail.as_ref()?.episodes.iter().find(|e| e.id == video)?.clone();
                    Some(ep)
                });
                match pending {
                    Some(ep) => {
                        select_season(ep.season);
                        let idx = DETAIL.with(|d| d.borrow().season_episodes.iter().position(|e| e.id == ep.id));
                        if let Some(i) = idx {
                            select_episode(i);
                            with_ui(|ui| ui.set_episode_reveal(i as i32));
                        }
                    }
                    None => select_season(seasons.first().copied().unwrap_or(1)),
                }
            } else {
                with_ui(|ui| ui.set_detail_is_series(false));
                let target = DETAIL.with(|d| {
                    let d = d.borrow();
                    Target {
                        kind: d.meta.kind.clone(),
                        video_id: d.meta.id.clone(),
                        tmdb_id: d.detail.as_ref().and_then(|x| x.tmdb_id.clone()),
                        season: None,
                        episode: None,
                    }
                });
                start_search(target);
            }
        }
        Err(e) => {
            with_ui(|ui| ui.set_detail_status(crate::i18n::tf("Detail sa nepodarilo načítať: {}", &[&e]).into()));
            // Movies can still be searched by their id.
            let target = DETAIL.with(|d| {
                let d = d.borrow();
                (d.meta.kind == "movie").then(|| Target {
                    kind: "movie".into(),
                    video_id: d.meta.id.clone(),
                    tmdb_id: None,
                    season: None,
                    episode: None,
                })
            });
            if let Some(t) = target {
                start_search(t);
            }
        }
    }
}

fn select_season(season: u32) {
    // A new season has no episode picked: drop the last episode's sources.
    cancel_search();
    DETAIL.with(|d| {
        let mut d = d.borrow_mut();
        d.streams.clear();
        d.buckets.clear();
        d.langs.clear();
        d.subs.clear();
        d.sub = store::get().stream_sub.clone();
        d.others = false;
        d.filter = 0;
        d.streams_model.set_vec(vec![]);
        d.last_target = None;
    });
    update_counts();
    with_ui(|ui| {
        ui.set_streams_status(crate::i18n::t("Vyber epizódu.").into());
        ui.set_streams_busy(false);
        ui.set_streams_none(false);
    });
    let items = DETAIL.with(|d| {
        let mut d = d.borrow_mut();
        let eps: Vec<Episode> = d
            .detail
            .as_ref()
            .map(|x| x.episodes.iter().filter(|e| e.season == season).cloned().collect())
            .unwrap_or_default();
        d.season = season;
        d.season_episodes = eps;
        d.selected = None;
        (episode_items(&d), d.seasons.iter().position(|&s| s == season).unwrap_or(0))
    });
    let (items, index) = items;
    with_ui(|ui| {
        ui.set_season(season as i32);
        ui.set_season_index(index as i32);
    });
    DETAIL.with(|d| d.borrow().episodes_model.set_vec(items));
    request_thumbnails();
}

/// Episode stills for the shown season, decoded and scaled off the UI thread.
/// Requested last-first, so the loader (newest first) starts at the top.
fn request_thumbnails() {
    let (season, generation, urls) = DETAIL.with(|d| {
        let d = d.borrow();
        let urls: Vec<String> = d.season_episodes.iter().map(|e| e.thumbnail.clone()).collect();
        (d.season, d.generation, urls)
    });
    for (i, url) in urls.into_iter().enumerate().rev() {
        if url.is_empty() {
            continue;
        }
        let key = crate::image_key(crate::IMG_EPISODE, season, i as u32);
        loader().request(images::Job { key, url, width: 320, height: 180, generation });
    }
}

pub fn on_episode_image(season: u32, idx: usize, generation: u64, image: slint::Image) {
    DETAIL.with(|d| {
        let d = d.borrow();
        if d.generation != generation || d.season != season {
            return;
        }
        if let Some(mut item) = slint::Model::row_data(&*d.episodes_model, idx) {
            item.thumb = image;
            slint::Model::set_row_data(&*d.episodes_model, idx, item);
        }
    });
}

fn episode_items(d: &DetailState) -> Vec<EpisodeItem> {
    d.season_episodes
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let (progress, watched) = crate::history::progress(&e.id);
            EpisodeItem {
            idx: i as i32,
            number: e.episode.to_string().into(),
            title: if e.title.is_empty() { crate::i18n::tf("Epizóda {}", &[&e.episode]).into() } else { e.title.as_str().into() },
            desc: e.overview.as_str().into(),
            released: e.released.as_str().into(),
            selected: d.selected == Some(i),
            thumb: slint::Image::default(),
            progress,
            watched,
        }
        })
        .collect()
}

fn select_episode(idx: usize) {
    let target = DETAIL.with(|d| {
        let mut d = d.borrow_mut();
        let ep = d.season_episodes.get(idx)?.clone();
        let prev = d.selected.replace(idx);
        let model = d.episodes_model.clone();
        for i in [prev, Some(idx)].into_iter().flatten() {
            if let Some(mut item) = slint::Model::row_data(&*model, i) {
                item.selected = i == idx;
                slint::Model::set_row_data(&*model, i, item);
            }
        }
        Some(Target {
            kind: "series".into(),
            video_id: ep.id.clone(),
            tmdb_id: d.detail.as_ref().and_then(|x| x.tmdb_id.clone()),
            season: Some(ep.season),
            episode: Some(ep.episode),
        })
    });
    if let Some(t) = target {
        start_search(t);
    }
}

pub fn cancel_search() {
    DETAIL.with(|d| {
        let mut d = d.borrow_mut();
        d.search_generation += 1;
        if let Some(c) = d.cancel.take() {
            c.store(true, Ordering::Relaxed);
        }
    });
}

/// Runs the last source search again, e.g. after sources were added.
pub fn research() {
    if let Some(t) = DETAIL.with(|d| d.borrow().last_target.clone()) {
        start_search(t);
    }
}

fn start_search(target: Target) {
    cancel_search();
    let cancel = Arc::new(AtomicBool::new(false));
    let search_generation = DETAIL.with(|d| {
        let mut d = d.borrow_mut();
        d.cancel = Some(cancel.clone());
        d.last_target = Some(target.clone());
        d.streams.clear();
        d.buckets.clear();
        d.langs.clear();
        d.subs.clear();
        d.sub = store::get().stream_sub.clone();
        d.others = false;
        d.filter = 0;
        d.streams_model.set_vec(vec![]);
        d.total = 0;
        d.answered = 0;
        d.unsupported = 0;
        d.failed.clear();
        d.note = None;
        d.search_generation
    });
    let settings = store::snapshot();
    let (total, note) = sources::search(&settings, target, cancel, move |ev| {
        let _ = slint::invoke_from_event_loop(move || on_source(search_generation, ev));
    });
    DETAIL.with(|d| {
        let mut d = d.borrow_mut();
        d.total = total;
        d.note = note;
    });
    update_status();
}

fn on_source(search_generation: u64, ev: Event) {
    let fresh = DETAIL.with(|d| {
        let mut d = d.borrow_mut();
        if d.search_generation != search_generation {
            return None;
        }
        d.answered += 1;
        match ev {
            Event::Found { streams, unsupported, .. } => {
                d.unsupported += unsupported;
                for s in streams.iter() {
                    let info = crate::stream_info::parse(&s.title, &s.detail);
                    d.buckets.push(info.bucket);
                    d.langs.push(if info.langs.is_empty() { vec!["en"] } else { info.langs });
                    d.subs.push(info.subs);
                }
                d.streams.extend(streams);
                // Preferred languages go first: place the new ones in order.
                refilter(&d);
                Some(vec![])
            }
            Event::Failed { source, error } => {
                eprintln!("[sources] {source}: {error}");
                d.failed.push(source);
                Some(vec![])
            }
        }
    });
    if let Some(items) = fresh {
        DETAIL.with(|d| {
            let model = d.borrow().streams_model.clone();
            for item in items {
                model.push(item);
            }
        });
        update_status();
    }
}

fn stream_item(idx: usize, s: &Stream) -> StreamItem {
    let info = crate::stream_info::parse(&s.title, &s.detail);
    StreamItem {
        idx: idx as i32,
        source: s.source.as_str().into(),
        title: crate::stream_info::clean_title(&s.title).into(),
        detail: crate::stream_info::clean_detail(&s.detail).into(),
        quality: info.quality.into(),
        tags: info.tags.into(),
        size: info.size.into(),
        audio: info.langs.iter().map(|l| lang_label(l)).collect::<Vec<_>>().join(" · ").into(),
        service: info.service.into(),
        cached: match info.cached {
            Some(true) => 1,
            Some(false) => 2,
            None => 0,
        },
    }
}

/// Preferred audio languages from the settings, primary first.
fn preferred() -> Vec<String> {
    let s = store::get();
    [s.audio_primary.clone(), s.audio_secondary.clone()].into_iter().filter(|l| !l.is_empty()).collect()
}

/// 0 = primary language, 1 = secondary, 2 = Multi (may have them), 3 = other.
fn rank(d: &DetailState, i: usize, prefs: &[String]) -> usize {
    if let Some(p) = prefs.iter().position(|p| d.langs[i].contains(&p.as_str())) {
        return p;
    }
    if d.langs[i].contains(&"multi") { 2 } else { 3 }
}

fn base_ok(d: &DetailState, i: usize) -> bool {
    (d.filter == 0 || d.buckets[i] == d.filter) && (d.sub.is_empty() || d.subs[i].contains(&d.sub.as_str()))
}

/// Whether any stream names one of the preferred languages.
fn has_preferred(d: &DetailState, prefs: &[String]) -> bool {
    !prefs.is_empty() && (0..d.streams.len()).any(|i| rank(d, i, prefs) < 2)
}

/// Streams on screen, in order: with preferred languages set, those in them
/// first (primary, secondary); the others only when none is in them, or on
/// request.
fn visible(d: &DetailState, prefs: &[String]) -> Vec<usize> {
    let only_preferred = has_preferred(d, prefs) && !d.others;
    let mut out: Vec<usize> =
        (0..d.streams.len()).filter(|&i| base_ok(d, i) && (!only_preferred || rank(d, i, prefs) < 2)).collect();
    if !prefs.is_empty() {
        out.sort_by_key(|&i| rank(d, i, prefs));
    }
    out
}

fn refilter(d: &DetailState) {
    let items: Vec<StreamItem> = visible(d, &preferred()).into_iter().map(|i| stream_item(i, &d.streams[i])).collect();
    d.streams_model.set_vec(items);
}

/// After the preferred languages changed in Settings.
pub fn refilter_now() {
    DETAIL.with(|d| refilter(&d.borrow()));
    update_status();
}

/// Display name of a language code.
fn lang_label(code: &str) -> String {
    if code == "multi" { "Multi".into() } else { crate::tracks::language(code) }
}

/// Languages with their stream counts, most streams first.
fn tally(lists: &[Vec<&'static str>]) -> Vec<(&'static str, usize)> {
    let mut per: Vec<(&'static str, usize)> = Vec::new();
    for l in lists.iter().flatten() {
        match per.iter_mut().find(|(c, _)| c == l) {
            Some((_, n)) => *n += 1,
            None => per.push((l, 1)),
        }
    }
    per.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    per
}

/// "All" chip, then each language; the chosen one stays listed (count 0)
/// even when no stream names it, so it can be seen and turned off.
fn chips(lists: &[Vec<&'static str>], total: usize, chosen: &str) -> Vec<LangChip> {
    let per = tally(lists);
    let mut out = vec![LangChip { code: "".into(), label: crate::i18n::t("Všetky").into(), count: total as i32 }];
    if !chosen.is_empty() && !per.iter().any(|(c, _)| *c == chosen) {
        out.push(LangChip { code: chosen.into(), label: lang_label(chosen).into(), count: 0 });
    }
    out.extend(per.into_iter().map(|(c, n)| LangChip { code: c.into(), label: lang_label(c).into(), count: n as i32 }));
    out
}

/// No stream in the preferred languages: say so and what the others are.
fn lang_note(d: &DetailState, prefs: &[String]) -> String {
    if prefs.is_empty() || d.streams.is_empty() || has_preferred(d, prefs) {
        return String::new();
    }
    let tf = crate::i18n::tf;
    let names: Vec<String> = prefs.iter().map(|p| lang_label(p)).collect();
    let mut lines = vec![tf("V jazyku {} sme nenašli žiadny stream, ale našli sme ich v iných jazykoch.", &[&names.join(" / ")])];
    let dubs: Vec<String> = tally(&d.langs).into_iter().take(5).map(|(c, k)| format!("{} ({k})", lang_label(c))).collect();
    lines.push(tf("Dostupné: {}.", &[&dubs.join(", ")]));
    let in_subs = (0..d.streams.len()).filter(|&i| prefs.iter().any(|p| d.subs[i].contains(&p.as_str()))).count();
    if in_subs > 0 {
        lines.push(tf("V titulkoch je {} streamov.", &[&in_subs]));
    }
    if d.langs.iter().any(|l| l.contains(&"multi")) {
        lines.push(crate::i18n::t("Multi streamy majú viac zvukových stôp a tvoj jazyk môžu obsahovať; prehrávač ho vyberie sám.").into());
    }
    lines.join("\n")
}

/// The subtitle filter left nothing: say why and offer to clear it.
fn filter_note(d: &DetailState) -> String {
    if d.streams.is_empty() || d.sub.is_empty() || (0..d.streams.len()).any(|i| base_ok(d, i)) {
        return String::new();
    }
    let tf = crate::i18n::tf;
    let mut lines = vec![tf("Pre tvoj filter (titulky {}) sa nenašiel žiadny stream.", &[&lang_label(&d.sub)])];
    if d.filter != 0 && d.subs.iter().any(|s| s.contains(&d.sub.as_str())) {
        lines.push(crate::i18n::t("V inej kvalite také streamy sú.").into());
    } else {
        lines.push(crate::i18n::t("Väčšina streamov titulky v popise neuvádza, aj keď ich súbor má. Titulky sa dajú zapnúť aj v prehrávači.").into());
    }
    lines.join("\n")
}

/// Filter chip counts and the language notes.
fn update_counts() {
    let prefs = preferred();
    let pref_label = prefs.iter().map(|p| lang_label(p)).collect::<Vec<_>>().join(" / ");
    let (counts, filter, subs, sub, note, lang_note, hidden, others, pref_count) = DETAIL.with(|d| {
        let d = d.borrow();
        let mut c = vec![d.streams.len() as i32, 0, 0, 0, 0];
        for b in &d.buckets {
            c[*b] += 1;
        }
        let (hidden, pref_count) = if has_preferred(&d, &prefs) {
            let ok: Vec<usize> = (0..d.streams.len()).filter(|&i| base_ok(&d, i)).collect();
            let pref = ok.iter().filter(|&&i| rank(&d, i, &prefs) < 2).count();
            (ok.len() - pref, pref)
        } else {
            (0, 0)
        };
        (
            c,
            d.filter as i32,
            chips(&d.subs, d.streams.len(), &d.sub),
            d.sub.clone(),
            filter_note(&d),
            lang_note(&d, &prefs),
            hidden as i32,
            d.others,
            pref_count as i32,
        )
    });
    // What the filters show, for the summary next to the filter button.
    let mut active: Vec<String> = Vec::new();
    if filter > 0 {
        active.push(["", "4K", "1080p", "720p", &crate::i18n::t("Iné")][filter as usize].to_string());
    }
    if hidden > 0 && !others {
        active.push(pref_label.clone());
    }
    if !sub.is_empty() {
        active.push(crate::i18n::tf("Titulky {}", &[&lang_label(&sub)]));
    }
    with_ui(|ui| {
        ui.set_stream_counts(ModelRc::new(VecModel::from(counts)));
        ui.set_streams_filter(filter);
        ui.set_stream_subs(ModelRc::new(VecModel::from(subs)));
        ui.set_streams_sub(sub.into());
        ui.set_streams_filter_note(note.into());
        ui.set_streams_lang_note(lang_note.into());
        ui.set_streams_other_count(hidden);
        ui.set_streams_others(others);
        ui.set_streams_pref_count(pref_count);
        ui.set_streams_pref_label(pref_label.clone().into());
        ui.set_streams_filter_active(active.len() as i32);
        ui.set_streams_filter_summary(
            if active.is_empty() { crate::i18n::t("Všetky zdroje").to_string() } else { active.join("  ·  ") }.into(),
        );
    });
}

fn update_status() {
    update_counts();
    let (text, busy, none) = DETAIL.with(|d| {
        let d = d.borrow();
        let found = d.streams.len();
        let mut parts = Vec::new();
        let busy = d.answered < d.total;
        if d.total == 0 {
            parts.push(
                d.note.clone().unwrap_or_else(|| crate::i18n::t("Žiadny nainštalovaný addon ani plugin neposkytuje zdroje.").into()),
            );
            return (parts.join(" "), false, true);
        }
        if busy {
            parts.push(crate::i18n::tf("Hľadám zdroje… {}/{} · nájdených {}", &[&d.answered, &d.total, &found]));
        } else if found == 0 {
            parts.push(crate::i18n::t("Nenašli sa žiadne prehrateľné zdroje.").into());
        } else {
            parts.push(crate::i18n::tf("Nájdených {} zdrojov.", &[&found]));
        }
        if d.unsupported > 0 {
            parts.push(crate::i18n::tf("{} torrentových alebo externých odkazov sa nedá prehrať priamo.", &[&d.unsupported]));
        }
        if !d.failed.is_empty() {
            parts.push(format!("Neodpovedali: {}.", d.failed.join(", ")));
        }
        if let Some(n) = &d.note {
            parts.push(n.clone());
        }
        (parts.join(" "), busy, !busy && found == 0)
    });
    with_ui(|ui| {
        ui.set_streams_status(text.into());
        ui.set_streams_busy(busy);
        ui.set_streams_none(none);
    });
}

pub fn on_image(kind: u64, generation: u64, image: slint::Image) {
    if DETAIL.with(|d| d.borrow().generation) != generation {
        return;
    }
    with_ui(|ui| {
        if kind == crate::IMG_DETAIL_BACKDROP {
            ui.set_detail_backdrop(image);
        } else {
            ui.set_detail_poster(image);
        }
    });
}

#[cfg(test)]
mod filter_tests {
    use super::*;

    fn state() -> DetailState {
        let mut d = DetailState::default();
        for (langs, subs) in [(vec!["en"], vec!["sk"]), (vec!["cs"], vec![]), (vec!["multi"], vec![]), (vec!["sk"], vec![])] {
            d.streams.push(Stream::default());
            d.buckets.push(2);
            d.langs.push(langs);
            d.subs.push(subs);
        }
        d
    }

    #[test]
    fn preferred_languages_first_others_on_request() {
        let mut d = state();
        let prefs = vec!["sk".to_string(), "cs".to_string()];
        assert_eq!(visible(&d, &prefs), vec![3, 1]);
        assert!(lang_note(&d, &prefs).is_empty());
        d.others = true;
        assert_eq!(visible(&d, &prefs), vec![3, 1, 2, 0]);
    }

    #[test]
    fn none_preferred_shows_all_with_a_note() {
        let d = state();
        let prefs = vec!["de".to_string()];
        assert_eq!(visible(&d, &prefs).len(), 4);
        let note = lang_note(&d, &prefs);
        assert!(note.lines().count() >= 3, "{note}");
    }

    #[test]
    fn subtitle_filter_is_strict() {
        let mut d = state();
        d.sub = "sk".into();
        assert_eq!(visible(&d, &[]), vec![0]);
        d.sub = "de".into();
        assert!(visible(&d, &[]).is_empty());
        assert!(!filter_note(&d).is_empty());
    }
}
