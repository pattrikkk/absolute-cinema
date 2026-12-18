// SPDX-License-Identifier: GPL-3.0-only
//! Catalog source speaking the open Stremio addon protocol
//! (`/catalog/{type}/{id}[/{extra}].json`). Defaults to the public Cinemeta
//! metadata addon; any compatible addon works via KINO_ADDON.

use serde_json::Value;
use std::sync::OnceLock;
use std::time::Duration;

pub const PAGE_SIZE: usize = 50;

#[derive(Debug, Clone)]
pub struct Meta {
    pub id: String,
    pub name: String,
    pub poster: Option<String>,
    pub background: Option<String>,
    pub description: String,
    pub year: String,
    pub rating: String,
    pub runtime: String,
    pub genres: Vec<String>,
}

pub fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(20)))
            .user_agent("kino/0.1")
            .build()
            .into()
    })
}

fn base_url() -> String {
    std::env::var("KINO_ADDON")
        .unwrap_or_else(|_| "https://v3-cinemeta.strem.io".into())
        .trim_end_matches('/')
        .to_string()
}

fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub fn fetch(kind: &str, search: &str, skip: usize) -> Result<Vec<Meta>, String> {
    let extra = if !search.trim().is_empty() {
        format!("/search={}", encode(search.trim()))
    } else if skip > 0 {
        format!("/skip={skip}")
    } else {
        String::new()
    };
    let url = format!("{}/catalog/{kind}/top{extra}.json", base_url());
    let body = agent()
        .get(&url)
        .call()
        .map_err(|e| format!("Katalóg sa nepodarilo načítať: {e}"))?
        .body_mut()
        .read_to_string()
        .map_err(|e| e.to_string())?;
    let json: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    let metas = json.get("metas").and_then(Value::as_array).cloned().unwrap_or_default();
    Ok(metas.iter().filter_map(parse_meta).collect())
}

fn text(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn parse_meta(v: &Value) -> Option<Meta> {
    let name = text(v, "name");
    if name.is_empty() {
        return None;
    }
    let opt = |k: &str| Some(text(v, k)).filter(|s| s.starts_with("http"));
    let year = Some(text(v, "releaseInfo")).filter(|s| !s.is_empty()).unwrap_or_else(|| text(v, "year"));
    Some(Meta {
        id: text(v, "id"),
        name,
        poster: opt("poster"),
        background: opt("background"),
        description: text(v, "description"),
        year,
        rating: text(v, "imdbRating"),
        runtime: text(v, "runtime"),
        genres: v
            .get("genres")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|g| g.as_str().map(String::from)).take(3).collect())
            .unwrap_or_default(),
    })
}
