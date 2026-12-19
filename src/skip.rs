// SPDX-License-Identifier: GPL-3.0-only
//! Skippable parts of a video: intro, recap and end credits.
//!
//! Two sources, merged per kind (chapters win):
//! - the file's own chapters, when they are named like "Intro", "Opening",
//!   "Recap", "Previously on…", "Credits" or "Ending";
//! - IntroDB (https://introdb.app), a crowd-sourced database of segment
//!   times by IMDb id, season and episode.
//!
//! The chapter title rules follow NuvioDesktop's ChapterSkipIntervals.kt
//! (https://github.com/NuvioMedia/NuvioDesktop, GPL-3.0, © Nuvio authors).

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Intro,
    Recap,
    /// End credits (of an episode or a movie).
    Outro,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Segment {
    pub kind: Kind,
    pub start: f64,
    pub end: f64,
}

const MIN_LEN: f64 = 5.0;
/// Intro and recap chapters longer than this are scenes, not segments.
const MAX_LEN: f64 = 240.0;

/// What a chapter title names, if it is a skippable part. Only titles that
/// are the label itself (plus an optional number) count, so scene titles
/// like "The Opening" or "Alternate Ending" are left alone.
fn classify(title: &str) -> Option<(Kind, bool)> {
    let t = title.trim().to_lowercase();
    if t.contains("post-credits") || t.contains("post credits") || t.contains("mid-credits") || t.contains("after credits") {
        return None;
    }
    let base = t.trim_end_matches(|c: char| c.is_ascii_digit() || c.is_whitespace());
    let base = base.strip_suffix(" theme").or_else(|| base.strip_suffix(" credits")).unwrap_or(base).trim();
    match base {
        "op" | "opening" => Some((Kind::Intro, true)),
        "intro" => Some((Kind::Intro, false)),
        "ed" | "ending" | "credits" | "end credits" | "closing credits" | "end" | "closing" => {
            // "end"/"closing" alone are only credits when "credits" followed.
            if matches!(base, "end" | "closing") && !t.contains("credits") {
                return None;
            }
            Some((Kind::Outro, true))
        }
        "recap" => Some((Kind::Recap, true)),
        _ if base.starts_with("previously") => Some((Kind::Recap, true)),
        _ => None,
    }
}

/// Segments from mpv's `chapter-list` (JSON: [{title, time}, …]).
pub fn from_chapters(json: &str, duration: f64) -> Vec<Segment> {
    let Ok(Value::Array(list)) = serde_json::from_str::<Value>(json) else { return Vec::new() };
    let chapters: Vec<(f64, String)> = list
        .iter()
        .map(|c| (c["time"].as_f64().unwrap_or(0.0), c["title"].as_str().unwrap_or("").to_string()))
        .collect();
    if chapters.len() < 2 || duration <= 0.0 {
        return Vec::new();
    }
    let classified: Vec<(f64, f64, Option<(Kind, bool)>)> = chapters
        .iter()
        .enumerate()
        .map(|(i, (start, title))| {
            let end = chapters.get(i + 1).map(|c| c.0).unwrap_or(duration);
            (*start, end, classify(title))
        })
        .collect();
    // A plain "Intro" chapter counts only when there is no "Opening".
    let has_opening = classified.iter().any(|c| matches!(c.2, Some((Kind::Intro, true))));
    classified
        .into_iter()
        .filter_map(|(start, end, c)| {
            let (kind, explicit) = c?;
            if kind == Kind::Intro && !explicit && has_opening {
                return None;
            }
            let len = end - start;
            if len < MIN_LEN || (kind != Kind::Outro && len > MAX_LEN) {
                return None;
            }
            Some(Segment { kind, start, end })
        })
        .collect()
}

