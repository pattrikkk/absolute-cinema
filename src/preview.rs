// SPDX-License-Identifier: GPL-3.0-only
//! Seek bar preview.
//!
//! Two layers:
//! - A thumbnail strip: while the video plays (and only while the main
//!   stream has a healthy read-ahead), a background worker grabs small frames
//!   spread over the whole video, coarse to fine (middle, quarters, eighths…),
//!   so a hover shows the nearest one at once. The strip is saved on disk per
//!   video, so the next time it is there from the start.
//! - The exact frame: the same worker jumps to the nearest keyframe of the
//!   hovered time and renders it; it replaces the strip frame a moment later.
//!
//! The worker is a second, silent mpv instance (libmpv software render API)
//! on its own thread. It exists only while it has work: it quits once the
//! strip is done and nothing was hovered for a while.

use crate::mpv::{self, Api, Handle, RenderCtx, RenderParam};
use slint::{Rgb8Pixel, SharedPixelBuffer};
use std::collections::BTreeMap;
use std::ffi::{CString, c_char, c_int, c_void};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const WIDTH: u32 = 256;
pub const HEIGHT: u32 = 144;
/// Strip frames are smaller: they only stand in until the exact frame comes.
const STRIP_W: u32 = 192;
const STRIP_H: u32 = 108;
const EVENT_END_FILE: c_int = 7;
const EVENT_FILE_LOADED: c_int = 8;
const EVENT_PLAYBACK_RESTART: c_int = 21;
/// The instance is torn down after this long without work.
const IDLE: Duration = Duration::from_secs(10);
/// The strip is only built while the main stream has this much read ahead
/// (or is cached to the end), so it never competes with playback.
const MIN_AHEAD: f64 = 15.0;
/// How long the pointer must rest before the exact frame is decoded.
const REST: Duration = Duration::from_millis(150);

#[derive(Clone, Default)]
pub struct Source {
    /// Identifies the video for the strip on disk (the video id, else the URL).
    pub key: String,
    pub url: String,
    pub user_agent: String,
    pub referrer: String,
    /// Extra "Name: value" header lines.
    pub headers: Vec<String>,
}

type Pixels = SharedPixelBuffer<Rgb8Pixel>;
type Deliver = dyn Fn(f64, Pixels) + Send + Sync;

#[derive(Default)]
struct Shared {
    /// Newest hover time not yet served.
    wanted: Option<f64>,
    /// Set by mpv's render update callback.
    frame_ready: bool,
    stop: bool,
    /// The worker left on its own (idle timeout or error).
    exited: bool,
}

/// The thumbnail strip of the current video.
#[derive(Default)]
struct Strip {
    key: String,
    dir: Option<PathBuf>,
    duration: f64,
    /// Frames by time in ms.
    frames: BTreeMap<u64, Pixels>,
    /// Times still to grab, next first.
    todo: Vec<f64>,
    /// The main stream's read-ahead allows grabbing now.
    buffer_ok: bool,
}

fn strip() -> &'static Mutex<Strip> {
    static S: OnceLock<Mutex<Strip>> = OnceLock::new();
    S.get_or_init(Default::default)
}

struct Worker {
    shared: Arc<(Mutex<Shared>, Condvar)>,
    thread: Option<std::thread::JoinHandle<()>>,
}

thread_local! {
    static SOURCE: std::cell::RefCell<Option<Source>> = const { std::cell::RefCell::new(None) };
    static WORKER: std::cell::RefCell<Option<Worker>> = const { std::cell::RefCell::new(None) };
    static DELIVER: std::cell::RefCell<Option<Arc<Deliver>>> = const { std::cell::RefCell::new(None) };
}

/// Called once at startup with the function that shows a finished frame.
pub fn install(deliver: impl Fn(f64, Pixels) + Send + Sync + 'static) {
    DELIVER.with(|d| *d.borrow_mut() = Some(Arc::new(deliver)));
}

