// SPDX-License-Identifier: GPL-3.0-only
//! The "Continue watching" row on Home and its context menu.

use crate::addons::Meta;
use crate::history::{self, Entry};
use crate::{ContinueItem, Home, images, loader, store, with_ui};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::cell::RefCell;
use std::rc::Rc;

/// Context menu actions (Home.continue-action).
const ACT_RESUME: i32 = 0;
const ACT_RESTART: i32 = 1;
const ACT_WATCHED: i32 = 2;
const ACT_REMOVE: i32 = 3;
const ACT_DETAILS: i32 = 4;

#[derive(Default)]
struct State {
    generation: u64,
    entries: Vec<Entry>,
    model: Rc<VecModel<ContinueItem>>,
}

thread_local! {
    static S: RefCell<State> = RefCell::new(State::default());
}

pub fn install(ui: &crate::AppWindow) {
    let home = ui.global::<Home>();
    S.with(|s| home.set_continue_items(ModelRc::from(s.borrow().model.clone())));
    home.on_continue_open(|i| act(i, ACT_RESUME));
    home.on_continue_action(act);
    refresh();
}

pub fn is_empty() -> bool {
    S.with(|s| s.borrow().entries.is_empty())
}

fn episode_code(e: &Entry) -> Option<String> {
    Some(format!("S{}E{}", e.season?, e.episode?))
}

fn subtitle(e: &Entry) -> String {
    let code = episode_code(e);
    if e.up_next {
        return match code {
            Some(c) => crate::i18n::tf("Ďalšia epizóda · {}", &[&c]),
            None => crate::i18n::t("Ďalšia epizóda").into(),
        };
    }
    let left = if e.duration > 0.0 {
        let m = ((e.duration - e.position).max(0.0) / 60.0).round() as i64;
        if m >= 60 { crate::i18n::tf("zostáva {} h {} min", &[&(m / 60), &(m % 60)]) } else { crate::i18n::tf("zostáva {} min", &[&m]) }
    } else {
        String::new()
    };
    [code.unwrap_or_default(), left].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" · ")
}

fn item(e: &Entry) -> ContinueItem {
    ContinueItem {
        title: e.name.as_str().into(),
        subtitle: subtitle(e).into(),
        progress: if e.duration > 0.0 { (e.position / e.duration).clamp(0.0, 1.0) as f32 } else { 0.0 },
        up_next: e.up_next,
        is_series: e.kind == "series",
        image: Default::default(),
        loaded: false,
    }
}

/// Rebuilds the row from the history (after playback, imports, removals).
pub fn refresh() {
    let entries = history::continue_list();
    let empty = entries.is_empty();
    let generation = S.with(|s| {
        let mut s = s.borrow_mut();
        s.generation += 1;
        let items: Vec<ContinueItem> = entries.iter().map(item).collect();
        s.model.set_vec(items);
        s.entries = entries.clone();
        s.generation
    });
    for (i, e) in entries.iter().enumerate() {
        // Best first: the frame where it was left, the episode's still, the
        // title's backdrop, its poster. The loader takes the first that loads.
        let mut urls = Vec::new();
        let frame = frame_path(&e.video_id);
        if !e.up_next && frame.exists() {
            urls.push(format!("file:{}", frame.display()));
        }
        urls.push(e.thumbnail.clone());
        // Imported history has no episode still; Cinemeta's are at a fixed
        // address for IMDb ids.
        if let (true, Some(season), Some(episode)) = (e.meta_id.starts_with("tt"), e.season, e.episode) {
            urls.push(format!("https://episodes.metahub.space/{}/{season}/{episode}/w780.jpg", e.meta_id));
        }
        urls.extend(e.background.clone());
        urls.extend(e.poster.clone());
        let url = urls.into_iter().filter(|u| !u.is_empty()).collect::<Vec<_>>().join("\n");
        if !url.is_empty() {
            loader().request(images::Job {
                key: crate::image_key(crate::IMG_CONTINUE, i as u32, 0),
                url,
                width: 480,
                height: 270,
                generation,
            });
        }
    }
    crate::home::sync_continue(!empty);
}

/// Where the frame the video was left at is kept.
pub fn frame_path(video_id: &str) -> std::path::PathBuf {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    video_id.hash(&mut h);
    images::cache_root().join("frames").join(format!("{:016x}.jpg", h.finish()))
}

/// Scales a full-size screenshot down to the size the row and the
/// transition need (keeps the 16:9 frame, ~60 kB).
pub fn shrink_frame(path: &std::path::Path) -> bool {
    let Ok(img) = image::open(path) else { return false };
    let small = img.resize(1280, 720, image::imageops::FilterType::Triangle).into_rgb8();
    let tmp = path.with_extension("tmp.jpg");
    if small.save(&tmp).is_err() {
        return false;
    }
    std::fs::rename(&tmp, path).is_ok()
}

