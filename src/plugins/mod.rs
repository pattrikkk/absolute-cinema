// SPDX-License-Identifier: GPL-3.0-only
//! Scraper plugins compatible with Nuvio plugin repositories: a manifest that
//! lists JavaScript scrapers, each exporting `getStreams(tmdbId, type, s, e)`.
//! Repository handling follows Nuvio's PluginRepository; the JS runs in
//! [`runtime`].

pub mod crypto;
pub mod dom;
pub mod runtime;

use crate::addons::{Stream, get_json, text};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

const PLATFORM_TAGS: &[&str] = &["desktop", "windows", "jvm"];
pub const TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Repo {
    pub url: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub scrapers: Vec<Scraper>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Scraper {
    pub id: String,
    pub name: String,
    pub description: String,
    pub version: String,
    pub types: Vec<String>,
    pub enabled: bool,
    pub code_file: String,
}

impl Scraper {
    /// Plugins declare `tv`, older ones `series`.
    pub fn supports(&self, kind: &str) -> bool {
        self.types.is_empty()
            || self.types.iter().any(|t| {
                let t = t.to_lowercase();
                t == kind || (kind == "series" && t == "tv") || (kind == "tv" && t == "series")
            })
    }
}

fn code_dir() -> PathBuf {
    crate::store::data_dir().join("plugins")
}

fn strs(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_lowercase())).collect())
        .unwrap_or_default()
}

fn supported_here(s: &Value) -> bool {
    let supported = strs(s.get("supportedPlatforms"));
    let disabled = strs(s.get("disabledPlatforms"));
    if !supported.is_empty() && !PLATFORM_TAGS.iter().any(|t| supported.iter().any(|s| s == t)) {
        return false;
    }
    !PLATFORM_TAGS.iter().any(|t| disabled.iter().any(|d| d == t))
}

/// Downloads a repository manifest and all of its scrapers. Enabled flags of
/// scrapers already known (same id) are kept, so this also serves as refresh.
pub fn fetch_repo(input: &str, previous: Option<&Repo>) -> Result<Repo, String> {
    let mut url = input.trim().to_string();
    if !url.starts_with("http://") && !url.starts_with("https://") {
        url = format!("https://{url}");
    }
    if !url.split('?').next().unwrap_or("").ends_with(".json") {
        url = format!("{}/manifest.json", url.trim_end_matches('/'));
    }
    let manifest = get_json(&url)?;
    let list = manifest
        .get("scrapers")
        .and_then(Value::as_array)
        .ok_or_else(|| crate::i18n::t("Toto nie je repozitár pluginov (chýba zoznam scrapers)."))?;
    let base = url.split('?').next().unwrap_or("").trim_end_matches("/manifest.json").to_string();
    let base = base.rsplit_once('/').filter(|_| base.ends_with(".json")).map_or(base.clone(), |(b, _)| b.to_string());
    let _ = std::fs::create_dir_all(code_dir());

    let mut scrapers = Vec::new();
    let mut errors = Vec::new();
    for s in list.iter().filter(|s| supported_here(s)) {
        let id = text(s, "id");
        let filename = text(s, "filename");
        if id.is_empty() || filename.is_empty() {
            continue;
        }
        let code_url = if filename.starts_with("http://") || filename.starts_with("https://") {
            filename.clone()
        } else {
            format!("{base}/{}", filename.trim_start_matches('/'))
        };
        let code = match crate::addons::agent().get(&code_url).call() {
            Ok(mut r) => match r.body_mut().with_config().limit(8 * 1024 * 1024).read_to_string() {
                Ok(c) => c,
                Err(e) => {
                    errors.push(format!("{id}: {e}"));
                    continue;
                }
            },
            Err(e) => {
                errors.push(format!("{id}: {e}"));
                continue;
            }
        };
        let full_id = format!("{}:{id}", url.to_lowercase());
        let code_file = format!("{}.js", hex::encode(&crypto::digest("SHA256", full_id.as_bytes()).unwrap_or_default()[..12]));
        std::fs::write(code_dir().join(&code_file), code).map_err(|e| e.to_string())?;
        let was = previous.and_then(|p| p.scrapers.iter().find(|x| x.id == id));
        scrapers.push(Scraper {
            id,
            name: Some(text(s, "name")).filter(|n| !n.is_empty()).unwrap_or_else(|| text(s, "id")),
            description: text(s, "description"),
            version: text(s, "version"),
            types: strs(s.get("supportedTypes")),
            enabled: was.map_or(s.get("enabled").and_then(Value::as_bool).unwrap_or(true), |w| w.enabled),
            code_file,
        });
    }
    if scrapers.is_empty() {
        return Err(if errors.is_empty() {
            crate::i18n::t("Repozitár neobsahuje žiadne pluginy pre desktop.")
        } else {
            crate::i18n::tf("Pluginy sa nepodarilo stiahnuť: {}", &[&errors.join("; ")])
        });
    }
    Ok(Repo {
        url,
        name: Some(text(&manifest, "name")).filter(|n| !n.is_empty()).unwrap_or_else(|| "Repozitár".into()),
        version: text(&manifest, "version"),
        description: text(&manifest, "description"),
        scrapers,
    })
}

