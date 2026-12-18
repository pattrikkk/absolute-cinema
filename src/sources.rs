// SPDX-License-Identifier: GPL-3.0-only
//! Finds playable streams for a title: asks every installed addon that serves
//! streams and runs every enabled plugin, all in parallel, and reports each
//! source as soon as it answers.

use crate::addons::{self, Stream};
use crate::plugins;
use crate::store::Settings;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Condvar, Mutex};

const MAX_PLUGINS_AT_ONCE: usize = 6;

#[derive(Debug, Clone)]
pub struct Target {
    /// "movie" or "series".
    pub kind: String,
    /// Addon video id: `tt123` or `tt123:1:2`.
    pub video_id: String,
    pub tmdb_id: Option<String>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
}

pub enum Event {
    Found { streams: Vec<Stream>, unsupported: usize },
    Failed { source: String, error: String },
}

/// Number of sources that will report, then each report through `on_event`.
pub fn search(
    settings: &Settings,
    target: Target,
    cancel: Arc<AtomicBool>,
    on_event: impl Fn(Event) + Send + Sync + 'static,
) -> (usize, Option<String>) {
    let on_event = Arc::new(on_event);
    let mut total = 0;
    let mut note = None;

    for addon in settings.addons.iter().filter(|a| a.supports("stream", &target.kind, &target.video_id)) {
        total += 1;
        let (addon, target, on_event) = (addon.clone(), target.clone(), on_event.clone());
        std::thread::spawn(move || {
            on_event(match addons::streams(&addon, &target.kind, &target.video_id) {
                Ok(r) => Event::Found { streams: r.playable, unsupported: r.unsupported },
                Err(error) => Event::Failed { source: addon.name(), error },
            })
        });
    }

    let scrapers: Vec<plugins::Scraper> = settings
        .plugin_repos
        .iter()
        .flat_map(|r| r.scrapers.iter())
        .filter(|s| s.enabled && s.supports(&target.kind))
        .cloned()
        .collect();
    if scrapers.is_empty() {
        return (total, note);
    }
    let key = settings.tmdb_api_key.trim().to_string();
    if target.tmdb_id.is_none() && key.is_empty() {
        note = Some(crate::i18n::t("Pluginy potrebujú TMDB ID; tento titul ho nemá a TMDB kľúč nie je nastavený.").into());
        return (total, note);
    }
    total += scrapers.len();
    let gate = Arc::new((Mutex::new(0usize), Condvar::new()));
    let tmdb = Arc::new(Mutex::new(target.tmdb_id.clone()));
    for scraper in scrapers {
        let (target, on_event, cancel, gate, tmdb, key) =
            (target.clone(), on_event.clone(), cancel.clone(), gate.clone(), tmdb.clone(), key.clone());
        std::thread::spawn(move || {
            {
                let (lock, cv) = &*gate;
                let mut running = lock.lock().unwrap();
                while *running >= MAX_PLUGINS_AT_ONCE {
                    running = cv.wait(running).unwrap();
                }
                *running += 1;
            }
            let result = resolve_tmdb(&tmdb, &target, &key).and_then(|tmdb_id| {
                let req = plugins::Request {
                    tmdb_id,
                    media_type: if target.kind == "series" { "tv".into() } else { "movie".into() },
                    season: target.season,
                    episode: target.episode,
                    tmdb_api_key: key,
                };
                plugins::run_scraper(&scraper, &req, cancel)
            });
            {
                let (lock, cv) = &*gate;
                *lock.lock().unwrap() -= 1;
                cv.notify_one();
            }
            on_event(match result {
                Ok(streams) => Event::Found { streams, unsupported: 0 },
                Err(error) => Event::Failed { source: scraper.name, error },
            });
        });
    }
    (total, note)
}

/// Looks the IMDb id up on TMDB once, shared by all plugin threads.
fn resolve_tmdb(cache: &Mutex<Option<String>>, target: &Target, key: &str) -> Result<String, String> {
    let mut cached = cache.lock().unwrap();
    if let Some(id) = cached.as_ref() {
        return Ok(id.clone());
    }
    let imdb = target.video_id.split(':').next().unwrap_or("");
    let json = addons::get_json(&format!(
        "https://api.themoviedb.org/3/find/{imdb}?external_source=imdb_id&api_key={}",
        addons::encode(key)
    ))
    .map_err(|e| format!("TMDB: {e}"))?;
    let field = if target.kind == "series" { "tv_results" } else { "movie_results" };
    let id = json
        .get(field)
        .and_then(|a| a.get(0))
        .map(|r| addons::text(r, "id"))
        .filter(|s| !s.is_empty())
        .ok_or_else(|| crate::i18n::t("TMDB nepozná tento titul"))?;
    *cached = Some(id.clone());
    Ok(id)
}
