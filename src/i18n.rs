// SPDX-License-Identifier: GPL-3.0-only
//! UI language. Slovak is the source language: strings in the code are the
//! Slovak text, and `translations/en/LC_MESSAGES/absolute-cinema.po` maps them
//! to English. The `.slint` UI uses the same file through Slint's bundled
//! translations (`@tr`); Rust-side strings (statuses, row titles, messages) go
//! through `t` and `tf` here.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

static ENGLISH: AtomicBool = AtomicBool::new(false);

fn catalog() -> &'static HashMap<String, String> {
    static CATALOG: OnceLock<HashMap<String, String>> = OnceLock::new();
    CATALOG.get_or_init(|| parse_po(include_str!("../translations/en/LC_MESSAGES/absolute-cinema.po")))
}

/// Reads msgid/msgstr pairs from a gettext `.po` file (no plurals/contexts).
fn parse_po(text: &str) -> HashMap<String, String> {
    fn unquote(s: &str) -> String {
        let s = s.trim();
        let s = s.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(s);
        let mut out = String::new();
        let mut chars = s.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some(o) => out.push(o),
                    None => {}
                }
            } else {
                out.push(c);
            }
        }
        out
    }
    let mut map = HashMap::new();
    let (mut id, mut msg, mut target) = (String::new(), String::new(), 0);
    let mut flush = |id: &mut String, msg: &mut String| {
        if !id.is_empty() && !msg.is_empty() {
            map.insert(std::mem::take(id), std::mem::take(msg));
        }
        id.clear();
        msg.clear();
    };
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("msgid ") {
            flush(&mut id, &mut msg);
            id = unquote(rest);
            target = 1;
        } else if let Some(rest) = line.strip_prefix("msgstr ") {
            msg = unquote(rest);
            target = 2;
        } else if line.starts_with('"') {
            match target {
                1 => id.push_str(&unquote(line)),
                2 => msg.push_str(&unquote(line)),
                _ => {}
            }
        } else if line.is_empty() || line.starts_with('#') {
            target = 0;
        }
    }
    flush(&mut id, &mut msg);
    map
}

pub fn is_english() -> bool {
    ENGLISH.load(Ordering::Relaxed)
}

/// The text in the current language (Slovak source text as the key).
pub fn t(sk: &str) -> String {
    if is_english() {
        if let Some(en) = catalog().get(sk) {
            return en.clone();
        }
    }
    sk.to_string()
}

/// Like `t`, then fills each `{}` with the next argument.
pub fn tf(sk: &str, args: &[&dyn std::fmt::Display]) -> String {
    let template = t(sk);
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template.as_str();
    let mut args = args.iter();
    while let Some(i) = rest.find("{}") {
        out.push_str(&rest[..i]);
        match args.next() {
            Some(a) => out.push_str(&a.to_string()),
            None => out.push_str("{}"),
        }
        rest = &rest[i + 2..];
    }
    out.push_str(rest);
    out
}

/// The language to use: the saved choice, else the system's (Slovak and
/// Czech systems get Slovak, others English).
pub fn initial_language() -> String {
    let saved = crate::store::get().language.clone();
    if saved == "sk" || saved == "en" {
        return saved;
    }
    if system_prefers_slovak() { "sk".into() } else { "en".into() }
}

#[cfg(windows)]
fn system_prefers_slovak() -> bool {
    // SAFETY: no arguments; returns the user's UI language id.
    let lang = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
    matches!(lang & 0x3ff, 0x1b | 0x05)
}

#[cfg(not(windows))]
fn system_prefers_slovak() -> bool {
    std::env::var("LANG").is_ok_and(|l| l.starts_with("sk") || l.starts_with("cs"))
}

/// Switches the UI language; `.slint` strings update at once.
pub fn set_language(lang: &str) {
    ENGLISH.store(lang == "en", Ordering::Relaxed);
    // "" selects the source language (Slovak).
    let _ = slint::select_bundled_translation(if lang == "en" { "en" } else { "" });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn po_parsing_and_formatting() {
        let map = parse_po("msgid \"\"\nmsgstr \"Language: en\\n\"\n\nmsgid \"Nájdených {} zdrojov.\"\nmsgstr \"Found {} \"\n\"sources.\"\n");
        assert_eq!(map.get("Nájdených {} zdrojov.").map(String::as_str), Some("Found {} sources."));
        assert!(!map.contains_key(""));
        // Every Rust-side key used with arguments keeps its placeholders.
        for (k, v) in catalog() {
            assert_eq!(k.matches("{}").count(), v.matches("{}").count(), "{k}");
        }
    }
}
