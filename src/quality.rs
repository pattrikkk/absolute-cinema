// SPDX-License-Identifier: GPL-3.0-only
//! The player's quality menu (gear button): the other streams of the video
//! that plays, one row per resolution and dynamic range. A stream is one file
//! in one resolution, so changing the quality means switching to another
//! stream: it keeps the position and, when it can, the dub that is playing.

use crate::addons::Stream;
use crate::i18n::{t, tf};
use crate::stream_info;
use crate::{with_ui, TrackItem};
use slint::{Model, ModelRc, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub quality: String,
    pub bucket: usize,
    pub hdr: bool,
    pub stream: Stream,
    /// The stream has the wanted dub (or no dub is wanted).
    pub dub_ok: bool,
    pub current: bool,
}

#[derive(Default)]
struct State {
    video_id: String,
    streams: Vec<Stream>,
    total: usize,
    answered: usize,
    cancel: Option<Arc<AtomicBool>>,
    generation: u64,
    rows: Vec<Row>,
    /// Language of the audio track that plays (two-letter code).
    audio_lang: Option<&'static str>,
}

thread_local! {
    static S: RefCell<State> = RefCell::new(State::default());
    static ITEMS: Rc<VecModel<TrackItem>> = Rc::new(VecModel::default());
}

pub fn install(ui: &crate::AppWindow) {
    ITEMS.with(|m| ui.set_quality_items(ModelRc::from(m.clone())));
    ui.on_quality_open(open);
    ui.on_quality_pick(|id| pick(id));
}

/// The audio track changed: its language is the dub to keep.
pub fn set_audio_lang(code: Option<&str>) {
    let l = code.and_then(stream_info::lang_code).filter(|l| *l != "multi");
    let changed = S.with(|s| {
        let mut s = s.borrow_mut();
        let changed = s.audio_lang != l;
        s.audio_lang = l;
        changed
    });
    if changed && S.with(|s| !s.borrow().video_id.is_empty()) {
        rebuild();
    }
}

/// A new video plays: forget the streams of the last one.
pub fn reset() {
    S.with(|s| {
        let mut s = s.borrow_mut();
        if let Some(c) = s.cancel.take() {
            c.store(true, Ordering::Relaxed);
        }
        s.generation += 1;
        s.video_id.clear();
        s.streams.clear();
        s.rows.clear();
        s.total = 0;
        s.answered = 0;
    });
    ITEMS.with(|m| m.set_vec(vec![]));
}

/// The menu opens: list the streams of what plays, searching once per video
/// (or taking the list the details page already has).
fn open() {
    let Some(entry) = crate::playing_entry() else {
        S.with(|s| s.borrow_mut().rows.clear());
        ITEMS.with(|m| m.set_vec(vec![]));
        with_ui(|ui| ui.set_quality_status(t("Pre toto video nie sú ďalšie zdroje.").into()));
        return;
    };
    if S.with(|s| s.borrow().video_id == entry.video_id) {
        rebuild();
        return;
    }
    reset();
    let generation = S.with(|s| {
        let mut s = s.borrow_mut();
        s.video_id = entry.video_id.clone();
        s.generation
    });
    if let Some(streams) = crate::details::streams_for(&entry.video_id) {
        S.with(|s| {
            let mut s = s.borrow_mut();
            s.streams = streams;
            s.total = 0;
        });
        rebuild();
        return;
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let target = crate::sources::Target {
        kind: entry.kind.clone(),
        video_id: entry.video_id.clone(),
        tmdb_id: crate::details::tmdb_for(&entry.meta_id),
        season: entry.season,
        episode: entry.episode,
    };
    let settings = crate::store::snapshot();
    let (total, _) = crate::sources::search(&settings, target, cancel.clone(), move |ev| {
        let _ = slint::invoke_from_event_loop(move || {
            let fresh = S.with(|s| {
                let mut s = s.borrow_mut();
                if s.generation != generation {
                    return false;
                }
                s.answered += 1;
                if let crate::sources::Event::Found { streams, .. } = ev {
                    s.streams.extend(streams);
                }
                true
            });
            if fresh {
                rebuild();
            }
        });
    });
    S.with(|s| {
        let mut s = s.borrow_mut();
        s.total = total;
        s.cancel = Some(cancel);
    });
    rebuild();
}

fn rebuild() {
    let current = crate::playing_stream();
    let (rows, status) = S.with(|s| {
        let mut s = s.borrow_mut();
        let want = s.audio_lang.or_else(|| current.as_ref().and_then(text_lang));
        s.rows = build_rows(&s.streams, current.as_ref(), want);
        let searching = s.answered < s.total;
        let status = if searching {
            tf("Hľadám zdroje… {}/{}", &[&s.answered, &s.total])
        } else if s.rows.len() <= 1 {
            t("Iné rozlíšenia pre toto video sa nenašli.").into()
        } else {
            String::new()
        };
        let lang_name = want.map(|l| crate::tracks::language(l)).unwrap_or_default();
        let rows: Vec<TrackItem> = s
            .rows
            .iter()
            .enumerate()
            .map(|(i, r)| item(i, r, &lang_name))
            .collect();
        (rows, status)
    });
    ITEMS.with(|m| {
        if m.iter().collect::<Vec<_>>() != rows {
            m.set_vec(rows);
        }
    });
    with_ui(|ui| ui.set_quality_status(status.into()));
}

fn item(i: usize, r: &Row, lang_name: &str) -> TrackItem {
    let info = stream_info::parse(&r.stream.title, &r.stream.detail);
    let mut label = if r.quality.is_empty() { t("Neznáma kvalita").to_string() } else { r.quality.clone() };
    if r.hdr {
        label.push_str(" HDR");
    }
    let detail: Vec<&str> = [info.tags.as_str(), info.size.as_str(), r.stream.source.as_str()]
        .into_iter()
        .filter(|x| !x.is_empty())
        .collect();
    TrackItem {
        id: i as i32,
        label: label.into(),
        detail: detail.join(" · ").into(),
        note: if r.dub_ok || lang_name.is_empty() {
            "".into()
        } else {
            tf("V tomto rozlíšení nie je dabing: {}", &[&lang_name]).into()
        },
        selected: r.current,
    }
}

/// The dub a stream's text names, when it names exactly one language.
fn text_lang(s: &Stream) -> Option<&'static str> {
    let info = stream_info::parse(&s.title, &s.detail);
    let l: Vec<&str> = info.langs.into_iter().filter(|l| *l != "multi").collect();
    (l.len() == 1).then(|| l[0])
}

