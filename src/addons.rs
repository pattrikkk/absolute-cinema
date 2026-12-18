// SPDX-License-Identifier: GPL-3.0-only
//! Addons speaking the open Stremio addon protocol: a `manifest.json` that
//! declares catalogs and resources, then `/{resource}/{type}/{id}[/{extra}].json`.
//! Cinemeta (public metadata) is installed by default; users add others by URL.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::OnceLock;
use std::time::Duration;

pub const CINEMETA: &str = "https://v3-cinemeta.strem.io";
pub const PAGE_SIZE: usize = 50;

pub fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(20)))
            .user_agent("AbsoluteCinema/0.1")
            .build()
            .into()
    })
}

pub fn get_json(url: &str) -> Result<Value, String> {
    let body = agent()
        .get(url)
        .call()
        .map_err(|e| e.to_string())?
        .body_mut()
        .with_config()
        .limit(16 * 1024 * 1024)
        .read_to_string()
        .map_err(|e| e.to_string())?;
    serde_json::from_str(&body).map_err(|e| crate::i18n::tf("neplatná odpoveď: {}", &[&e]))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Addon {
    /// Transport URL without the trailing `/manifest.json`.
    pub url: String,
    pub manifest: Value,
}

#[derive(Debug, Clone)]
pub struct CatalogDef {
    pub addon_url: String,
    pub addon_name: String,
    pub kind: String,
    pub id: String,
    pub name: String,
    pub required: Vec<String>,
    pub supports_search: bool,
    pub genres: Vec<String>,
}

/// Accepts `stremio://`, a bare host, or a URL with or without `/manifest.json`.
pub fn normalize_url(input: &str) -> String {
    let mut s = input.trim().to_string();
    if let Some(rest) = s.strip_prefix("stremio://") {
        s = format!("https://{rest}");
    }
    if !s.starts_with("http://") && !s.starts_with("https://") {
        s = format!("https://{s}");
    }
    let s = s.split('?').next().unwrap_or("").trim_end_matches('/');
    s.strip_suffix("/manifest.json").unwrap_or(s).trim_end_matches('/').to_string()
}

pub fn install(input: &str) -> Result<Addon, String> {
    let url = normalize_url(input);
    let manifest = get_json(&format!("{url}/manifest.json"))?;
    if manifest.get("id").and_then(Value::as_str).is_none() {
        return Err(crate::i18n::t("Toto nie je manifest addonu (chýba id).").into());
    }
    Ok(Addon { url, manifest })
}

fn strs(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default()
}

impl Addon {
    pub fn id(&self) -> String {
        text(&self.manifest, "id")
    }
    pub fn name(&self) -> String {
        Some(text(&self.manifest, "name")).filter(|s| !s.is_empty()).unwrap_or_else(|| self.id())
    }
    pub fn version(&self) -> String {
        text(&self.manifest, "version")
    }
    pub fn description(&self) -> String {
        text(&self.manifest, "description")
    }

    pub fn catalogs(&self) -> Vec<CatalogDef> {
        let mut out = Vec::new();
        for c in self.manifest.get("catalogs").and_then(Value::as_array).into_iter().flatten() {
            let (kind, id) = (text(c, "type"), text(c, "id"));
            if id.is_empty() || !(kind == "movie" || kind == "series") {
                continue;
            }
            let mut required = strs(c.get("extraRequired"));
            let mut supports_search = strs(c.get("extraSupported")).iter().any(|e| e == "search");
            let mut genres = Vec::new();
            for e in c.get("extra").and_then(Value::as_array).into_iter().flatten() {
                let name = text(e, "name");
                if e.get("isRequired").and_then(Value::as_bool) == Some(true) && !required.contains(&name) {
                    required.push(name.clone());
                }
                if name == "search" {
                    supports_search = true;
                }
                if name == "genre" {
                    genres = strs(e.get("options"));
                }
            }
            out.push(CatalogDef {
                addon_url: self.url.clone(),
                addon_name: self.name(),
                kind,
                id,
                name: text(c, "name"),
                required,
                supports_search,
                genres,
            });
        }
        out
    }

    /// Whether the addon serves `resource` for this type and id.
    pub fn supports(&self, resource: &str, kind: &str, id: &str) -> bool {
        let top_types = strs(self.manifest.get("types"));
        let top_prefixes = strs(self.manifest.get("idPrefixes"));
        for r in self.manifest.get("resources").and_then(Value::as_array).into_iter().flatten() {
            let (name, types, prefixes) = match r {
                Value::String(s) => (s.clone(), top_types.clone(), top_prefixes.clone()),
                Value::Object(_) => {
                    let t = r.get("types").map(|t| strs(Some(t))).unwrap_or_else(|| top_types.clone());
                    let p = r.get("idPrefixes").map(|p| strs(Some(p))).unwrap_or_else(|| top_prefixes.clone());
                    (text(r, "name"), t, p)
                }
                _ => continue,
            };
            if name == resource
                && (types.is_empty() || types.iter().any(|t| t == kind))
                && (prefixes.is_empty() || prefixes.iter().any(|p| id.starts_with(p.as_str())))
            {
                return true;
            }
        }
        false
    }
}

pub fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

// ------------------------------------------------------------------ Catalogs

#[derive(Debug, Clone, Default)]
pub struct Meta {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub poster: Option<String>,
    pub background: Option<String>,
    pub description: String,
    pub year: String,
    pub rating: String,
    pub runtime: String,
    pub genres: Vec<String>,
}

pub fn catalog(
    addon_url: &str,
    kind: &str,
    id: &str,
    extra: &[(&str, String)],
) -> Result<Vec<Meta>, String> {
    let extra: Vec<String> = extra
        .iter()
        .filter(|(_, v)| !v.is_empty() && v != "0")
        .map(|(k, v)| format!("{k}={}", encode(v)))
        .collect();
    let suffix = if extra.is_empty() { String::new() } else { format!("/{}", extra.join("&")) };
    let json = get_json(&format!("{addon_url}/catalog/{kind}/{}{suffix}.json", encode(id)))
        .map_err(|e| crate::i18n::tf("Katalóg sa nepodarilo načítať: {}", &[&e]))?;
    let metas = json.get("metas").and_then(Value::as_array).cloned().unwrap_or_default();
    Ok(metas.iter().filter_map(|m| parse_meta(m, kind)).collect())
}

pub fn text(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn parse_meta(v: &Value, kind: &str) -> Option<Meta> {
    let name = text(v, "name");
    let id = text(v, "id");
    if name.is_empty() || id.is_empty() {
        return None;
    }
    let opt = |k: &str| Some(text(v, k)).filter(|s| s.starts_with("http"));
    let year = Some(text(v, "releaseInfo")).filter(|s| !s.is_empty()).unwrap_or_else(|| text(v, "year"));
    Some(Meta {
        id,
        kind: Some(text(v, "type")).filter(|t| !t.is_empty()).unwrap_or_else(|| kind.to_string()),
        name,
        poster: opt("poster"),
        background: opt("background"),
        description: text(v, "description"),
        year,
        rating: text(v, "imdbRating"),
        runtime: text(v, "runtime"),
        genres: strs(v.get("genres").or(v.get("genre"))).into_iter().take(3).collect(),
    })
}

// ---------------------------------------------------------------- Meta detail

#[derive(Debug, Clone, Default)]
pub struct Episode {
    pub id: String,
    pub season: u32,
    pub episode: u32,
    pub title: String,
    pub overview: String,
    pub released: String,
    /// Still image of the episode (Cinemeta: `thumbnail`).
    pub thumbnail: String,
}

#[derive(Debug, Clone, Default)]
pub struct Detail {
    pub meta: Meta,
    pub tmdb_id: Option<String>,
    pub episodes: Vec<Episode>,
}

pub fn detail(addons: &[Addon], kind: &str, id: &str) -> Result<Detail, String> {
    let mut last_err = crate::i18n::t("Žiadny addon neposkytuje detail pre tento titul.");
    for addon in addons.iter().filter(|a| a.supports("meta", kind, id)) {
        match get_json(&format!("{}/meta/{kind}/{}.json", addon.url, encode(id))) {
            Ok(json) => {
                let Some(m) = json.get("meta") else { continue };
                let Some(meta) = parse_meta(m, kind) else { continue };
                let tmdb_id = Some(text(m, "moviedb_id")).filter(|s| !s.is_empty() && s != "0");
                let mut episodes: Vec<Episode> = m
                    .get("videos")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|v| {
                        let season = v.get("season").and_then(Value::as_u64)? as u32;
                        let episode = v.get("episode").or(v.get("number")).and_then(Value::as_u64)? as u32;
                        Some(Episode {
                            id: Some(text(v, "id")).filter(|s| !s.is_empty()).unwrap_or_else(|| format!("{id}:{season}:{episode}")),
                            season,
                            episode,
                            title: Some(text(v, "name")).filter(|s| !s.is_empty()).unwrap_or_else(|| text(v, "title")),
                            overview: Some(text(v, "overview")).filter(|s| !s.is_empty()).unwrap_or_else(|| text(v, "description")),
                            released: text(v, "released").chars().take(10).collect(),
                            thumbnail: text(v, "thumbnail"),
                        })
                    })
                    .collect();
                episodes.sort_by_key(|e| (e.season, e.episode));
                return Ok(Detail { meta, tmdb_id, episodes });
            }
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

// -------------------------------------------------------------------- Streams

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Stream {
    pub source: String,
    pub title: String,
    pub detail: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub subtitles: Vec<(String, String)>,
}

pub struct AddonStreams {
    pub playable: Vec<Stream>,
    /// Torrent (infoHash) or external-link results that this player cannot open.
    pub unsupported: usize,
}

pub fn streams(addon: &Addon, kind: &str, video_id: &str) -> Result<AddonStreams, String> {
    let json = get_json(&format!("{}/stream/{kind}/{}.json", addon.url, encode(video_id)))?;
    let mut playable = Vec::new();
    let mut unsupported = 0;
    for s in json.get("streams").and_then(Value::as_array).into_iter().flatten() {
        let url = text(s, "url");
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            unsupported += 1;
            continue;
        }
        let name = text(s, "name");
        let desc = Some(text(s, "description")).filter(|d| !d.is_empty()).unwrap_or_else(|| text(s, "title"));
        let (title, detail) = if name.is_empty() {
            let mut lines = desc.lines();
            (lines.next().unwrap_or("Stream").to_string(), lines.collect::<Vec<_>>().join("\n"))
        } else {
            (name.replace('\n', " · "), desc)
        };
        let headers = s
            .pointer("/behaviorHints/proxyHeaders/request")
            .and_then(Value::as_object)
            .map(|o| o.iter().filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string()))).collect())
            .unwrap_or_default();
        let subtitles = s
            .get("subtitles")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|t| Some((text(t, "url")).filter_url()?).map(|u| (u, text(t, "lang"))))
            .collect();
        playable.push(Stream { source: addon.name(), title, detail, url, headers, subtitles });
    }
    Ok(AddonStreams { playable, unsupported })
}

trait FilterUrl {
    fn filter_url(self) -> Option<String>;
}
impl FilterUrl for String {
    fn filter_url(self) -> Option<String> {
        (self.starts_with("http://") || self.starts_with("https://")).then_some(self)
    }
}
