// SPDX-License-Identifier: GPL-3.0-only
//! Real HDR output. The app window is an 8-bit SDR OpenGL surface, so HDR
//! video drawn into it is always tone mapped to SDR. While an HDR video plays
//! and Windows HDR is on, mpv instead draws into its own native window with
//! Direct3D 11 and an HDR10 swap chain (vo=gpu-next, target-colorspace-hint).
//! That window is owned by the app window, sits on top of its client area and
//! follows it. With Windows HDR on, DWM composes neither the per-pixel alpha
//! nor a color key of the OpenGL app window, so a video window underneath
//! stays hidden; instead the video window gets holes (a window region) where
//! the UI shows: controls, menus, panels (`hdr-holes` in the UI). Mouse input
//! passes through it to the app window (HTTRANSPARENT, mpv's child disabled).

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
    fn SetWindowLongPtrW(h: Hwnd, i: i32, v: isize) -> isize;
    fn SetWindowRgn(h: Hwnd, rgn: isize, redraw: i32) -> i32;
    fn EnumChildWindows(h: Hwnd, f: unsafe extern "system" fn(Hwnd, isize) -> i32, l: isize)
    -> i32;
    fn EnableWindow(h: Hwnd, enable: i32) -> i32;
    fn IsWindowEnabled(h: Hwnd) -> i32;
}
#[link(name = "gdi32")]
unsafe extern "system" {
    fn GetStockObject(i: i32) -> isize;
    fn CreateRectRgn(l: i32, t: i32, r: i32, b: i32) -> isize;
    fn CombineRgn(dst: isize, a: isize, b: isize, mode: i32) -> i32;
    fn DeleteObject(o: isize) -> i32;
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
const WS_CLIPCHILDREN: u32 = 0x0200_0000;
const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
const SWP_NOACTIVATE: u32 = 0x0010;
const SWP_SHOWWINDOW: u32 = 0x0040;
const SW_HIDE: i32 = 0;
const WM_MOVE: u32 = 0x0003;
const WM_SIZE: u32 = 0x0005;
const WM_WINDOWPOSCHANGED: u32 = 0x0047;
const WM_NCHITTEST: u32 = 0x0084;
const HTTRANSPARENT: isize = -1;
const BLACK_BRUSH: i32 = 4;
const SUBCLASS_ID: usize = 0xAC1E;
const GWLP_HWNDPARENT: i32 = -8;
const SWP_NOZORDER: u32 = 0x0004;
const RGN_DIFF: i32 = 4;

thread_local! {
    static HOLES_TIMER: slint::Timer = slint::Timer::default();
    static LAST_HOLES: std::cell::RefCell<Vec<(i32, i32, i32, i32)>> = const { std::cell::RefCell::new(Vec::new()) };
}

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
unsafe extern "system" fn app_proc(
    h: Hwnd,
    msg: u32,
    w: usize,
    l: isize,
    _: usize,
    _: usize,
) -> isize {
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
        let mut r = Rect {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        let mut p = Point { x: 0, y: 0 };
        GetClientRect(app, &mut r);
        ClientToScreen(app, &mut p);
        // Owned by the app window, so it always stays right above it.
        SetWindowPos(
            video,
            0,
            p.x,
            p.y,
            r.right - r.left,
            r.bottom - r.top,
            SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOZORDER,
        );
    }
}

unsafe extern "system" fn disable_child(h: Hwnd, _: isize) -> i32 {
    unsafe {
        if IsWindowEnabled(h) != 0 {
            EnableWindow(h, 0);
        }
    }
    1
}

/// Cuts the UI's holes out of the video window, and keeps mpv's own child
/// window disabled: clicks on a disabled child go to its parent, whose
/// HTTRANSPARENT passes them on to the app window.
fn update_holes() {
    let video = VIDEO.load(Ordering::Relaxed);
    if video == 0 || !active() {
        return;
    }
    unsafe { EnumChildWindows(video, disable_child, 0) };
    let Some((holes, scale)) = crate::with_ui_get(|ui| {
        use slint::ComponentHandle;
        use slint::Model;
        (
            ui.get_hdr_holes().iter().collect::<Vec<_>>(),
            ui.window().scale_factor(),
        )
    }) else {
        return;
    };
    let px = |v: f32| (v * scale).round() as i32;
    let mut r = Rect {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    unsafe { GetClientRect(video, &mut r) };
    // The window size leads the list, so a resize also rebuilds the region.
    let rects: Vec<(i32, i32, i32, i32)> = std::iter::once((0, 0, r.right.max(1), r.bottom.max(1)))
        .chain(
            holes
                .iter()
                .filter(|h| h.w > 0.5 && h.h > 0.5)
                .map(|h| (px(h.x), px(h.y), px(h.x + h.w), px(h.y + h.h))),
        )
        .collect();
    if LAST_HOLES.with(|l| *l.borrow() == rects) {
        return;
    }
    unsafe {
        let (_, _, w, h) = rects[0];
        let rgn = CreateRectRgn(0, 0, w, h);
        for &(l, t, rr, b) in &rects[1..] {
            let hole = CreateRectRgn(l, t, rr, b);
            CombineRgn(rgn, rgn, hole, RGN_DIFF);
            DeleteObject(hole);
        }
        // The system owns the region from here on.
        SetWindowRgn(video, rgn, 1);
    }
    LAST_HOLES.with(|l| *l.borrow_mut() = rects);
}

fn app_hwnd() -> Option<Hwnd> {
    use slint::ComponentHandle;
    use slint::winit_030::WinitWindowAccessor;
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    crate::with_ui_get(|ui| {
        ui.window()
            .with_winit_window(|w| match w.window_handle().ok()?.as_raw() {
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
            WS_POPUP | WS_CLIPCHILDREN,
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
    let Some(player) = crate::ready_player() else {
        return;
    };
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
        SetWindowLongPtrW(video, GWLP_HWNDPARENT, app);
        SetWindowSubclass(app, app_proc, SUBCLASS_ID, 0);
    }
    LAST_HOLES.with(|l| l.borrow_mut().clear());
    update_holes();
    sync();
    HOLES_TIMER.with(|t| {
        t.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(16),
            update_holes,
        )
    });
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
    HOLES_TIMER.with(|t| t.stop());
    if let Some(player) = crate::ready_player() {
        player.set_property("vo", "libmpv");
        player.set_property("wid", "-1");
        reopen_video(player);
    }
    crate::hdr::apply();
    crate::with_ui(|ui| ui.set_hdr_out(false));
    let (video, app) = (
        VIDEO.swap(0, Ordering::Relaxed),
        APP.swap(0, Ordering::Relaxed),
    );
    unsafe {
        if app != 0 {
            RemoveWindowSubclass(app, app_proc, SUBCLASS_ID);
        }
        if video != 0 {
            ShowWindow(video, SW_HIDE);
            SetWindowRgn(video, 0, 0);
            SetWindowLongPtrW(video, GWLP_HWNDPARENT, 0);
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
