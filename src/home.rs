// SPDX-License-Identifier: GPL-3.0-only
//! Browse screen: a hero banner and horizontal rows built from the catalogs
//! of every installed addon. Rows fetch their first page in parallel, more
//! pages as the user scrolls a row, and posters only for cards in view.

use crate::addons::{self, CatalogDef, Meta};
use crate::{Card, Home, Shelf, images, loader, store, with_ui};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

const KIND_CATALOG: i32 = 0;
const KIND_HERO: i32 = 1;
const KIND_HEADER: i32 = 2;
const KIND_CONTINUE: i32 = 3;
const CONTINUE_ID: i32 = -2;
const MAX_PAGES: usize = 8;
const GENRE_ROWS_HOME: usize = 2;
const GENRE_ROWS_TAB: usize = 10;

#[derive(Clone)]
struct RowDef {
    addon_url: String,
    kind: String,
    catalog: String,
    title: String,
    extra: Vec<(&'static str, String)>,
}

struct Row {
    id: i32,
    def: RowDef,
    items: Vec<Meta>,
    ids: HashSet<String>,
    images: Vec<Option<slint::Image>>,
    requested: Vec<bool>,
    model: Rc<VecModel<Card>>,
    next_skip: usize,
    loading: bool,
    exhausted: bool,
}

#[derive(Default)]
struct HomeState {
    generation: u64,
    tab: String,
    search: String,
    rows: Vec<Row>,
    model: Rc<VecModel<Shelf>>,
    hero: Option<Meta>,
    pending: usize,
}

thread_local! {
    static HOME: RefCell<HomeState> = RefCell::new(HomeState::default());
}

pub fn install(ui: &crate::AppWindow) {
    HOME.with(|h| ui.set_shelves(ModelRc::from(h.borrow().model.clone())));
    let home = ui.global::<Home>();
    home.on_range(|shelf, first, last| on_range(shelf, first.max(0) as usize, last.max(0) as usize));
    home.on_open(|shelf, idx| {
        let picked = HOME.with(|h| {
            let h = h.borrow();
            let row = h.rows.iter().find(|r| r.id == shelf)?;
            let i = idx as usize;
            Some((row.items.get(i)?.clone(), row.images.get(i).cloned().flatten()))
        });
        if let Some((meta, image)) = picked {
            crate::details::open(meta, image);
        }
    });
    home.on_hero_open(|| {
        if let Some(meta) = HOME.with(|h| h.borrow().hero.clone()) {
            crate::details::open(meta, None);
        }
    });
}

pub fn current_tab() -> String {
    HOME.with(|h| h.borrow().tab.clone())
}

pub fn current_search() -> String {
    HOME.with(|h| h.borrow().search.clone())
}

fn type_label(kind: &str) -> String {
    crate::i18n::t(if kind == "series" { "seriály" } else { "filmy" })
}

fn genre_adjective(genre: &str) -> Option<&'static str> {
    Some(match genre {
        "Action" => "Akčné",
        "Adventure" => "Dobrodružné",
        "Animation" => "Animované",
        "Biography" => "Životopisné",
        "Comedy" => "Komediálne",
        "Crime" => "Kriminálne",
        "Documentary" => "Dokumentárne",
        "Drama" => "Dramatické",
        "Family" => "Rodinné",
        "Fantasy" => "Fantasy",
        "History" => "Historické",
        "Horror" => "Hororové",
        "Mystery" => "Mysteriózne",
        "Romance" => "Romantické",
        "Sci-Fi" => "Sci-fi",
        "Sport" => "Športové",
        "Thriller" => "Napínavé",
        "War" => "Vojnové",
        "Western" => "Westernové",
        "Animated" => "Animované",
        "Reality-TV" => "Reality",
        _ => return None,
    })
}

