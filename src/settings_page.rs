// SPDX-License-Identifier: GPL-3.0-only
//! Settings screen: theme, addons, plugin repositories and the scrapers in
//! them, and the TMDB key some plugins need.
//!
//! Feedback follows Material 3: errors stay next to the field they belong to,
//! confirmations are a brief snackbar, and removals can be undone from it.

use crate::addons::Addon;
use crate::plugins::Repo;
use crate::{AddonItem, RepoItem, ScraperItem, addons, plugins, store, with_ui};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// A removal that can still be undone from the snackbar.
enum Removed {
    Addon(usize, Addon),
    Repo(usize, Repo),
    Continue(crate::history::Entry),
}

/// Snackbar with Undo for a title removed from Continue watching.
pub fn snack_undo_continue(entry: crate::history::Entry, text: String) {
    set_undo(Removed::Continue(entry));
    snack(text, "Späť");
}

thread_local! {
    static UNDO: RefCell<Option<Removed>> = const { RefCell::new(None) };
    /// Page to return to when leaving Settings.
    static RETURN_PAGE: Cell<i32> = const { Cell::new(0) };
    /// Whether sources changed while Settings was open.
    static CHANGED: Cell<bool> = const { Cell::new(false) };
}

/// Languages offered for the preferred audio ("" = none).
const AUDIO_LANGS: [&str; 13] = ["", "sk", "cs", "en", "de", "hu", "pl", "fr", "es", "it", "ru", "uk", "pt"];

fn show_audio_langs(ui: &crate::AppWindow) {
    let s = crate::store::get();
    let options: Vec<crate::LangChip> = AUDIO_LANGS
        .iter()
        .map(|c| crate::LangChip {
            code: (*c).into(),
            label: if c.is_empty() { crate::i18n::t("Žiadny").into() } else { crate::tracks::language(c).into() },
            count: 0,
        })
        .collect();
    ui.set_audio_lang_options(ModelRc::new(VecModel::from(options)));
    ui.set_audio_primary(s.audio_primary.as_str().into());
    ui.set_audio_secondary(s.audio_secondary.as_str().into());
    let label = |c: &str| if c.is_empty() { crate::i18n::t("Žiadny").to_string() } else { crate::tracks::language(c) };
    ui.set_audio_primary_label(label(&s.audio_primary).into());
    ui.set_audio_secondary_label(label(&s.audio_secondary).into());
}

