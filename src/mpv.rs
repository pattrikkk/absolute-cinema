// SPDX-License-Identifier: GPL-3.0-only
//! Minimal libmpv binding, loaded at runtime so the app starts without mpv
//! and needs no import library at build time.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;

pub type Handle = *mut c_void;
pub type RenderCtx = *mut c_void;

pub const FORMAT_STRING: c_int = 1;
pub const FORMAT_FLAG: c_int = 3;
pub const FORMAT_INT64: c_int = 4;
pub const FORMAT_DOUBLE: c_int = 5;

pub const EVENT_SHUTDOWN: c_int = 1;
pub const EVENT_START_FILE: c_int = 6;
pub const EVENT_END_FILE: c_int = 7;
pub const EVENT_FILE_LOADED: c_int = 8;
pub const EVENT_PROPERTY_CHANGE: c_int = 22;

pub const END_FILE_REASON_ERROR: c_int = 4;

pub const RENDER_PARAM_INVALID: c_int = 0;
pub const RENDER_PARAM_API_TYPE: c_int = 1;
pub const RENDER_PARAM_OPENGL_INIT_PARAMS: c_int = 2;
pub const RENDER_PARAM_OPENGL_FBO: c_int = 3;
pub const RENDER_PARAM_FLIP_Y: c_int = 4;
pub const RENDER_PARAM_BLOCK_FOR_TARGET_TIME: c_int = 12;

#[repr(C)]
pub struct RenderParam {
    pub kind: c_int,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct OpenGlInitParams {
    pub get_proc_address: Option<unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void>,
    pub get_proc_address_ctx: *mut c_void,
}

#[repr(C)]
pub struct OpenGlFbo {
    pub fbo: c_int,
    pub w: c_int,
    pub h: c_int,
    pub internal_format: c_int,
}

#[repr(C)]
struct Event {
    event_id: c_int,
    error: c_int,
    reply_userdata: u64,
    data: *mut c_void,
}

#[repr(C)]
struct EventProperty {
    name: *const c_char,
    format: c_int,
    data: *mut c_void,
}

#[repr(C)]
struct EventEndFile {
    reason: c_int,
    error: c_int,
}

type UpdateFn = unsafe extern "C" fn(*mut c_void);

/// Function table resolved from libmpv-2.dll.
pub struct Api {
    _lib: libloading::Library,
    pub client_api_version: unsafe extern "C" fn() -> u64,
    create: unsafe extern "C" fn() -> Handle,
    initialize: unsafe extern "C" fn(Handle) -> c_int,
    terminate_destroy: unsafe extern "C" fn(Handle),
    set_option_string: unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> c_int,
    set_property_string: unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> c_int,
    command: unsafe extern "C" fn(Handle, *mut *const c_char) -> c_int,
    observe_property: unsafe extern "C" fn(Handle, u64, *const c_char, c_int) -> c_int,
    wait_event: unsafe extern "C" fn(Handle, f64) -> *mut Event,
    wakeup: unsafe extern "C" fn(Handle),
    error_string: unsafe extern "C" fn(c_int) -> *const c_char,
    pub render_context_create: unsafe extern "C" fn(*mut RenderCtx, Handle, *mut RenderParam) -> c_int,
    pub render_context_set_update_callback: unsafe extern "C" fn(RenderCtx, Option<UpdateFn>, *mut c_void),
    pub render_context_update: unsafe extern "C" fn(RenderCtx) -> u64,
    pub render_context_render: unsafe extern "C" fn(RenderCtx, *mut RenderParam) -> c_int,
    pub render_context_report_swap: unsafe extern "C" fn(RenderCtx),
    pub render_context_free: unsafe extern "C" fn(RenderCtx),
}

impl Api {
    fn load() -> Result<Api, String> {
        let candidates = library_candidates();
        let mut last_err = String::from("libmpv-2.dll sa nenašiel");
        for path in &candidates {
            if !path.exists() {
                continue;
            }
            match unsafe { open_library(path) } {
                Ok(lib) => return unsafe { Api::resolve(lib) },
                Err(e) => last_err = format!("{}: {e}", path.display()),
            }
        }
        Err(format!(
            "{last_err}. Polož libmpv-2.dll vedľa AbsoluteCinema.exe alebo nastav ACINEMA_LIBMPV."
        ))
    }

