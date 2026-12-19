// SPDX-License-Identifier: GPL-3.0-only
//! Real HDR output. The app window is an 8-bit SDR OpenGL surface, so HDR
//! video drawn into it is always tone mapped to SDR. While an HDR video plays
//! and Windows HDR is on, mpv instead draws into its own native window with
//! Direct3D 11 and an HDR10 swap chain (vo=gpu-next, target-colorspace-hint).
//! That window sits right under the app window and follows it; the app window
//! is transparent where the video is, so the controls still draw on top.

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

type Hwnd = isize;

#[repr(C)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
struct Point {
    x: i32,
    y: i32,
}

type WndProc = unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize;
type SubclassProc = unsafe extern "system" fn(Hwnd, u32, usize, isize, usize, usize) -> isize;

#[repr(C)]
struct WndClassExW {
    size: u32,
    style: u32,
    wnd_proc: Option<WndProc>,
    cls_extra: i32,
    wnd_extra: i32,
    instance: isize,
    icon: isize,
    cursor: isize,
    background: isize,
    menu_name: *const u16,
    class_name: *const u16,
    icon_sm: isize,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn RegisterClassExW(c: *const WndClassExW) -> u16;
    fn CreateWindowExW(
        ex: u32,
        class: *const u16,
        name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: Hwnd,
        menu: isize,
        instance: isize,
        param: *const core::ffi::c_void,
    ) -> Hwnd;
    fn DestroyWindow(h: Hwnd) -> i32;
    fn DefWindowProcW(h: Hwnd, msg: u32, w: usize, l: isize) -> isize;
    fn SetWindowPos(h: Hwnd, after: Hwnd, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> i32;
    fn GetClientRect(h: Hwnd, r: *mut Rect) -> i32;
    fn ClientToScreen(h: Hwnd, p: *mut Point) -> i32;
    fn ShowWindow(h: Hwnd, cmd: i32) -> i32;
    fn IsIconic(h: Hwnd) -> i32;
    fn GetWindowLongPtrW(h: Hwnd, i: i32) -> isize;
    fn SetWindowLongPtrW(h: Hwnd, i: i32, v: isize) -> isize;
    fn SetLayeredWindowAttributes(h: Hwnd, key: u32, alpha: u8, flags: u32) -> i32;
}
#[link(name = "gdi32")]
unsafe extern "system" {
    fn GetStockObject(i: i32) -> isize;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleW(name: *const u16) -> isize;
}
#[link(name = "comctl32")]
unsafe extern "system" {
    fn SetWindowSubclass(h: Hwnd, proc_: SubclassProc, id: usize, data: usize) -> i32;
    fn RemoveWindowSubclass(h: Hwnd, proc_: SubclassProc, id: usize) -> i32;
    fn DefSubclassProc(h: Hwnd, msg: u32, w: usize, l: isize) -> isize;
}

const WS_POPUP: u32 = 0x8000_0000;
const WS_DISABLED: u32 = 0x0800_0000;
const WS_CLIPCHILDREN: u32 = 0x0200_0000;
const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
const SWP_NOACTIVATE: u32 = 0x0010;
const SWP_SHOWWINDOW: u32 = 0x0040;
const SWP_NOOWNERZORDER: u32 = 0x0200;
const SW_HIDE: i32 = 0;
const WM_MOVE: u32 = 0x0003;
const WM_SIZE: u32 = 0x0005;
const WM_WINDOWPOSCHANGED: u32 = 0x0047;
const WM_NCHITTEST: u32 = 0x0084;
const HTTRANSPARENT: isize = -1;
const BLACK_BRUSH: i32 = 4;
const SUBCLASS_ID: usize = 0xAC1E;
const GWL_EXSTYLE: i32 = -20;
const WS_EX_LAYERED: isize = 0x0008_0000;
const LWA_COLORKEY: u32 = 0x1;
/// The app window paints exactly this color where the video should show
/// (`Media.hdr-key` in the UI, rgb(1, 2, 3)); DWM leaves those pixels out.
/// A color key instead of the alpha channel: per-pixel alpha of an OpenGL
/// window (DWM blur-behind) is not composed when Windows HDR is on, the
/// window then covers the video in black.
const KEY: u32 = 0x0003_0201;

static VIDEO: AtomicIsize = AtomicIsize::new(0);
static APP: AtomicIsize = AtomicIsize::new(0);
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Whether mpv draws into the native HDR window right now.
pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe extern "system" fn video_proc(h: Hwnd, msg: u32, w: usize, l: isize) -> isize {
    if msg == WM_NCHITTEST {
        return HTTRANSPARENT;
    }
    unsafe { DefWindowProcW(h, msg, w, l) }
}

/// Follows every move, resize, z-order change and minimize of the app window.
unsafe extern "system" fn app_proc(h: Hwnd, msg: u32, w: usize, l: isize, _: usize, _: usize) -> isize {
    let r = unsafe { DefSubclassProc(h, msg, w, l) };
    if matches!(msg, WM_MOVE | WM_SIZE | WM_WINDOWPOSCHANGED) {
        sync();
    }
    r
}

/// Puts the video window exactly under the app window's client area.
fn sync() {
    let (video, app) = (VIDEO.load(Ordering::Relaxed), APP.load(Ordering::Relaxed));
    if video == 0 || app == 0 {
        return;
    }
    unsafe {
        if IsIconic(app) != 0 {
            ShowWindow(video, SW_HIDE);
            return;
        }
        let mut r = Rect { left: 0, top: 0, right: 0, bottom: 0 };
        let mut p = Point { x: 0, y: 0 };
        GetClientRect(app, &mut r);
        ClientToScreen(app, &mut p);
        // Inserting "after" the app window places it directly below it.
        SetWindowPos(video, app, p.x, p.y, r.right - r.left, r.bottom - r.top, SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOOWNERZORDER);
    }
}

fn app_hwnd() -> Option<Hwnd> {
    use slint::ComponentHandle;
    use slint::winit_030::WinitWindowAccessor;
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    crate::with_ui_get(|ui| {
        ui.window().with_winit_window(|w| match w.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
            _ => None,
        })
    })
    .flatten()
    .flatten()
}