fn catalog_title(c: &CatalogDef, many_addons: bool) -> String {
    let t = type_label(&c.kind);
    let known = c.addon_url.contains("cinemeta");
    let title = match (known, c.id.as_str()) {
        (true, "top") => crate::i18n::tf("Populárne {}", &[&t]),
        (true, "imdbRating") => crate::i18n::tf("Najlepšie hodnotené {}", &[&t]),
        (true, "year") => crate::i18n::tf("Nové {}", &[&t]),
        _ => format!("{} · {t}", if c.name.is_empty() { &c.id } else { &c.name }),
    };
    if many_addons && !known { format!("{title} — {}", c.addon_name) } else { title }
}

fn genre_title(genre: &str, kind: &str) -> String {
    match genre_adjective(genre) {
        Some(adj) => format!("{} {}", crate::i18n::t(adj), type_label(kind)),
        None => format!("{genre} · {}", type_label(kind)),
    }
}

/// Which rows a tab shows, from the catalogs the addons declare.
fn row_defs(tab: &str, search: &str) -> Vec<RowDef> {
    let settings = store::snapshot();
    let catalogs: Vec<CatalogDef> = settings.addons.iter().flat_map(|a| a.catalogs()).collect();
    let many = settings.addons.len() > 1;
    let def = |c: &CatalogDef, title: String, extra: Vec<(&'static str, String)>| RowDef {
        addon_url: c.addon_url.clone(),
        kind: c.kind.clone(),
        catalog: c.id.clone(),
        title,
        extra,
    };
    let mut rows = Vec::new();
    if tab == "search" {
        for c in catalogs.iter().filter(|c| c.supports_search && c.required.iter().all(|r| r == "search")) {
            let title = if many { format!("{} — {}", cap(&type_label(&c.kind)), c.addon_name) } else { cap(&type_label(&c.kind)) };
            rows.push(def(c, title, vec![("search", search.to_string())]));
        }
        return rows;
    }
    let wanted = |kind: &str| tab == "home" || tab == kind;
    for c in catalogs.iter().filter(|c| wanted(&c.kind)) {
        if c.required.is_empty() {
            rows.push(def(c, catalog_title(c, many), vec![]));
        } else if c.required == ["genre"] && c.id == "year" {
            // Cinemeta's "New" catalog needs a year; show the latest one.
            if let Some(year) = c.genres.first() {
                rows.push(def(c, format!("{} · {year}", catalog_title(c, many)), vec![("genre", year.clone())]));
            }
        }
    }
    // Genre rows from the first catalog of each type that offers genres.
    let limit = if tab == "home" { GENRE_ROWS_HOME } else { GENRE_ROWS_TAB };
    for kind in ["movie", "series"].into_iter().filter(|k| wanted(k)) {
        if let Some(c) = catalogs.iter().find(|c| c.kind == kind && c.required.is_empty() && !c.genres.is_empty()) {
            let preferred = ["Action", "Comedy", "Animation", "Crime", "Drama", "Sci-Fi", "Horror", "Thriller", "Documentary", "Family", "Romance", "Fantasy"];
            let mut genres: Vec<&String> = preferred.iter().filter_map(|p| c.genres.iter().find(|g| g == p)).collect();
            genres.extend(c.genres.iter().filter(|g| !preferred.contains(&g.as_str())));
            for g in genres.into_iter().take(limit) {
                rows.push(def(c, genre_title(g, kind), vec![("genre", g.clone())]));
            }
        }
    }
    if tab == "home" {
        // Interleave so movies and series alternate down the page.
        let (movies, series): (Vec<_>, Vec<_>) = rows.into_iter().partition(|r| r.kind == "movie");
        let mut out = Vec::new();
        let (mut m, mut s) = (movies.into_iter(), series.into_iter());
        loop {
            match (m.next(), s.next()) {
                (None, None) => break,
                (a, b) => out.extend(a.into_iter().chain(b)),
            }
        }
        rows = out;
    }
    rows
}

