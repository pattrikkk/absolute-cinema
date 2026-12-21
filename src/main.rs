// SPDX-License-Identifier: GPL-3.0-only
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod addons;
mod continue_watching;
mod details;
mod hdr;
mod hdrwin;
mod history;
mod home;
mod i18n;
mod images;
mod mpv;
mod perf;
mod playlog;
mod plugins;
mod preview;
mod quality;
mod stats;
mod quick_search;
mod settings_page;
mod skip;
mod sources;
#[cfg(test)]
mod sources_test;
mod store;
mod stream_info;
mod theme;
mod throttle;
mod tracks;
mod upnext;
mod update;
mod video;

use slint::ComponentHandle;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

slint::include_modules!();

/// Big Buck Bunny (CC BY 3.0, Blender Foundation) as an adaptive HLS stream.
/// Used only by the smoke test.
const DEMO_STREAM: &str = "https://test-streams.mux.dev/x36xhzz/x36xhzz.m3u8";
const BROWSER_UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36";

pub const IMG_CARD: u64 = 1;
pub const IMG_HERO: u64 = 2;
pub const IMG_DETAIL_BACKDROP: u64 = 3;
pub const IMG_DETAIL_POSTER: u64 = 4;
pub const IMG_EPISODE: u64 = 5;
pub const IMG_QUICK: u64 = 6;
pub const IMG_CONTINUE: u64 = 7;
pub const IMG_NEXT: u64 = 8;

pub fn image_key(kind: u64, a: u32, b: u32) -> u64 {
    (kind << 56) | ((a as u64 & 0x0fff_ffff) << 28) | (b as u64 & 0x0fff_ffff)
}

thread_local! {
    static UI: RefCell<Option<slint::Weak<AppWindow>>> = const { RefCell::new(None) };
    static STATE: RefCell<State> = RefCell::new(State::default());
    static HIDE_TIMER: slint::Timer = slint::Timer::default();
    static CLICK_TIMER: slint::Timer = slint::Timer::default();
    // Track menus keep their models: rows are updated in place, so a pick
    // animates (selection pill, ripple) instead of rebuilding the list.
    static AUDIO_ROWS: Rc<slint::VecModel<TrackItem>> = Rc::new(slint::VecModel::default());
    static SUB_ROWS: Rc<slint::VecModel<TrackItem>> = Rc::new(slint::VecModel::default());
}

/// Replaces a model's rows, touching only rows that changed when the length
/// stays the same.
fn update_rows(model: &slint::VecModel<TrackItem>, items: Vec<TrackItem>) {
    use slint::Model;
    if model.row_count() != items.len() {
        model.set_vec(items);
        return;
    }
    for (i, item) in items.into_iter().enumerate() {
        if model.row_data(i).as_ref() != Some(&item) {
            model.set_row_data(i, item);
        }
    }
}

static LOADER: OnceLock<images::Loader> = OnceLock::new();
static PLAYER: OnceLock<Result<mpv::Player, String>> = OnceLock::new();
static VIDEO_ALIVE: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
struct State {
    duration: f64,
    shown_second: i64,
    volume: f64,
    /// Playback speed (0 until mpv reports it; treated as 1).
    speed: f64,
    fullscreen: bool,
    /// Subtitles to attach once the current file has loaded.
    pending_subs: Vec<(String, String)>,
    /// Page to return to from the player.
    player_return: i32,
    /// What is playing, for the watch history (None for a bare URL).
    playing: Option<history::Entry>,
    /// When the position was last recorded / written to disk.
    recorded: Option<Instant>,
    saved: Option<Instant>,
    /// The Dolby Vision filter is on for the current file.
    dovi_vf: bool,
    /// Dolby Vision profile and transfer curve of the current video.
    dovi_profile: Option<i64>,
    transfer: String,
    /// Dolby Vision profile from the track list, and the decoded color
    /// matrix (profile 5 shows as "dolbyvision" even without the former).
    track_dovi: Option<i64>,
    matrix: String,
    /// A direct resume from "Continue watching": the title and video to open
    /// instead if the saved stream no longer plays.
    resume_fallback: Option<(addons::Meta, String)>,
    /// A quality switch: where the new stream starts and the dub to keep.
    switch_start: Option<f64>,
    switch_alang: Option<&'static str>,
}

/// Counts loadfile commands: a stop queued for an older video must not stop
/// a newer one.
static PLAY_GEN: std::sync::Mutex<u64> = std::sync::Mutex::new(0);

/// Track language codes mpv's `alang` should try for a two-letter code.
fn lang_track_codes(l: &str) -> String {
    match l {
        "sk" => "sk,slo,slk".into(),
        "cs" => "cs,cze,ces".into(),
        "en" => "en,eng".into(),
        "de" => "de,ger,deu".into(),
        "fr" => "fr,fre,fra".into(),
        "hu" => "hu,hun".into(),
        "pl" => "pl,pol".into(),
        "es" => "es,spa".into(),
        "it" => "it,ita".into(),
        "ru" => "ru,rus".into(),
        "uk" => "uk,ukr".into(),
        "pt" => "pt,por".into(),
        other => other.into(),
    }
}

/// Dolby Vision video needs its RPU applied to get the right colors: profile
/// 5 has no HDR10 base at all (without it the picture turns green and
/// purple), and the others look better with it. mpv's OpenGL renderer used
/// by the libmpv render API cannot do that, so libplacebo does it in the
/// filter chain (on the GPU, through Vulkan) and hands mpv plain SDR BT.709.
const DOVI_VF: &str = "lavfi=[libplacebo=apply_dolbyvision=1:colorspace=bt709:color_primaries=bt709:color_trc=bt709:range=tv:format=yuv420p]";

fn apply_dovi(profile: Option<i64>) {
    // Test aid: ACINEMA_FORCE_DOVI=<profile> treats any video as Dolby Vision.
    let profile = profile.or_else(|| std::env::var("ACINEMA_FORCE_DOVI").ok().and_then(|p| p.parse().ok()));
    // Some streams carry no Dolby Vision record in the container; the decoder
    // still reports profile 5's IPT matrix. Without the filter: green tint.
    let profile = profile.or_else(|| STATE.with(|s| (s.borrow().matrix == "dolbyvision").then_some(5)));
    // HDR10 / HLG too: mpv's OpenGL renderer tone maps them with a green
    // cast on some content; libplacebo's tone mapping is the reliable one.
    let hdr = STATE.with(|s| matches!(s.borrow().transfer.as_str(), "pq" | "hlg"));
    // With real HDR output, mpv (gpu-next) does all of it itself.
    let want = (profile.is_some() || hdr) && std::env::var_os("ACINEMA_NO_DOVI").is_none() && !hdrwin::active();
    let changed = STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.dovi_profile = profile;
        let changed = s.dovi_vf != want;
        s.dovi_vf = want;
        changed
    });
    perf::set_dovi(profile, want);
    if !changed {
        return;
    }
    playlog::note(&format!("HDR (Dolby Vision {profile:?}): libplacebo SDR filter {}", if want { "on" } else { "off" }));
    if let Some(p) = ready_player() {
        p.set_property("vf", if want { DOVI_VF } else { "" });
    }
}

