// SPDX-License-Identifier: GPL-3.0-only
//! Reads quality, tags and size out of the free-form text addons put in a
//! stream's name and description, for the source cards and quality filter.

#[derive(Debug, Default, PartialEq)]
pub struct Info {
    /// Badge text: "4K", "1080p", "720p", "480p" or "" when unknown.
    pub quality: String,
    /// 1-based filter bucket, matching the chips after "All":
    /// 1 = 4K, 2 = 1080p/1440p, 3 = 720p, 4 = other.
    pub bucket: usize,
    /// Short technical tags, e.g. "DV · HDR10+ · HEVC · Atmos".
    pub tags: String,
    /// File size as written by the addon, e.g. "4.45 GB".
    pub size: String,
    /// Audio languages the text names (two-letter codes, "multi" for
    /// multi-language releases), from flags and words like "CZ" or "Slovak".
    /// Languages named only as subtitles ("CZ titulky") are left out.
    pub langs: Vec<&'static str>,
    /// Subtitle languages the text names ("CZ titulky", "Subs: EN, CZ").
    pub subs: Vec<&'static str>,
    /// HDR10, HDR10+, HDR or Dolby Vision.
    pub hdr: bool,
}

pub fn parse(title: &str, detail: &str) -> Info {
    let text = format!("{title}\n{detail}");
    // Words with dots kept ("5.1", "h.265") and split on dots too, for
    // release names like "Movie.2160p.HDR.mkv".
    let mut words: Vec<String> = Vec::new();
    for w in text.split(|c: char| !(c.is_alphanumeric() || c == '.' || c == '+')) {
        let w = w.trim_matches('.').to_ascii_lowercase();
        if w.is_empty() {
            continue;
        }
        if w.contains('.') {
            words.extend(w.split('.').filter(|p| !p.is_empty()).map(str::to_string));
        }
        words.push(w);
    }
    let has = |w: &str| words.iter().any(|x| x == w);
    let lower = text.to_lowercase();

    let (quality, bucket) = if has("2160p") || has("4k") || has("uhd") {
        ("4K", 1)
    } else if has("1440p") {
        ("1440p", 2)
    } else if has("1080p") || has("1080i") {
        ("1080p", 2)
    } else if has("720p") {
        ("720p", 3)
    } else if has("576p") || has("480p") || has("sd") {
        ("480p", 4)
    } else {
        ("", 4)
    };

    let mut tags = Vec::new();
    if has("remux") {
        tags.push("REMUX");
    }
    if has("dv") || has("dovi") || lower.contains("dolby vision") {
        tags.push("DV");
    }
    if has("hdr10+") {
        tags.push("HDR10+");
    } else if has("hdr10") {
        tags.push("HDR10");
    } else if has("hdr") {
        tags.push("HDR");
    }
    if has("hevc") || has("x265") || has("h.265") || has("h265") {
        tags.push("HEVC");
    } else if has("av1") {
        tags.push("AV1");
    }
    if has("atmos") {
        tags.push("Atmos");
    }
    if has("7.1") {
        tags.push("7.1");
    } else if has("5.1") {
        tags.push("5.1");
    }

    let hdr = tags.iter().any(|t| t.starts_with("HDR") || *t == "DV");
    let (langs, subs) = languages(&text);
    Info { quality: quality.into(), bucket, tags: tags.join(" · "), size: size(&text), langs, subs, hdr }
}

/// Two-letter code for a language word, flag country or track code.
pub fn lang_code(word: &str) -> Option<&'static str> {
    Some(match word.to_lowercase().as_str() {
        "sk" | "slo" | "slk" | "svk" | "slovak" | "slovensky" | "slovenský" | "slovenčina" | "slovencina" => "sk",
        "cz" | "cs" | "cze" | "ces" | "czech" | "cesky" | "česky" | "český" | "čeština" | "cestina" => "cs",
        "en" | "eng" | "english" | "gb" | "us" | "uk-en" => "en",
        "de" | "ger" | "deu" | "german" | "deutsch" | "at" => "de",
        "hu" | "hun" | "hungarian" | "magyar" => "hu",
        "pl" | "pol" | "polish" | "polski" => "pl",
        "fr" | "fre" | "fra" | "french" | "francais" | "français" => "fr",
        "es" | "spa" | "spanish" | "espanol" | "español" | "latino" | "mx" => "es",
        "it" | "ita" | "italian" | "italiano" => "it",
        "ru" | "rus" | "russian" => "ru",
        "ua" | "ukr" | "ukrainian" => "uk",
        "pt" | "por" | "portuguese" | "br" => "pt",
        "multi" | "dual" | "multi-audio" => "multi",
        _ => return None,
    })
}

