// SPDX-License-Identifier: GPL-3.0-only
//! Updates from the project's GitHub releases: find versions newer than this
//! one with their notes, download the Windows zip, put the new exe in place
//! of the running one and start it.
//!
//! Windows lets a running exe be renamed but not overwritten, so the old one
//! is moved aside (`*.old-update.exe`) and removed at the next start.

use crate::with_ui;
use serde_json::Value;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

const RELEASES: &str = "https://api.github.com/repos/pattrikkk/absolute-cinema/releases?per_page=20";
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, Default)]
pub struct Release {
    pub version: String,
    /// Notes of every version newer than this one, newest first, plain text.
    pub notes: String,
    pub asset_url: String,
    pub asset_size: u64,
}

fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_recv_response(Some(Duration::from_secs(30)))
            .user_agent(concat!("AbsoluteCinema/", env!("CARGO_PKG_VERSION")))
            .build()
            .into()
    })
}

/// "v0.4.0" / "0.4" → (0, 4, 0).
pub fn parse_version(s: &str) -> Option<(u64, u64, u64)> {
    let s = s.trim().trim_start_matches(['v', 'V']);
    let mut it = s.split(['.', '-', '+']).map(|p| p.parse::<u64>());
    let major = it.next()?.ok()?;
    let minor = it.next().and_then(Result::ok).unwrap_or(0);
    let patch = it.next().and_then(Result::ok).unwrap_or(0);
    Some((major, minor, patch))
}