/// Real HDR output (a native D3D11 window under the app) while an HDR video
/// plays on the player page and Windows HDR is on; inside the app otherwise.
pub fn update_hdr_out() {
    let (transfer, dovi) = STATE.with(|s| {
        let s = s.borrow();
        (s.transfer.clone(), s.dovi_profile)
    });
    let hdr_video = matches!(transfer.as_str(), "pq" | "hlg") || dovi.is_some();
    let on_player = with_ui_get(|ui| ui.get_page() == 2).unwrap_or(false);
    let want = on_player && hdr_video && hdr::is_on() && std::env::var_os("ACINEMA_NO_HDR_OUT").is_none();
    if want == hdrwin::active() {
        return;
    }
    if want {
        hdrwin::enter();
    } else {
        hdrwin::leave();
    }
    // The Dolby Vision filter is only needed for SDR output.
    apply_dovi(dovi);
}

thread_local! {
    static CACHED: std::rc::Rc<slint::VecModel<TimeRange>> = std::rc::Rc::new(slint::VecModel::default());
    static LAST_SCRUB: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

/// Shows the downloaded stretches on the seek bar (rounded to half a
/// second, so the model only changes when the bar would).
fn set_cached_ranges(ranges: &[(f64, f64)]) {
    use slint::Model;
    // Like YouTube: only the stretch the playhead is in (older stretches
    // from before a seek would look like random marks on the bar).
    let pos = with_ui_get(|ui| ui.get_position() as f64).unwrap_or(0.0);
    let rows: Vec<TimeRange> = ranges
        .iter()
        .filter(|(a, b)| *a - 1.0 <= pos && pos <= *b + 1.0)
        .map(|(a, b)| TimeRange { start: ((a * 2.0).floor() / 2.0) as f32, end: ((b * 2.0).ceil() / 2.0) as f32 })
        .collect();
    CACHED.with(|m| {
        if m.iter().collect::<Vec<_>>() != rows {
            m.set_vec(rows);
        }
    });
}

/// Seeks to exactly `t` (decodes from the keyframe before it), like a
/// click on YouTube's bar: the frame shown is the one at that time.
pub fn seek_to(t: f64) {
    LAST_SCRUB.with(|l| l.set(None));
    if let Some(p) = ready_player() {
        let _ = p.command(&["seek", &format!("{t:.3}"), "absolute+exact"]);
    }
    with_ui(|ui| ui.set_position(t as f32));
    show_controls();
}

/// The stream playing now, if it belongs to a title.
pub fn playing_entry() -> Option<history::Entry> {
    STATE.with(|s| s.borrow().playing.clone())
}

/// Another stream of the same video (quality menu): starts where this one
/// is and prefers the audio track in `lang`.
pub fn switch_stream(stream: addons::Stream, lang: Option<&'static str>) {
    let (pos, title) = with_ui_get(|ui| (ui.get_position() as f64, ui.get_player_title().to_string())).unwrap_or_default();
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.switch_start = Some(pos);
        s.switch_alang = lang;
    });
    play(stream, title);
}

pub fn playing_stream() -> Option<addons::Stream> {
    STATE.with(|s| s.borrow().playing.as_ref().and_then(|e| e.stream.clone()))
}

/// The current episode is done because the next one starts: mark it
/// watched (its next episode takes its place in "Continue watching").
pub fn finish_for_next() {
    if let Some(p) = ready_player() {
        p.set_property("pause", "yes");
    }
    finish_playing(true);
}

pub fn leave_player() {
    player_back();
}

pub fn set_resume_fallback(f: Option<(addons::Meta, String)>) {
    STATE.with(|s| s.borrow_mut().resume_fallback = f);
}

/// Ends the frame-to-video transition (the video is showing, or failed).
fn end_zoom() {
    with_ui(|ui| ui.global::<Home>().set_zoom_hold(false));
    // Reset once it has faded out.
    slint::Timer::single_shot(Duration::from_millis(400), || {
        with_ui(|ui| {
            let home = ui.global::<Home>();
            if !home.get_zoom_hold() {
                home.set_zoom_open(false);
            }
        })
    });
}

thread_local! {
    /// The time the seek bar was last hovered at.
    static LAST_HOVER: std::cell::Cell<f64> = const { std::cell::Cell::new(-1.0) };
}

/// Sets what the next play() is, for the watch history.
pub fn set_playing(entry: Option<history::Entry>) {
    STATE.with(|s| s.borrow_mut().playing = entry);
}

/// Records the position: in memory every few seconds, on disk less often.
fn track(position: f64, force_save: bool) {
    let job = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let duration = s.duration;
        let now = Instant::now();
        let due = s.recorded.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(5));
        let save = force_save || s.saved.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(30));
        let e = s.playing.as_mut()?;
        e.position = position;
        e.duration = duration;
        if !due && !force_save {
            return None;
        }
        let e = e.clone();
        s.recorded = Some(now);
        if save {
            s.saved = Some(now);
        }
        Some((e, save))
    });
    if let Some((e, save)) = job {
        history::record(&e, save);
    }
}

/// Playback stopped (back, or the end of the file): mark the video watched
/// when it got near the end, else keep where it was left.
fn finish_playing(ended: bool) {
    let Some(e) = STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.recorded = None;
        s.saved = None;
        s.playing.take()
    }) else {
        return;
    };
    if ended || (e.duration > 0.0 && e.position >= e.duration * history::FINISHED) {
        let next = details::next_after(&e);
        // Started from "Continue watching" without its page: fetch the
        // episode list to know the next episode.
        if next.is_none() && e.kind == "series" && e.season.is_some() {
            continue_watching::finish_series(e, false);
            details::refresh_progress();
            return;
        }
        history::finish(&e, next);
    } else {
        history::record(&e, true);
    }
    continue_watching::refresh();
    details::refresh_progress();
}

