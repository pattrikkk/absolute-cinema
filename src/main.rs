// SPDX-License-Identifier: GPL-3.0-only
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod catalog;
mod images;
mod mpv;
mod perf;
mod video;

use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

slint::include_modules!();

/// Big Buck Bunny (CC BY 3.0, Blender Foundation) as an adaptive HLS stream.
const DEMO_STREAM: &str = "https://test-streams.mux.dev/x36xhzz/x36xhzz.m3u8";
const BACKDROP_KEY: usize = usize::MAX;
const MAX_PAGES: usize = 10;

thread_local! {
    static UI: RefCell<Option<slint::Weak<AppWindow>>> = const { RefCell::new(None) };
    static STATE: RefCell<State> = RefCell::new(State::default());
    static HIDE_TIMER: slint::Timer = slint::Timer::default();
}

static LOADER: OnceLock<images::Loader> = OnceLock::new();
static PLAYER: OnceLock<Result<mpv::Player, String>> = OnceLock::new();
static VIDEO_ALIVE: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
struct State {
    items: Vec<catalog::Meta>,
    ids: HashSet<String>,
    images: Vec<Option<slint::Image>>,
    requested: Vec<bool>,
    cols: usize,
    rows: Rc<VecModel<PosterRow>>,
    row_models: Vec<Rc<VecModel<Poster>>>,
    generation: u64,
    detail_generation: u64,
    kind: String,
    search: String,
    next_skip: usize,
    loading: bool,
    exhausted: bool,
    selected: Option<usize>,
    duration: f64,
    shown_second: i64,
    volume: f64,
    fullscreen: bool,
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

fn ready_player() -> Option<&'static mpv::Player> {
    PLAYER.get().and_then(|p| p.as_ref().ok())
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
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("femtovg".into())
        .select()?;

    mark(started, "backend selected");
    let ui = AppWindow::new()?;
    mark(started, "window created");
    UI.with(|u| *u.borrow_mut() = Some(ui.as_weak()));
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.kind = "movie".into();
        s.volume = 100.0;
        s.cols = 1;
        ui.set_rows(ModelRc::from(s.rows.clone()));
    });

    let _ = LOADER.set(images::Loader::new(6, |job, pixels| {
        let _ = slint::invoke_from_event_loop(move || on_image(job, pixels));
    }));

    wire_callbacks(&ui);
    perf::install(&ui, started)?;

    // Load libmpv off the UI thread so it never delays the first frame.
    std::thread::spawn(|| {
        match player() {
            // One frame so the render context gets created right away.
            Ok(_) => {
                let _ = slint::invoke_from_event_loop(|| with_ui(|ui| ui.window().request_redraw()));
            }
            Err(e) => eprintln!("[kino] {e}"),
        }
    });
    load_catalog(true);
    if smoke() || std::env::var_os("KINO_HUD").is_some() {
        ui.set_perf_visible(true);
    }
    if smoke() {
        run_smoke_test();
    }

    mark(started, "entering event loop");
    ui.run()?;
    ui.hide()?;
    drop(ui);

    match ready_player() {
        Some(p) if !VIDEO_ALIVE.load(Ordering::SeqCst) => p.destroy(),
        // The GL context is gone with a live mpv render context; let the OS clean up.
        Some(_) => std::process::exit(0),
        None => {}
    }
    Ok(())
}

