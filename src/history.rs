// SPDX-License-Identifier: GPL-3.0-only
//! Watch history: where each video was left, which videos were watched, and
//! the "Continue watching" list built from it. Stored in history.json next to
//! settings.json. Also imports history from Nuvio (its local files) and from
//! a Stremio account (its public API).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Mutex;

/// Below this, a video counts as not started; from FINISHED of its length on,
/// as watched.
pub const MIN_POSITION: f64 = 30.0;
pub const FINISHED: f64 = 0.9;
const MAX_POSITIONS: usize = 3000;
const MAX_ENTRIES: usize = 60;

/// One title in "Continue watching": the video the user is on.
#[derive(Serialize, Deserialize, Clone, Default, Debug, PartialEq)]
pub struct Entry {
    pub meta_id: String,
    /// "movie" or "series".
    pub kind: String,
    pub name: String,
    #[serde(default)]
    pub poster: Option<String>,
    #[serde(default)]
    pub background: Option<String>,
    /// The movie's id, or the episode's.
    pub video_id: String,
    #[serde(default)]
    pub season: Option<u32>,
    #[serde(default)]
    pub episode: Option<u32>,
    #[serde(default)]
    pub episode_title: String,
    #[serde(default)]
    pub thumbnail: String,
    /// Seconds.
    #[serde(default)]
    pub position: f64,
    #[serde(default)]
    pub duration: f64,
    /// Unix time in ms.
    #[serde(default)]
    pub updated: u64,
    /// The next episode after a finished one; not started yet.
    #[serde(default)]
    pub up_next: bool,
    /// The stream it was played from, so "Continue" can start it directly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<crate::addons::Stream>,
}

impl Entry {
    pub fn in_progress(&self) -> bool {
        self.position >= MIN_POSITION && (self.duration <= 0.0 || self.position < self.duration * FINISHED)
    }
}

#[derive(Serialize, Deserialize, Default, Clone)]
pub struct History {
    /// Newest first, one per title.
    #[serde(default)]
    pub entries: Vec<Entry>,
    /// Resume points: video id -> [position, duration] in seconds.
    #[serde(default)]
    pub positions: BTreeMap<String, [f64; 2]>,
    /// Watched video ids.
    #[serde(default)]
    pub watched: BTreeSet<String>,
}

static HISTORY: Mutex<Option<History>> = Mutex::new(None);

fn path() -> PathBuf {
    crate::store::data_dir().join("history.json")
}