/// Decoded image pixels the UI holds (RGB, CPU side), for the HUD.
pub fn image_bytes() -> u64 {
    use slint::Model;
    fn px(i: &slint::Image) -> u64 {
        let s = i.size();
        s.width as u64 * s.height as u64 * 3
    }
    let mut total = home::image_bytes();
    with_ui(|ui| {
        let home = ui.global::<Home>();
        total += px(&home.get_hero_backdrop()) + px(&ui.get_detail_backdrop()) + px(&ui.get_detail_poster());
        total += home.get_continue_items().iter().map(|c| px(&c.image)).sum::<u64>();
        total += ui.get_episodes().iter().map(|e| px(&e.thumb)).sum::<u64>();
        total += px(&ui.get_seek_preview());
    });
    total
}

pub fn with_ui_get<R>(f: impl FnOnce(&AppWindow) -> R) -> Option<R> {
    let mut out = None;
    with_ui(|ui| out = Some(f(ui)));
    out
}

pub fn with_ui(f: impl FnOnce(&AppWindow)) {
    UI.with(|u| {
        if let Some(ui) = u.borrow().as_ref().and_then(|w| w.upgrade()) {
            f(&ui)
        }
    })
}

fn player() -> Result<&'static mpv::Player, String> {
    PLAYER
        .get_or_init(|| {
            mpv::Player::new(|ev| {
                let _ = slint::invoke_from_event_loop(move || on_player_event(ev));
            })
        })
        .as_ref()
        .map_err(Clone::clone)
}

pub(crate) fn ready_player() -> Option<&'static mpv::Player> {
    PLAYER.get().and_then(|p| p.as_ref().ok())
}

pub fn loader() -> &'static images::Loader {
    LOADER.get().expect("loader initialised in main")
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let started = Instant::now();
    // Slint paces frames with a ~16 ms timer; at Windows' default 15.6 ms timer
    // granularity that fires every ~31 ms and halves the frame rate.
    #[cfg(windows)]
    unsafe {
        windows_sys::Win32::Media::timeBeginPeriod(1);
    }
    // femtovg on OpenGL: mpv renders into the same GL back buffer.
    // ACINEMA_NO_ACTIVATE=1 opens the window without taking keyboard focus,
    // so automated test runs don't steal the keyboard from other apps.
    let no_activate = std::env::var_os("ACINEMA_NO_ACTIVATE").is_some();
    // ACINEMA_ONSCREEN=1: a test run on screen (still without focus), for
    // checks that need the real desktop composition.
    let offscreen = if std::env::var_os("ACINEMA_ONSCREEN").is_some() { (40, 40) } else { (-6000, 200) };
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("femtovg".into())
        // Test runs also open off-screen, out of the user's way (screenshots
        // of the window still work).
        .with_winit_window_attributes_hook(move |a| {
            // Transparent surface: with real HDR output the video shows
            // through from a native window underneath (see hdrwin).
            let a = a.with_transparent(true);
            if no_activate {
                a.with_active(false).with_position(slint::winit_030::winit::dpi::PhysicalPosition::new(offscreen.0, offscreen.1))
            } else {
                a
            }
        })
        .select()?;

    mark(started, "backend selected");
    let ui = AppWindow::new()?;
    mark(started, "window created");
    ui.global::<Motion>().set_reduce(!system_animations_enabled());
    UI.with(|u| *u.borrow_mut() = Some(ui.as_weak()));
    STATE.with(|s| s.borrow_mut().volume = 100.0);
    // Language first, so every text built from here on is in it.
    // ACINEMA_LANG: a language for this run only (testing).
    let lang = std::env::var("ACINEMA_LANG").unwrap_or_else(|_| i18n::initial_language());
    i18n::set_language(&lang);
    ui.set_language(lang.into());
    ui.set_language_setting(store::get().language.clone().into());
    // Test aid: ACINEMA_SIZE=WxH sets the window's logical size.
    if let Some((w, h)) = std::env::var("ACINEMA_SIZE").ok().and_then(|v| {
        let (w, h) = v.split_once('x')?;
        Some((w.parse::<f32>().ok()?, h.parse::<f32>().ok()?))
    }) {
        ui.window().set_size(slint::LogicalSize::new(w, h));
    }
    // "" = the system's language, else "en" or "sk".
    ui.on_set_language(|choice| {
        store::update(|s| s.language = choice.to_string());
        let lang = i18n::initial_language();
        i18n::set_language(&lang);
        with_ui(|ui| {
            ui.set_language(lang.into());
            ui.set_language_setting(choice.clone());
        });
        // Rebuild the texts made in Rust (row titles, statuses).
        if with_page() == 0 {
            home::show(&home::current_tab(), &home::current_search());
        }
        continue_watching::refresh();
    });

    let _ = LOADER.set(images::Loader::new(6, |job, pixels| {
        let _ = slint::invoke_from_event_loop(move || on_image(job, pixels));
    }));

    wire_callbacks(&ui);
    home::install(&ui);
    quick_search::install(&ui);
    continue_watching::install(&ui);
    upnext::install(&ui);
    quality::install(&ui);
    stats::install(&ui);
    hdr::start();
    playlog::start();
    AUDIO_ROWS.with(|m| ui.set_audio_tracks(slint::ModelRc::from(m.clone())));
    SUB_ROWS.with(|m| ui.set_sub_tracks(slint::ModelRc::from(m.clone())));
    details::install(&ui);
    settings_page::install(&ui);
    update::install_ui(&ui);
    theme::install(&ui);
    perf::install(&ui, started)?;

    // Load libmpv off the UI thread so it never delays the first frame.
    std::thread::spawn(|| match player() {
        // One frame so the render context gets created right away.
        Ok(_) => {
            let _ = slint::invoke_from_event_loop(|| with_ui(|ui| ui.window().request_redraw()));
        }
        Err(e) => eprintln!("[acinema] {e}"),
    });

    if store::get().initialized {
        home::show("home", "");
    } else {
        first_run();
    }
    if smoke() || std::env::var_os("ACINEMA_HUD").is_some() {
        ui.set_perf_visible(true);
    }
    if smoke() {
        run_smoke_test();
    }
    // Development aid: ACINEMA_START=details|settings|scrolled|search|series
    // opens that screen; ACINEMA_START=play:<url> plays a URL straight away.
    if let Ok(start) = std::env::var("ACINEMA_START") {
        slint::Timer::single_shot(Duration::from_secs(3), move || match start.as_str() {
            url if url.starts_with("play:") => {
                play(addons::Stream { url: url["play:".len()..].into(), ..Default::default() }, "Test prehrávania".into());
                // Test aid: ACINEMA_PEEK_VOLUME=<s> turns the volume down 5 %
                // after that many seconds, which shows the volume panel.
                if let Some(t) = std::env::var("ACINEMA_PEEK_VOLUME").ok().and_then(|t| t.parse::<f64>().ok()) {
                    slint::Timer::single_shot(Duration::from_secs_f64(t), || with_ui(|ui| ui.invoke_volume_step(-5.0)));
                }
                // Test aid: ACINEMA_PREVIEW_AT=30,120,300 asks for seek previews
                // as if the pointer moved over those times.
                if let Ok(times) = std::env::var("ACINEMA_PREVIEW_AT") {
                    let times: Vec<f64> = times.split(',').filter_map(|t| t.trim().parse().ok()).collect();
                    for (i, t) in times.into_iter().enumerate() {
                        slint::Timer::single_shot(Duration::from_secs(5 + 3 * i as u64), move || {
                            eprintln!("[preview] request {t}s");
                            preview::request(t);
                        });
                    }
                }
            }
            // Test aids: the first Continue watching item, its menu.
            "continue" => with_ui(|ui| ui.global::<Home>().invoke_continue_open(0)),
            "menu" => with_ui(|ui| {
                let home = ui.global::<Home>();
                home.set_menu_idx(0);
                home.set_menu_series(true);
                home.set_menu_x(260.0);
                home.set_menu_y(420.0);
                home.set_menu_open(true);
            }),
            "import-nuvio" => with_ui(|ui| {
                ui.invoke_open_settings();
                ui.invoke_import_nuvio();
                ui.invoke_scroll_settings_to_end();
            }),
            "settings" => with_ui(|ui| ui.invoke_open_settings()),
            // Settings with the primary audio language menu open.
            "audio-menu" => with_ui(|ui| {
                ui.invoke_open_settings();
                ui.set_lang_menu_x(700.0);
                ui.set_lang_menu_y(180.0);
                ui.set_lang_menu_w(240.0);
                ui.set_audio_menu(1);
            }),
            "unit-menu" => with_ui(|ui| {
                ui.invoke_open_settings();
                ui.set_lang_menu_x(560.0);
                ui.set_lang_menu_y(660.0);
                ui.set_unit_menu(1);
            }),
            "lang-menu" => with_ui(|ui| {
                ui.invoke_open_settings();
                ui.invoke_open_language_menu();
            }),
            "scrolled" => with_ui(|ui| ui.invoke_scroll_by(700.0)),
            "search" => with_ui(|ui| ui.invoke_select_tab("search".into())),
            "series" => {
                home::show("series", "");
                slint::Timer::single_shot(Duration::from_secs(3), || {
                    if let Some((shelf, idx)) = home::first_card() {
                        with_ui(|ui| ui.global::<Home>().invoke_open(shelf, idx));
                    }
                });
            }
            _ => {
                if let Some((shelf, idx)) = home::first_card() {
                    with_ui(|ui| ui.global::<Home>().invoke_open(shelf, idx));
                }
                // Test aid: the sources filter panel open.
                if std::env::var_os("ACINEMA_FILTERS_OPEN").is_some() {
                    with_ui(|ui| ui.set_filters_open(true));
                }
            }
        });
    }

    // Test aid: ACINEMA_BACK_AT=<seconds> leaves the player then (as the
    // back button does).
    if let Some(t) = std::env::var("ACINEMA_BACK_AT").ok().and_then(|t| t.parse::<f64>().ok()) {
        slint::Timer::single_shot(Duration::from_secs_f64(t), || {
            if with_page() == 2 {
                player_back();
            }
        });
    }
    // Test aid: ACINEMA_SNAPSHOTS=<dir> with ACINEMA_SNAPSHOT_AT=8,12 saves the
    // window as PNG at those seconds (works with the window off-screen).
    if let (Some(dir), Ok(times)) = (std::env::var_os("ACINEMA_SNAPSHOTS"), std::env::var("ACINEMA_SNAPSHOT_AT")) {
        for t in times.split(',').filter_map(|t| t.trim().parse::<f64>().ok()) {
            let dir = std::path::PathBuf::from(&dir);
            slint::Timer::single_shot(Duration::from_secs_f64(t), move || {
                with_ui(|ui| match ui.window().take_snapshot() {
                    Ok(px) => {
                        let path = dir.join(format!("snap_{t:.0}.png"));
                        let _ = image::save_buffer(&path, px.as_bytes(), px.width(), px.height(), image::ExtendedColorType::Rgba8);
                        eprintln!("[snapshot] {}", path.display());
                    }
                    Err(e) => eprintln!("[snapshot] {e}"),
                });
            });
        }
    }
    if let Some(t) = std::env::var("ACINEMA_PRESS_ALL").ok().and_then(|t| t.parse::<f64>().ok()) {
        slint::Timer::single_shot(Duration::from_secs_f64(t), || with_ui(|ui| ui.global::<RippleDebug>().set_all(true)));
    }
    if let Ok(q) = std::env::var("ACINEMA_QUICK") {
        slint::Timer::single_shot(Duration::from_millis(1500), move || {
            with_ui(|ui| {
                ui.invoke_open_search();
                ui.invoke_quick_query(q.clone().into());
                ui.invoke_set_quick_text(q.clone().into());
            });
        });
    }
    mark(started, "entering event loop");
    ui.run()?;
    ui.hide()?;
    drop(ui);
    // A removal still waiting in the undo snackbar becomes permanent.
    settings_page::finalize();

    match ready_player() {
        Some(p) if !VIDEO_ALIVE.load(Ordering::SeqCst) => p.destroy(),
        // The GL context is gone with a live mpv render context; let the OS clean up.
        Some(_) => std::process::exit(0),
        None => {}
    }
    Ok(())
}