fn create_video_window() -> Option<Hwnd> {
    unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        let class = wide("AbsoluteCinemaHdrVideo");
        static REGISTERED: std::sync::Once = std::sync::Once::new();
        REGISTERED.call_once(|| {
            let wc = WndClassExW {
                size: std::mem::size_of::<WndClassExW>() as u32,
                style: 0,
                wnd_proc: Some(video_proc),
                cls_extra: 0,
                wnd_extra: 0,
                instance,
                icon: 0,
                cursor: 0,
                background: GetStockObject(BLACK_BRUSH),
                menu_name: std::ptr::null(),
                class_name: class.as_ptr(),
                icon_sm: 0,
            };
            RegisterClassExW(&wc);
        });
        let title = wide("AbsoluteCinema video");
        let h = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class.as_ptr(),
            title.as_ptr(),
            WS_POPUP | WS_DISABLED | WS_CLIPCHILDREN,
            0,
            0,
            16,
            16,
            0,
            0,
            instance,
            std::ptr::null(),
        );
        (h != 0).then_some(h)
    }
}

/// mpv draws into a native window with HDR output.
pub fn enter() {
    if active() {
        return;
    }
    let Some(player) = crate::ready_player() else { return };
    let Some(app) = app_hwnd() else { return };
    let video = match VIDEO.load(Ordering::Relaxed) {
        0 => match create_video_window() {
            Some(h) => h,
            None => return,
        },
        h => h,
    };
    VIDEO.store(video, Ordering::Relaxed);
    APP.store(app, Ordering::Relaxed);
    unsafe {
        SetWindowSubclass(app, app_proc, SUBCLASS_ID, 0);
        let ex = GetWindowLongPtrW(app, GWL_EXSTYLE);
        SetWindowLongPtrW(app, GWL_EXSTYLE, ex | WS_EX_LAYERED);
        SetLayeredWindowAttributes(app, KEY, 255, LWA_COLORKEY);
    }
    sync();
    ACTIVE.store(true, Ordering::Relaxed);
    crate::with_ui(|ui| ui.set_hdr_out(true));
    player.set_property("wid", &video.to_string());
    player.set_property("gpu-api", "d3d11");
    player.set_property("target-colorspace-hint", "yes");
    // The sRGB encoding for SDR output (see hdr.rs) would force SDR here.
    player.set_property("target-trc", "auto");
    player.set_property("vo", "gpu-next");
    // Diagnostics: mpv's own log of the D3D11 output (swap chain, color
    // space, errors) next to playback.log while the HDR window is in use.
    {
        let log = crate::store::data_dir().join("mpv-hdr.log");
        player.set_property("msg-level", "all=v");
        player.set_property("log-file", &log.to_string_lossy());
    }
    reopen_video(player);
    crate::playlog::note("HDR output: native D3D11 window");
}

/// A changed `vo` only takes effect when the video output is created again:
/// switching the video track off and back on does that (audio keeps playing).
fn reopen_video(player: &crate::mpv::Player) {
    let vid = player.get("vid").unwrap_or_default();
    if vid.is_empty() || vid == "no" {
        return;
    }
    player.set_property("vid", "no");
    player.set_property("vid", &vid);
}

/// Back to drawing inside the app window.
pub fn leave() {
    if !active() {
        return;
    }
    ACTIVE.store(false, Ordering::Relaxed);
    if let Some(player) = crate::ready_player() {
        player.set_property("vo", "libmpv");
        player.set_property("wid", "-1");
        reopen_video(player);
    }
    crate::hdr::apply();
    crate::with_ui(|ui| ui.set_hdr_out(false));
    let (video, app) = (VIDEO.swap(0, Ordering::Relaxed), APP.swap(0, Ordering::Relaxed));
    unsafe {
        if app != 0 {
            RemoveWindowSubclass(app, app_proc, SUBCLASS_ID);
            let ex = GetWindowLongPtrW(app, GWL_EXSTYLE);
            SetWindowLongPtrW(app, GWL_EXSTYLE, ex & !WS_EX_LAYERED);
        }
        if video != 0 {
            ShowWindow(video, SW_HIDE);
        }
    }
    // mpv takes down its own child window on its thread first.
    if video != 0 {
        slint::Timer::single_shot(std::time::Duration::from_millis(800), move || unsafe {
            DestroyWindow(video);
        });
    }
    crate::playlog::note("HDR output: off (inside the app window)");
}