fn read_file() -> History {
    std::fs::read_to_string(path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

/// Runs `f` on the history; with `save`, writes it back.
fn with<R>(save: bool, f: impl FnOnce(&mut History) -> R) -> R {
    let mut guard = HISTORY.lock().unwrap();
    let h = guard.get_or_insert_with(read_file);
    let r = f(h);
    if save {
        trim(h);
        if let Ok(json) = serde_json::to_string(h) {
            let _ = std::fs::create_dir_all(crate::store::data_dir());
            let tmp = path().with_extension("json.tmp");
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(&tmp, path());
            }
        }
    }
    r
}

fn trim(h: &mut History) {
    h.entries.sort_by(|a, b| b.updated.cmp(&a.updated));
    h.entries.truncate(MAX_ENTRIES);
    while h.positions.len() > MAX_POSITIONS {
        let Some(k) = h.positions.keys().next().cloned() else { break };
        h.positions.remove(&k);
    }
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Titles for the "Continue watching" row, newest first.
pub fn continue_list() -> Vec<Entry> {
    with(false, |h| h.entries.iter().filter(|e| e.up_next || e.in_progress()).cloned().collect())
}

/// Where to resume a video, if it was left part way.
pub fn resume_point(video_id: &str) -> Option<f64> {
    with(false, |h| {
        let [pos, dur] = *h.positions.get(video_id)?;
        (pos >= MIN_POSITION && (dur <= 0.0 || pos < dur * FINISHED)).then_some(pos)
    })
}

/// Progress of a video for its list item: (fraction 0..1, watched).
pub fn progress(video_id: &str) -> (f32, bool) {
    with(false, |h| {
        let watched = h.watched.contains(video_id);
        let frac = h
            .positions
            .get(video_id)
            .filter(|[p, d]| *d > 0.0 && *p >= MIN_POSITION)
            .map(|[p, d]| (p / d).clamp(0.0, 1.0) as f32)
            .unwrap_or(0.0);
        (frac, watched)
    })
}

/// Records playback of `entry` at its position (and saves when `save`).
pub fn record(entry: &Entry, save: bool) {
    with(save, |h| {
        if entry.duration > 0.0 && entry.position >= entry.duration * FINISHED {
            return;
        }
        h.positions.insert(entry.video_id.clone(), [entry.position, entry.duration]);
        if entry.position >= MIN_POSITION {
            upsert(h, Entry { up_next: false, updated: now_ms(), ..entry.clone() });
        }
    });
}

fn upsert(h: &mut History, e: Entry) {
    h.entries.retain(|x| x.meta_id != e.meta_id);
    h.entries.insert(0, e);
}

/// The video was watched to the end: mark it, and for a series put the next
/// episode (when known) in its place in "Continue watching".
pub fn finish(entry: &Entry, next: Option<Entry>) {
    with(true, |h| {
        h.watched.insert(entry.video_id.clone());
        h.positions.remove(&entry.video_id);
        h.entries.retain(|x| x.meta_id != entry.meta_id);
        if let Some(n) = next {
            if !h.watched.contains(&n.video_id) {
                upsert(h, Entry { up_next: true, position: 0.0, duration: 0.0, updated: now_ms(), stream: None, ..n });
            }
        }
    });
}

/// Drops a title from "Continue watching" (its resume points stay).
pub fn remove(meta_id: &str) {
    with(true, |h| h.entries.retain(|x| x.meta_id != meta_id));
}

/// Puts an entry back, e.g. after Undo.
pub fn restore(entry: Entry) {
    with(true, |h| upsert(h, entry));
}

/// Starts a video over: forgets its resume point.
pub fn forget_position(video_id: &str) {
    with(true, |h| {
        h.positions.remove(video_id);
    });
}

/// Adds imported entries and watched ids; newer local data wins. Returns how
/// many titles and watched videos were new.
pub fn merge(entries: Vec<Entry>, watched: Vec<String>) -> (usize, usize) {
    with(true, |h| {
        let mut added = 0;
        for e in entries {
            if e.video_id.is_empty() || e.meta_id.is_empty() {
                continue;
            }
            if e.position > 0.0 {
                let newer = h.positions.get(&e.video_id).is_none();
                if newer {
                    h.positions.insert(e.video_id.clone(), [e.position, e.duration]);
                }
            }
            if !e.in_progress() {
                continue;
            }
            match h.entries.iter().position(|x| x.meta_id == e.meta_id) {
                Some(i) if h.entries[i].updated >= e.updated => {}
                Some(i) => h.entries[i] = e,
                None => {
                    h.entries.push(e);
                    added += 1;
                }
            }
        }
        let before = h.watched.len();
        h.watched.extend(watched.into_iter().filter(|w| !w.is_empty()));
        // A watched video is no longer "in progress".
        let watched_now = h.watched.clone();
        h.entries.retain(|e| e.up_next || !watched_now.contains(&e.video_id));
        (added, h.watched.len() - before)
    })
}

// --------------------------------------------------------------- Nuvio import

/// Nuvio Desktop keeps its data in %APPDATA%\Nuvio as Java .properties files.
pub fn nuvio_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_default();
    base.join("Nuvio")
}

/// Values of a Java .properties file (escapes and continuation lines).
pub fn parse_properties(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut logical = String::new();
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        let mut line = line.trim_start().to_string();
        if logical.is_empty() && (line.starts_with('#') || line.starts_with('!') || line.is_empty()) {
            continue;
        }
        // An odd number of trailing backslashes continues the line.
        loop {
            let trailing = line.chars().rev().take_while(|&c| c == '\\').count();
            if trailing % 2 == 1 {
                line.pop();
                logical.push_str(&line);
                match lines.next() {
                    Some(next) => line = next.trim_start().to_string(),
                    None => {
                        line.clear();
                        break;
                    }
                }
            } else {
                logical.push_str(&line);
                break;
            }
        }
        let raw = std::mem::take(&mut logical);
        let (k, v) = split_property(&raw);
        out.insert(unescape(&k), unescape(&v));
    }
    out
}

fn split_property(raw: &str) -> (String, String) {
    let mut chars = raw.char_indices();
    let mut escaped = false;
    while let Some((i, c)) = chars.next() {
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' => escaped = true,
            '=' | ':' | ' ' | '\t' => {
                let key = raw[..i].to_string();
                let rest = raw[i + c.len_utf8()..].trim_start();
                let rest = if c.is_whitespace() { rest.strip_prefix(['=', ':']).unwrap_or(rest).trim_start() } else { rest };
                return (key, rest.to_string());
            }
            _ => {}
        }
    }
    (raw.to_string(), String::new())
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('f') => out.push('\u{c}'),
            Some('u') => {
                let hex: String = chars.by_ref().take(4).collect();
                if let Some(ch) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    out.push(ch);
                }
            }
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or_default().to_string()
}