/// Installs the default metadata addon (Cinemeta) on first start.
fn first_run() {
    home::show("home", "");
    std::thread::spawn(|| {
        let result = addons::install(addons::CINEMETA);
        let _ = slint::invoke_from_event_loop(move || {
            match result {
                Ok(addon) => store::update(|s| {
                    if !s.addons.iter().any(|a| a.url == addon.url) {
                        s.addons.insert(0, addon);
                    }
                    s.initialized = true;
                }),
                Err(e) => eprintln!("[acinema] default addon: {e}"),
            }
            if with_page() == 0 {
                home::show(&home::current_tab(), "");
            }
        });
    });
}

/// Whether Windows' "Animation effects" setting is on; off means the user
/// asked for reduced motion.
#[cfg(windows)]
fn system_animations_enabled() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW};
    let mut on: i32 = 1;
    let ok = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut on).cast(), 0) };
    ok == 0 || on != 0
}

#[cfg(not(windows))]
fn system_animations_enabled() -> bool {
    true
}

pub fn with_page() -> i32 {
    let mut page = 0;
    with_ui(|ui| page = ui.get_page());
    page
}

fn wire_callbacks(ui: &AppWindow) {
    ui.global::<Fmt>().on_time(|t| fmt_time(t as f64).into());

    ui.on_select_tab(|tab| {
        with_ui(|ui| ui.set_search_text("".into()));
        home::show(&tab, "");
    });
    ui.on_search(|text| {
        let text = text.trim().to_string();
        if text.is_empty() {
            home::show("search", "");
        } else {
            home::show("search", &text);
        }
    });
    ui.on_go_back(|| {
        match with_page() {
            1 => {
                details::cancel_search();
                with_ui(|ui| ui.set_page(0));
            }
            3 => {
                let (back, changed) = settings_page::leave();
                if back == 1 {
                    with_ui(|ui| ui.set_page(1));
                    if changed {
                        // New sources: search again for the open title.
                        details::research();
                    }
                } else if changed {
                    home::show(&home::current_tab(), "");
                } else {
                    with_ui(|ui| ui.set_page(0));
                }
            }
            _ => with_ui(|ui| ui.set_page(0)),
        }
    });
    ui.on_play_url(|text| {
        let url = text.trim().trim_matches('"').to_string();
        if !url.is_empty() {
            let title = url.rsplit(['/', '\\']).next().unwrap_or(&url).to_string();
            set_playing(None);
            play(addons::Stream { url, ..Default::default() }, title);
        }
    });

    ui.on_toggle_pause(|| {
        if let Some(p) = ready_player() {
            let _ = p.command(&["cycle", "pause"]);
        }
        show_controls();
    });
    // A click on the video pauses only once no second click follows (the
    // system double-click time), so a double click just toggles fullscreen.
    ui.on_video_clicked(|| {
        let wait = Duration::from_millis(double_click_ms());
        CLICK_TIMER.with(|t| {
            t.start(slint::TimerMode::SingleShot, wait, || {
                with_ui(|ui| ui.invoke_toggle_pause());
            })
        });
    });
    ui.on_video_double_clicked(|| {
        CLICK_TIMER.with(|t| t.stop());
        with_ui(|ui| ui.invoke_toggle_fullscreen());
    });
    ui.on_seek_to(|t| seek_to(t as f64));
    CACHED.with(|m| ui.set_cached_ranges(slint::ModelRc::from(m.clone())));
    // Dragging the bar: keyframe seeks (fast) at most every 80 ms, so the
    // picture follows the pointer; the release then seeks exactly.
    ui.on_seek_scrub(|t| {
        let due = LAST_SCRUB.with(|l| l.get().is_none_or(|x| x.elapsed() >= Duration::from_millis(80)));
        if !due {
            return;
        }
        LAST_SCRUB.with(|l| l.set(Some(Instant::now())));
        if let Some(p) = ready_player() {
            let _ = p.command(&["seek", &format!("{t:.3}"), "absolute+keyframes"]);
        }
        show_controls();
    });
    ui.on_seek_relative(|d| {
        if let Some(p) = ready_player() {
            let _ = p.command(&["seek", &format!("{d}"), "relative+exact"]);
        }
        show_controls();
    });
    ui.on_set_volume(|v| set_volume(v as f64));
    ui.on_toggle_mute(|| {
        if let Some(p) = ready_player() {
            let _ = p.command(&["cycle", "mute"]);
        }
        show_controls();
    });
    ui.on_cycle_speed(|| {
        const SPEEDS: [f64; 6] = [1.0, 1.25, 1.5, 2.0, 0.5, 0.75];
        let cur = STATE.with(|s| s.borrow().speed);
        let cur = if cur == 0.0 { 1.0 } else { cur };
        let i = SPEEDS.iter().position(|v| (v - cur).abs() < 0.01).map_or(0, |i| (i + 1) % SPEEDS.len());
        if let Some(p) = ready_player() {
            p.set_property("speed", &SPEEDS[i].to_string());
        }
        show_controls();
    });
    // Cycles off -> each subtitle track -> off.
    ui.on_toggle_subs(|| {
        if let Some(p) = ready_player() {
            let _ = p.command(&["cycle", "sub"]);
        }
        show_controls();
    });
    ui.on_cycle_audio(|| {
        if let Some(p) = ready_player() {
            let _ = p.command(&["cycle", "audio"]);
        }
        show_controls();
    });
    ui.on_select_audio(|id| {
        if let Some(p) = ready_player() {
            p.set_property("aid", &id.to_string());
        }
        show_controls();
    });
    ui.on_select_sub(|id| {
        if let Some(p) = ready_player() {
            p.set_property("sid", &if id == 0 { "no".to_string() } else { id.to_string() });
        }
        show_controls();
    });
    ui.on_sub_delay_step(|d| {
        if let Some(p) = ready_player() {
            let _ = p.command(&["add", "sub-delay", &format!("{d:.2}")]);
        }
        show_controls();
    });
    ui.on_sub_delay_reset(|| {
        if let Some(p) = ready_player() {
            p.set_property("sub-delay", "0");
        }
        show_controls();
    });
    ui.on_volume_step(|d| {
        let v = STATE.with(|s| s.borrow().volume) + d as f64;
        set_volume(v);
        show_controls();
        with_ui(|ui| {
            // Restart the panel's timer.
            ui.set_volume_peek(false);
            ui.set_volume_peek(true);
        });
    });
    ui.on_toggle_fullscreen(|| {
        let fs = STATE.with(|s| !s.borrow().fullscreen);
        set_fullscreen(fs);
    });
    ui.on_escape_pressed(|| {
        if STATE.with(|s| s.borrow().fullscreen) {
            set_fullscreen(false);
        } else {
            player_back();
        }
    });
    ui.on_player_back(player_back);
    preview::install(|t, pixels| {
        // Test aid: ACINEMA_PREVIEW_DUMP=<dir> saves each preview frame as PNG.
        if let Some(dir) = std::env::var_os("ACINEMA_PREVIEW_DUMP") {
            let path = std::path::Path::new(&dir).join(format!("preview_{t:.0}.png"));
            let _ = image::save_buffer(&path, pixels.as_bytes(), pixels.width(), pixels.height(), image::ExtendedColorType::Rgb8);
            eprintln!("[preview] frame {t:.1}s -> {}", path.display());
        }
        let _ = slint::invoke_from_event_loop(move || {
            with_ui(|ui| {
                // Frames come from the strip (at once) and the exact one (a
                // moment later); one that arrives late for an older hover
                // must not replace a closer frame.
                let hover = LAST_HOVER.with(|h| h.get());
                let shown = ui.get_seek_preview_time() as f64;
                let has = ui.get_seek_preview().size().width > 0;
                if has && shown >= 0.0 && (t - hover).abs() > (shown - hover).abs() {
                    return;
                }
                ui.set_seek_preview(slint::Image::from_rgb8(pixels));
                ui.set_seek_preview_time(t as f32);
            });
        });
    });
    ui.on_seek_hover(|t| {
        LAST_HOVER.with(|h| h.set(t as f64));
        preview::request(t as f64);
    });
    ui.on_activity(show_controls);
}

