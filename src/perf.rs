// SPDX-License-Identifier: GPL-3.0-only
//! Rendering hook: draws video under the UI and measures every frame
//! (press F3 in the app to see the numbers).

use crate::{AppWindow, PLAYER, VIDEO_ALIVE, video::VideoRenderer};
use slint::{ComponentHandle, GraphicsAPI, RenderingState};
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

thread_local! {
    static PLAYBACK: RefCell<(String, i64)> = RefCell::new((String::new(), 0));
}

thread_local! {
    static DOVI: RefCell<String> = const { RefCell::new(String::new()) };
}

/// Dolby Vision profile of the video and whether the color filter is on.
pub fn set_dovi(profile: Option<i64>, filter: bool) {
    let text = match profile {
        Some(p) if filter => format!("   Dolby Vision P{p} → libplacebo"),
        Some(p) => format!("   Dolby Vision P{p} (bez filtra)"),
        None => String::new(),
    };
    DOVI.with(|d| *d.borrow_mut() = text);
}

pub fn set_hwdec(name: String) {
    PLAYBACK.with(|p| p.borrow_mut().0 = name);
}

thread_local! {
    static CACHE_BYTES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Bytes currently held in mpv's demuxer cache.
pub fn set_cache(bytes: u64) {
    CACHE_BYTES.with(|c| c.set(bytes));
}

pub fn set_dropped(n: i64) {
    PLAYBACK.with(|p| p.borrow_mut().1 = n);
}

struct Stats {
    started: Instant,
    startup_ms: Option<f64>,
    frame_begin: Instant,
    last_end: Option<Instant>,
    window_start: Instant,
    frames: u32,
    worst_interval: f64,
    cpu_sum: f64,
    cpu_max: f64,
    last_text: String,
}

impl Stats {
    fn new(started: Instant) -> Stats {
        let now = Instant::now();
        Stats {
            started,
            startup_ms: None,
            frame_begin: now,
            last_end: None,
            window_start: now,
            frames: 0,
            worst_interval: 0.0,
            cpu_sum: 0.0,
            cpu_max: 0.0,
            last_text: String::new(),
        }
    }

    /// Returns new HUD text at most twice a second.
    fn frame_done(&mut self) -> Option<String> {
        let now = Instant::now();
        let cpu = (now - self.frame_begin).as_secs_f64() * 1000.0;
        if self.startup_ms.is_none() {
            let ms = (now - self.started).as_secs_f64() * 1000.0;
            eprintln!("[acinema] first frame {ms:.0} ms after start");
            self.startup_ms = Some(ms);
        }
        if let Some(prev) = self.last_end {
            let gap = (now - prev).as_secs_f64() * 1000.0;
            // Gaps over 250 ms are idle time (nothing to redraw), not stutter.
            if gap < 250.0 {
                self.worst_interval = self.worst_interval.max(gap);
                if crate::smoke() && gap > 40.0 {
                    let t = (now - self.started).as_secs_f64();
                    eprintln!("[hitch] t={t:.2}s gap {gap:.0} ms (render {cpu:.1} ms)");
                }
            }
        }
        self.last_end = Some(now);
        self.frames += 1;
        self.cpu_sum += cpu;
        self.cpu_max = self.cpu_max.max(cpu);

        let window = (now - self.window_start).as_secs_f64();
        if window < 0.5 {
            return None;
        }
        let (hwdec, dropped) = PLAYBACK.with(|p| p.borrow().clone());
        let mut text = format!(
            "FPS {:>5.1}   najdlhšia snímka {:>5.1} ms\nUI+video render {:>4.2} ms (max {:.2})\nRAM {} MB (súkromná {} MB)   štart {:.0} ms\nobrázky {:.1} MB   náhľady {}",
            self.frames as f64 / window,
            self.worst_interval,
            self.cpu_sum / self.frames as f64,
            self.cpu_max,
            memory().0,
            memory().1,
            self.startup_ms.unwrap_or(0.0),
            crate::image_bytes() as f64 / 1048576.0,
            crate::preview::status(),
        );
        if !hwdec.is_empty() || dropped > 0 {
            let hw = if hwdec.is_empty() { "sw" } else { hwdec.as_str() };
            text.push_str(&format!("\nhwdec {hw}   zahodené snímky {dropped}"));
            DOVI.with(|d| text.push_str(&d.borrow()));
            let cache = CACHE_BYTES.with(|c| c.get());
            text.push_str(&format!("   cache {} MB", cache / (1024 * 1024)));
        }
        self.window_start = now;
        self.frames = 0;
        self.worst_interval = 0.0;
        self.cpu_sum = 0.0;
        self.cpu_max = 0.0;
        if text == self.last_text {
            return None;
        }
        if crate::smoke() || std::env::var_os("ACINEMA_MEMLOG").is_some() {
            eprintln!("[perf] {}", text.replace('\n', " | "));
        }
        self.last_text = text.clone();
        Some(text)
    }
}

/// Steady frame rate: every frame requests the next one, paced by vsync
/// (swap interval 1), so a VRR display runs at a constant refresh rate.
static STEADY: AtomicBool = AtomicBool::new(false);
static STEADY_DIRTY: AtomicBool = AtomicBool::new(true);

pub fn set_steady(on: bool) {
    if STEADY.swap(on, Ordering::SeqCst) != on {
        STEADY_DIRTY.store(true, Ordering::SeqCst);
        crate::with_ui(|ui| ui.window().request_redraw());
    }
}

pub fn install(ui: &AppWindow, started: Instant) -> Result<(), slint::SetRenderingNotifierError> {
    let weak = ui.as_weak();
    let mut stats = Stats::new(started);
    let mut video: Option<VideoRenderer> = None;
    let mut video_failed = false;
    let mut pacing_checked = false;
    let mut dwm_pacing = false;
    #[cfg(windows)]
    let mut readback_gl: Option<glow::Context> = None;

    ui.window().set_rendering_notifier(move |state, api| match state {
        RenderingState::RenderingSetup => {
            pacing_checked = false;
            STEADY_DIRTY.store(true, Ordering::SeqCst);
        }
        RenderingState::BeforeRendering => {
            if !pacing_checked {
                pacing_checked = true;
                if let GraphicsAPI::NativeOpenGL { get_proc_address } = api {
                    dwm_pacing = pacing::use_compositor_pacing(*get_proc_address);
                }
            }
            if STEADY_DIRTY.swap(false, Ordering::SeqCst) && !dwm_pacing {
                if let GraphicsAPI::NativeOpenGL { get_proc_address } = api {
                    // Steady: wait for vsync on every swap. Otherwise leave it
                    // to the driver (what measured best for video).
                    pacing::set_swap_interval(*get_proc_address, if STEADY.load(Ordering::SeqCst) { 1 } else { -2 });
                }
            }
            if dwm_pacing {
                pacing::wait_for_compositor();
            }
            stats.frame_begin = Instant::now();
            let Some(ui) = weak.upgrade() else { return };
            // Create mpv's render context as soon as mpv is up (shader setup costs
            // ~100 ms), so pressing Play never stalls the UI.
            if video.is_none() && !video_failed {
                if let (Some(Ok(player)), GraphicsAPI::NativeOpenGL { get_proc_address }) = (PLAYER.get(), api) {
                    match VideoRenderer::new(player, *get_proc_address) {
                        Ok(v) => {
                            VIDEO_ALIVE.store(true, Ordering::SeqCst);
                            video = Some(v);
                        }
                        Err(e) => {
                            video_failed = true;
                            ui.set_error(e.into());
                        }
                    }
                }
            }
            if ui.get_page() != 2 {
                return;
            }
            // With real HDR output mpv draws into its own window underneath.
            if crate::hdrwin::active() {
                return;
            }
            if let Some(v) = video.as_mut() {
                let size = ui.window().size();
                v.render(size.width, size.height);
            }
        }
        RenderingState::AfterRendering => {
            if let Some(v) = &video {
                v.report_swap();
            }
            // HDR output: the UI goes to a layered window above mpv's window.
            #[cfg(windows)]
            if crate::hdrwin::active() {
                if let GraphicsAPI::NativeOpenGL { get_proc_address } = api {
                    let gl = readback_gl.get_or_insert_with(|| unsafe {
                        glow::Context::from_loader_function_cstr(|s| get_proc_address(s))
                    });
                    if let Some(ui) = weak.upgrade() {
                        let size = ui.window().size();
                        crate::hdrwin::present_ui(gl, size.width, size.height);
                    }
                }
            }
            // No video in this window while mpv has its own HDR window: redraw
            // only when the UI changes (each frame is read back).
            if STEADY.load(Ordering::Relaxed) && !crate::hdrwin::active() {
                if let Some(ui) = weak.upgrade() {
                    ui.window().request_redraw();
                }
            }
            if let Some(text) = stats.frame_done() {
                if let Some(ui) = weak.upgrade() {
                    if ui.get_perf_visible() {
                        ui.set_perf_text(text.into());
                    }
                }
            }
        }
        RenderingState::RenderingTeardown => {
            video = None;
            #[cfg(windows)]
            {
                readback_gl = None;
            }
            VIDEO_ALIVE.store(false, Ordering::SeqCst);
        }
        _ => {}
    })
}

/// Frame pacing. Default: leave the swap interval as the driver set it; that
/// measured best (video locked to the display rate, no hitches). Forcing an
/// interval of 1 made video uneven. ACINEMA_VSYNC=dwm turns the swap interval
/// off and waits for the desktop compositor (DwmFlush) instead; it measured
/// worse (100-190 ms hitches) and is kept only for comparison on other drivers.
#[cfg(windows)]
mod pacing {
    use std::ffi::{CStr, c_void};

    pub fn use_compositor_pacing(get_proc_address: &dyn Fn(&CStr) -> *const c_void) -> bool {
        if !std::env::var("ACINEMA_VSYNC").is_ok_and(|v| v == "dwm") {
            return false;
        }
        let f = get_proc_address(c"wglSwapIntervalEXT");
        if f.is_null() {
            return false;
        }
        let swap_interval: extern "system" fn(i32) -> i32 = unsafe { std::mem::transmute(f) };
        swap_interval(0) != 0
    }

    /// interval -2 = back to the driver's own setting.
    pub fn set_swap_interval(get_proc_address: &dyn Fn(&CStr) -> *const c_void, interval: i32) {
        static DRIVER: std::sync::OnceLock<i32> = std::sync::OnceLock::new();
        let get = get_proc_address(c"wglGetSwapIntervalEXT");
        let set = get_proc_address(c"wglSwapIntervalEXT");
        if set.is_null() {
            return;
        }
        let set: extern "system" fn(i32) -> i32 = unsafe { std::mem::transmute(set) };
        let driver = *DRIVER.get_or_init(|| {
            if get.is_null() {
                1
            } else {
                let get: extern "system" fn() -> i32 = unsafe { std::mem::transmute(get) };
                get()
            }
        });
        set(if interval == -2 { driver } else { interval });
    }

    pub fn wait_for_compositor() {
        unsafe { windows_sys::Win32::Graphics::Dwm::DwmFlush() };
    }
}

#[cfg(not(windows))]
mod pacing {
    use std::ffi::{CStr, c_void};
    pub fn use_compositor_pacing(_: &dyn Fn(&CStr) -> *const c_void) -> bool {
        false
    }
    pub fn set_swap_interval(_: &dyn Fn(&CStr) -> *const c_void, _: i32) {}
    pub fn wait_for_compositor() {}
}

/// Working set and private (committed) memory in MB.
#[cfg(windows)]
pub fn memory() -> (u64, u64) {
    use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    unsafe {
        let mut pmc: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
        pmc.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        if GetProcessMemoryInfo(GetCurrentProcess(), (&mut pmc as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(), pmc.cb) != 0 {
            return (pmc.WorkingSetSize as u64 / (1024 * 1024), pmc.PrivateUsage as u64 / (1024 * 1024));
        }
    }
    (0, 0)
}

#[cfg(not(windows))]
pub fn memory() -> (u64, u64) {
    (0, 0)
}
