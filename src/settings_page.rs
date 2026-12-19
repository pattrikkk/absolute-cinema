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

pub fn install(ui: &crate::AppWindow) {
    {
        let s = store::get();
        ui.set_download_limit(s.download_limit);
        let mb = if s.cache_mb == 0 { 160 } else { s.cache_mb };
        ui.set_cache_index(store::CACHE_CHOICES.iter().position(|c| *c == mb).unwrap_or(1) as i32);
    }
    ui.on_set_download_limit(|i| {
        store::update(|s| s.download_limit = i);
        crate::throttle::apply_settings();
        with_ui(|ui| ui.set_download_limit(i));
    });
    ui.on_set_cache_index(|i| {
        store::update(|s| s.cache_mb = store::CACHE_CHOICES.get(i as usize).copied().unwrap_or(160));
        crate::throttle::apply_settings();
        with_ui(|ui| ui.set_cache_index(i));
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
