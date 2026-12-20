// SPDX-License-Identifier: GPL-3.0-only
//! "Stats for nerds": a panel over the video with what mpv reports about the
//! stream, the decoder, the colors and the buffer, refreshed twice a second
//! while it is open. Turned on from the gear menu.

use crate::i18n::t;
use crate::{with_ui, StatRow};
use slint::{Model, ModelRc, VecModel};
use std::rc::Rc;
use std::time::Duration;

thread_local! {
    static ROWS: Rc<VecModel<StatRow>> = Rc::new(VecModel::default());
    static TIMER: slint::Timer = slint::Timer::default();
}

pub fn install(ui: &crate::AppWindow) {
    ROWS.with(|m| ui.set_stats(ModelRc::from(m.clone())));
    ui.on_stats_toggled(|on| {
        with_ui(|ui| ui.set_stats_on(on));
        if on {
            refresh();
            TIMER.with(|t| t.start(slint::TimerMode::Repeated, Duration::from_millis(500), refresh));
        } else {
            TIMER.with(|t| t.stop());
        }
    });    // Test aid: ACINEMA_STATS=1 opens the panel.
    if std::env::var_os("ACINEMA_STATS").is_some() {
        ui.invoke_stats_toggled(true);
    }
}

fn row(label: &str, value: String) -> StatRow {
    StatRow { label: label.into(), value: value.into() }
}

fn refresh() {
    let Some(p) = crate::ready_player() else { return };
    let get = |k: &str| p.get(k).unwrap_or_default();
    let osd = |k: &str| p.get_osd(k).unwrap_or_default();
    let num = |k: &str| p.get(k).and_then(|v| v.parse::<f64>().ok());
    let dash = |v: String| if v.is_empty() { "—".to_string() } else { v };
    let mut rows = Vec::new();

    if let Some(s) = crate::playing_stream() {
        rows.push(row(&t("Zdroj"), dash(s.source.clone())));
        let first = s.title.lines().next().unwrap_or("").to_string();
        rows.push(row(&t("Stream"), dash(first)));
    }
    if let Some(e) = crate::playing_entry() {
        rows.push(row(&t("ID videa"), e.video_id));
    }

    // Video: size, frame rate, codec, decoder.
    let (w, h) = (get("video-params/w"), get("video-params/h"));
    let fps = num("container-fps").map(|f| format!(" @ {f:.3} fps")).unwrap_or_default();
    let disp = num("estimated-display-fps").map(|f| format!(" ({} {f:.0} Hz)", t("obrazovka"))).unwrap_or_default();
    rows.push(row(&t("Rozlíšenie"), if w.is_empty() { "—".into() } else { format!("{w}×{h}{fps}{disp}") }));
    let hw = get("hwdec-current");
    let hw = if hw.is_empty() || hw == "no" { t("softvér").to_string() } else { hw };
    rows.push(row(&t("Video kodek"), format!("{} · {} · {hw}", dash(get("video-format").to_uppercase()), get("video-params/pixelformat"))));
    rows.push(row(&t("Bitrate videa"), dash(osd("video-bitrate"))));

    // Colors (HDR / Dolby Vision).
    // As decoded: video-params already show the SDR output of the HDR filter.
    let colors = [get("video-dec-params/primaries"), get("video-dec-params/gamma"), get("video-dec-params/colormatrix")]
        .into_iter()
        .filter(|v| !v.is_empty())
        .collect::<Vec<_>>()
        .join(" / ");
    let peak = num("video-dec-params/sig-peak").filter(|p| *p > 1.0).map(|p| format!(" · {} {:.0} nits", t("špička"), p * 203.0)).unwrap_or_default();
    let dovi = if !get("vf").contains("libplacebo") {
        ""
    } else if get("video-dec-params/colormatrix") == "dolbyvision" {
        " · Dolby Vision → SDR"
    } else {
        " · HDR → SDR (libplacebo)"
    };
    rows.push(row(&t("Farby"), format!("{}{peak}{dovi}", dash(colors))));
    rows.push(row(
        &t("Výstup"),
        if crate::hdrwin::active() {
            // What mpv actually sends to the display (its output target).
            let trc = get("video-target-params/gamma");
            let prim = get("video-target-params/primaries");
            let luma = num("video-target-params/max-luma").map(|l| format!(" · max {l:.0} nits")).unwrap_or_default();
            if trc == "pq" || trc == "hlg" {
                format!("HDR10 · {} · {}{luma} · Direct3D 11", trc.to_uppercase(), dash(prim))
            } else {
                format!("{} · {} / {} · Direct3D 11", t("SDR (HDR sa prevádza)"), dash(trc), dash(prim))
            }
        } else if crate::hdr::is_on() {
            t("Windows HDR zapnuté · SDR obraz kódovaný pre sRGB").into()
        } else {
            t("SDR").into()
        },
    ));

    // Audio.
    let ch = get("audio-params/channel-count");
    let rate = num("audio-params/samplerate").map(|r| format!(" · {:.1} kHz", r / 1000.0)).unwrap_or_default();
    let lang = get("current-tracks/audio/lang");
    let lang = if lang.is_empty() { String::new() } else { format!(" · {}", crate::tracks::language(&lang)) };
    rows.push(row(
        &t("Zvuk"),
        format!("{} · {} ch{rate} · {}{lang}", dash(get("audio-codec-name")), dash(ch), dash(osd("audio-bitrate"))),
    ));

    // Playback health.
    let drops = format!(
        "{} {} · {} {}",
        get("frame-drop-count").parse::<i64>().unwrap_or(0),
        t("zobrazenie"),
        get("decoder-frame-drop-count").parse::<i64>().unwrap_or(0),
        t("dekóder")
    );
    rows.push(row(&t("Zahodené snímky"), drops));
    rows.push(row(&t("A/V synchronizácia"), num("avsync").map(|a| format!("{:+.0} ms", a * 1000.0)).unwrap_or_else(|| "—".into())));

    // Network and buffer.
    let ahead = num("demuxer-cache-duration").map(|d| format!("{d:.1} s")).unwrap_or_else(|| "—".into());
    rows.push(row(&t("Vyrovnávacia pamäť"), format!("{ahead} {}", t("dopredu"))));
    rows.push(row(&t("Rýchlosť siete"), dash(osd("cache-speed"))));
    let size = num("file-size").map(|b| format!("{:.2} GB", b / 1e9)).unwrap_or_else(|| "—".into());
    rows.push(row(&t("Veľkosť súboru"), size));

    ROWS.with(|m| {
        if m.iter().collect::<Vec<_>>() != rows {
            m.set_vec(rows);
        }
    });
}
