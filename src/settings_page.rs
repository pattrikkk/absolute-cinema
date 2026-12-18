// SPDX-License-Identifier: GPL-3.0-only
//! Settings screen: install and remove addons, plugin repositories and the
//! scrapers in them, and the TMDB key some plugins need.

use crate::{AddonItem, RepoItem, ScraperItem, addons, plugins, store, with_ui};
use slint::{ModelRc, VecModel};
use std::rc::Rc;

pub fn install(ui: &crate::AppWindow) {
    ui.on_open_settings(|| {
        refresh();
        with_ui(|ui| {
            ui.set_settings_status("".into());
            ui.set_tmdb_key(store::get().tmdb_api_key.as_str().into());
            ui.set_page(3);
        });
    });
    ui.on_install_addon(|url| install_addon(url.to_string()));
    ui.on_remove_addon(|idx| {
        let name = store::update(|s| {
            let i = idx as usize;
            (i < s.addons.len()).then(|| s.addons.remove(i).name())
        });
        if let Some(name) = name {
            status(format!("Addon {name} bol odstránený."), false);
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
        let removed = store::update(|s| {
            let i = idx as usize;
            (i < s.plugin_repos.len()).then(|| s.plugin_repos.remove(i))
        });
        if let Some(repo) = removed {
            plugins::remove_code(&repo);
            status(format!("Repozitár {} bol odstránený.", repo.name), false);
        }
        refresh();
    });
    ui.on_toggle_scraper(|repo, idx, enabled| {
        store::update(|s| {
            if let Some(sc) = s.plugin_repos.get_mut(repo as usize).and_then(|r| r.scrapers.get_mut(idx as usize)) {
                sc.enabled = enabled;
            }
        });
    });
    ui.on_save_tmdb_key(|key| {
        store::update(|s| s.tmdb_api_key = key.trim().to_string());
        status("TMDB kľúč bol uložený.".into(), false);
    });
}

fn status(text: String, error: bool) {
    with_ui(|ui| {
        ui.set_settings_status(text.into());
        ui.set_settings_error(error);
    });
}

fn busy(on: bool) {
    with_ui(|ui| ui.set_settings_busy(on));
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
    busy(true);
    status("Inštalujem addon…".into(), false);
    std::thread::spawn(move || {
        let result = addons::install(&input);
        let _ = slint::invoke_from_event_loop(move || {
            busy(false);
            match result {
                Ok(addon) => {
                    let name = addon.name();
                    store::update(|s| match s.addons.iter().position(|a| a.url == addon.url || a.id() == addon.id()) {
                        Some(i) => s.addons[i] = addon,
                        None => s.addons.push(addon),
                    });
                    with_ui(|ui| ui.set_addon_input("".into()));
                    status(format!("Addon {name} je nainštalovaný."), false);
                    refresh();
                }
                Err(e) => status(format!("Addon sa nepodarilo nainštalovať: {e}"), true),
            }
        });
    });
}

fn add_repo(input: String, replace: Option<usize>) {
    if input.trim().is_empty() {
        return;
    }
    busy(true);
    status(if replace.is_some() { "Obnovujem repozitár…" } else { "Sťahujem repozitár a pluginy…" }.into(), false);
    let previous = replace.and_then(|i| store::get().plugin_repos.get(i).cloned());
    std::thread::spawn(move || {
        let result = plugins::fetch_repo(&input, previous.as_ref());
        let _ = slint::invoke_from_event_loop(move || {
            busy(false);
            match result {
                Ok(repo) => {
                    let msg = format!("Repozitár {}: {} pluginov pripravených.", repo.name, repo.scrapers.len());
                    store::update(|s| match s.plugin_repos.iter().position(|r| r.url == repo.url) {
                        Some(i) => s.plugin_repos[i] = repo,
                        None => s.plugin_repos.push(repo),
                    });
                    with_ui(|ui| ui.set_repo_input("".into()));
                    status(msg, false);
                    refresh();
                }
                Err(e) => status(format!("Repozitár sa nepodarilo pridať: {e}"), true),
            }
        });
    });
}