fn cap(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// Shows a tab ("home", "movie", "series") or search results.
pub fn show(tab: &str, search: &str) {
    let tab = if search.trim().is_empty() { tab.to_string() } else { "search".to_string() };
    let defs = if tab == "search" && search.trim().is_empty() { vec![] } else { row_defs(&tab, search.trim()) };
    let header = match tab.as_str() {
        "search" if search.trim().is_empty() => Some(String::new()),
        "search" => Some(crate::i18n::tf("Výsledky pre „{}“", &[&search.trim()])),
        _ if defs.is_empty() => Some(crate::i18n::t("Žiadne katalógy")),
        _ => None,
    };
    let generation = HOME.with(|h| {
        let mut h = h.borrow_mut();
        h.generation += 1;
        h.tab = tab.clone();
        h.search = search.trim().to_string();
        h.hero = None;
        h.rows.clear();
        let mut shelves = vec![Shelf {
            id: -1,
            kind: if header.is_some() { KIND_HEADER } else { KIND_HERO },
            title: Default::default(),
            cards: Default::default(),
            loading: false,
        }];
        if tab == "home" && header.is_none() && !crate::continue_watching::is_empty() {
            shelves.push(continue_shelf());
        }
        for (i, def) in defs.into_iter().enumerate() {
            let model = Rc::new(VecModel::default());
            shelves.push(Shelf {
                id: i as i32,
                kind: KIND_CATALOG,
                title: def.title.as_str().into(),
                cards: ModelRc::from(model.clone()),
                loading: true,
            });
            h.rows.push(Row {
                id: i as i32,
                def,
                items: vec![],
                ids: HashSet::new(),
                images: vec![],
                requested: vec![],
                model,
                next_skip: 0,
                loading: false,
                exhausted: false,
            });
        }
        h.pending = h.rows.len();
        h.model.set_vec(shelves);
        h.generation
    });
    loader().clear();
    with_ui(|ui| {
        ui.set_tab(tab.as_str().into());
        ui.set_page(0);
        ui.invoke_scroll_top();
        let home = ui.global::<Home>();
        home.set_hero_title("".into());
        home.set_hero_meta("".into());
        home.set_hero_desc("".into());
        home.set_hero_loaded(false);
        home.set_hero_backdrop(slint::Image::default());
        home.set_header(header.clone().unwrap_or_default().into());
        home.set_status(if header.is_some() && tab != "search" {
            crate::i18n::t("Nainštaluj addon s katalógom v Nastaveniach.").into()
        } else if tab == "search" && search.trim().is_empty() {
            crate::i18n::t("Zadaj názov filmu alebo seriálu a stlač Enter.").into()
        } else if tab == "search" {
            crate::i18n::t("Hľadám…").into()
        } else {
            "".into()
        });
    });
    let ids: Vec<i32> = HOME.with(|h| h.borrow().rows.iter().map(|r| r.id).collect());
    for id in ids {
        fetch_page(id, generation);
    }
}

fn fetch_page(row_id: i32, generation: u64) {
    let job = HOME.with(|h| {
        let mut h = h.borrow_mut();
        if h.generation != generation {
            return None;
        }
        let row = h.rows.iter_mut().find(|r| r.id == row_id)?;
        if row.loading || row.exhausted {
            return None;
        }
        row.loading = true;
        let mut extra = row.def.extra.clone();
        if row.next_skip > 0 {
            extra.push(("skip", row.next_skip.to_string()));
        }
        Some((row.def.clone(), extra))
    });
    let Some((def, extra)) = job else { return };
    std::thread::spawn(move || {
        let result = addons::catalog(&def.addon_url, &def.kind, &def.catalog, &extra);
        let _ = slint::invoke_from_event_loop(move || on_page(row_id, generation, result));
    });
}

fn subtitle(m: &Meta) -> String {
    let mut parts = Vec::new();
    if !m.year.is_empty() {
        parts.push(m.year.clone());
    }
    if !m.rating.is_empty() {
        parts.push(format!("IMDb {}", m.rating));
    }
    if !m.runtime.is_empty() {
        parts.push(m.runtime.clone());
    }
    if !m.genres.is_empty() {
        parts.push(m.genres.join(", "));
    }
    parts.join("   ·   ")
}

fn on_page(row_id: i32, generation: u64, result: Result<Vec<Meta>, String>) {
    let mut hero_pick = None;
    let mut remove = false;
    let mut first_page = false;
    let mut status = None;
    HOME.with(|h| {
        let mut h = h.borrow_mut();
        if h.generation != generation {
            return;
        }
        let shelf_card = |row: &Row, i: usize| card(row, i);
        let Some(pos) = h.rows.iter().position(|r| r.id == row_id) else { return };
        let row = &mut h.rows[pos];
        row.loading = false;
        first_page = row.next_skip == 0;
        match result {
            Ok(metas) => {
                let got = metas.len();
                let fresh: Vec<Meta> = metas.into_iter().filter(|m| row.ids.insert(m.id.clone())).collect();
                row.next_skip += got.max(1);
                row.exhausted = row.def.extra.iter().any(|(k, _)| *k == "search")
                    || got < addons::PAGE_SIZE / 2
                    || fresh.is_empty()
                    || row.next_skip >= addons::PAGE_SIZE * MAX_PAGES;
                for meta in fresh {
                    row.items.push(meta);
                    row.images.push(None);
                    row.requested.push(false);
                    let c = shelf_card(row, row.items.len() - 1);
                    row.model.push(c);
                }
                remove = row.items.is_empty();
            }
            Err(e) => {
                eprintln!("[home] {}: {e}", row.def.title);
                row.exhausted = true;
                remove = row.items.is_empty();
            }
        }
        if first_page {
            h.pending = h.pending.saturating_sub(1);
        }
        // Update the row's loading flag or drop an empty row.
        if let Some(i) = (0..h.model.row_count()).find(|&i| h.model.row_data(i).is_some_and(|s| s.id == row_id)) {
            if remove {
                h.model.remove(i);
            } else if let Some(mut s) = h.model.row_data(i) {
                if s.loading {
                    s.loading = false;
                    h.model.set_row_data(i, s);
                }
            }
        }
        if h.hero.is_none() && (h.tab == "home" || h.tab == "movie" || h.tab == "series") && !remove {
            // The first row to arrive picks the hero: a varied pick among the
            // top items that have a backdrop.
            let row = &h.rows[pos];
            let candidates: Vec<&Meta> = row.items.iter().take(10).filter(|m| m.background.is_some()).collect();
            if !candidates.is_empty() {
                let seed = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs() / 3600)
                    .unwrap_or(0) as usize;
                let pick = candidates[seed % candidates.len()].clone();
                h.hero = Some(pick.clone());
                hero_pick = Some(pick);
            }
        }
        if h.pending == 0 {
            let total: usize = h.rows.iter().map(|r| r.items.len()).sum();
            status = Some(if h.tab == "search" {
                if total == 0 { crate::i18n::t("Nič sa nenašlo.") } else { crate::i18n::tf("{} titulov", &[&total]) }
            } else if total == 0 {
                crate::i18n::t("Katalógy sa nepodarilo načítať. Skontroluj pripojenie.")
            } else {
                String::new()
            });
        }
    });
    if let Some(meta) = hero_pick {
        with_ui(|ui| {
            let home = ui.global::<Home>();
            home.set_hero_title(meta.name.as_str().into());
            home.set_hero_meta(subtitle(&meta).into());
            home.set_hero_desc(meta.description.as_str().into());
        });
        if let Some(url) = meta.background {
            loader().request(images::Job { key: crate::image_key(crate::IMG_HERO, 0, 0), url, width: 1920, height: 1080, generation });
        }
    }
    if let Some(status) = status {
        with_ui(|ui| {
            let home = ui.global::<Home>();
            if !home.get_header().is_empty() || !status.is_empty() {
                home.set_status(status.into());
            }
        });
    }
}