pub fn is_newer(candidate: &str, than: &str) -> bool {
    match (parse_version(candidate), parse_version(than)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

/// Release notes in Markdown as plain text for the dialog.
pub fn plain_notes(md: &str) -> String {
    let mut out = Vec::new();
    for line in md.lines() {
        let l = line.trim_end();
        let lower = l.trim_start_matches('#').trim().to_lowercase();
        // The dialog names each version itself; install steps don't apply.
        if l.starts_with('#') && (lower.starts_with("novinky") || lower.starts_with("what's new")) {
            continue;
        }
        if l.starts_with('#') && (lower.starts_with("inštal") || lower.starts_with("install")) {
            break;
        }
        let l = l.trim_start_matches('#').trim_start();
        let l = if let Some(rest) = l.strip_prefix("- ").or_else(|| l.strip_prefix("* ")) {
            format!("•  {rest}")
        } else {
            l.to_string()
        };
        out.push(l.replace("**", "").replace('`', ""));
    }
    // No runs of blank lines.
    let mut text = out.join("\n");
    while text.contains("\n\n\n") {
        text = text.replace("\n\n\n", "\n\n");
    }
    text.trim().to_string()
}

/// The newest release above `current` from the GitHub releases list.
pub fn pick(list: &Value, current: &str) -> Option<Release> {
    let mut newer: Vec<&Value> = list
        .as_array()?
        .iter()
        .filter(|r| !r["draft"].as_bool().unwrap_or(false) && !r["prerelease"].as_bool().unwrap_or(false))
        .filter(|r| r["tag_name"].as_str().is_some_and(|t| is_newer(t, current)))
        .collect();
    newer.sort_by_key(|r| std::cmp::Reverse(parse_version(r["tag_name"].as_str().unwrap_or(""))));
    let top = newer.first()?;
    let asset = top["assets"]
        .as_array()?
        .iter()
        .find(|a| a["name"].as_str().is_some_and(|n| n.ends_with("windows-x64.zip")))?;
    let notes = newer
        .iter()
        .map(|r| {
            let v = r["tag_name"].as_str().unwrap_or("").trim_start_matches('v');
            format!("{}\n{}", crate::i18n::tf("Verzia {}", &[&v]), plain_notes(r["body"].as_str().unwrap_or("")))
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    Some(Release {
        version: top["tag_name"].as_str().unwrap_or("").trim_start_matches('v').to_string(),
        notes,
        asset_url: asset["browser_download_url"].as_str()?.to_string(),
        asset_size: asset["size"].as_u64().unwrap_or(0),
    })
}

/// A newer release, or None when this is the latest.
pub fn check() -> Result<Option<Release>, String> {
    // Test aid: another releases list (a local server).
    let url = std::env::var("ACINEMA_UPDATE_API").unwrap_or_else(|_| RELEASES.to_string());
    let mut resp = agent()
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| crate::i18n::tf("GitHub neodpovedá: {}", &[&e]))?;
    let text = resp.body_mut().read_to_string().map_err(|e| e.to_string())?;
    let list: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let current = std::env::var("ACINEMA_VERSION").unwrap_or_else(|_| CURRENT.to_string());
    Ok(pick(&list, &current))
}

fn tar_exe() -> PathBuf {
    let root = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    root.join("System32").join("tar.exe")
}

fn find_file(dir: &Path, name: &str) -> Option<PathBuf> {
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if let Some(found) = find_file(&p, name) {
                return Some(found);
            }
        } else if p.file_name().is_some_and(|n| n.eq_ignore_ascii_case(name)) {
            return Some(p);
        }
    }
    None
}

/// Downloads the release and swaps the running exe for the new one; returns
/// the exe to start. `progress(done, total)` runs on this thread.
pub fn install(rel: &Release, progress: impl Fn(u64, u64)) -> Result<PathBuf, String> {
    let current = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = current.parent().ok_or("no exe folder")?.to_path_buf();
    let work = std::env::temp_dir().join(format!("absolute-cinema-update-{}", rel.version));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let zip = work.join("update.zip");

    let mut resp = agent().get(&rel.asset_url).call().map_err(|e| crate::i18n::tf("Sťahovanie zlyhalo: {}", &[&e]))?;
    let total = resp.body().content_length().unwrap_or(rel.asset_size);
    let mut reader = resp.body_mut().with_config().limit(512 * 1024 * 1024).reader();
    let mut file = std::fs::File::create(&zip).map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; 256 * 1024];
    let mut done = 0u64;
    loop {
        let n = reader.read(&mut buf).map_err(|e| crate::i18n::tf("Sťahovanie zlyhalo: {}", &[&e]))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        done += n as u64;
        progress(done, total);
    }
    drop(file);
    if rel.asset_size > 0 && done != rel.asset_size {
        return Err(crate::i18n::t("Stiahnutý súbor nie je celý.").into());
    }

    let out = work.join("files");
    std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    let status = std::process::Command::new(tar_exe())
        .arg("-xf")
        .arg(&zip)
        .arg("-C")
        .arg(&out)
        .status()
        .map_err(|e| e.to_string())?;
    if !status.success() {
        return Err(crate::i18n::t("Balík sa nepodarilo rozbaliť.").into());
    }
    let new_exe = find_file(&out, "AbsoluteCinema.exe").ok_or_else(|| crate::i18n::t("V balíku nie je AbsoluteCinema.exe.").to_string())?;

    // Next to the running exe first, so the swap is two renames on one disk.
    let staged = dir.join("AbsoluteCinema.new-update.exe");
    std::fs::copy(&new_exe, &staged).map_err(|e| crate::i18n::tf("Do priečinka appky sa nedá zapisovať: {}", &[&e]))?;
    let old = dir.join("AbsoluteCinema.old-update.exe");
    let _ = std::fs::remove_file(&old);
    std::fs::rename(&current, &old).map_err(|e| e.to_string())?;
    if let Err(e) = std::fs::rename(&staged, &current) {
        // Put the old one back so the app still starts.
        let _ = std::fs::rename(&old, &current);
        return Err(e.to_string());
    }
    // The player library, when the package has another one. A loaded DLL
    // can be renamed too, so the same swap works while the app runs.
    if let Some(new_dll) = find_file(&out, "libmpv-2.dll") {
        let dll = dir.join("libmpv-2.dll");
        let same = std::fs::metadata(&dll).ok().map(|m| m.len()) == std::fs::metadata(&new_dll).ok().map(|m| m.len());
        if !same {
            let staged = dir.join("libmpv-2.new-update.dll");
            let old = dir.join("libmpv-2.old-update.dll");
            let _ = std::fs::remove_file(&old);
            if std::fs::copy(&new_dll, &staged).is_ok() {
                let had = dll.exists();
                if !had || std::fs::rename(&dll, &old).is_ok() {
                    if std::fs::rename(&staged, &dll).is_err() && had {
                        let _ = std::fs::rename(&old, &dll);
                    }
                }
            }
            let _ = std::fs::remove_file(&staged);
        }
    }
    // Its license notice travels with it.
    if let Some(notice) = find_file(&out, "THIRD-PARTY.md") {
        let _ = std::fs::copy(notice, dir.join("THIRD-PARTY.md"));
    }
    let _ = std::fs::remove_dir_all(&work);
    Ok(current)
}