pub fn on_image(idx: u32, generation: u64, image: slint::Image) {
    S.with(|s| {
        let s = s.borrow();
        if s.generation != generation {
            return;
        }
        if let Some(mut row) = s.model.row_data(idx as usize) {
            row.image = image;
            row.loaded = true;
            s.model.set_row_data(idx as usize, row);
        }
    });
}

pub fn meta_of(e: &Entry) -> Meta {
    Meta {
        id: e.meta_id.clone(),
        kind: e.kind.clone(),
        name: e.name.clone(),
        poster: e.poster.clone(),
        background: e.background.clone(),
        ..Default::default()
    }
}

fn act(idx: i32, action: i32) {
    let Some(e) = S.with(|s| s.borrow().entries.get(idx as usize).cloned()) else { return };
    with_ui(|ui| ui.global::<Home>().set_menu_open(false));
    match action {
        ACT_RESUME if can_play_directly(&e) => play_directly(e),
        ACT_RESUME => crate::details::open_at(meta_of(&e), Some(e.video_id.clone())),
        ACT_DETAILS => crate::details::open_at(meta_of(&e), None),
        ACT_RESTART => {
            history::forget_position(&e.video_id);
            if can_play_directly(&e) {
                play_directly(e);
            } else {
                crate::details::open_at(meta_of(&e), Some(e.video_id.clone()));
            }
        }
        ACT_WATCHED => mark_watched(e),
        ACT_REMOVE => {
            history::remove(&e.meta_id);
            refresh();
            crate::settings_page::snack_undo_continue(e.clone(), crate::i18n::tf("{} odstránené z Pokračovať.", &[&e.name]));
        }
        _ => {}
    }
}

/// "S1E2 · Title" for an episode.
pub fn episode_label(e: &Entry) -> String {
    match episode_code(e) {
        Some(code) if !e.episode_title.is_empty() => format!("{code} · {}", e.episode_title),
        Some(code) => code,
        None => e.name.clone(),
    }
}

/// The player's title line: "Show · S1E2 · Title".
pub fn player_title(e: &Entry) -> String {
    if episode_code(e).is_some() { format!("{} · {}", e.name, episode_label(e)) } else { e.name.clone() }
}

fn can_play_directly(e: &Entry) -> bool {
    !e.up_next && e.stream.as_ref().is_some_and(|s| !s.url.is_empty())
}

/// Starts the stream it was played from, at the saved position: the card's
/// frame grows to fill the window and the video takes over from it. If the
/// stream no longer plays (links expire), the title's page opens instead.
fn play_directly(e: Entry) {
    let Some(stream) = e.stream.clone() else { return };
    let frame = frame_path(&e.video_id);
    with_ui(|ui| {
        let home = ui.global::<Home>();
        // The full-size frame (sharper than the card's) when there is one.
        if let Ok(img) = image::open(&frame) {
            let img = img.into_rgb8();
            let px = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::clone_from_slice(img.as_raw(), img.width(), img.height());
            home.set_zoom_image(slint::Image::from_rgb8(px));
        }
        home.set_zoom_hold(true);
        home.set_zoom_open(true);
    });
    let title = player_title(&e);
    crate::set_resume_fallback(Some((meta_of(&e), e.video_id.clone())));
    crate::set_playing(Some(Entry { stream: None, ..e }));
    crate::play(stream, title);
}

/// Marks the video watched; for a series the next episode takes its place,
/// which needs the episode list, so that is fetched first.
fn mark_watched(e: Entry) {
    if e.kind != "series" {
        history::finish(&e, None);
        refresh();
        crate::settings_page::snack(crate::i18n::tf("{} je označené ako videné.", &[&e.name]), "");
        return;
    }
    finish_series(e, true);
}

/// Marks an episode watched and puts the next one (fetched first) in its
/// place; `announce` shows a snackbar when done.
pub fn finish_series(e: Entry, announce: bool) {
    let addons = store::snapshot().addons;
    std::thread::spawn(move || {
        let next = crate::addons::detail(&addons, &e.kind, &e.meta_id)
            .ok()
            .and_then(|d| crate::details::next_in(&d.episodes, &e.video_id, &e));
        let _ = slint::invoke_from_event_loop(move || {
            let code = episode_code(&e).map(|c| format!(" {c}")).unwrap_or_default();
            history::finish(&e, next);
            refresh();
            crate::details::refresh_progress();
            if announce {
                crate::settings_page::snack(crate::i18n::tf("{}{} je označené ako videné.", &[&e.name, &code]), "");
            }
        });
    });
}