fn card(row: &Row, i: usize) -> Card {
    let image = row.images[i].clone();
    Card {
        shelf: row.id,
        idx: i as i32,
        title: row.items[i].name.as_str().into(),
        loaded: image.is_some(),
        image: image.unwrap_or_default(),
    }
}

fn card_size() -> (u32, u32) {
    let mut size = (0, 0);
    with_ui(|ui| {
        let px = (ui.get_card_w() * ui.window().scale_factor()).ceil() as u32;
        let w = px.div_ceil(16) * 16;
        size = (w.max(96), w.max(96) * 3 / 2);
    });
    size
}

/// Metahub serves several sizes; only fetch the bigger one on large cards.
fn poster_url(url: &str, width: u32) -> String {
    if width > 240 { url.replace("/poster/small/", "/poster/medium/") } else { url.to_string() }
}

/// A row reports which cards are in view: load their posters (plus one page
/// of look-ahead) and fetch the next catalog page near the end.
fn on_range(row_id: i32, first: usize, last: usize) {
    let (w, h) = card_size();
    if w == 0 {
        return;
    }
    let more = HOME.with(|state| {
        let mut state = state.borrow_mut();
        let generation = state.generation;
        let Some(row) = state.rows.iter_mut().find(|r| r.id == row_id) else { return None };
        let span = last.saturating_sub(first) + 1;
        let end = (last + span).min(row.items.len());
        for i in first.min(end)..end {
            if row.requested[i] {
                continue;
            }
            row.requested[i] = true;
            if let Some(url) = row.items[i].poster.clone() {
                loader().request(images::Job {
                    key: crate::image_key(crate::IMG_CARD, row_id as u32, i as u32),
                    url: poster_url(&url, w),
                    width: w,
                    height: h,
                    generation,
                });
            }
        }
        (!row.loading && !row.exhausted && !row.items.is_empty() && last + span >= row.items.len())
            .then_some(generation)
    });
    if let Some(generation) = more {
        fetch_page(row_id, generation);
    }
}

