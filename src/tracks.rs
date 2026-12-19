// SPDX-License-Identifier: GPL-3.0-only
//! Turns mpv's `track-list` JSON into the rows of the player's track menu.

use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    pub id: i64,
    pub label: String,
    pub detail: String,
    pub selected: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tracks {
    pub audio: Vec<Track>,
    /// Subtitle tracks, preceded by an "Off" row with id 0.
    pub subs: Vec<Track>,
    pub sub_count: usize,
    /// Dolby Vision profile of the playing video track, if it has one.
    pub dovi_profile: Option<i64>,
    /// Language code of the selected audio track, as the file names it.
    pub audio_lang: Option<String>,
}

pub fn parse(json: &str) -> Tracks {
    let list: Vec<Value> = serde_json::from_str(json).unwrap_or_default();
    let mut out = Tracks::default();
    let mut any_sub_selected = false;
    for t in &list {
        let kind = t["type"].as_str().unwrap_or("");
        if kind == "video" && t["selected"].as_bool() == Some(true) {
            out.dovi_profile = t["dolby-vision-profile"].as_i64();
        }
        if kind != "audio" && kind != "sub" {
            continue;
        }
        let n = if kind == "audio" { out.audio.len() } else { out.sub_count } + 1;
        let track = describe(t, n);
        if kind == "audio" && track.selected {
            out.audio_lang = t["lang"].as_str().map(str::to_string);
        }
        if kind == "audio" {
            out.audio.push(track);
        } else {
            any_sub_selected |= track.selected;
            out.sub_count += 1;
            out.subs.push(track);
        }
    }
    out.subs.insert(
        0,
        Track { id: 0, label: crate::i18n::t("Vypnuté").into(), detail: String::new(), selected: !any_sub_selected },
    );
    out
}

fn describe(t: &Value, n: usize) -> Track {
    let title = t["title"].as_str().unwrap_or("").trim().to_string();
    let lang = t["lang"].as_str().map(language).unwrap_or_default();
    let label = match (lang.is_empty(), title.is_empty()) {
        (false, _) => lang.clone(),
        (true, false) => title.clone(),
        (true, true) => crate::i18n::tf("Stopa {}", &[&n]),
    };
    let mut detail = Vec::new();
    if !lang.is_empty() && !title.is_empty() && !title.eq_ignore_ascii_case(&lang) {
        detail.push(title);
    }
    if let Some(c) = t["codec"].as_str() {
        detail.push(codec(c));
    }
    if let Some(ch) = t["demux-channel-count"].as_i64() {
        detail.push(channels(ch));
    }
    if t["forced"].as_bool() == Some(true) {
        detail.push(crate::i18n::t("Vynútené").into());
    }
    if t["external"].as_bool() == Some(true) {
        detail.push(crate::i18n::t("Externé").into());
    }
    Track {
        id: t["id"].as_i64().unwrap_or(0),
        label,
        detail: detail.join(" · "),
        selected: t["selected"].as_bool() == Some(true),
    }
}

pub fn language(code: &str) -> String {
    let name = match code.to_ascii_lowercase().as_str() {
        "sk" | "slo" | "slk" => "Slovenčina",
        "cs" | "cze" | "ces" => "Čeština",
        "en" | "eng" => "Angličtina",
        "de" | "ger" | "deu" => "Nemčina",
        "fr" | "fre" | "fra" => "Francúzština",
        "es" | "spa" => "Španielčina",
        "it" | "ita" => "Taliančina",
        "pl" | "pol" => "Poľština",
        "hu" | "hun" => "Maďarčina",
        "ru" | "rus" => "Ruština",
        "uk" | "ukr" => "Ukrajinčina",
        "pt" | "por" => "Portugalčina",
        "nl" | "dut" | "nld" => "Holandčina",
        "ja" | "jpn" => "Japončina",
        "ko" | "kor" => "Kórejčina",
        "zh" | "chi" | "zho" => "Čínština",
        "tr" | "tur" => "Turečtina",
        "hr" | "hrv" => "Chorvátčina",
        "ro" | "rum" | "ron" => "Rumunčina",
        "sv" | "swe" => "Švédčina",
        "und" | "" => return String::new(),
        other => return other.to_uppercase(),
    };
    crate::i18n::t(name)
}

fn codec(c: &str) -> String {
    match c {
        "subrip" => "SRT".into(),
        "ass" | "ssa" => "ASS".into(),
        "hdmv_pgs_subtitle" => "PGS".into(),
        "dvd_subtitle" => "VobSub".into(),
        "webvtt" => "WebVTT".into(),
        "mov_text" => "Text".into(),
        "eia_608" | "cc_dec" => crate::i18n::t("Skryté titulky (CC)").into(),
        "eac3" => "E-AC-3".into(),
        "ac3" => "AC-3".into(),
        "truehd" => "TrueHD".into(),
        "dts" => "DTS".into(),
        "aac" => "AAC".into(),
        "opus" => "Opus".into(),
        "flac" => "FLAC".into(),
        "mp3" => "MP3".into(),
        other => other.to_uppercase(),
    }
}

fn channels(n: i64) -> String {
    match n {
        1 => "mono".into(),
        2 => "stereo".into(),
        6 => "5.1".into(),
        8 => "7.1".into(),
        n => format!("{n} kan."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_dub_and_subtitles() {
        let json = r#"[
            {"id":1,"type":"video","codec":"hevc"},
            {"id":1,"type":"audio","lang":"eng","codec":"eac3","demux-channel-count":6,"selected":true},
            {"id":2,"type":"audio","lang":"cze","title":"Dabing","codec":"ac3","demux-channel-count":2},
            {"id":1,"type":"sub","lang":"slo","codec":"subrip"},
            {"id":2,"type":"sub","lang":"eng","title":"SDH","codec":"hdmv_pgs_subtitle","forced":true}
        ]"#;
        let t = parse(json);
        assert_eq!(t.audio.len(), 2);
        assert_eq!(t.audio[0].label, "Angličtina");
        assert_eq!(t.audio[0].detail, "E-AC-3 · 5.1");
        assert!(t.audio[0].selected);
        assert_eq!(t.audio[1].label, "Čeština");
        assert_eq!(t.audio[1].detail, "Dabing · AC-3 · stereo");
        assert_eq!(t.sub_count, 2);
        assert_eq!(t.subs[0].label, "Vypnuté");
        assert!(t.subs[0].selected);
        assert_eq!(t.subs[1].label, "Slovenčina");
        assert_eq!(t.subs[2].detail, "SDH · PGS · Vynútené");
    }

    #[test]
    fn falls_back_to_title_or_number() {
        let t = parse(r#"[{"id":3,"type":"sub","title":"Forced","selected":true},{"id":4,"type":"sub"}]"#);
        assert_eq!(t.subs[1].label, "Forced");
        assert!(!t.subs[0].selected);
        assert_eq!(t.subs[2].label, "Stopa 2");
        assert_eq!(parse("garbage"), Tracks { subs: parse("[]").subs, ..Default::default() });
    }
}