pub fn install(ui: &crate::AppWindow) {
    show_audio_langs(ui);
    ui.on_pick_audio_lang(|slot, code| {
        let code = code.to_string();
        crate::store::update(|s| {
            if slot == 1 {
                s.audio_primary = code.clone();
                if s.audio_secondary == code {
                    s.audio_secondary.clear();
                }
            } else {
                s.audio_secondary = if s.audio_primary == code { String::new() } else { code.clone() };
            }
        });
        crate::with_ui(show_audio_langs);
        crate::details::refilter_now();
    });
    ui.set_steady_fps(!crate::store::get().variable_fps);
    crate::perf::set_steady(!crate::store::get().variable_fps);
    ui.on_set_steady_fps(|on| {
        crate::store::update(|s| s.variable_fps = !on);
        crate::perf::set_steady(on);
        crate::with_ui(|ui| ui.set_steady_fps(on));
    });
    show_network(ui);
    ui.on_speed_accepted(|text| {
        match number(&text) {
            Some(v) if v > 0.0 => {
                store::update(|s| {
                    let per_unit = if s.download_unit == 1 { 8000.0 } else { 1000.0 };
                    s.download_limit = 2;
                    s.download_kbps = (v * per_unit).clamp(500.0, 10_000_000.0) as u64;
                });
                network_changed(None, None);
            }
            // The mode's own name (unchanged text) is fine.
            _ if text.trim() == speed_text(&store::snapshot()) => network_changed(None, None),
            _ => network_changed(Some(crate::i18n::t("Zadaj číslo, napr. 25").into()), None),
        }
    });
    ui.on_pick_speed(|i| {
        store::update(|s| match i {
            0 | 1 => {
                s.download_unit = i;
                if s.download_limit != 2 {
                    s.download_limit = 2;
                    if s.download_kbps == 0 {
                        s.download_kbps = 50_000;
                    }
                }
            }
            2 => s.download_limit = 0,
            _ => s.download_limit = 1,
        });
        network_changed(None, None);
    });
    ui.on_cache_accepted(|text| match number(&text) {
        Some(v) if v > 0.0 => {
            store::update(|s| {
                let mb = if s.cache_unit == 1 { v * 1000.0 } else { v };
                s.cache_mb = mb.clamp(50.0, 20_000.0).round() as u32;
            });
            network_changed(None, None);
        }
        _ => network_changed(None, Some(crate::i18n::t("Zadaj číslo, napr. 400").into())),
    });
    ui.on_pick_cache_unit(|i| {
        store::update(|s| s.cache_unit = i);
        network_changed(None, None);
    });
    // The expand button is hidden for now, so the rail always starts collapsed.
    ui.set_rail_expanded(false);
    ui.on_set_rail_expanded(|expanded| {
        store::update(|s| s.rail_expanded = expanded);
        with_ui(|ui| ui.set_rail_expanded(expanded));
    });
    ui.on_open_settings(open);
    ui.global::<crate::Home>().on_open_settings(open);
    ui.on_install_addon(|url| install_addon(url.to_string()));
    // Lists on screen come from this window's copy of the settings; match by
    // URL, since update() re-reads the file and another window may have
    // reordered it.
    ui.on_remove_addon(|idx| {
        let url = store::get().addons.get(idx as usize).map(|a| a.url.clone());
        let removed = url.and_then(|url| {
            store::update(|s| {
                let i = s.addons.iter().position(|a| a.url == url)?;
                Some((i, s.addons.remove(i)))
            })
        });
        if let Some((i, addon)) = removed {
            let name = addon.name();
            set_undo(Removed::Addon(i, addon));
            snack(crate::i18n::tf("Addon {} bol odstránený.", &[&name]), "Späť");
            changed();
        }
        refresh();
    });
    ui.on_add_repo(|url| add_repo(url.to_string(), None));
    ui.on_refresh_repo(|idx| {
        let url = store::get().plugin_repos.get(idx as usize).map(|r| r.url.clone());
        if let Some(url) = url {
            add_repo(url, Some(idx as usize));
        }
    });
    ui.on_remove_repo(|idx| {
        let url = store::get().plugin_repos.get(idx as usize).map(|r| r.url.clone());
        let removed = url.and_then(|url| {
            store::update(|s| {
                let i = s.plugin_repos.iter().position(|r| r.url == url)?;
                Some((i, s.plugin_repos.remove(i)))
            })
        });
        if let Some((i, repo)) = removed {
            // The plugin code stays on disk until the undo window closes.
            let name = repo.name.clone();
            set_undo(Removed::Repo(i, repo));
            snack(crate::i18n::tf("Repozitár {} bol odstránený.", &[&name]), "Späť");
            changed();
        }
        refresh();
    });
    ui.on_toggle_scraper(|repo, idx, enabled| {
        let url = store::get().plugin_repos.get(repo as usize).map(|r| r.url.clone());
        store::update(|s| {
            let r = s.plugin_repos.iter_mut().find(|r| Some(&r.url) == url.as_ref());
            if let Some(sc) = r.and_then(|r| r.scrapers.get_mut(idx as usize)) {
                sc.enabled = enabled;
            }
        });
        changed();
    });
    ui.on_save_tmdb_key(|key| {
        store::update(|s| s.tmdb_api_key = key.trim().to_string());
        snack(crate::i18n::t("TMDB kľúč bol uložený.").into(), "");
        changed();
    });
    ui.on_snack_action_clicked(undo);
    ui.on_import_nuvio_sources(import_nuvio_sources);
    ui.on_import_nuvio(|| {
        with_ui(|ui| {
            ui.set_import_busy(true);
            ui.set_import_status("".into());
        });
        std::thread::spawn(|| {
            let r = crate::history::import_nuvio();
            let _ = slint::invoke_from_event_loop(move || imported("Nuvio", r));
        });
    });
    ui.on_import_stremio(|email, password| {
        let (email, password) = (email.trim().to_string(), password.to_string());
        if email.is_empty() || password.is_empty() {
            with_ui(|ui| ui.set_import_status(crate::i18n::t("Zadaj e-mail a heslo k účtu Stremio.").into()));
            return;
        }
        with_ui(|ui| {
            ui.set_import_busy(true);
            ui.set_import_status("".into());
        });
        std::thread::spawn(move || {
            let r = crate::history::import_stremio(&email, &password);
            let _ = slint::invoke_from_event_loop(move || imported("Stremio", r));
        });
    });
    ui.on_snack_closed(finalize);
}