    unsafe fn resolve(lib: libloading::Library) -> Result<Api, String> {
        macro_rules! sym {
            ($name:literal) => {
                *unsafe { lib.get(concat!($name, "\0").as_bytes()) }
                    .map_err(|e| format!("libmpv: chýba {}: {e}", $name))?
            };
        }
        Ok(Api {
            client_api_version: sym!("mpv_client_api_version"),
            create: sym!("mpv_create"),
            initialize: sym!("mpv_initialize"),
            terminate_destroy: sym!("mpv_terminate_destroy"),
            set_option_string: sym!("mpv_set_option_string"),
            set_property_string: sym!("mpv_set_property_string"),
            command: sym!("mpv_command"),
            observe_property: sym!("mpv_observe_property"),
            wait_event: sym!("mpv_wait_event"),
            wakeup: sym!("mpv_wakeup"),
            error_string: sym!("mpv_error_string"),
            render_context_create: sym!("mpv_render_context_create"),
            render_context_set_update_callback: sym!("mpv_render_context_set_update_callback"),
            render_context_update: sym!("mpv_render_context_update"),
            render_context_render: sym!("mpv_render_context_render"),
            render_context_report_swap: sym!("mpv_render_context_report_swap"),
            render_context_free: sym!("mpv_render_context_free"),
            _lib: lib,
        })
    }

    pub fn error(&self, code: c_int) -> String {
        unsafe { CStr::from_ptr((self.error_string)(code)) }
            .to_string_lossy()
            .into_owned()
    }
}

fn library_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(p) = std::env::var("ACINEMA_LIBMPV") {
        out.push(PathBuf::from(p));
    }
    if let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())) {
        for name in ["libmpv-2.dll", "mpv-2.dll", "libmpv.so.2", "libmpv.2.dylib"] {
            out.push(dir.join(name));
        }
    }
    out
}

#[cfg(windows)]
unsafe fn open_library(path: &std::path::Path) -> Result<libloading::Library, libloading::Error> {
    use libloading::os::windows::{LOAD_WITH_ALTERED_SEARCH_PATH, Library};
    // Altered search path lets the DLL find its own dependencies in its folder.
    unsafe { Library::load_with_flags(path, LOAD_WITH_ALTERED_SEARCH_PATH) }.map(Into::into)
}

#[cfg(not(windows))]
unsafe fn open_library(path: &std::path::Path) -> Result<libloading::Library, libloading::Error> {
    unsafe { libloading::Library::new(path) }
}

pub fn api() -> Result<&'static Api, String> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(Api::load).as_ref().map_err(Clone::clone)
}

/// Everything the UI needs to know about playback, pushed from the event thread.
#[derive(Debug, Clone)]
pub enum PlayerEvent {
    TimePos(f64),
    Duration(f64),
    Paused(bool),
    Buffering(bool),
    Volume(f64),
    Muted(bool),
    Speed(f64),
    /// Selected subtitle track id, or "no".
    SubId(String),
    /// Number of subtitle tracks in the file (embedded and added).
    SubCount(usize),
    HwDec(String),
    Dropped(i64),
    Loading,
    Loaded,
    Error(String),
}

pub struct Player {
    pub api: &'static Api,
    pub handle: Handle,
    quit: Arc<AtomicBool>,
    events: std::sync::Mutex<Option<JoinHandle<()>>>,
}

// mpv's client API is thread-safe; the handle is only an opaque pointer.
unsafe impl Send for Player {}
unsafe impl Sync for Player {}

struct SendHandle(Handle);
unsafe impl Send for SendHandle {}