/// Removes the exe a previous update moved aside.
pub fn cleanup() {
    if let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)) {
        let _ = std::fs::remove_file(dir.join("AbsoluteCinema.old-update.exe"));
        let _ = std::fs::remove_file(dir.join("AbsoluteCinema.new-update.exe"));
        let _ = std::fs::remove_file(dir.join("libmpv-2.old-update.dll"));
    }
}

// ------------------------------------------------------------------- UI

thread_local! {
    static PENDING: std::cell::RefCell<Option<Release>> = const { std::cell::RefCell::new(None) };
}

fn show(rel: Release) {
    with_ui(|ui| {
        ui.set_update_version(rel.version.as_str().into());
        ui.set_update_notes(rel.notes.as_str().into());
        ui.set_update_busy(false);
        ui.set_update_progress(0.0);
        ui.set_update_status("".into());
        ui.set_update_open(true);
    });
    PENDING.with(|p| *p.borrow_mut() = Some(rel));
}

/// Looks for an update; `manual` comes from the Settings button (always
/// reports, ignores a skipped version).
pub fn check_async(manual: bool) {
    if manual {
        with_ui(|ui| {
            ui.set_update_check_busy(true);
            ui.set_update_check_status("".into());
        });
    }
    std::thread::spawn(move || {
        let result = check();
        let _ = slint::invoke_from_event_loop(move || {
            with_ui(|ui| ui.set_update_check_busy(false));
            match result {
                Ok(Some(rel)) => {
                    let skipped = crate::store::get().skipped_update == rel.version;
                    if manual || !skipped {
                        if manual {
                            with_ui(|ui| {
                                ui.set_update_check_status(crate::i18n::tf("Je dostupná verzia {}.", &[&rel.version]).into())
                            });
                        }
                        show(rel);
                        // Test aid: ACINEMA_UPDATE_AUTO=1 presses "Update".
                        if std::env::var_os("ACINEMA_UPDATE_AUTO").is_some() {
                            with_ui(|ui| ui.invoke_update_now());
                        }
                    }
                }
                Ok(None) => {
                    if manual {
                        with_ui(|ui| ui.set_update_check_status(crate::i18n::t("Máš najnovšiu verziu.").into()));
                    }
                }
                Err(e) => {
                    eprintln!("[update] {e}");
                    if manual {
                        with_ui(|ui| ui.set_update_check_status(e.into()));
                    }
                }
            }
        });
    });
}

