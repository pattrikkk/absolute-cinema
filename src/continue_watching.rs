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
        let url = if !e.thumbnail.is_empty() && e.up_next {
            Some(e.thumbnail.clone())
        } else {
            e.background.clone().or_else(|| (!e.thumbnail.is_empty()).then(|| e.thumbnail.clone())).or_else(|| e.poster.clone())
        };
        if let Some(url) = url {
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

fn meta_of(e: &Entry) -> Meta {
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
        ACT_RESUME => crate::details::open_at(meta_of(&e), Some(e.video_id.clone())),
        ACT_DETAILS => crate::details::open_at(meta_of(&e), None),
        ACT_RESTART => {
            history::forget_position(&e.video_id);
            crate::details::open_at(meta_of(&e), Some(e.video_id.clone()));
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

/// Marks the video watched; for a series the next episode takes its place,
/// which needs the episode list, so that is fetched first.
fn mark_watched(e: Entry) {
    if e.kind != "series" {
        history::finish(&e, None);
        refresh();
        crate::settings_page::snack(crate::i18n::tf("{} je označené ako videné.", &[&e.name]), "");
        return;
    }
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
            crate::settings_page::snack(crate::i18n::tf("{}{} je označené ako videné.", &[&e.name, &code]), "");
        });
    });
}