fn on_image(job: images::Job, pixels: images::Pixels) {
    let image = slint::Image::from_rgb8(pixels);
    let kind = job.key >> 56;
    let a = ((job.key >> 28) & 0x0fff_ffff) as u32;
    let b = (job.key & 0x0fff_ffff) as u32;
    match kind {
        IMG_CARD => home::on_card_image(a, b, job.generation, image),
        IMG_HERO => home::on_hero_image(job.generation, image),
        IMG_DETAIL_BACKDROP | IMG_DETAIL_POSTER => details::on_image(kind, job.generation, image),
        IMG_EPISODE => details::on_episode_image(a, b as usize, job.generation, image),
        IMG_QUICK => quick_search::on_image(a, job.generation, image),
        IMG_CONTINUE => continue_watching::on_image(a, job.generation, image),
        IMG_NEXT => upnext::on_image(job.generation, image),
        _ => {}
    }
}

// ------------------------------------------------------------------- Player

/// Plays a stream, applying the HTTP headers its source asked for.
pub fn play(stream: addons::Stream, title: String) {
    let back = with_page();
    with_ui(|ui| {
        ui.set_player_title(title.into());
        ui.set_error("".into());
        ui.set_loading(true);
        ui.set_position(0.0);
        ui.set_duration(0.0);
        ui.set_time_text("".into());
        ui.set_page(2);
    });
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.shown_second = -1;
        s.dovi_vf = false;
        s.pending_subs = stream.subtitles.clone();
        // Remembered for "Continue watching" to start it again directly.
        if let Some(e) = s.playing.as_mut() {
            e.stream = Some(stream.clone());
        }
        // Started from the player (next episode): keep where it returns to.
        if back != 2 {
            s.player_return = back;
        }
    });
    show_controls();
    set_cached_ranges(&[]);
    playlog::file_started(&stream.url);
    upnext::start(STATE.with(|s| s.borrow().playing.clone()));
    let (switch_start, switch_alang) = STATE.with(|s| {
        let mut s = s.borrow_mut();
        (s.switch_start.take(), s.switch_alang.take())
    });
    if switch_start.is_none() {
        quality::reset();
    }
    let start = switch_start.or_else(|| STATE.with(|s| s.borrow().playing.as_ref().and_then(|e| history::resume_point(&e.video_id))));
    // The bar shows where it resumes right away (the frame from "Continue
    // watching" is that moment), not 0 until the file has loaded.
    if let Some(t) = start {
        let dur = STATE.with(|s| s.borrow().playing.as_ref().map(|e| e.duration).unwrap_or(0.0));
        with_ui(|ui| {
            ui.set_position(t as f32);
            if dur > t {
                ui.set_duration(dur as f32);
            }
        });
    }
    // The dub that played before a quality switch comes first.
    let alang = {
        let s = store::get();
        let mut parts: Vec<String> = Vec::new();
        for l in [switch_alang.unwrap_or(""), s.audio_primary.as_str(), s.audio_secondary.as_str()] {
            if !l.is_empty() {
                parts.push(lang_track_codes(l));
            }
        }
        parts.push(mpv::DEFAULT_ALANG.to_string());
        parts.join(",")
    };
    // The thumbnail strip on disk belongs to the video, not to one stream URL.
    let key = STATE.with(|s| s.borrow().playing.as_ref().map(|e| e.video_id.clone())).unwrap_or_else(|| stream.url.clone());
    std::thread::spawn(move || {
        let result = player().and_then(|p| {
            let mut ua = BROWSER_UA.to_string();
            let mut referrer = String::new();
            let _ = p.command(&["change-list", "http-header-fields", "clr", ""]);
            for (k, v) in &stream.headers {
                match k.to_ascii_lowercase().as_str() {
                    "user-agent" => ua = v.clone(),
                    "referer" | "referrer" => referrer = v.clone(),
                    _ => {
                        let _ = p.command(&["change-list", "http-header-fields", "append", &format!("{k}: {v}")]);
                    }
                }
            }
            // The Dolby Vision filter belongs to the previous file.
            p.set_property("vf", "");
            p.set_property("user-agent", &ua);
            p.set_property("referrer", &referrer);
            p.set_property("alang", &alang);
            p.set_property("http-proxy", &throttle::proxy_for_playback());
            throttle::apply_settings();
            hdr::apply();
            p.set_property("pause", "no");
            // Resume where the video was left (Continue watching).
            p.set_property("start", &start.map(|t| format!("{t:.1}")).unwrap_or_else(|| "none".into()));
            // A subtitle offset belongs to one file; mpv would keep it.
            p.set_property("sub-delay", "0");
            let headers: Vec<String> = stream
                .headers
                .iter()
                .filter(|(k, _)| !matches!(k.to_ascii_lowercase().as_str(), "user-agent" | "referer" | "referrer"))
                .map(|(k, v)| format!("{k}: {v}"))
                .collect();
            let source = preview::Source { key: key.clone(), url: stream.url.clone(), user_agent: ua.clone(), referrer: referrer.clone(), headers };
            let _ = slint::invoke_from_event_loop(move || {
                preview::set_source(source);
                with_ui(|ui| ui.set_seek_preview(slint::Image::default()));
            });
            let mut generation = PLAY_GEN.lock().unwrap();
            *generation += 1;
            video::NEW_FRAMES.store(0, std::sync::atomic::Ordering::Relaxed);
            p.command(&["loadfile", &stream.url, "replace"])
        });
        if let Err(e) = result {
            let _ = slint::invoke_from_event_loop(move || {
                with_ui(|ui| {
                    ui.set_loading(false);
                    ui.set_error(e.into());
                })
            });
        }
    });
}