/// Segments from an IntroDB answer.
pub fn from_introdb(json: &Value) -> Vec<Segment> {
    let mut out = Vec::new();
    for (key, kind) in [("intro", Kind::Intro), ("recap", Kind::Recap), ("outro", Kind::Outro)] {
        let s = &json[key];
        let start = s["start_sec"].as_f64().or_else(|| s["start_ms"].as_f64().map(|m| m / 1000.0));
        let end = s["end_sec"].as_f64().or_else(|| s["end_ms"].as_f64().map(|m| m / 1000.0));
        if let (Some(start), Some(mut end)) = (start, end) {
            // Credits stop before a post-credits scene.
            if kind == Kind::Outro {
                if let Some(pc) = json["post_credits"]["start_sec"].as_f64() {
                    if pc > start && pc < end {
                        end = pc;
                    }
                }
            }
            if end - start >= MIN_LEN {
                out.push(Segment { kind, start, end });
            }
        }
    }
    out
}

/// Asks IntroDB for a movie (`tt…`) or an episode (`tt…:season:episode`).
/// Blocking; call off the UI thread.
pub fn fetch(video_id: &str) -> Vec<Segment> {
    let mut parts = video_id.split(':');
    let imdb = parts.next().unwrap_or("");
    if !imdb.starts_with("tt") {
        return Vec::new();
    }
    let url = match (parts.next(), parts.next()) {
        (Some(s), Some(e)) => format!("https://api.introdb.app/segments?imdb_id={imdb}&season={s}&episode={e}"),
        _ => format!("https://api.introdb.app/segments?imdb_id={imdb}&is_movie=true"),
    };
    match crate::addons::get_json(&url) {
        Ok(json) => from_introdb(&json),
        Err(_) => Vec::new(),
    }
}

/// Chapters win over IntroDB for each kind they have.
pub fn merge(chapters: &[Segment], api: &[Segment]) -> Vec<Segment> {
    let mut out: Vec<Segment> = chapters.to_vec();
    for s in api {
        if !chapters.iter().any(|c| c.kind == s.kind) {
            out.push(*s);
        }
    }
    out.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap());
    out
}

/// The segment playing at `t`, unless it is about to end anyway.
pub fn active(segments: &[Segment], t: f64) -> Option<Segment> {
    segments.iter().copied().find(|s| t >= s.start && t < s.end - 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chapter_titles() {
        assert_eq!(classify("Opening"), Some((Kind::Intro, true)));
        assert_eq!(classify("OP 2"), Some((Kind::Intro, true)));
        assert_eq!(classify("Intro"), Some((Kind::Intro, false)));
        assert_eq!(classify("Previously on Breaking Bad"), Some((Kind::Recap, true)));
        assert_eq!(classify("End Credits"), Some((Kind::Outro, true)));
        assert_eq!(classify("Ending Theme"), Some((Kind::Outro, true)));
        assert_eq!(classify("The Opening"), None);
        assert_eq!(classify("Alternate Ending"), None);
        assert_eq!(classify("Post-Credits Scene"), None);
        assert_eq!(classify("Chapter 3"), None);
    }

    #[test]
    fn chapters_and_merge() {
        let json = r#"[{"title":"Recap","time":0},{"title":"Intro","time":40},{"title":"Chapter 1","time":95},{"title":"Credits","time":1250}]"#;
        let segs = from_chapters(json, 1320.0);
        assert_eq!(segs.len(), 3, "{segs:?}");
        assert_eq!(segs[1], Segment { kind: Kind::Intro, start: 40.0, end: 95.0 });
        let api = from_introdb(&serde_json::json!({
            "intro": {"start_sec": 102, "end_sec": 134},
            "outro": {"start_sec": 1232, "end_sec": 1316},
            "post_credits": {"start_sec": 1300, "end_sec": 1316},
            "recap": null
        }));
        assert_eq!(api[1], Segment { kind: Kind::Outro, start: 1232.0, end: 1300.0 });
        let merged = merge(&segs, &api);
        // Chapters have all three kinds, so IntroDB adds nothing.
        assert_eq!(merged.len(), 3);
        let merged = merge(&[], &api);
        assert_eq!(active(&merged, 110.0).map(|s| s.kind), Some(Kind::Intro));
        assert_eq!(active(&merged, 133.5), None);
    }
}