impl Player {
    pub fn new(on_event: impl Fn(PlayerEvent) + Send + 'static) -> Result<Player, String> {
        let api = api()?;
        let handle = unsafe { (api.create)() };
        if handle.is_null() {
            return Err("mpv_create zlyhalo".into());
        }
        let player = Player {
            api,
            handle,
            quit: Arc::new(AtomicBool::new(false)),
            events: std::sync::Mutex::new(None),
        };
        let shader_cache = crate::images::cache_root().join("shaders").to_string_lossy().into_owned();
        let options = [
            ("vo", "libmpv"),
            ("hwdec", "auto-safe"),
            ("config", "no"),
            ("load-scripts", "no"),
            ("osc", "no"),
            ("input-default-bindings", "no"),
            ("input-vo-keyboard", "no"),
            ("ytdl", "no"),
            ("idle", "yes"),
            ("keep-open", "yes"),
            ("cache", "yes"),
            ("demuxer-max-bytes", "96MiB"),
            ("demuxer-max-back-bytes", "32MiB"),
            ("gpu-shader-cache-dir", &shader_cache),
            ("network-timeout", "20"),
            ("sub-auto", "fuzzy"),
            ("slang", "sk,slo,cs,cze,en,eng"),
            ("alang", "sk,slo,cs,cze,en,eng"),
            ("terminal", "yes"),
            ("msg-level", "all=warn"),
        ];
        for (k, v) in options {
            player.set_option(k, v)?;
        }
        let v = unsafe { (api.client_api_version)() };
        eprintln!("[acinema] libmpv client API {}.{}", v >> 16, v & 0xffff);
        let rc = unsafe { (api.initialize)(handle) };
        if rc < 0 {
            return Err(format!("mpv_initialize: {}", api.error(rc)));
        }
        let observed: [(&str, c_int); 11] = [
            ("time-pos", FORMAT_DOUBLE),
            ("duration", FORMAT_DOUBLE),
            ("pause", FORMAT_FLAG),
            ("paused-for-cache", FORMAT_FLAG),
            ("volume", FORMAT_DOUBLE),
            ("hwdec-current", FORMAT_STRING),
            ("frame-drop-count", FORMAT_INT64),
            ("mute", FORMAT_FLAG),
            ("speed", FORMAT_DOUBLE),
            ("sid", FORMAT_STRING),
            // Node properties come as JSON when observed as strings.
            ("track-list", FORMAT_STRING),
        ];
        for (i, (name, fmt)) in observed.iter().enumerate() {
            let c = CString::new(*name).unwrap();
            unsafe { (api.observe_property)(handle, i as u64, c.as_ptr(), *fmt) };
        }

        let quit = player.quit.clone();
        let h = SendHandle(handle);
        let thread = std::thread::Builder::new()
            .name("mpv-events".into())
            .spawn(move || {
                let h = h;
                event_loop(api, h.0, &quit, on_event)
            })
            .map_err(|e| e.to_string())?;
        *player.events.lock().unwrap() = Some(thread);
        Ok(player)
    }

    fn set_option(&self, k: &str, v: &str) -> Result<(), String> {
        let (ck, cv) = (CString::new(k).unwrap(), CString::new(v).unwrap());
        let rc = unsafe { (self.api.set_option_string)(self.handle, ck.as_ptr(), cv.as_ptr()) };
        if rc < 0 {
            return Err(format!("mpv option {k}={v}: {}", self.api.error(rc)));
        }
        Ok(())
    }

    pub fn set_property(&self, k: &str, v: &str) {
        let (ck, cv) = (CString::new(k).unwrap(), CString::new(v).unwrap());
        unsafe { (self.api.set_property_string)(self.handle, ck.as_ptr(), cv.as_ptr()) };
    }

    pub fn command(&self, args: &[&str]) -> Result<(), String> {
        let owned: Vec<CString> = args
            .iter()
            .map(|a| CString::new(*a).map_err(|e| e.to_string()))
            .collect::<Result<_, _>>()?;
        let mut ptrs: Vec<*const c_char> = owned.iter().map(|c| c.as_ptr()).collect();
        ptrs.push(std::ptr::null());
        let rc = unsafe { (self.api.command)(self.handle, ptrs.as_mut_ptr()) };
        if rc < 0 {
            return Err(format!("mpv {}: {}", args[0], self.api.error(rc)));
        }
        Ok(())
    }