fn player_back() {
    if smoke() {
        eprintln!("[smoke] player_back");
    }
    STATE.with(|s| s.borrow_mut().resume_fallback = None);
    end_zoom();
    upnext::stop();
    // Keep the frame the video was left at for "Continue watching", then
    // stop. Both off the UI thread (a 4K screenshot takes a moment); the
    // video is paused at once so nothing plays on.
    let frame = STATE.with(|s| s.borrow().playing.as_ref().map(|e| continue_watching::frame_path(&e.video_id)));
    if let Some(p) = ready_player() {
        p.set_property("pause", "yes");
        let generation = *PLAY_GEN.lock().unwrap();
        let has_video = with_ui_get(|ui| ui.get_position() > 1.0 && ui.get_error().is_empty()).unwrap_or(false);
        std::thread::spawn(move || {
            let mut saved = false;
            if let Some(path) = frame.filter(|_| has_video) {
                let _ = std::fs::create_dir_all(path.parent().unwrap());
                let full = path.with_extension("full.jpg");
                if p.command(&["screenshot-to-file", &full.to_string_lossy(), "video"]).is_ok() {
                    saved = continue_watching::shrink_frame(&full) && std::fs::rename(&full, &path).is_ok();
                }
                let _ = std::fs::remove_file(&full);
            }
            if *PLAY_GEN.lock().unwrap() == generation {
                let _ = p.command(&["stop"]);
            }
            if saved {
                let _ = slint::invoke_from_event_loop(continue_watching::refresh);
            }
        });
    }
    preview::clear();
    set_fullscreen(false);
    HIDE_TIMER.with(|t| t.stop());
    CLICK_TIMER.with(|t| t.stop());
    set_cursor_hidden(false);
    hdrwin::leave();
    let position = with_ui_get(|ui| ui.get_position() as f64).unwrap_or(0.0);
    if position > 0.0 {
        track(position, false);
    }
    finish_playing(false);
    let back = STATE.with(|s| s.borrow().player_return);
    with_ui(|ui| {
        ui.set_controls_visible(true);
        ui.set_track_menu(0);
        ui.set_page(back);
    });
}