pub fn on_card_image(row_id: u32, idx: u32, generation: u64, image: slint::Image) {
    HOME.with(|h| {
        let mut h = h.borrow_mut();
        if h.generation != generation {
            return;
        }
        let Some(row) = h.rows.iter_mut().find(|r| r.id == row_id as i32) else { return };
        let i = idx as usize;
        if i >= row.items.len() {
            return;
        }
        row.images[i] = Some(image);
        let c = card(row, i);
        if i < row.model.row_count() {
            row.model.set_row_data(i, c);
        }
    });
}

pub fn on_hero_image(generation: u64, image: slint::Image) {
    if HOME.with(|h| h.borrow().generation) != generation {
        return;
    }
    with_ui(|ui| {
        let home = ui.global::<Home>();
        home.set_hero_backdrop(image);
        home.set_hero_loaded(true);
    });
}

/// Smoke test helper: the first card of the first loaded row.
pub fn first_card() -> Option<(i32, i32)> {
    HOME.with(|h| h.borrow().rows.iter().find(|r| !r.items.is_empty()).map(|r| (r.id, 0)))
}

pub fn stats() -> (usize, usize) {
    HOME.with(|h| {
        let h = h.borrow();
        (h.rows.iter().filter(|r| !r.items.is_empty()).count(), h.rows.iter().map(|r| r.items.len()).sum())
    })
}

fn continue_shelf() -> Shelf {
    Shelf {
        id: CONTINUE_ID,
        kind: KIND_CONTINUE,
        title: crate::i18n::t("Pokračovať v pozeraní").into(),
        cards: Default::default(),
        loading: false,
    }
}

/// Shows or hides the "Continue watching" row on Home as it fills or empties.
pub fn sync_continue(show: bool) {
    HOME.with(|h| {
        let h = h.borrow();
        if h.tab != "home" || h.model.row_count() == 0 {
            return;
        }
        let at = (0..h.model.row_count()).find(|&i| h.model.row_data(i).is_some_and(|s| s.id == CONTINUE_ID));
        let hero = h.model.row_data(0).is_some_and(|s| s.kind == KIND_HERO);
        match (show, at) {
            (true, None) if hero => h.model.insert(1, continue_shelf()),
            (false, Some(i)) => {
                h.model.remove(i);
            }
            _ => {}
        }
    });
}

/// Decoded poster pixels held by the rows (RGB), for the HUD.
pub fn image_bytes() -> u64 {
    HOME.with(|h| {
        h.borrow()
            .rows
            .iter()
            .flat_map(|r| r.images.iter().flatten())
            .map(|i| {
                let s = i.size();
                s.width as u64 * s.height as u64 * 3
            })
            .sum()
    })
}