    /// Only safe once the render context (if any) has been freed.
    pub fn destroy(&self) {
        self.quit.store(true, Ordering::SeqCst);
        unsafe { (self.api.wakeup)(self.handle) };
        if let Some(t) = self.events.lock().unwrap().take() {
            let _ = t.join();
        }
        unsafe { (self.api.terminate_destroy)(self.handle) };
    }
}

fn event_loop(api: &'static Api, handle: Handle, quit: &AtomicBool, emit: impl Fn(PlayerEvent)) {
    while !quit.load(Ordering::SeqCst) {
        let ev = unsafe { &*(api.wait_event)(handle, -1.0) };
        match ev.event_id {
            EVENT_SHUTDOWN => break,
            EVENT_START_FILE => emit(PlayerEvent::Loading),
            EVENT_FILE_LOADED => emit(PlayerEvent::Loaded),
            EVENT_END_FILE => {
                let end = unsafe { &*(ev.data as *const EventEndFile) };
                if crate::smoke() {
                    eprintln!("[mpv] end-file reason {} error {}", end.reason, end.error);
                }
                if end.reason == END_FILE_REASON_ERROR {
                    emit(PlayerEvent::Error(api.error(end.error)));
                }
            }
            EVENT_PROPERTY_CHANGE => {
                let p = unsafe { &*(ev.data as *const EventProperty) };
                if let Some(e) = unsafe { property_event(p) } {
                    emit(e);
                }
            }
            _ => {}
        }
    }
}

/// Counts subtitle tracks in mpv's `track-list` (JSON array of tracks).
pub fn count_subs(json: &str) -> usize {
    serde_json::from_str::<Vec<serde_json::Value>>(json)
        .map(|tracks| tracks.iter().filter(|t| t["type"] == "sub").count())
        .unwrap_or(0)
}

unsafe fn property_event(p: &EventProperty) -> Option<PlayerEvent> {
    let name = unsafe { CStr::from_ptr(p.name) }.to_str().ok()?;
    if p.data.is_null() {
        // Property became unavailable (e.g. no file loaded).
        return match name {
            "time-pos" => Some(PlayerEvent::TimePos(0.0)),
            "duration" => Some(PlayerEvent::Duration(0.0)),
            "hwdec-current" => Some(PlayerEvent::HwDec(String::new())),
            "sid" => Some(PlayerEvent::SubId("no".into())),
            "track-list" => Some(PlayerEvent::SubCount(0)),
            _ => None,
        };
    }
    unsafe {
        let double = || *(p.data as *const f64);
        let flag = || *(p.data as *const c_int) != 0;
        match (name, p.format) {
            ("time-pos", FORMAT_DOUBLE) => Some(PlayerEvent::TimePos(double())),
            ("duration", FORMAT_DOUBLE) => Some(PlayerEvent::Duration(double())),
            ("volume", FORMAT_DOUBLE) => Some(PlayerEvent::Volume(double())),
            ("pause", FORMAT_FLAG) => Some(PlayerEvent::Paused(flag())),
            ("paused-for-cache", FORMAT_FLAG) => Some(PlayerEvent::Buffering(flag())),
            ("frame-drop-count", FORMAT_INT64) => Some(PlayerEvent::Dropped(*(p.data as *const i64))),
            ("mute", FORMAT_FLAG) => Some(PlayerEvent::Muted(flag())),
            ("speed", FORMAT_DOUBLE) => Some(PlayerEvent::Speed(double())),
            ("sid", FORMAT_STRING) => {
                let s = *(p.data as *const *const c_char);
                Some(PlayerEvent::SubId(CStr::from_ptr(s).to_string_lossy().into_owned()))
            }
            ("track-list", FORMAT_STRING) => {
                let s = *(p.data as *const *const c_char);
                Some(PlayerEvent::SubCount(count_subs(&CStr::from_ptr(s).to_string_lossy())))
            }
            ("hwdec-current", FORMAT_STRING) => {
                let s = *(p.data as *const *const c_char);
                Some(PlayerEvent::HwDec(CStr::from_ptr(s).to_string_lossy().into_owned()))
            }
            _ => None,
        }
    }
}