fn opt(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).filter(|x| !x.is_empty()).map(str::to_string)
}

fn num(v: &Value, k: &str) -> f64 {
    v.get(k).and_then(Value::as_f64).unwrap_or(0.0)
}

fn small(v: &Value, k: &str) -> Option<u32> {
    v.get(k).and_then(Value::as_u64).map(|n| n as u32)
}

/// Entries and watched ids from Nuvio's watch_progress / watched payloads.
pub fn from_nuvio(progress: &BTreeMap<String, String>, watched: &BTreeMap<String, String>) -> (Vec<Entry>, Vec<String>) {
    let mut entries = Vec::new();
    let mut seen = Vec::new();
    for (key, payload) in progress {
        if !key.starts_with("watch_progress_") {
            continue;
        }
        let Ok(json) = serde_json::from_str::<Value>(payload) else { continue };
        for e in json.get("entries").and_then(Value::as_array).into_iter().flatten() {
            let duration = num(e, "durationMs") / 1000.0;
            let position = num(e, "lastPositionMs") / 1000.0;
            let percent = e.get("progressPercent").and_then(Value::as_f64);
            let completed = e.get("isCompleted").and_then(Value::as_bool).unwrap_or(false)
                || percent.is_some_and(|p| p >= FINISHED * 100.0)
                || (duration > 0.0 && position >= duration * FINISHED);
            let video_id = s(e, "videoId");
            let meta_id = { let p = s(e, "parentMetaId"); if p.is_empty() { s(e, "contentId") } else { p } };
            let kind = { let t = s(e, "parentMetaType"); if t.is_empty() { s(e, "contentType") } else { t } };
            if completed {
                seen.push(video_id);
                continue;
            }
            entries.push(Entry {
                meta_id,
                kind,
                name: s(e, "title"),
                poster: opt(e, "poster"),
                background: opt(e, "background"),
                video_id,
                season: small(e, "seasonNumber"),
                episode: small(e, "episodeNumber"),
                episode_title: s(e, "episodeTitle"),
                thumbnail: s(e, "episodeThumbnail"),
                position,
                duration,
                updated: num(e, "lastUpdatedEpochMs") as u64,
                up_next: false,
                stream: None,
            });
        }
    }
    for (key, payload) in watched {
        if !key.starts_with("watched_") {
            continue;
        }
        let Ok(json) = serde_json::from_str::<Value>(payload) else { continue };
        for w in json.get("items").and_then(Value::as_array).into_iter().flatten() {
            let id = s(w, "id");
            let video = s(w, "videoId");
            match (small(w, "season"), small(w, "episode")) {
                _ if !video.is_empty() => seen.push(video),
                (Some(se), Some(ep)) => seen.push(format!("{id}:{se}:{ep}")),
                _ => seen.push(id),
            }
        }
    }
    (entries, seen)
}

/// Addon manifest URLs (only the enabled ones) and plugin repository URLs
/// from Nuvio's local files, every profile, without duplicates.
pub fn nuvio_sources() -> Result<(Vec<String>, Vec<String>), String> {
    let dir = nuvio_dir();
    let addons_file = std::fs::read_to_string(dir.join("nuvio_addons.properties"))
        .map_err(|_| crate::i18n::tf("Nuvio sa nenašlo v {}.", &[&dir.display()]))?;
    let plugins_file = std::fs::read_to_string(dir.join("nuvio_plugins.properties")).unwrap_or_default();
    Ok(sources_from_nuvio(&parse_properties(&addons_file), &parse_properties(&plugins_file)))
}

pub fn sources_from_nuvio(addons: &BTreeMap<String, String>, plugins: &BTreeMap<String, String>) -> (Vec<String>, Vec<String>) {
    let mut urls: Vec<String> = Vec::new();
    for (key, value) in addons {
        let Some(profile) = key.strip_prefix("installed_addon_urls_") else { continue };
        let states: BTreeMap<String, bool> = addons
            .get(&format!("addon_enabled_states_{profile}"))
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        let list: Vec<String> = serde_json::from_str(value).unwrap_or_default();
        for url in list {
            if states.get(&url) == Some(&false) || url.trim().is_empty() || urls.contains(&url) {
                continue;
            }
            urls.push(url);
        }
    }
    let mut repos: Vec<String> = Vec::new();
    for (key, value) in plugins {
        if !key.starts_with("plugins_state_") {
            continue;
        }
        let Ok(state) = serde_json::from_str::<Value>(value) else { continue };
        for r in state["repositories"].as_array().into_iter().flatten() {
            if let Some(url) = r["manifestUrl"].as_str().filter(|u| !u.trim().is_empty()) {
                if !repos.iter().any(|x| x == url) {
                    repos.push(url.to_string());
                }
            }
        }
    }
    (urls, repos)
}