/// How many strip frames a video gets: one a minute, 20 to 100.
pub fn strip_len(duration: f64) -> usize {
    ((duration / 60.0).round() as usize).clamp(20, 100)
}

/// Strip slot times, coarse to fine: the order of a binary subdivision
/// (1/2, 1/4, 3/4, 1/8, …), so a few seconds in every part has a frame near it.
pub fn strip_order(duration: f64, n: usize) -> Vec<f64> {
    let mut p = 1usize;
    while p < n {
        p <<= 1;
    }
    let bits = p.trailing_zeros();
    let mut seen = vec![false; n];
    let mut out = Vec::with_capacity(n);
    for k in 0..p {
        let r = if bits == 0 { 0 } else { k.reverse_bits() >> (usize::BITS - bits) };
        let i = r * n / p;
        if !seen[i] {
            seen[i] = true;
            out.push((i as f64 + 0.5) * duration / n as f64);
        }
    }
    for (i, s) in seen.iter().enumerate() {
        if !s {
            out.push((i as f64 + 0.5) * duration / n as f64);
        }
    }
    out
}

fn strip_dir(key: &str) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut h);
    crate::images::cache_root().join("thumbs").join(format!("{:016x}", h.finish()))
}

/// The stream being played; the strip is loaded from disk if it was made
/// before, and the worker starts once the stream is buffered.
pub fn set_source(source: Source) {
    stop();
    let dir = (!source.key.is_empty()).then(|| strip_dir(&source.key));
    {
        let mut s = strip().lock().unwrap();
        *s = Strip { key: source.key.clone(), dir: dir.clone(), ..Default::default() };
    }
    if let Some(dir) = dir {
        let key = source.key.clone();
        std::thread::spawn(move || load_strip(&key, &dir));
    }
    SOURCE.with(|s| *s.borrow_mut() = Some(source));
}

fn load_strip(key: &str, dir: &std::path::Path) {
    let Ok(list) = std::fs::read_dir(dir) else { return };
    let mut loaded = Vec::new();
    for e in list.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(ms) = name.strip_suffix(".jpg").and_then(|m| m.parse::<u64>().ok()) else { continue };
        let Ok(img) = image::open(e.path()) else { continue };
        let img = img.into_rgb8();
        loaded.push((ms, SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(img.as_raw(), img.width(), img.height())));
    }
    let mut s = strip().lock().unwrap();
    if s.key != key {
        return;
    }
    let n = loaded.len();
    for (ms, px) in loaded {
        s.frames.insert(ms, px);
    }
    let have: Vec<u64> = s.frames.keys().copied().collect();
    s.todo.retain(|t| !have.contains(&((t * 1000.0) as u64)));
    if n > 0 && (crate::smoke() || std::env::var_os("ACINEMA_PREVIEW_DUMP").is_some()) {
        eprintln!("[preview] strip: {n} frames from disk");
    }
}

/// The video's length is known: plan the strip.
pub fn set_duration(duration: f64) {
    if duration <= 0.0 {
        return;
    }
    let mut s = strip().lock().unwrap();
    if (s.duration - duration).abs() < 1.0 {
        return;
    }
    s.duration = duration;
    let have: Vec<u64> = s.frames.keys().copied().collect();
    s.todo = strip_order(duration, strip_len(duration))
        .into_iter()
        .filter(|t| !have.contains(&((t * 1000.0) as u64)))
        .collect();
}

/// The main stream's read-ahead: the strip is built only while it is healthy.
pub fn set_buffer(secs: f64, eof: bool) {
    let ok = eof || secs >= MIN_AHEAD;
    let start = {
        let mut s = strip().lock().unwrap();
        s.buffer_ok = ok;
        ok && !s.todo.is_empty()
    };
    if start {
        ensure_worker();
        notify();
    }
}