/// Opens Settings, remembering where to go back to.
pub fn open() {
    let page = crate::with_page();
    if page != 3 {
        RETURN_PAGE.with(|r| r.set(page));
        CHANGED.with(|c| c.set(false));
    }
    refresh();
    with_ui(|ui| {
        ui.set_addon_error("".into());
        ui.set_repo_error("".into());
        ui.set_tmdb_key(store::get().tmdb_api_key.as_str().into());
        ui.set_page(3);
    });
}

/// Page to return to from Settings, and whether sources changed meanwhile.
pub fn leave() -> (i32, bool) {
    (RETURN_PAGE.with(Cell::get), CHANGED.with(|c| c.replace(false)))
}

fn changed() {
    CHANGED.with(|c| c.set(true));
}

/// Shows a snackbar; an empty action means none.
pub fn snack(text: String, action: &str) {
    with_ui(|ui| {
        ui.set_snack_text(text.into());
        ui.set_snack_action(crate::i18n::t(action).into());
        ui.set_snack_serial(ui.get_snack_serial().wrapping_add(1));
    });
}

fn set_undo(removed: Removed) {
    finalize();
    UNDO.with(|u| *u.borrow_mut() = Some(removed));
}

fn undo() {
    let Some(removed) = UNDO.with(|u| u.borrow_mut().take()) else { return };
    let removed = match removed {
        Removed::Continue(e) => {
            crate::history::restore(e);
            crate::continue_watching::refresh();
            return;
        }
        other => other,
    };
    store::update(|s| match removed {
        Removed::Addon(i, addon) => s.addons.insert(i.min(s.addons.len()), addon),
        Removed::Repo(i, repo) => s.plugin_repos.insert(i.min(s.plugin_repos.len()), repo),
        Removed::Continue(_) => {}
    });
    changed();
    refresh();
}

/// Makes the last removal permanent (deletes a removed repository's code).
pub fn finalize() {
    if let Some(Removed::Repo(_, repo)) = UNDO.with(|u| u.borrow_mut().take()) {
        plugins::remove_code(&repo);
    }
}