fn wire_callbacks(ui: &AppWindow) {
    ui.global::<Fmt>().on_time(|t| fmt_time(t as f64).into());

    ui.on_columns_changed(|cols| {
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.cols = cols.max(1) as usize;
            rebuild_rows(&mut s);
        });
        request_visible_now();
    });
    ui.on_visible_rows(|first, last| request_rows(first.max(0) as usize, last.max(0) as usize));

    ui.on_select_kind(|kind| {
        let changed = STATE.with(|s| {
            let mut s = s.borrow_mut();
            let changed = s.kind != kind.as_str() || !s.search.is_empty();
            s.kind = kind.to_string();
            s.search.clear();
            changed
        });
        with_ui(|ui| {
            ui.set_kind(kind.clone());
            ui.set_search_text("".into());
        });
        if changed {
            load_catalog(true);
        }
    });
    ui.on_search(|text| {
        STATE.with(|s| s.borrow_mut().search = text.trim().to_string());
        load_catalog(true);
    });

    ui.on_open_item(open_item);
    ui.on_go_back(|| with_ui(|ui| ui.set_page(0)));

    ui.on_play_demo(|| {
        let title = STATE.with(|s| {
            let s = s.borrow();
            s.selected.map(|i| format!("{} — ukážka (Big Buck Bunny)", s.items[i].name))
        });
        play(DEMO_STREAM.into(), title.unwrap_or_else(|| "Big Buck Bunny".into()));
    });
    ui.on_play_url(|text| {
        let url = text.trim().trim_matches('"').to_string();
        if !url.is_empty() {
            let title = url.rsplit(['/', '\\']).next().unwrap_or(&url).to_string();
            play(url, title);
        }
    });

    ui.on_toggle_pause(|| {
        if let Some(p) = ready_player() {
            let _ = p.command(&["cycle", "pause"]);
        }
        show_controls();
    });
    ui.on_seek_to(|t| {
        if let Some(p) = ready_player() {
            let _ = p.command(&["seek", &format!("{t:.3}"), "absolute"]);
        }
        with_ui(|ui| ui.set_position(t));
        show_controls();
    });
    ui.on_seek_relative(|d| {
        if let Some(p) = ready_player() {
            let _ = p.command(&["seek", &format!("{d}"), "relative"]);
        }
        show_controls();
    });
    ui.on_set_volume(|v| set_volume(v as f64));
    ui.on_volume_step(|d| {
        let v = STATE.with(|s| s.borrow().volume) + d as f64;
        set_volume(v);
        show_controls();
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
    ui.on_activity(show_controls);
}

// ------------------------------------------------------------------ Catalog

fn load_catalog(reset: bool) {
    let request = STATE.with(|s| {
        let mut s = s.borrow_mut();
        if s.loading && !reset {
            return None;
        }
        if reset {
            s.generation += 1;
            s.next_skip = 0;
            s.exhausted = false;
            s.items.clear();
            s.ids.clear();
            s.images.clear();
            s.requested.clear();
            rebuild_rows(&mut s);
        }
        s.loading = true;
        Some((s.kind.clone(), s.search.clone(), s.next_skip, s.generation))
    });
    let Some((kind, search, skip, generation)) = request else { return };
    if reset {
        loader().clear();
        with_ui(|ui| {
            ui.set_status("Načítavam katalóg…".into());
            ui.invoke_scroll_top();
        });
    }
    std::thread::spawn(move || {
        let result = catalog::fetch(&kind, &search, skip);
        let _ = slint::invoke_from_event_loop(move || on_catalog(generation, result));
    });
}

fn on_catalog(generation: u64, result: Result<Vec<catalog::Meta>, String>) {
    let status = STATE.with(|s| {
        let mut s = s.borrow_mut();
        if s.generation != generation {
            return None;
        }
        s.loading = false;
        match result {
            Ok(metas) => {
                let got = metas.len();
                let fresh: Vec<_> = metas.into_iter().filter(|m| s.ids.insert(m.id.clone())).collect();
                s.next_skip += catalog::PAGE_SIZE;
                s.exhausted = !s.search.is_empty()
                    || got < catalog::PAGE_SIZE / 2
                    || fresh.is_empty()
                    || s.next_skip >= catalog::PAGE_SIZE * MAX_PAGES;
                append_items(&mut s, fresh);
                Some(if s.items.is_empty() { "Nič sa nenašlo.".to_string() } else { String::new() })
            }
            Err(e) => {
                s.exhausted = true;
                Some(e)
            }
        }
    });
    if let Some(status) = status {
        with_ui(|ui| ui.set_status(status.into()));
        request_visible_now();
    }
}

fn subtitle(m: &catalog::Meta) -> String {
    let mut parts = Vec::new();
    if !m.year.is_empty() {
        parts.push(m.year.clone());
    }
    if !m.rating.is_empty() {
        parts.push(format!("IMDb {}", m.rating));
    }
    parts.join("  ·  ")
}

fn poster(s: &State, idx: usize) -> Poster {
    let m = &s.items[idx];
    let image = s.images[idx].clone();
    Poster {
        idx: idx as i32,
        title: m.name.as_str().into(),
        sub: subtitle(m).into(),
        loaded: image.is_some(),
        image: image.unwrap_or_default(),
    }
}

fn rebuild_rows(s: &mut State) {
    let cols = s.cols.max(1);
    s.row_models.clear();
    let mut rows = Vec::new();
    for start in (0..s.items.len()).step_by(cols) {
        let end = (start + cols).min(s.items.len());
        let model = Rc::new(VecModel::from((start..end).map(|i| poster(s, i)).collect::<Vec<_>>()));
        rows.push(PosterRow { items: ModelRc::from(model.clone()) });
        s.row_models.push(model);
    }
    s.rows.set_vec(rows);
}

fn append_items(s: &mut State, fresh: Vec<catalog::Meta>) {
    let cols = s.cols.max(1);
    for meta in fresh {
        let idx = s.items.len();
        s.items.push(meta);
        s.images.push(None);
        s.requested.push(false);
        let row = idx / cols;
        if row == s.row_models.len() {
            let model = Rc::new(VecModel::default());
            s.rows.push(PosterRow { items: ModelRc::from(model.clone()) });
            s.row_models.push(model);
        }
        let p = poster(s, idx);
        s.row_models[row].push(p);
    }
}

fn loader() -> &'static images::Loader {
    LOADER.get().expect("loader initialised in main")
}

