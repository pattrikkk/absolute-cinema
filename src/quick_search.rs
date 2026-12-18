// SPDX-License-Identifier: GPL-3.0-only
//! Search view opened from the rail: results appear while typing (debounced),
//! from every installed catalog that supports search. Enter opens the full
//! search page instead.

use crate::addons::{self, Meta};
use crate::{images, loader, store, with_ui, QuickResult};
use slint::{Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

const MAX: usize = 8;
const DEBOUNCE: Duration = Duration::from_millis(250);

#[derive(Default)]
struct State {
    generation: u64,
    query: String,
    metas: Vec<Meta>,
    model: Rc<VecModel<QuickResult>>,
    timer: Option<slint::Timer>,
}

thread_local! {
    static S: RefCell<State> = RefCell::new(State::default());
}

pub fn install(ui: &crate::AppWindow) {
    S.with(|s| ui.set_quick_results(ModelRc::from(s.borrow().model.clone())));
    ui.on_quick_query(|text| query(text.to_string()));
    ui.on_quick_open_result(|i| {
        let picked = S.with(|s| s.borrow().metas.get(i as usize).cloned());
        if let Some(meta) = picked {
            close();
            crate::details::open(meta, None);
        }
    });
    ui.on_quick_submit(|text| {
        let text = text.trim().to_string();
        close();
        with_ui(|ui| ui.set_search_text(text.clone().into()));
        crate::home::show("search", &text);
    });
    ui.on_quick_close(close);
}

fn close() {
    S.with(|s| {
        let mut s = s.borrow_mut();
        s.generation += 1;
        s.timer = None;
    });
    with_ui(|ui| ui.set_quick_open(false));
}

fn query(text: String) {
    let q = text.trim().to_string();
    let generation = S.with(|s| {
        let mut s = s.borrow_mut();
        s.generation += 1;
        s.query = q.clone();
        s.timer = None;
        s.generation
    });
    if q.chars().count() < 2 {
        S.with(|s| {
            let mut s = s.borrow_mut();
            s.metas.clear();
            s.model.set_vec(Vec::new());
        });
        with_ui(|ui| {
            ui.set_quick_busy(false);
            ui.set_quick_status("".into());
        });
        return;
    }
    with_ui(|ui| ui.set_quick_busy(true));
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::SingleShot, DEBOUNCE, move || run(q.clone(), generation));
    S.with(|s| s.borrow_mut().timer = Some(timer));
}

fn run(q: String, generation: u64) {
    let settings = store::snapshot();
    let catalogs: Vec<_> = settings
        .addons
        .iter()
        .flat_map(|a| a.catalogs())
        .filter(|c| c.supports_search && c.required.iter().all(|r| r == "search"))
        .collect();
    if catalogs.is_empty() {
        with_ui(|ui| {
            ui.set_quick_busy(false);
            ui.set_quick_status(crate::i18n::t("Žiadny nainštalovaný addon nepodporuje vyhľadávanie.").into());
        });
        return;
    }
    std::thread::spawn(move || {
        // Catalogs in parallel; results interleaved so movies and series mix.
        let handles: Vec<_> = catalogs
            .into_iter()
            .map(|c| {
                let q = q.clone();
                std::thread::spawn(move || addons::catalog(&c.addon_url, &c.kind, &c.id, &[("search", q)]))
            })
            .collect();
        let lists: Vec<Vec<Meta>> = handles.into_iter().filter_map(|h| h.join().ok()?.ok()).collect();
        let merged = interleave(lists, MAX);
        let _ = slint::invoke_from_event_loop(move || deliver(generation, merged));
    });
}

/// Round-robin over the lists, skipping ids already taken, up to `max`.
fn interleave(lists: Vec<Vec<Meta>>, max: usize) -> Vec<Meta> {
    let mut out: Vec<Meta> = Vec::new();
    let longest = lists.iter().map(Vec::len).max().unwrap_or(0);
    for i in 0..longest {
        for l in &lists {
            if out.len() >= max {
                return out;
            }
            if let Some(m) = l.get(i) {
                if !out.iter().any(|o| o.id == m.id) {
                    out.push(m.clone());
                }
            }
        }
    }
    out
}

fn type_text(kind: &str) -> &'static str {
    match kind {
        "movie" => "Film",
        "series" => "Seriál",
        "tv" => "TV",
        _ => "",
    }
}

fn deliver(generation: u64, metas: Vec<Meta>) {
    let current = S.with(|s| s.borrow().generation == generation);
    if !current {
        return;
    }
    let rows: Vec<QuickResult> = metas
        .iter()
        .map(|m| QuickResult {
            title: m.name.clone().into(),
            detail: [m.year.as_str(), &crate::i18n::t(type_text(&m.kind))]
                .iter()
                .filter(|p| !p.is_empty())
                .copied()
                .collect::<Vec<_>>()
                .join(" · ")
                .into(),
            poster: Default::default(),
        })
        .collect();
    for (i, m) in metas.iter().enumerate() {
        if let Some(url) = &m.poster {
            loader().request(images::Job {
                key: crate::image_key(crate::IMG_QUICK, i as u32, 0),
                url: url.clone(),
                width: 96,
                height: 144,
                generation,
            });
        }
    }
    let empty = metas.is_empty();
    S.with(|s| {
        let mut s = s.borrow_mut();
        s.metas = metas;
        s.model.set_vec(rows);
    });
    with_ui(|ui| {
        ui.set_quick_busy(false);
        ui.set_quick_status(if empty { SharedString::from(crate::i18n::t("Nič sa nenašlo.")) } else { SharedString::new() });
    });
}

pub fn on_image(idx: u32, generation: u64, image: slint::Image) {
    S.with(|s| {
        let s = s.borrow();
        if s.generation != generation {
            return;
        }
        if let Some(mut row) = s.model.row_data(idx as usize) {
            row.poster = image;
            s.model.set_row_data(idx as usize, row);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(id: &str) -> Meta {
        Meta { id: id.into(), ..Default::default() }
    }

    #[test]
    fn interleave_alternates_and_dedups() {
        let a = vec![m("1"), m("2"), m("3")];
        let b = vec![m("x"), m("2"), m("y")];
        let ids: Vec<_> = interleave(vec![a, b], 5).into_iter().map(|m| m.id).collect();
        assert_eq!(ids, ["1", "x", "2", "3", "y"]);
    }
}