pub fn refresh() {
    let s = store::snapshot();
    let addons: Vec<AddonItem> = s
        .addons
        .iter()
        .enumerate()
        .map(|(i, a)| {
            let version = a.version();
            AddonItem {
                idx: i as i32,
                name: if version.is_empty() { a.name().into() } else { format!("{}  ·  v{version}", a.name()).into() },
                desc: a.description().into(),
                url: a.url.as_str().into(),
            }
        })
        .collect();
    let repos: Vec<RepoItem> = s
        .plugin_repos
        .iter()
        .enumerate()
        .map(|(ri, r)| {
            let scrapers: Vec<ScraperItem> = r
                .scrapers
                .iter()
                .enumerate()
                .map(|(si, sc)| {
                    let mut desc = vec![];
                    if !sc.version.is_empty() {
                        desc.push(format!("v{}", sc.version));
                    }
                    if !sc.types.is_empty() {
                        desc.push(sc.types.join(", "));
                    }
                    if !sc.description.is_empty() {
                        desc.push(sc.description.clone());
                    }
                    ScraperItem {
                        repo: ri as i32,
                        idx: si as i32,
                        name: sc.name.as_str().into(),
                        desc: desc.join("  ·  ").into(),
                        enabled: sc.enabled,
                    }
                })
                .collect();
            RepoItem {
                idx: ri as i32,
                name: format!("{}  ·  {} pluginov", r.name, r.scrapers.len()).into(),
                desc: r.description.as_str().into(),
                url: r.url.as_str().into(),
                scrapers: ModelRc::from(Rc::new(VecModel::from(scrapers))),
            }
        })
        .collect();
    with_ui(|ui| {
        ui.set_addons(ModelRc::from(Rc::new(VecModel::from(addons))));
        ui.set_repos(ModelRc::from(Rc::new(VecModel::from(repos))));
    });
}

/// A number typed by hand ("25", "2,5", "1.5 GB").
fn number(text: &str) -> Option<f64> {
    let t: String = text.trim().chars().take_while(|c| c.is_ascii_digit() || *c == '.' || *c == ',').collect();
    t.replace(',', ".").parse().ok()
}

fn trim_num(v: f64) -> String {
    let s = format!("{v:.1}");
    s.strip_suffix(".0").map(str::to_string).unwrap_or(s)
}

fn speed_text(s: &store::Settings) -> String {
    match s.download_limit {
        0 => crate::i18n::t("Bez limitu").into(),
        1 => crate::i18n::t("Šetriť linku").into(),
        _ => trim_num(s.download_kbps as f64 / if s.download_unit == 1 { 8000.0 } else { 1000.0 }),
    }
}

fn show_network(ui: &crate::AppWindow) {
    let s = store::snapshot();
    ui.set_download_limit(s.download_limit);
    ui.set_speed_unit(s.download_unit);
    ui.set_cache_unit(s.cache_unit);
    ui.set_dl_text(speed_text(&s).into());
    let mb = if s.cache_mb == 0 { 160 } else { s.cache_mb } as f64;
    ui.set_cache_text(if s.cache_unit == 1 { trim_num(mb / 1000.0) } else { trim_num(mb) }.into());
}

fn network_changed(speed_error: Option<String>, cache_error: Option<String>) {
    crate::throttle::apply_settings();
    with_ui(|ui| {
        if speed_error.is_none() && cache_error.is_none() {
            show_network(ui);
        }
        ui.set_speed_error(speed_error.unwrap_or_default().into());
        ui.set_cache_error(cache_error.unwrap_or_default().into());
    });
}

fn install_addon(input: String) {
    if input.trim().is_empty() {
        return;
    }
    with_ui(|ui| {
        ui.set_addon_busy(true);
        ui.set_addon_error("".into());
    });
    std::thread::spawn(move || {
        let result = addons::install(&input);
        let _ = slint::invoke_from_event_loop(move || {
            with_ui(|ui| ui.set_addon_busy(false));
            match result {
                Ok(addon) => {
                    let name = addon.name();
                    store::update(|s| match s.addons.iter().position(|a| a.url == addon.url || a.id() == addon.id()) {
                        Some(i) => s.addons[i] = addon,
                        None => s.addons.push(addon),
                    });
                    with_ui(|ui| ui.set_addon_input("".into()));
                    snack(crate::i18n::tf("Addon {} je nainštalovaný.", &[&name]), "");
                    changed();
                    refresh();
                }
                Err(e) => with_ui(|ui| {
                    ui.set_addon_error(crate::i18n::tf("Addon sa nepodarilo nainštalovať: {}. Skontroluj URL a pripojenie.", &[&e]).into())
                }),
            }
        });
    });
}