fn set_volume(v: f64) {
    let v = v.clamp(0.0, 100.0);
    STATE.with(|s| s.borrow_mut().volume = v);
    if let Some(p) = ready_player() {
        p.set_property("volume", &format!("{v:.0}"));
    }
    with_ui(|ui| ui.set_volume(v as f32));
}

fn set_fullscreen(fs: bool) {
    STATE.with(|s| s.borrow_mut().fullscreen = fs);
    with_ui(|ui| {
        ui.window().set_fullscreen(fs);
        ui.set_fullscreen(fs);
    });
}

fn double_click_ms() -> u64 {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetDoubleClickTime() -> u32;
    }
    (unsafe { GetDoubleClickTime() } as u64).clamp(150, 500)
}

/// Hides the mouse pointer over the window right away (the cursor property
/// of the video area only takes effect on the next pointer move).
fn set_cursor_hidden(hidden: bool) {
    use slint::winit_030::WinitWindowAccessor;
    with_ui(|ui| {
        ui.window().with_winit_window(|w| w.set_cursor_visible(!hidden));
    });
}

/// Show the player controls and hide them again after 2.5 s without input,
/// unless the pointer is on a control or playback is paused.
fn show_controls() {
    with_ui(|ui| ui.set_controls_visible(true));
    set_cursor_hidden(false);
    HIDE_TIMER.with(|t| {
        t.start(slint::TimerMode::SingleShot, Duration::from_millis(2500), || {
            let mut again = false;
            let mut hide = false;
            with_ui(|ui| {
                if ui.get_page() != 2 || ui.get_paused() {
                    return;
                }
                if ui.get_controls_hovered() {
                    again = true;
                } else {
                    ui.set_controls_visible(false);
                    hide = true;
                }
            });
            if again {
                show_controls();
            }
            if hide {
                set_cursor_hidden(true);
            }
        })
    });
}

fn on_player_event(ev: mpv::PlayerEvent) {
    use mpv::PlayerEvent::*;
    match ev {
        TimePos(t) => {
            // The video is running: the frame transition can fade out, and
            // a saved stream proved it still works.
            // Only once frames of this file are really on screen (a few drawn,
            // not buffering), so no black gap shows between frame and video.
            let drawn = video::NEW_FRAMES.load(std::sync::atomic::Ordering::Relaxed) >= 3 || hdrwin::active();
            if t > 0.0
                && drawn
                && with_ui_get(|ui| !ui.get_loading() && !ui.get_buffering() && ui.global::<Home>().get_zoom_hold()).unwrap_or(false)
            {
                STATE.with(|s| s.borrow_mut().resume_fallback = None);
                slint::Timer::single_shot(std::time::Duration::from_millis(120), end_zoom);
            }
            let (changed, duration) = STATE.with(|s| {
                let mut s = s.borrow_mut();
                let sec = t.floor() as i64;
                let changed = sec != s.shown_second;
                s.shown_second = sec;
                (changed, s.duration)
            });
            with_ui(|ui| {
                ui.set_position(t as f32);
                if changed {
                    ui.set_time_text(time_text(t, duration).into());
                }
            });
            if changed && t > 0.0 {
                track(t, false);
            }
            if changed {
                upnext::on_time(t);
            }
        }
        Ended => {
            if !upnext::on_ended() {
                finish_playing(true);
            }
        }
        Chapters(json) => upnext::set_chapters(&json),
        Duration(d) => {
            STATE.with(|s| s.borrow_mut().duration = d);
            preview::set_duration(d);
            upnext::set_duration(d);
            with_ui(|ui| {
                ui.set_duration(d as f32);
                ui.set_time_text(time_text(ui.get_position() as f64, d).into());
            });
        }
        Paused(p) => {
            with_ui(|ui| ui.set_paused(p));
            show_controls();
        }
        Buffering(b) => {
            playlog::buffering(b);
            with_ui(|ui| ui.set_buffering(b));
        }
        Volume(v) => {
            STATE.with(|s| s.borrow_mut().volume = v);
            with_ui(|ui| ui.set_volume(v as f32));
        }
        Muted(m) => with_ui(|ui| ui.set_muted(m)),
        SubDelay(d) => with_ui(|ui| {
            ui.set_sub_delay_text(delay_text(d).into());
            ui.set_sub_delay_zero(d.abs() < 0.05);
        }),
        Speed(v) => {
            STATE.with(|s| s.borrow_mut().speed = v);
            with_ui(|ui| ui.set_speed_text(speed_text(v).into()));
        }
        SubId(id) => with_ui(|ui| ui.set_subs_on(id != "no" && id != "false")),
        Tracks(t) => {
            STATE.with(|s| s.borrow_mut().track_dovi = t.dovi_profile);
            apply_dovi(t.dovi_profile);
            update_hdr_out();
            quality::set_audio_lang(t.audio_lang.as_deref());
            with_ui(|ui| {
            let rows = |v: &[tracks::Track]| {
                v
                    .iter()
                    .map(|t| TrackItem {
                        id: t.id as i32,
                        label: t.label.as_str().into(),
                        detail: t.detail.as_str().into(),
                        note: "".into(),
                        selected: t.selected,
                    })
                    .collect::<Vec<TrackItem>>()
            };
            ui.set_subs_count(t.sub_count as i32);
            // Test aid: ACINEMA_OPEN_TRACKS=1 opens the track menu once tracks are known.
            // ACINEMA_OPEN_TRACKS=audio opens the audio menu instead.
            if std::env::var("ACINEMA_OPEN_TRACKS").is_ok_and(|v| v == "audio") && t.audio.len() > 1 {
                ui.set_track_menu(1);
                ui.set_controls_visible(true);
            } else if std::env::var_os("ACINEMA_OPEN_TRACKS").is_some() && !t.subs.is_empty() && t.sub_count > 0 {
                ui.set_track_menu(2);
                ui.set_controls_visible(true);
            }
            AUDIO_ROWS.with(|m| update_rows(m, rows(&t.audio)));
            SUB_ROWS.with(|m| update_rows(m, rows(&t.subs)));
            })
        }
        Cache { bytes, secs, eof, ranges } => {
            perf::set_cache(bytes);
            preview::set_buffer(secs, eof);
            throttle::on_buffer(if eof { 9999.0 } else { secs });
            set_cached_ranges(&ranges);
        }
        Transfer(t) => {
            // Switching the output reopens the video, and the curve is
            // briefly unknown then: keep the last one until a new one comes.
            if t.is_empty() && hdrwin::active() {
                return;
            }
            STATE.with(|s| s.borrow_mut().transfer = t);
            update_hdr_out();
            let dovi = STATE.with(|s| s.borrow().dovi_profile);
            apply_dovi(dovi);
        }
        Matrix(m) => {
            if m.is_empty() && hdrwin::active() {
                return;
            }
            let track = STATE.with(|s| {
                let mut s = s.borrow_mut();
                s.matrix = m;
                s.track_dovi
            });
            apply_dovi(track);
            update_hdr_out();
        }
        HwDec(name) => perf::set_hwdec(name),
        Dropped(n) => perf::set_dropped(n),
        Loading => with_ui(|ui| {
            ui.set_loading(true);
            ui.set_error("".into());
        }),
        Loaded => {
            with_ui(|ui| ui.set_loading(false));
            let subs = STATE.with(|s| std::mem::take(&mut s.borrow_mut().pending_subs));
            if let Some(p) = ready_player() {
                for (url, lang) in subs {
                    let title = if lang.is_empty() { "Titulky".to_string() } else { lang.clone() };
                    let _ = p.command(&["sub-add", &url, "auto", &title, &lang]);
                }
            }
        }
        Error(e) => {
            end_zoom();
            // A saved stream from "Continue watching" that no longer plays:
            // open the title's page at that video to pick a fresh one.
            if let Some((meta, video)) = STATE.with(|s| s.borrow_mut().resume_fallback.take()) {
                if smoke() {
                    eprintln!("[smoke] saved stream failed, opening details: {e}");
                }
                player_back();
                details::open_at(meta, Some(video));
                return;
            }
            with_ui(|ui| {
                ui.set_loading(false);
                ui.set_error(crate::i18n::tf("Prehrávanie zlyhalo: {}", &[&e]).into());
            })
        }
    }
}