pub fn install_ui(ui: &crate::AppWindow) {
    cleanup();
    ui.set_app_version(CURRENT.into());
    ui.set_update_check(!crate::store::get().no_update_check);
    ui.on_set_update_check(|on| {
        crate::store::update(|s| s.no_update_check = !on);
        with_ui(|ui| ui.set_update_check(on));
    });
    ui.on_check_updates(|| check_async(true));
    ui.on_update_later(|| with_ui(|ui| ui.set_update_open(false)));
    ui.on_update_skip(|| {
        if let Some(rel) = PENDING.with(|p| p.borrow().clone()) {
            crate::store::update(|s| s.skipped_update = rel.version.clone());
        }
        with_ui(|ui| ui.set_update_open(false));
    });
    ui.on_update_now(|| {
        let Some(rel) = PENDING.with(|p| p.borrow().clone()) else { return };
        with_ui(|ui| {
            ui.set_update_busy(true);
            ui.set_update_status(crate::i18n::t("Sťahujem…").into());
        });
        std::thread::spawn(move || {
            let result = install(&rel, |done, total| {
                let _ = slint::invoke_from_event_loop(move || {
                    with_ui(|ui| {
                        let mb = |b: u64| format!("{:.1}", b as f64 / 1_048_576.0);
                        ui.set_update_progress(if total > 0 { done as f32 / total as f32 } else { 0.0 });
                        ui.set_update_status(crate::i18n::tf("Sťahujem… {} / {} MB", &[&mb(done), &mb(total)]).into());
                    })
                });
            });
            let _ = slint::invoke_from_event_loop(move || match result {
                Ok(exe) => {
                    with_ui(|ui| ui.set_update_status(crate::i18n::t("Reštartujem…").into()));
                    // The new exe inherits this process's environment (e.g.
                    // ACINEMA_LIBMPV); settings are saved on every change.
                    match std::process::Command::new(&exe).env_remove("ACINEMA_UPDATE_AUTO").spawn() {
                        Ok(_) => std::process::exit(0),
                        Err(e) => with_ui(|ui| {
                            ui.set_update_busy(false);
                            ui.set_update_status(
                                crate::i18n::tf("Aktualizované, ale appku treba spustiť znova: {}", &[&e]).into(),
                            );
                        }),
                    }
                }
                Err(e) => with_ui(|ui| {
                    ui.set_update_busy(false);
                    ui.set_update_status(e.into());
                }),
            });
        });
    });
    // At start: a few seconds in, so it doesn't compete with the first screen.
    if !crate::store::get().no_update_check && std::env::var_os("ACINEMA_NO_UPDATE_CHECK").is_none() {
        slint::Timer::single_shot(Duration::from_secs(4), || check_async(false));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare() {
        assert!(is_newer("v0.4.1", "0.4.0"));
        assert!(is_newer("1.0", "0.9.9"));
        assert!(!is_newer("v0.4.0", "0.4.0"));
        assert!(!is_newer("garbage", "0.1.0"));
    }

    #[test]
    fn picks_newest_with_all_notes() {
        let list = serde_json::json!([
            {"tag_name": "v0.5.0", "draft": false, "prerelease": false, "body": "## Novinky\n- **A** `x`",
             "assets": [{"name": "AbsoluteCinema-0.5.0-windows-x64.zip", "browser_download_url": "https://x/5.zip", "size": 10}]},
            {"tag_name": "v0.4.1", "draft": false, "prerelease": false, "body": "- B", "assets": []},
            {"tag_name": "v0.6.0", "draft": true, "prerelease": false, "body": "", "assets": []},
            {"tag_name": "v0.4.0", "draft": false, "prerelease": false, "body": "- old", "assets": []}
        ]);
        let r = pick(&list, "0.4.0").unwrap();
        assert_eq!((r.version.as_str(), r.asset_url.as_str(), r.asset_size), ("0.5.0", "https://x/5.zip", 10));
        assert!(r.notes.contains("•  A x") && r.notes.contains("•  B") && !r.notes.contains("old"), "{}", r.notes);
        assert!(pick(&list, "0.5.0").is_none());
        assert_eq!(plain_notes("## Novinky v 1\n- A\n\n## Inštalácia\nRozbaľ"), "•  A");
    }
}