/// Installs Nuvio's addons and plugin repositories (already installed ones
/// are refreshed, nothing is removed).
fn import_nuvio_sources() {
    with_ui(|ui| {
        ui.set_addon_busy(true);
        ui.set_addon_error("".into());
    });
    std::thread::spawn(|| {
        let result = crate::history::nuvio_sources().map(|(addon_urls, repo_urls)| {
            let mut failed = 0;
            let addons: Vec<_> = addon_urls.iter().filter_map(|u| addons::install(u).map_err(|_| failed += 1).ok()).collect();
            let repos: Vec<_> = repo_urls.iter().filter_map(|u| plugins::fetch_repo(u, None).map_err(|_| failed += 1).ok()).collect();
            (addons, repos, failed)
        });
        let _ = slint::invoke_from_event_loop(move || {
            with_ui(|ui| ui.set_addon_busy(false));
            match result {
                Ok((addons, repos, failed)) => {
                    let (na, nr) = (addons.len(), repos.len());
                    store::update(|s| {
                        for addon in addons {
                            match s.addons.iter().position(|a| a.url == addon.url || a.id() == addon.id()) {
                                Some(i) => s.addons[i] = addon,
                                None => s.addons.push(addon),
                            }
                        }
                        for repo in repos {
                            match s.plugin_repos.iter().position(|r| r.url == repo.url) {
                                Some(i) => s.plugin_repos[i] = repo,
                                None => s.plugin_repos.push(repo),
                            }
                        }
                    });
                    let mut msg = crate::i18n::tf("Z Nuvio: {} addonov, {} repozitárov pluginov.", &[&na, &nr]);
                    if failed > 0 {
                        msg = format!("{msg} {}", crate::i18n::tf("{} sa nepodarilo načítať.", &[&failed]));
                    }
                    snack(msg, "");
                    changed();
                    refresh();
                }
                Err(e) => with_ui(|ui| ui.set_addon_error(e.into())),
            }
        });
    });
}

fn add_repo(input: String, replace: Option<usize>) {
    if input.trim().is_empty() {
        return;
    }
    with_ui(|ui| {
        ui.set_repo_busy(true);
        ui.set_repo_error("".into());
    });
    let previous = replace.and_then(|i| store::get().plugin_repos.get(i).cloned());
    std::thread::spawn(move || {
        let result = plugins::fetch_repo(&input, previous.as_ref());
        let _ = slint::invoke_from_event_loop(move || {
            with_ui(|ui| ui.set_repo_busy(false));
            match result {
                Ok(repo) => {
                    let msg = crate::i18n::tf("Repozitár {}: {} pluginov pripravených.", &[&repo.name, &repo.scrapers.len()]);
                    store::update(|s| match s.plugin_repos.iter().position(|r| r.url == repo.url) {
                        Some(i) => s.plugin_repos[i] = repo,
                        None => s.plugin_repos.push(repo),
                    });
                    if replace.is_none() {
                        with_ui(|ui| ui.set_repo_input("".into()));
                    }
                    snack(msg, "");
                    changed();
                    refresh();
                }
                Err(e) => {
                    let what = crate::i18n::t(if replace.is_some() { "obnoviť" } else { "pridať" });
                    with_ui(|ui| ui.set_repo_error(crate::i18n::tf("Repozitár sa nepodarilo {}: {}", &[&what, &e]).into()));
                }
            }
        });
    });
}

/// Result of a history import, shown under the import buttons.
fn imported(from: &str, result: Result<(usize, usize), String>) {
    let text = match result {
        Ok((titles, watched)) => {
            crate::continue_watching::refresh();
            crate::details::refresh_progress();
            crate::i18n::tf("Import z {} hotový: {} rozpozeraných titulov, {} videných videí.", &[&from, &titles, &watched])
        }
        Err(e) => e,
    };
    with_ui(|ui| {
        ui.set_import_busy(false);
        // The password is not kept anywhere.
        ui.set_stremio_password("".into());
        ui.set_import_status(text.into());
    });
}