/// The strip frame nearest to `t`, if any.
fn nearest(t: f64) -> Option<(f64, Pixels)> {
    let s = strip().lock().unwrap();
    let ms = (t.max(0.0) * 1000.0) as u64;
    let after = s.frames.range(ms..).next();
    let before = s.frames.range(..ms).next_back();
    let pick = match (before, after) {
        (Some(b), Some(a)) => if ms - b.0 <= a.0 - ms { b } else { a },
        (Some(x), None) | (None, Some(x)) => x,
        (None, None) => return None,
    };
    Some((*pick.0 as f64 / 1000.0, pick.1.clone()))
}

fn notify() {
    WORKER.with(|w| {
        if let Some(w) = w.borrow().as_ref() {
            w.shared.1.notify_all();
        }
    });
}

fn ensure_worker() {
    // A worker that quit after being idle is replaced by a fresh one.
    let exited = WORKER.with(|w| w.borrow().as_ref().is_some_and(|w| w.shared.0.lock().unwrap().exited));
    if exited {
        WORKER.with(|w| w.borrow_mut().take());
    }
    if WORKER.with(|w| w.borrow().is_some()) {
        return;
    }
    let Some(source) = SOURCE.with(|s| s.borrow().clone()) else { return };
    let Some(deliver) = DELIVER.with(|d| d.borrow().clone()) else { return };
    let shared = Arc::new((Mutex::new(Shared::default()), Condvar::new()));
    let s2 = shared.clone();
    let thread = std::thread::Builder::new()
        .name("seek-preview".into())
        .spawn(move || {
            if let Err(e) = run(&source, &s2, &*deliver) {
                eprintln!("[preview] {e}");
            }
            s2.0.lock().unwrap().exited = true;
        })
        .ok();
    WORKER.with(|w| *w.borrow_mut() = Some(Worker { shared, thread }));
}

/// Asks for a frame at `t` seconds. Cheap; call on every pointer move.
/// The nearest strip frame is shown at once; the exact one follows.
pub fn request(t: f64) {
    if let Some((at, px)) = nearest(t) {
        if let Some(deliver) = DELIVER.with(|d| d.borrow().clone()) {
            deliver(at, px);
        }
    }
    ensure_worker();
    WORKER.with(|w| {
        if let Some(w) = w.borrow().as_ref() {
            let (lock, cv) = &*w.shared;
            lock.lock().unwrap().wanted = Some(t);
            cv.notify_all();
        }
    });
}

/// Ends the preview instance (playback stopped or another stream started).
pub fn stop() {
    if let Some(mut w) = WORKER.with(|w| w.borrow_mut().take()) {
        {
            let (lock, cv) = &*w.shared;
            lock.lock().unwrap().stop = true;
            cv.notify_all();
        }
        // Joined off the UI thread: tearing mpv down can take a moment.
        if let Some(t) = w.thread.take() {
            std::thread::spawn(move || {
                let _ = t.join();
            });
        }
    }
}

/// Playback ended: forget the strip (it stays on disk).
pub fn clear() {
    stop();
    *strip().lock().unwrap() = Strip::default();
}

struct Instance {
    api: &'static Api,
    handle: Handle,
    render: RenderCtx,
}

impl Instance {
    fn option(&self, k: &str, v: &str) {
        let (k, v) = (CString::new(k).unwrap(), CString::new(v).unwrap());
        unsafe { (self.api.set_option_string)(self.handle, k.as_ptr(), v.as_ptr()) };
    }

    fn command(&self, args: &[&str]) {
        let owned: Vec<CString> = args.iter().map(|a| CString::new(*a).unwrap_or_default()).collect();
        let mut ptrs: Vec<*const c_char> = owned.iter().map(|c| c.as_ptr()).collect();
        ptrs.push(std::ptr::null());
        unsafe { (self.api.command)(self.handle, ptrs.as_mut_ptr()) };
    }

    /// Drops queued events; returns true if `wanted` was among them.
    fn drain(&self, wanted: c_int) -> bool {
        let mut seen = false;
        loop {
            let ev = unsafe { &*(self.api.wait_event)(self.handle, 0.0) };
            if ev.event_id == 0 {
                break;
            }
            seen |= ev.event_id == wanted;
        }
        seen
    }