pub fn remove_code(repo: &Repo) {
    for s in &repo.scrapers {
        let _ = std::fs::remove_file(code_dir().join(&s.code_file));
    }
}

pub struct Request {
    pub tmdb_id: String,
    /// "movie" or "tv", as Nuvio passes it to plugins.
    pub media_type: String,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub tmdb_api_key: String,
}

/// Runs one scraper and converts its results.
pub fn run_scraper(scraper: &Scraper, req: &Request, cancel: Arc<AtomicBool>) -> Result<Vec<Stream>, String> {
    let code = std::fs::read_to_string(code_dir().join(&scraper.code_file))
        .map_err(|_| "kód pluginu chýba, obnov repozitár".to_string())?;
    // Same mapping as Nuvio's jsPluginMediaType.
    let media_type = if req.media_type == "tv"
        && req.season.is_some()
        && req.episode.is_some()
        && scraper.types.iter().any(|t| t == "series")
    {
        "series"
    } else {
        req.media_type.as_str()
    };
    let raw = runtime::run(
        &runtime::Job {
            scraper_id: &scraper.id,
            code: &code,
            settings_json: "{}",
            tmdb_api_key: &req.tmdb_api_key,
            tmdb_id: &req.tmdb_id,
            media_type,
            season: req.season,
            episode: req.episode,
            cancel: Some(cancel),
        },
        TIMEOUT,
    )?;
    let json: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    Ok(json.as_array().into_iter().flatten().filter_map(|v| parse_result(v, &scraper.name)).collect())
}

fn parse_result(v: &Value, plugin: &str) -> Option<Stream> {
    let url = match v.get("url") {
        Some(Value::String(s)) => s.clone(),
        Some(o @ Value::Object(_)) => text(o, "url"),
        _ => return None,
    };
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return None;
    }
    let name = Some(text(v, "name")).filter(|s| !s.is_empty()).unwrap_or_else(|| text(v, "title"));
    let title = Some(text(v, "title")).filter(|s| !s.is_empty() && *s != name).unwrap_or_default();
    let mut heading = vec![];
    for k in ["quality", "provider"] {
        let t = text(v, k);
        if !t.is_empty() {
            heading.push(t);
        }
    }
    if heading.is_empty() {
        heading.push(name.lines().next().unwrap_or("Stream").to_string());
    }
    let mut detail = vec![];
    if !title.is_empty() {
        detail.push(title);
    } else if !name.is_empty() && !heading.contains(&name) {
        detail.push(name);
    }
    let extras: Vec<String> = ["size", "language", "type"].iter().map(|k| text(v, k)).filter(|s| !s.is_empty()).collect();
    if !extras.is_empty() {
        detail.push(extras.join(" · "));
    }
    let headers = v
        .get("headers")
        .and_then(Value::as_object)
        .map(|o| o.iter().filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string()))).collect())
        .unwrap_or_default();
    let subtitles = v
        .get("subtitles")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|s| {
            let u = text(s, "url");
            u.starts_with("http").then(|| (u, Some(text(s, "language"))
                .filter(|l| !l.is_empty())
                .unwrap_or_else(|| text(s, "name"))))
        })
        .collect();
    Some(Stream {
        source: plugin.to_string(),
        title: heading.join(" · "),
        detail: detail.join("\n"),
        url,
        headers,
        subtitles,
    })
}
