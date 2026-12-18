// SPDX-License-Identifier: GPL-3.0-only
//! Seek bar preview: a second, silent mpv instance on its own thread that
//! jumps to the nearest keyframe of the hovered time and renders it into a
//! small CPU buffer (libmpv software render API). Only the newest hover
//! position is served; anything older is dropped. The instance is created on
//! the first hover and destroyed when playback ends, so it costs nothing
//! while the user doesn't use it.

use crate::mpv::{self, Api, Handle, RenderCtx, RenderParam};
use slint::{Rgb8Pixel, SharedPixelBuffer};
use std::ffi::{CString, c_char, c_int, c_void};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub const WIDTH: u32 = 256;
const EVENT_END_FILE: c_int = 7;
const EVENT_FILE_LOADED: c_int = 8;
const EVENT_PLAYBACK_RESTART: c_int = 21;
/// The instance is torn down after this long without a hover.
const IDLE: Duration = Duration::from_secs(10);
pub const HEIGHT: u32 = 144;

#[derive(Clone, Default)]
pub struct Source {
    pub url: String,
    pub user_agent: String,
    pub referrer: String,
    /// Extra "Name: value" header lines.
    pub headers: Vec<String>,
}

type Deliver = dyn Fn(f64, SharedPixelBuffer<Rgb8Pixel>) + Send + Sync;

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
pub fn install(deliver: impl Fn(f64, SharedPixelBuffer<Rgb8Pixel>) + Send + Sync + 'static) {
    DELIVER.with(|d| *d.borrow_mut() = Some(Arc::new(deliver)));
}

/// The stream being played; the preview opens it lazily on the first hover.
pub fn set_source(source: Source) {
    stop();
    SOURCE.with(|s| *s.borrow_mut() = Some(source));
}

/// Asks for a frame at `t` seconds. Cheap; call on every pointer move.
pub fn request(t: f64) {
    // A worker that quit after being idle is replaced by a fresh one.
    let exited = WORKER.with(|w| w.borrow().as_ref().is_some_and(|w| w.shared.0.lock().unwrap().exited));
    if exited {
        WORKER.with(|w| w.borrow_mut().take());
    }
    let started = WORKER.with(|w| w.borrow().is_some());
    if !started {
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
        // Barely any read-ahead: each hover is a fresh seek anyway.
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
    let mut size: [c_int; 2] = [WIDTH as c_int, HEIGHT as c_int];
    let mut stride: usize = WIDTH as usize * 4;
    let format = CString::new("rgb0").unwrap();
    let mut buf = vec![0u8; stride * HEIGHT as usize];
    let mut loaded = false;
    let mut last_use = Instant::now();
    loop {
        // Wait for the next hover position.
        // The lock is never held while calling into mpv: its render thread
        // takes it in `on_update`.
        let t = loop {
            {
                let mut s = lock.lock().unwrap();
                // Unused for a while: free the decoder and buffers.
                if s.stop || last_use.elapsed() > IDLE {
                    break None;
                }
                if let Some(t) = s.wanted.take() {
                    s.frame_ready = false;
                    break Some(t);
                }
                drop(cv.wait_timeout(s, Duration::from_millis(500)).unwrap());
            }
            loaded |= inst.drain(EVENT_FILE_LOADED);
        };
        let Some(t) = t else { break };
        last_use = Instant::now();
        if !loaded {
            loaded = inst.wait_for(EVENT_FILE_LOADED, Duration::from_secs(15), shared);
            if !loaded {
                continue;
            }
        }
        let started = Instant::now();
        inst.command(&["seek", &format!("{t:.3}"), "absolute+keyframes"]);
        // The seek is done once mpv restarts playback (paused) at the new spot;
        // frame updates before that still show the old position.
        if !inst.wait_for(EVENT_PLAYBACK_RESTART, Duration::from_secs(6), shared) {
            continue;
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
            continue;
        }
        let mut rparams = [
            RenderParam { kind: mpv::RENDER_PARAM_SW_SIZE, data: size.as_mut_ptr() as *mut c_void },
            RenderParam { kind: mpv::RENDER_PARAM_SW_FORMAT, data: format.as_ptr() as *mut c_void },
            RenderParam { kind: mpv::RENDER_PARAM_SW_STRIDE, data: &mut stride as *mut usize as *mut c_void },
            RenderParam { kind: mpv::RENDER_PARAM_SW_POINTER, data: buf.as_mut_ptr() as *mut c_void },
            RenderParam { kind: mpv::RENDER_PARAM_INVALID, data: std::ptr::null_mut() },
        ];
        let rc = unsafe { (api.render_context_render)(inst.render, rparams.as_mut_ptr()) };
        if rc < 0 {
            continue;
        }
        let mut pixels = SharedPixelBuffer::<Rgb8Pixel>::new(WIDTH, HEIGHT);
        for (dst, src) in pixels.make_mut_bytes().chunks_exact_mut(3).zip(buf.chunks_exact(4)) {
            dst.copy_from_slice(&src[..3]);
        }
        if crate::smoke() || std::env::var_os("ACINEMA_PREVIEW_DUMP").is_some() {
            eprintln!("[preview] {t:.1}s ready in {} ms", started.elapsed().as_millis());
        }
        deliver(t, pixels);
    }
    // Detach the callback before `inst` frees the render context.
    unsafe { (api.render_context_set_update_callback)(inst.render, None, std::ptr::null_mut()) };
    drop(inst);
    Ok(())
}

/// Short state for the HUD: whether the preview instance is running.
pub fn status() -> &'static str {
    let running = WORKER.with(|w| w.borrow().as_ref().is_some_and(|w| !w.shared.0.lock().unwrap().exited));
    if running { "mpv beží" } else { "vypnuté" }
}