fn is_sub_word(w: &str) -> bool {
    matches!(
        w.to_lowercase().as_str(),
        "tit" | "titulky" | "titulkami" | "titulok" | "sub" | "subs" | "subbed" | "subtitles" | "subtitle" | "forced" | "napisy" | "untertitel"
    )
}

/// Audio languages and subtitle languages the text names.
///
/// Subtitles: a language right before a subtitle word ("CZ titulky",
/// "ENG subs"), or languages right after one ("Titulky: CZ, SK",
/// "Subs EN/CZ", "💬 🇨🇿 🇬🇧"). Everything else names the audio.
fn languages(text: &str) -> (Vec<&'static str>, Vec<&'static str>) {
    enum Tok<'a> {
        Flag(&'static str),
        Word(&'a str),
        SubMark,
        Break,
    }
    let ri = |c: char| ('\u{1F1E6}'..='\u{1F1FF}').contains(&c);
    let mut toks: Vec<Tok> = Vec::new();
    let mut chars = text.char_indices().peekable();
    let mut word_start: Option<usize> = None;
    while let Some((i, c)) = chars.next() {
        if c.is_alphanumeric() || c == '-' {
            if word_start.is_none() {
                word_start = Some(i);
            }
            continue;
        }
        if let Some(s0) = word_start.take() {
            toks.push(Tok::Word(&text[s0..i]));
        }
        if ri(c) {
            if let Some(&(_, c2)) = chars.peek() {
                if ri(c2) {
                    chars.next();
                    let cc: String =
                        [c, c2].iter().map(|c| char::from(b'a' + (*c as u32 - 0x1F1E6) as u8)).collect();
                    // Unknown countries still end a run of subtitle flags.
                    toks.push(lang_code(&cc).map(Tok::Flag).unwrap_or(Tok::Break));
                }
            }
        } else if c == '💬' || c == '🔤' {
            toks.push(Tok::SubMark);
        } else if c == '\n' || c == '|' {
            toks.push(Tok::Break);
        }
    }
    if let Some(s0) = word_start {
        toks.push(Tok::Word(&text[s0..]));
    }

    // A language word counts unless it is too ambiguous: two-letter country
    // words are common in release names (e.g. "IT", "DE" as groups), so only
    // in capitals, and "en" only as "EN".
    let word_lang = |w: &str| -> Option<&'static str> {
        let l = lang_code(w)?;
        if w.len() <= 2 && w != w.to_uppercase() {
            return None;
        }
        if l == "en" && w.len() == 2 && w != "EN" {
            return None;
        }
        Some(l)
    };
    let (mut audio, mut subs): (Vec<&'static str>, Vec<&'static str>) = (Vec::new(), Vec::new());
    let push = |v: &mut Vec<&'static str>, l: &'static str| {
        if !v.contains(&l) {
            v.push(l);
        }
    };
    let mut sub_run = false;
    for (n, t) in toks.iter().enumerate() {
        let lang = match t {
            Tok::Flag(l) => Some(*l),
            Tok::Word(w) if is_sub_word(w) => {
                sub_run = true;
                continue;
            }
            Tok::Word(w) => word_lang(w),
            Tok::SubMark => {
                sub_run = true;
                continue;
            }
            Tok::Break => {
                sub_run = false;
                continue;
            }
        };
        let Some(l) = lang else {
            sub_run = false;
            continue;
        };
        let before_sub_word = matches!(toks.get(n + 1), Some(Tok::Word(w)) if is_sub_word(w));
        // "MULTI" always names the audio ("MULTI Subs EN").
        if (sub_run || before_sub_word) && l != "multi" {
            push(&mut subs, l);
        } else {
            push(&mut audio, l);
        }
    }
    (audio, subs)
}