fn request_visible_now() {
    let mut range = None;
    with_ui(|ui| range = Some((ui.get_first_row(), ui.get_last_row())));
    if let Some((first, last)) = range {
        request_rows(first.max(0) as usize, last.max(0) as usize);
    }
}

/// Queue posters for the visible rows plus two rows of look-ahead, and fetch
/// the next catalog page when the user nears the end.
fn request_rows(first: usize, last: usize) {
    let mut size = (0u32, 0u32);
    with_ui(|ui| {
        let px = (ui.get_card_width() * ui.window().scale_factor()).ceil() as u32;
        let w = px.div_ceil(16) * 16;
        size = (w.max(96), w.max(96) * 3 / 2);
    });
    if size.0 == 0 {
        return;
    }
    let need_more = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let cols = s.cols.max(1);
        let rows = s.row_models.len();
        for row in first..=(last + 2).min(rows.saturating_sub(1)) {
            for idx in row * cols..((row + 1) * cols).min(s.items.len()) {
                if s.requested[idx] {
                    continue;
                }
                s.requested[idx] = true;
                if let Some(url) = s.items[idx].poster.clone() {
                    loader().request(images::Job {
                        key: idx,
                        url: poster_url(&url, size.0),
                        width: size.0,
                        height: size.1,
                        generation: s.generation,
                    });
                }
            }
        }
        !s.loading && !s.exhausted && rows > 0 && last + 3 >= rows
    });
    if need_more {
        load_catalog(false);
    }
}

/// Metahub serves several sizes; only fetch the bigger one on HiDPI cards.
fn poster_url(url: &str, width: u32) -> String {
    if width > 240 { url.replace("/poster/small/", "/poster/medium/") } else { url.to_string() }
}

fn on_image(job: images::Job, pixels: images::Pixels) {
    let image = slint::Image::from_rgb8(pixels);
    if job.key == BACKDROP_KEY {
        let current = STATE.with(|s| s.borrow().detail_generation == job.generation);
        if current {
            with_ui(|ui| ui.set_detail_backdrop(image));
        }
        return;
    }
    let selected = STATE.with(|s| {
        let mut s = s.borrow_mut();
        if s.generation != job.generation || job.key >= s.items.len() {
            return false;
        }
        s.images[job.key] = Some(image.clone());
        let cols = s.cols.max(1);
        let (row, col) = (job.key / cols, job.key % cols);
        let p = poster(&s, job.key);
        if let Some(model) = s.row_models.get(row) {
            if col < model.row_count() {
                model.set_row_data(col, p);
            }
        }
        s.selected == Some(job.key)
    });
    if selected {
        with_ui(|ui| ui.set_detail_poster(image));
    }
}

// ------------------------------------------------------------------ Details

fn open_item(idx: i32) {
    let Some((meta, image, generation)) = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let idx = idx as usize;
        let meta = s.items.get(idx)?.clone();
        s.selected = Some(idx);
        s.detail_generation += 1;
        Some((meta, s.images[idx].clone(), s.detail_generation))
    }) else {
        return;
    };
    let mut parts = vec![];
    if !meta.year.is_empty() {
        parts.push(meta.year.clone());
    }
    if !meta.runtime.is_empty() {
        parts.push(meta.runtime.clone());
    }
    if !meta.rating.is_empty() {
        parts.push(format!("IMDb {}", meta.rating));
    }
    if !meta.genres.is_empty() {
        parts.push(meta.genres.join(", "));
    }
    with_ui(|ui| {
        ui.set_detail_title(meta.name.as_str().into());
        ui.set_detail_meta(parts.join("   ·   ").into());
        ui.set_detail_desc(meta.description.as_str().into());
        ui.set_detail_poster(image.unwrap_or_default());
        ui.set_detail_backdrop(slint::Image::default());
        ui.set_page(1);
    });
    if let Some(url) = meta.background {
        loader().request(images::Job { key: BACKDROP_KEY, url, width: 1600, height: 900, generation });
    }
}