/// Whether a stream has the dub `want`: it names it, is multi-language, or
/// (for English, the usual original) names no language at all.
fn has_dub(s: &Stream, want: &str) -> bool {
    let langs = stream_info::parse(&s.title, &s.detail).langs;
    langs.contains(&want) || langs.contains(&"multi") || (want == "en" && langs.is_empty())
}

/// One row per resolution and dynamic range, highest first. In each, the
/// stream that plays, else one with the dub, else one from the same source,
/// else the first found.
pub fn build_rows(streams: &[Stream], current: Option<&Stream>, want: Option<&str>) -> Vec<Row> {
    let mut rows: Vec<Row> = Vec::new();
    let mut all: Vec<&Stream> = streams.iter().collect();
    if let Some(c) = current {
        if !streams.contains(c) {
            all.insert(0, c);
        }
    }
    let score = |s: &Stream| -> i32 {
        let mut sc = 0;
        if Some(s) == current {
            sc += 100;
        }
        if want.is_none_or(|w| has_dub(s, w)) {
            sc += 10;
        }
        if current.is_some_and(|c| !c.source.is_empty() && c.source == s.source) {
            sc += 1;
        }
        sc
    };
    for s in all {
        let info = stream_info::parse(&s.title, &s.detail);
        let row = Row {
            quality: info.quality.clone(),
            bucket: info.bucket,
            hdr: info.hdr,
            stream: s.clone(),
            dub_ok: want.is_none_or(|w| has_dub(s, w)),
            current: Some(s) == current,
        };
        match rows.iter_mut().find(|r| r.quality == row.quality && r.hdr == row.hdr) {
            Some(r) if score(s) > score(&r.stream) => *r = row,
            Some(_) => {}
            None => rows.push(row),
        }
    }
    let rank = |q: &str| match q {
        "4K" => 0,
        "1440p" => 1,
        "1080p" => 2,
        "720p" => 3,
        "480p" => 4,
        _ => 5,
    };
    rows.sort_by_key(|r| (rank(&r.quality), !r.hdr));
    rows
}

fn pick(id: i32) {
    let row = S.with(|s| s.borrow().rows.get(id.max(0) as usize).cloned());
    with_ui(|ui| ui.set_track_menu(0));
    let Some(row) = row else { return };
    if row.current {
        return;
    }
    let want = S.with(|s| s.borrow().audio_lang).or_else(|| crate::playing_stream().as_ref().and_then(text_lang));
    crate::switch_stream(row.stream, want);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(source: &str, title: &str) -> Stream {
        Stream { source: source.into(), title: title.into(), detail: String::new(), url: format!("http://x/{title}"), headers: vec![], subtitles: vec![] }
    }

    #[test]
    fn groups_by_resolution_and_keeps_the_dub() {
        let current = s("A", "Film 2160p DV CZ");
        let found = vec![
            current.clone(),
            s("B", "Film 2160p HDR10 ENG"),
            s("A", "Film 1080p ENG"),
            s("B", "Film 1080p CZ dabing"),
            s("A", "Film 720p ENG"),
        ];
        let rows = build_rows(&found, Some(&current), Some("cs"));
        let names: Vec<(String, bool)> = rows.iter().map(|r| (r.quality.clone(), r.hdr)).collect();
        assert_eq!(names, vec![("4K".into(), true), ("1080p".into(), false), ("720p".into(), false)]);
        // 4K row keeps the stream that plays; 1080p takes the Czech dub over
        // the same source; 720p has no Czech dub.
        assert!(rows[0].current);
        assert_eq!(rows[1].stream.source, "B");
        assert!(rows[1].dub_ok);
        assert!(!rows[2].dub_ok);
    }

    #[test]
    fn hdr_and_sdr_are_separate_rows() {
        let found = vec![s("A", "Film 2160p HDR"), s("A", "Film 2160p")];
        let rows = build_rows(&found, None, None);
        assert_eq!(rows.len(), 2);
        assert!(rows[0].hdr && !rows[1].hdr);
        assert!(rows.iter().all(|r| r.dub_ok));
    }
}
