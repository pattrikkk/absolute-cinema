// SPDX-License-Identifier: GPL-3.0-only
//! User settings: installed addons, plugin repositories and keys, persisted as
//! JSON in the roaming app-data folder.

use crate::addons::Addon;
use crate::plugins::Repo;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, OnceLock};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub addons: Vec<Addon>,
    pub plugin_repos: Vec<Repo>,
    pub tmdb_api_key: String,
    /// 0 = dark, 1 = light, 2 = follow the system.
    pub theme_mode: i32,
    /// Seed color "#RRGGBB" (empty = the brand color).
    pub seed: String,
    /// Take the seed from the Windows accent color.
    pub seed_windows: bool,
    /// UI language: "sk" or "en" (empty = from the system).
    pub language: String,
    /// Navigation rail shown expanded (icons with labels beside them).
    pub rail_expanded: bool,
    /// Set once the default addons were installed, so removing them sticks.
    pub initialized: bool,
    /// Download speed: 0 = no limit, 1 = save bandwidth (paced to the
    /// video's bitrate once a minute is buffered), 2/3/4 = 50/20/10 Mbit/s.
    pub download_limit: i32,
    /// Read-ahead cache on disk in MB (0 = the default, 160).
    pub cache_mb: u32,
}

pub const CACHE_CHOICES: [u32; 4] = [80, 160, 400, 1000];

pub fn data_dir() -> PathBuf {
    // ACINEMA_DATA_DIR: a separate profile, so test runs never touch the user's.
    if let Some(dir) = std::env::var_os("ACINEMA_DATA_DIR") {
        return PathBuf::from(dir);
    }
    let base = std::env::var_os("APPDATA")
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("AbsoluteCinema")
}

fn path() -> PathBuf {
    data_dir().join("settings.json")
}

fn read_file() -> Option<Settings> {
    std::fs::read_to_string(path()).ok().and_then(|s| serde_json::from_str(&s).ok())
}

fn cell() -> &'static Mutex<Settings> {
    static CELL: OnceLock<Mutex<Settings>> = OnceLock::new();
    CELL.get_or_init(|| Mutex::new(read_file().unwrap_or_default()))
}

pub fn get() -> MutexGuard<'static, Settings> {
    cell().lock().unwrap_or_else(|e| e.into_inner())
}

pub fn snapshot() -> Settings {
    get().clone()
}

/// Changes the settings and writes them to disk atomically.
///
/// The file is read again first: another running window may have changed it,
/// and writing this process's older copy would undo that (e.g. drop an addon).
pub fn update<R>(f: impl FnOnce(&mut Settings) -> R) -> R {
    let mut s = get();
    if let Some(on_disk) = read_file() {
        *s = on_disk;
    }
    let r = f(&mut s);
    let _ = std::fs::create_dir_all(data_dir());
    if let Ok(json) = serde_json::to_string_pretty(&*s) {
        let tmp = path().with_extension("tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, path());
        }
    }
    r
}