// ------------------------------------------------------------------- Player

fn play(url: String, title: String) {
    with_ui(|ui| {
        ui.set_player_title(title.into());
        ui.set_error("".into());
        ui.set_loading(true);
        ui.set_position(0.0);
        ui.set_duration(0.0);
        ui.set_time_text("".into());
        ui.set_page(2);
    });
    STATE.with(|s| s.borrow_mut().shown_second = -1);
    show_controls();
    std::thread::spawn(move || {
        let result = player().and_then(|p| {
            p.set_property("pause", "no");
            p.command(&["loadfile", &url, "replace"])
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
    if let Some(p) = ready_player() {
        let _ = p.command(&["stop"]);
    }
    set_fullscreen(false);
    HIDE_TIMER.with(|t| t.stop());
    with_ui(|ui| {
        ui.set_controls_visible(true);
        ui.set_page(1);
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

/// Show the player controls and hide them again after 2.5 s without input,
/// unless the pointer is on a control or playback is paused.
fn show_controls() {
    with_ui(|ui| ui.set_controls_visible(true));
    HIDE_TIMER.with(|t| {
        t.start(slint::TimerMode::SingleShot, Duration::from_millis(2500), || {
            let mut again = false;
            with_ui(|ui| {
                if ui.get_page() != 2 || ui.get_paused() {
                    return;
                }
                if ui.get_controls_hovered() {
                    again = true;
                } else {
                    ui.set_controls_visible(false);
                }
            });
            if again {
                show_controls();
            }
        })
    });
}

fn on_player_event(ev: mpv::PlayerEvent) {
    use mpv::PlayerEvent::*;
    match ev {
        TimePos(t) => {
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
        }
        Duration(d) => {
            STATE.with(|s| s.borrow_mut().duration = d);
            with_ui(|ui| {
                ui.set_duration(d as f32);
                ui.set_time_text(time_text(ui.get_position() as f64, d).into());
            });
        }
        Paused(p) => {
            with_ui(|ui| ui.set_paused(p));
            show_controls();
        }
        Buffering(b) => with_ui(|ui| ui.set_buffering(b)),
        Volume(v) => {
            STATE.with(|s| s.borrow_mut().volume = v);
            with_ui(|ui| ui.set_volume(v as f32));
        }
        HwDec(name) => perf::set_hwdec(name),
        Dropped(n) => perf::set_dropped(n),
        Loading => with_ui(|ui| {
            ui.set_loading(true);
            ui.set_error("".into());
        }),
        Loaded => with_ui(|ui| ui.set_loading(false)),
        Error(e) => with_ui(|ui| {
            ui.set_loading(false);
            ui.set_error(format!("Prehrávanie zlyhalo: {e}").into());
        }),
    }
}

fn mark(started: Instant, what: &str) {
    if smoke() {
        eprintln!("[startup] {what}: {:.0} ms", started.elapsed().as_secs_f64() * 1000.0);
    }
}

pub fn smoke() -> bool {
    static SMOKE: OnceLock<bool> = OnceLock::new();
    *SMOKE.get_or_init(|| std::env::var_os("KINO_SMOKE").is_some())
}

/// KINO_SMOKE=1: scroll the catalog for 6 s, then play the demo for 15 s,
/// logging the perf HUD to stderr, then quit. Lets smoothness be measured
/// without anyone driving the UI.
fn run_smoke_test() {
    let t0 = Instant::now();
    let scroll = slint::Timer::default();
    scroll.start(slint::TimerMode::Repeated, Duration::from_millis(8), move || {
        let elapsed = t0.elapsed().as_secs_f64();
        if (2.0..8.0).contains(&elapsed) {
            with_ui(|ui| ui.invoke_scroll_by(9.0));
        }
    });
    std::mem::forget(scroll);
    slint::Timer::single_shot(Duration::from_secs(8), || {
        eprintln!("[smoke] opening details + demo playback");
        open_item(0);
        slint::Timer::single_shot(Duration::from_millis(800), || {
            with_ui(|ui| ui.invoke_play_demo());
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