    /// Waits up to `limit` for an mpv event, giving up early when a newer
    /// hover arrives or the preview is stopped.
    fn wait_for(&self, event: c_int, limit: Duration, shared: &(Mutex<Shared>, Condvar)) -> bool {
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            {
                let s = shared.0.lock().unwrap();
                if s.stop || s.wanted.is_some() {
                    return false;
                }
            }
            let ev = unsafe { &*(self.api.wait_event)(self.handle, 0.05) };
            if ev.event_id == event {
                return true;
            }
            if ev.event_id == EVENT_END_FILE && event == EVENT_FILE_LOADED {
                return false;
            }
        }
        false
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        unsafe {
            if !self.render.is_null() {
                (self.api.render_context_free)(self.render);
            }
            (self.api.terminate_destroy)(self.handle);
        }
    }
}

unsafe extern "C" fn on_update(ctx: *mut c_void) {
    let shared = unsafe { &*(ctx as *const (Mutex<Shared>, Condvar)) };
    shared.0.lock().unwrap().frame_ready = true;
    shared.1.notify_all();
}

fn run(source: &Source, shared: &Arc<(Mutex<Shared>, Condvar)>, deliver: &Deliver) -> Result<(), String> {
    let api = mpv::api()?;
    let handle = unsafe { (api.create)() };
    if handle.is_null() {
        return Err("mpv_create zlyhalo".into());
    }
    let mut inst = Instance { api, handle, render: std::ptr::null_mut() };
    for (k, v) in [
        ("vo", "libmpv"),
        ("config", "no"),
        ("load-scripts", "no"),
        ("ytdl", "no"),
        ("terminal", "no"),
        ("idle", "yes"),
        ("keep-open", "always"),
        ("pause", "yes"),
        ("aid", "no"),
        ("sid", "no"),
        ("audio", "no"),
        // Keyframe seeks only, decoded on the GPU and copied back (small).
        ("hr-seek", "no"),
        ("hwdec", "auto-copy"),
        ("vd-lavc-skiploopfilter", "all"),
        ("vd-lavc-fast", "yes"),
        ("vd-lavc-threads", "2"),
        // Barely any read-ahead: each frame is a fresh seek anyway.
        ("cache", "yes"),
        ("demuxer-max-bytes", "4MiB"),
        ("demuxer-max-back-bytes", "0"),
        ("demuxer-readahead-secs", "0"),
        ("network-timeout", "10"),
        ("user-agent", &source.user_agent),
        ("referrer", &source.referrer),
    ] {
        inst.option(k, v);
    }
    let rc = unsafe { (api.initialize)(handle) };
    if rc < 0 {
        return Err(format!("mpv_initialize: {}", api.error(rc)));
    }
    for h in &source.headers {
        inst.command(&["change-list", "http-header-fields", "append", h]);
    }

    let sw = CString::new("sw").unwrap();
    let mut params = [
        RenderParam { kind: mpv::RENDER_PARAM_API_TYPE, data: sw.as_ptr() as *mut c_void },
        RenderParam { kind: mpv::RENDER_PARAM_INVALID, data: std::ptr::null_mut() },
    ];
    let rc = unsafe { (api.render_context_create)(&mut inst.render, handle, params.as_mut_ptr()) };
    if rc < 0 {
        return Err(format!("render context: {}", api.error(rc)));
    }
    unsafe {
        (api.render_context_set_update_callback)(
            inst.render,
            Some(on_update),
            Arc::as_ptr(shared) as *mut c_void,
        )
    };
    inst.command(&["loadfile", &source.url, "replace"]);

    let (lock, cv) = &**shared;
    let mut loaded = false;
    let mut last_use = Instant::now();
    loop {
        // Next job: a hover first, else a strip frame while the main stream
        // is well buffered. The lock is never held while calling into mpv:
        // its render thread takes it in `on_update`.
        let job = loop {
            {
                let mut s = lock.lock().unwrap();
                if s.stop || last_use.elapsed() > IDLE {
                    break None;
                }
                if let Some(t) = s.wanted.take() {
                    s.frame_ready = false;
                    break Some((t, false));
                }
                let next = {
                    let st = strip().lock().unwrap();
                    if st.buffer_ok && st.key == source.key { st.todo.first().copied() } else { None }
                };
                if let Some(t) = next {
                    s.frame_ready = false;
                    break Some((t, true));
                }
                drop(cv.wait_timeout(s, Duration::from_millis(500)).unwrap());
            }
            loaded |= inst.drain(EVENT_FILE_LOADED);
        };
        let Some((t, for_strip)) = job else { break };
        last_use = Instant::now();
        if !loaded {
            loaded = inst.wait_for(EVENT_FILE_LOADED, Duration::from_secs(15), shared);
            if !loaded {
                continue;
            }
        }
        let started = Instant::now();
        let (w, h) = if for_strip { (STRIP_W, STRIP_H) } else { (WIDTH, HEIGHT) };
        let Some(pixels) = grab(&inst, t, w, h, false, shared) else {
            // A strip frame that failed on its own (not cut short by a
            // hover) is skipped rather than retried forever.
            let cut = {
                let s = lock.lock().unwrap();
                s.stop || s.wanted.is_some()
            };
            if for_strip && !cut {
                strip().lock().unwrap().todo.retain(|x| *x != t);
            }
            continue;
        };
        if for_strip {
            let mut st = strip().lock().unwrap();
            if st.key != source.key {
                continue;
            }
            st.todo.retain(|x| *x != t);
            let ms = (t * 1000.0) as u64;
            st.frames.insert(ms, pixels.clone());
            let dir = st.dir.clone();
            let left = st.todo.len();
            drop(st);
            if let Some(dir) = dir {
                let _ = std::fs::create_dir_all(&dir);
                let _ = image::save_buffer(dir.join(format!("{ms}.jpg")), pixels.as_bytes(), w, h, image::ExtendedColorType::Rgb8);
            }
            if crate::smoke() || std::env::var_os("ACINEMA_PREVIEW_DUMP").is_some() {
                eprintln!("[preview] strip {t:.0}s in {} ms, {left} left", started.elapsed().as_millis());
            }
            continue;
        }
        if crate::smoke() || std::env::var_os("ACINEMA_PREVIEW_DUMP").is_some() {
            eprintln!("[preview] {t:.1}s ready in {} ms", started.elapsed().as_millis());
        }
        deliver(t, pixels);
        // The pointer rests: refine to the exact frame at `t` (decoded from
        // the keyframe on), so the preview shows what a click would land on.
        let rested = {
            let s = lock.lock().unwrap();
            let (s, _) = cv.wait_timeout_while(s, REST, |s| !s.stop && s.wanted.is_none()).unwrap();
            !s.stop && s.wanted.is_none()
        };
        if rested {
            let started = Instant::now();
            if let Some(px) = grab(&inst, t, WIDTH, HEIGHT, true, shared) {
                if crate::smoke() || std::env::var_os("ACINEMA_PREVIEW_DUMP").is_some() {
                    eprintln!("[preview] {t:.1}s exact in {} ms", started.elapsed().as_millis());
                }
                deliver(t, px);
            }
        }
    }
    // Detach the callback before `inst` frees the render context.
    unsafe { (api.render_context_set_update_callback)(inst.render, None, std::ptr::null_mut()) };
    drop(inst);
    Ok(())
}