/// First "<number> GB/MB/GiB/MiB" in the text.
fn size(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_digit() && (i == 0 || !chars[i - 1].is_alphanumeric()) {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.' || chars[i] == ',') {
                i += 1;
            }
            let number: String = chars[start..i].iter().collect();
            let mut j = i;
            while j < chars.len() && chars[j] == ' ' {
                j += 1;
            }
            let unit: String = chars[j..(j + 3).min(chars.len())].iter().collect::<String>().to_ascii_uppercase();
            let unit = if unit.starts_with("GIB") || unit.starts_with("GB") {
                Some("GB")
            } else if unit.starts_with("MIB") || unit.starts_with("MB") {
                Some("MB")
            } else {
                None
            };
            if let Some(u) = unit {
                return format!("{} {u}", number.replace(',', "."));
            }
        } else {
            i += 1;
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_aiostreams_card() {
        let i = parse(
            "[TB ⚡] Comet 2160p",
            "🎥 WEB-DL 📺 HEVC 🏷 FLUX 📡 Hulu\n🎧 DD+ 🔊 5.1\n📦 4.06 GB (15.5 Mbps) 🔍 DMM\nOnly.Murders.in.the.Building.S01E01.2160p.HULU.WEB-DL.DDP5.1.H.265-FLUX.mkv",
        );
        assert_eq!(i.quality, "4K");
        assert_eq!(i.bucket, 1);
        assert_eq!(i.tags, "HEVC · 5.1");
        assert_eq!(i.size, "4.06 GB");
    }

    #[test]
    fn reads_hdr_and_dolby_vision() {
        let i = parse("Torrentio 2160p", "📺 HDR10+ | HDR10 | DV\n💾 2.38 GB Atmos REMUX");
        assert_eq!(i.tags, "REMUX · DV · HDR10+ · Atmos");
        assert_eq!(i.size, "2.38 GB");
    }

    #[test]
    fn reads_audio_languages() {
        assert_eq!(parse("Webshare 1080p", "Film.2020.CZ.dabing.1080p.mkv").langs, vec!["cs"]);
        assert_eq!(parse("x 720p", "🇸🇰 🇨🇿 | 2.1 GB").langs, vec!["sk", "cs"]);
        assert_eq!(parse("x", "Movie 2160p MULTI HDR").langs, vec!["multi"]);
        // Subtitles only: not a dub.
        assert!(parse("x", "Movie.1080p.ENG CZ titulky").langs == vec!["en"]);
        assert_eq!(parse("x", "Movie.1080p.ENG CZ titulky").subs, vec!["cs"]);
    }

    #[test]
    fn reads_subtitle_languages() {
        let i = parse("x", "Movie.2160p.CZ.dabing | Titulky: CZ, SK");
        assert_eq!((i.langs, i.subs), (vec!["cs"], vec!["cs", "sk"]));
        let i = parse("x", "🇬🇧 🇩🇪 💬 🇨🇿 🇸🇰\n2.1 GB");
        assert_eq!((i.langs, i.subs), (vec!["en", "de"], vec!["cs", "sk"]));
        let i = parse("x", "Movie 1080p MULTI Subs EN/CZ WEB-DL");
        assert_eq!((i.langs, i.subs), (vec!["multi"], vec!["en", "cs"]));
        assert!(parse("x", "Movie.1080p.CZ.mkv").subs.is_empty());
        assert!(parse("x", "Movie.2160p.DV.mkv").hdr);
        assert!(!parse("x", "Movie.1080p.mkv").hdr);
    }

    #[test]
    fn unknown_quality_goes_to_other() {
        let i = parse("Some source", "file.mkv 700MB");
        assert_eq!((i.quality.as_str(), i.bucket), ("", 4));
        assert_eq!(i.size, "700 MB");
        assert_eq!(parse("x", "S01E01 1080p").quality, "1080p");
        assert_eq!(parse("x", "Movie.720p.mkv").bucket, 3);
    }
}