pub fn import_nuvio() -> Result<(usize, usize), String> {
    let dir = nuvio_dir();
    let progress = std::fs::read_to_string(dir.join("nuvio_watch_progress.properties"))
        .map_err(|_| crate::i18n::tf("Nuvio sa nenašlo v {}.", &[&dir.display()]))?;
    let watched = std::fs::read_to_string(dir.join("nuvio_watched.properties")).unwrap_or_default();
    let (entries, seen) = from_nuvio(&parse_properties(&progress), &parse_properties(&watched));
    Ok(merge(entries, seen))
}

// ------------------------------------------------------------- Stremio import

const STREMIO_API: &str = "https://api.strem.io/api";

fn stremio_call(method: &str, body: Value) -> Result<Value, String> {
    let url = format!("{STREMIO_API}/{method}");
    let mut resp = crate::addons::agent()
        .post(&url)
        .header("Content-Type", "application/json")
        .send(body.to_string())
        .map_err(|e| crate::i18n::tf("Stremio neodpovedá: {}", &[&e]))?;
    let text = resp
        .body_mut()
        .with_config()
        .limit(64 * 1024 * 1024)
        .read_to_string()
        .map_err(|e| crate::i18n::tf("Neplatná odpoveď Stremia: {}", &[&e]))?;
    let json: Value = serde_json::from_str(&text).map_err(|e| crate::i18n::tf("Neplatná odpoveď Stremia: {}", &[&e]))?;
    if let Some(err) = json.get("error") {
        let msg = err.get("message").and_then(Value::as_str).unwrap_or("neznáma chyba");
        let msg = crate::i18n::t(msg);
        return Err(format!("Stremio: {msg}"));
    }
    Ok(json.get("result").cloned().unwrap_or(Value::Null))
}

/// Unix ms from an ISO 8601 UTC time ("2024-05-01T12:34:56.789Z").
pub fn iso_ms(t: &str) -> u64 {
    let n = |a: usize, b: usize| t.get(a..b).and_then(|x| x.parse::<i64>().ok());
    let (Some(y), Some(mo), Some(d)) = (n(0, 4), n(5, 7), n(8, 10)) else { return 0 };
    let (h, mi, sec) = (n(11, 13).unwrap_or(0), n(14, 16).unwrap_or(0), n(17, 19).unwrap_or(0));
    // Days from civil (Howard Hinnant).
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let secs = days * 86400 + h * 3600 + mi * 60 + sec;
    if secs < 0 { 0 } else { secs as u64 * 1000 }
}

/// Entries and watched ids from Stremio library items.
pub fn from_stremio(items: &[Value]) -> (Vec<Entry>, Vec<String>) {
    let mut entries = Vec::new();
    let mut seen = Vec::new();
    for it in items {
        let removed = it.get("removed").and_then(Value::as_bool).unwrap_or(false);
        let temp = it.get("temp").and_then(Value::as_bool).unwrap_or(false);
        let Some(state) = it.get("state") else { continue };
        let id = s(it, "_id");
        let kind = s(it, "type");
        let position = num(state, "timeOffset") / 1000.0;
        let duration = num(state, "duration") / 1000.0;
        let video = { let v = s(state, "video_id"); if v.is_empty() { id.clone() } else { v } };
        let times = num(state, "timesWatched") + num(state, "flaggedWatched");
        if times > 0.0 && kind == "movie" {
            seen.push(id.clone());
        }
        if position <= 0.0 || (removed && !temp) {
            continue;
        }
        let mut parts = video.split(':');
        let (season, episode) = (parts.nth(1).and_then(|x| x.parse().ok()), parts.next().and_then(|x| x.parse().ok()));
        entries.push(Entry {
            meta_id: id,
            kind,
            name: s(it, "name"),
            poster: opt(it, "poster"),
            background: opt(it, "background"),
            video_id: video,
            season: if season.is_some() && episode.is_some() { season } else { None },
            episode,
            episode_title: String::new(),
            thumbnail: String::new(),
            position,
            duration,
            updated: iso_ms(&s(state, "lastWatched")).max(iso_ms(&s(it, "_mtime"))),
            up_next: false,
            stream: None,
        });
    }
    (entries, seen)
}

