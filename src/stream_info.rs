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

    Info { quality: quality.into(), bucket, tags: tags.join(" · "), size: size(&text) }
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
    fn unknown_quality_goes_to_other() {
        let i = parse("Some source", "file.mkv 700MB");
        assert_eq!((i.quality.as_str(), i.bucket), ("", 4));
        assert_eq!(i.size, "700 MB");
        assert_eq!(parse("x", "S01E01 1080p").quality, "1080p");
        assert_eq!(parse("x", "Movie.720p.mkv").bucket, 3);
    }
}