/// Seeks to the keyframe nearest `t` and renders it at `w`×`h`. Gives up
/// (None) when a newer hover arrives first or the preview is stopped.
fn grab(inst: &Instance, t: f64, w: u32, h: u32, exact: bool, shared: &(Mutex<Shared>, Condvar)) -> Option<Pixels> {
    let api = inst.api;
    let (lock, cv) = shared;
    inst.command(&["seek", &format!("{t:.3}"), if exact { "absolute+exact" } else { "absolute+keyframes" }]);
    // The seek is done once mpv restarts playback (paused) at the new spot;
    // frame updates before that still show the old position.
    if !inst.wait_for(EVENT_PLAYBACK_RESTART, Duration::from_secs(6), shared) {
        return None;
    }
    // The new frame is usually announced by now; otherwise wait briefly.
    let mut got = unsafe { (api.render_context_update)(inst.render) } & mpv::RENDER_UPDATE_FRAME != 0;
    lock.lock().unwrap().frame_ready = false;
    let deadline = Instant::now() + Duration::from_millis(if got { 0 } else { 400 });
    loop {
        let mut s = lock.lock().unwrap();
        if s.stop || s.wanted.is_some() {
            break;
        }
        if s.frame_ready {
            s.frame_ready = false;
            drop(s);
            let flags = unsafe { (api.render_context_update)(inst.render) };
            if flags & mpv::RENDER_UPDATE_FRAME != 0 {
                got = true;
                break;
            }
            continue;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        drop(cv.wait_timeout(s, left).unwrap());
    }
    inst.drain(0);
    // A newer hover is waiting: skip this frame. Without an update after
    // the restart, the frame on screen is already the right one.
    let superseded = {
        let s = lock.lock().unwrap();
        s.stop || s.wanted.is_some()
    };
    if superseded && !got {
        return None;
    }
    let mut size: [c_int; 2] = [w as c_int, h as c_int];
    let mut stride: usize = w as usize * 4;
    let format = CString::new("rgb0").unwrap();
    let mut buf = vec![0u8; stride * h as usize];
    let mut rparams = [
        RenderParam { kind: mpv::RENDER_PARAM_SW_SIZE, data: size.as_mut_ptr() as *mut c_void },
        RenderParam { kind: mpv::RENDER_PARAM_SW_FORMAT, data: format.as_ptr() as *mut c_void },
        RenderParam { kind: mpv::RENDER_PARAM_SW_STRIDE, data: &mut stride as *mut usize as *mut c_void },
        RenderParam { kind: mpv::RENDER_PARAM_SW_POINTER, data: buf.as_mut_ptr() as *mut c_void },
        RenderParam { kind: mpv::RENDER_PARAM_INVALID, data: std::ptr::null_mut() },
    ];
    let rc = unsafe { (api.render_context_render)(inst.render, rparams.as_mut_ptr()) };
    if rc < 0 {
        return None;
    }
    let mut pixels = Pixels::new(w, h);
    for (dst, src) in pixels.make_mut_bytes().chunks_exact_mut(3).zip(buf.chunks_exact(4)) {
        dst.copy_from_slice(&src[..3]);
    }
    Some(pixels)
}

/// Short state for the HUD: the strip's progress and whether mpv runs.
pub fn status() -> String {
    let running = WORKER.with(|w| w.borrow().as_ref().is_some_and(|w| !w.shared.0.lock().unwrap().exited));
    let s = strip().lock().unwrap();
    let total = s.frames.len() + s.todo.len();
    let kb = s.frames.values().map(|p| p.width() as usize * p.height() as usize * 3).sum::<usize>() / 1024;
    format!("pás {}/{} ({} kB)   mpv {}", s.frames.len(), total, kb, if running { "beží" } else { "vypnuté" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_order_is_coarse_to_fine_and_complete() {
        let order = strip_order(1000.0, 10);
        assert_eq!(order.len(), 10);
        // Start, middle, then the quarters.
        assert!((order[0] - 50.0).abs() < 1e-9, "{order:?}");
        assert!((order[1] - 550.0).abs() < 1e-9, "{order:?}");
        let mut sorted = order.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
        sorted.dedup();
        assert_eq!(sorted.len(), 10);
        assert_eq!(strip_len(45.0 * 60.0), 45);
        assert_eq!(strip_len(10.0), 20);
        assert_eq!(strip_len(4.0 * 3600.0), 100);
    }
}