/// Signs in (the password is sent to Stremio only and not kept), reads the
/// library, and merges it in.
pub fn import_stremio(email: &str, password: &str) -> Result<(usize, usize), String> {
    let login = stremio_call("login", serde_json::json!({ "type": "Login", "email": email, "password": password, "facebook": false }))?;
    let key = login.get("authKey").and_then(Value::as_str).ok_or_else(|| crate::i18n::t("Stremio nevrátilo prihlásenie."))?.to_string();
    let items = stremio_call(
        "datastoreGet",
        serde_json::json!({ "authKey": key, "collection": "libraryItem", "ids": [], "all": true }),
    )?;
    let list = items.as_array().cloned().unwrap_or_default();
    let (entries, seen) = from_stremio(&list);
    // Sign out again: the session key is not needed after the import.
    let _ = stremio_call("logout", serde_json::json!({ "type": "Logout", "authKey": key }));
    Ok(merge(entries, seen))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn properties_unescape_and_continue() {
        let p = parse_properties("# c\nwatch_progress_1={\"a\"\\:\"x\\u00e9\"}\nk2 = one \\\n  two\n");
        assert_eq!(p["watch_progress_1"], "{\"a\":\"xé\"}");
        assert_eq!(p["k2"], "one two");
    }

    #[test]
    fn nuvio_addons_and_repos() {
        let mut addons = BTreeMap::new();
        addons.insert("installed_addon_urls_1".into(), r#"["https://a.example/manifest.json","https://b.example/manifest.json"]"#.into());
        addons.insert("addon_enabled_states_1".into(), r#"{"https://b.example/manifest.json":false}"#.into());
        addons.insert("installed_addon_urls_2".into(), r#"["https://a.example/manifest.json","https://c.example/manifest.json"]"#.into());
        let mut plugins = BTreeMap::new();
        plugins.insert("plugins_state_1".into(), r#"{"repositories":[{"manifestUrl":"https://r.example/manifest.json","name":"R"}],"scrapers":[]}"#.into());
        let (a, r) = sources_from_nuvio(&addons, &plugins);
        assert_eq!(a, vec!["https://a.example/manifest.json", "https://c.example/manifest.json"]);
        assert_eq!(r, vec!["https://r.example/manifest.json"]);
    }

    #[test]
    fn nuvio_entries_and_watched() {
        let mut progress = BTreeMap::new();
        progress.insert(
            "watch_progress_1".into(),
            r#"{"entries":[
                {"contentType":"series","parentMetaId":"tt1","parentMetaType":"series","videoId":"tt1:1:2","title":"Show",
                 "seasonNumber":1,"episodeNumber":2,"lastPositionMs":600000,"durationMs":3000000,"lastUpdatedEpochMs":5},
                {"contentType":"movie","parentMetaId":"tt2","parentMetaType":"movie","videoId":"tt2","title":"Film",
                 "lastPositionMs":5000000,"durationMs":5200000,"lastUpdatedEpochMs":6,"isCompleted":true}]}"#
                .into(),
        );
        let mut watched = BTreeMap::new();
        watched.insert("watched_1".into(), r#"{"items":[{"id":"tt3","type":"series","name":"X","season":1,"episode":4,"markedAtEpochMs":1}]}"#.into());
        let (e, w) = from_nuvio(&progress, &watched);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].video_id, "tt1:1:2");
        assert_eq!(e[0].season, Some(1));
        assert!((e[0].position - 600.0).abs() < 0.01);
        assert_eq!(w, ["tt2", "tt3:1:4"]);
    }

    #[test]
    fn stremio_items() {
        let items: Vec<Value> = serde_json::from_str(
            r#"[{"_id":"tt9","name":"Show","type":"series","removed":false,"temp":false,
                 "state":{"timeOffset":120000,"duration":2400000,"video_id":"tt9:2:3","lastWatched":"2024-01-02T03:04:05.000Z","timesWatched":0}},
                {"_id":"tt8","name":"Film","type":"movie","removed":true,"temp":false,
                 "state":{"timeOffset":0,"duration":0,"video_id":"","timesWatched":1}}]"#,
        )
        .unwrap();
        let (e, w) = from_stremio(&items);
        assert_eq!(e.len(), 1);
        assert_eq!((e[0].season, e[0].episode), (Some(2), Some(3)));
        assert_eq!(e[0].updated, 1704164645000);
        assert_eq!(w, ["tt8"]);
    }
}