fn mark(started: Instant, what: &str) {
    if smoke() {
        eprintln!("[startup] {what}: {:.0} ms", started.elapsed().as_secs_f64() * 1000.0);
    }
}

pub fn smoke() -> bool {
    static SMOKE: OnceLock<bool> = OnceLock::new();
    *SMOKE.get_or_init(|| std::env::var_os("ACINEMA_SMOKE").is_some())
}

/// ACINEMA_SMOKE=1: scroll the home rows, open a title, play the demo stream
/// and seek, logging the perf HUD to stderr, then quit. Lets smoothness be
/// measured without anyone driving the UI.
fn run_smoke_test() {
    let t0 = Instant::now();
    let scroll = slint::Timer::default();
    scroll.start(slint::TimerMode::Repeated, Duration::from_millis(8), move || {
        let elapsed = t0.elapsed().as_secs_f64();
        if (3.0..7.0).contains(&elapsed) {
            with_ui(|ui| ui.invoke_scroll_by(if elapsed < 5.0 { 9.0 } else { -9.0 }));
        }
    });
    std::mem::forget(scroll);
    slint::Timer::single_shot(Duration::from_secs(8), || {
        let (rows, cards) = home::stats();
        eprintln!("[smoke] home: {rows} rows, {cards} cards; opening a title");
        if let Some((shelf, idx)) = home::first_card() {
            with_ui(|ui| ui.global::<Home>().invoke_open(shelf, idx));
        }
        slint::Timer::single_shot(Duration::from_millis(2500), || {
            let mut status = String::new();
            with_ui(|ui| status = format!("{} | {}", ui.get_detail_title(), ui.get_streams_status()));
            eprintln!("[smoke] details: {status}");
            play(
                addons::Stream { url: DEMO_STREAM.into(), ..Default::default() },
                format!("{} — ukážka", details::title()),
            );
            slint::Timer::single_shot(Duration::from_secs(10), || {
                with_ui(|ui| ui.invoke_seek_relative(60.0));
                eprintln!("[smoke] seek +60 s");
            });
            slint::Timer::single_shot(Duration::from_secs(16), || {
                eprintln!("[smoke] done");
                let _ = slint::quit_event_loop();
            });
        });
    });
}

/// "1×", "1,25×": Slovak decimal comma.
/// Subtitle offset as shown in the menu: "+0,3 s", "−1,0 s", "0,0 s".
fn delay_text(d: f64) -> String {
    let r = (d * 10.0).round() / 10.0;
    if r == 0.0 {
        return "0,0 s".into();
    }
    let sign = if r > 0.0 { "+" } else { "−" };
    format!("{sign}{:.1} s", r.abs()).replace('.', ",")
}

fn speed_text(v: f64) -> String {
    let s = format!("{v:.2}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    format!("{}×", s.replace('.', ","))
}

fn fmt_time(t: f64) -> String {
    let t = t.max(0.0) as u64;
    let (h, m, s) = (t / 3600, (t / 60) % 60, t % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

fn time_text(pos: f64, duration: f64) -> String {
    if duration > 0.0 {
        format!("{} / {}", fmt_time(pos), fmt_time(duration))
    } else {
        fmt_time(pos)
    }
}

#[cfg(test)]
mod player_text_test {
    #[test]
    fn delay_text_is_signed_with_comma() {
        assert_eq!(super::delay_text(0.0), "0,0 s");
        assert_eq!(super::delay_text(-0.0001), "0,0 s");
        assert_eq!(super::delay_text(0.3), "+0,3 s");
        assert_eq!(super::delay_text(-1.25), "−1,3 s");
    }

    #[test]
    fn speed_uses_decimal_comma() {
        assert_eq!(super::speed_text(1.0), "1×");
        assert_eq!(super::speed_text(1.25), "1,25×");
        assert_eq!(super::speed_text(1.5), "1,5×");
        assert_eq!(super::speed_text(0.75), "0,75×");
    }
}
