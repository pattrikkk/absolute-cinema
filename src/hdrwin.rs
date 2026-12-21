// SPDX-License-Identifier: GPL-3.0-only
//! Real HDR output. The app window is an 8-bit SDR OpenGL surface, so HDR
//! video drawn into it is always tone mapped to SDR. While an HDR video plays
//! and Windows HDR is on, mpv instead draws into its own native window with
//! Direct3D 11 and an HDR10 swap chain (vo=gpu-next, target-colorspace-hint).
//!
//! Three windows, bottom to top:
//! 1. the app window: Slint draws the UI as usual, on a transparent
//!    background; nobody sees it directly;
//! 2. the video window (owned by the app window) with mpv's HDR swap chain;
//! 3. a layered UI window (owned by the video window): after every frame the
//!    app window's pixels, alpha included, are read back and handed to it
//!    with UpdateLayeredWindow.
//!
//! Why: with Windows HDR on, DWM composes neither the per-pixel alpha nor a
//! color key of an OpenGL window, so the UI can't sit translucently on the
//! video in one window. A layered window with per-pixel alpha is composed
//! correctly in HDR (as SDR content at the SDR white level).
//!
//! Mouse input goes to the app window: the UI window is click-through
//! (WS_EX_TRANSPARENT), the video window answers HTTRANSPARENT, and mpv's own
//! child window inside it is kept disabled (clicks on a disabled child go to
//! its parent).

use std::cell::RefCell;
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
#[derive(Clone, Copy)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
struct Size {
    cx: i32,
    cy: i32,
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

#[repr(C)]
struct BitmapInfoHeader {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    size_image: u32,
    x_ppm: i32,
    y_ppm: i32,
    clr_used: u32,
    clr_important: u32,
}

#[repr(C)]
struct BlendFunction {
    op: u8,
    flags: u8,
    alpha: u8,
    format: u8,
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
    fn EnumChildWindows(h: Hwnd, f: unsafe extern "system" fn(Hwnd, isize) -> i32, l: isize) -> i32;
    fn EnableWindow(h: Hwnd, enable: i32) -> i32;
    fn IsWindowEnabled(h: Hwnd) -> i32;
    fn GetDC(h: Hwnd) -> isize;
    fn ReleaseDC(h: Hwnd, dc: isize) -> i32;
    fn UpdateLayeredWindow(
        h: Hwnd,
        dst: isize,
        pos: *const Point,
        size: *const Size,
        src: isize,
        src_pos: *const Point,
        key: u32,
        blend: *const BlendFunction,
        flags: u32,
    ) -> i32;
}
#[link(name = "gdi32")]
unsafe extern "system" {
    fn GetStockObject(i: i32) -> isize;
    fn CreateCompatibleDC(dc: isize) -> isize;
    fn DeleteDC(dc: isize) -> i32;
    fn CreateDIBSection(
        dc: isize,
        info: *const BitmapInfoHeader,
        usage: u32,
        bits: *mut *mut core::ffi::c_void,
        section: isize,
        offset: u32,
    ) -> isize;
    fn SelectObject(dc: isize, o: isize) -> isize;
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
const WS_EX_LAYERED: u32 = 0x0008_0000;
const WS_EX_TRANSPARENT: u32 = 0x0000_0020;
const SWP_NOZORDER: u32 = 0x0004;
const SWP_NOACTIVATE: u32 = 0x0010;
const SWP_SHOWWINDOW: u32 = 0x0040;
const SW_HIDE: i32 = 0;
const SW_SHOWNOACTIVATE: i32 = 4;
const WM_MOVE: u32 = 0x0003;
const WM_SIZE: u32 = 0x0005;
const WM_WINDOWPOSCHANGED: u32 = 0x0047;
const WM_NCHITTEST: u32 = 0x0084;
const HTTRANSPARENT: isize = -1;
const BLACK_BRUSH: i32 = 4;
const SUBCLASS_ID: usize = 0xAC1E;
const GWLP_HWNDPARENT: i32 = -8;
const ULW_ALPHA: u32 = 0x2;
const AC_SRC_ALPHA: u8 = 0x1;

static VIDEO: AtomicIsize = AtomicIsize::new(0);
static UI: AtomicIsize = AtomicIsize::new(0);
static APP: AtomicIsize = AtomicIsize::new(0);
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// The DIB the UI pixels are read into (bottom-up BGRA, like OpenGL rows).
struct Dib {
    dc: isize,
    bitmap: isize,
    old: isize,
    bits: *mut u8,
    w: i32,
    h: i32,
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

thread_local! {
    static CHILD_TIMER: slint::Timer = slint::Timer::default();
    static DIB: RefCell<Option<Dib>> = const { RefCell::new(None) };
}

/// Whether mpv draws into the native HDR window right now.
pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe extern "system" fn pass_through_proc(h: Hwnd, msg: u32, w: usize, l: isize) -> isize {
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

/// The app window's client area on screen.
fn client_rect(app: Hwnd) -> (Point, i32, i32) {
    let mut r = Rect { left: 0, top: 0, right: 0, bottom: 0 };
    let mut p = Point { x: 0, y: 0 };
    unsafe {
        GetClientRect(app, &mut r);
        ClientToScreen(app, &mut p);
    }
    (p, r.right - r.left, r.bottom - r.top)
}

/// Puts the video and UI windows exactly over the app window's client area.
fn sync() {
    let (video, ui, app) = (VIDEO.load(Ordering::Relaxed), UI.load(Ordering::Relaxed), APP.load(Ordering::Relaxed));
    if video == 0 || app == 0 {
        return;
    }
    unsafe {
        if IsIconic(app) != 0 {
            ShowWindow(video, SW_HIDE);
            if ui != 0 {
                ShowWindow(ui, SW_HIDE);
            }
            return;
        }
        let (p, w, h) = client_rect(app);
        // The video window is owned by the app window, so it stays above it;
        // it goes right below the UI window (owned windows keep their order
        // only when Windows re-sorts them, so set it here).
        if ui != 0 {
            SetWindowPos(ui, 0, p.x, p.y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOZORDER);
            SetWindowPos(video, ui, p.x, p.y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        } else {
            SetWindowPos(video, 0, p.x, p.y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOZORDER);
        }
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

/// Keeps mpv's own child window disabled, so clicks reach the app window.
fn disable_mpv_child() {
    let video = VIDEO.load(Ordering::Relaxed);
    if video != 0 && active() {
        unsafe { EnumChildWindows(video, disable_child, 0) };
    }
}

/// Called by the renderer after the app window's frame is drawn, before it is
/// presented: copies the frame (premultiplied BGRA with alpha) to the layered
/// UI window above the video.
pub fn present_ui(gl: &glow::Context, width: u32, height: u32) {
    use glow::HasContext;
    let (ui, app) = (UI.load(Ordering::Relaxed), APP.load(Ordering::Relaxed));
    if !active() || ui == 0 || app == 0 || width == 0 || height == 0 {
        return;
    }
    let (w, h) = (width as i32, height as i32);
    DIB.with(|cell| {
        let mut cell = cell.borrow_mut();
        if cell.as_ref().is_none_or(|d| d.w != w || d.h != h) {
            *cell = None;
            unsafe {
                let screen = GetDC(0);
                let dc = CreateCompatibleDC(screen);
                ReleaseDC(0, screen);
                let info = BitmapInfoHeader {
                    size: std::mem::size_of::<BitmapInfoHeader>() as u32,
                    width: w,
                    // Positive: bottom-up rows, the order glReadPixels writes.
                    height: h,
                    planes: 1,
                    bit_count: 32,
                    compression: 0,
                    size_image: 0,
                    x_ppm: 0,
                    y_ppm: 0,
                    clr_used: 0,
                    clr_important: 0,
                };
                let mut bits = std::ptr::null_mut();
                let bitmap = CreateDIBSection(dc, &info, 0, &mut bits, 0, 0);
                if bitmap == 0 || bits.is_null() {
                    DeleteDC(dc);
                    return;
                }
                let old = SelectObject(dc, bitmap);
                *cell = Some(Dib { dc, bitmap, old, bits: bits as *mut u8, w, h });
            }
        }
        let Some(dib) = cell.as_ref() else { return };
        unsafe {
            let pixels = std::slice::from_raw_parts_mut(dib.bits, (w * h * 4) as usize);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
            gl.read_buffer(glow::BACK);
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, 4);
            gl.pixel_store_i32(glow::PACK_ROW_LENGTH, 0);
            gl.read_pixels(0, 0, w, h, glow::BGRA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(pixels)));
            let (pos, _, _) = client_rect(app);
            let size = Size { cx: w, cy: h };
            let src = Point { x: 0, y: 0 };
            let blend = BlendFunction { op: 0, flags: 0, alpha: 255, format: AC_SRC_ALPHA };
            UpdateLayeredWindow(ui, 0, &pos, &size, dib.dc, &src, 0, &blend, ULW_ALPHA);
        }
    });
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

fn register_class(name: &[u16], background: isize) {
    unsafe {
        let wc = WndClassExW {
            size: std::mem::size_of::<WndClassExW>() as u32,
            style: 0,
            wnd_proc: Some(pass_through_proc),
            cls_extra: 0,
            wnd_extra: 0,
            instance: GetModuleHandleW(std::ptr::null()),
            icon: 0,
            cursor: 0,
            background,
            menu_name: std::ptr::null(),
            class_name: name.as_ptr(),
            icon_sm: 0,
        };
        RegisterClassExW(&wc);
    }
}

fn create_windows() -> Option<(Hwnd, Hwnd)> {
    let video_class = wide("AbsoluteCinemaHdrVideo");
    let ui_class = wide("AbsoluteCinemaHdrUi");
    static REGISTERED: std::sync::Once = std::sync::Once::new();
    REGISTERED.call_once(|| {
        register_class(&video_class, unsafe { GetStockObject(BLACK_BRUSH) });
        register_class(&ui_class, 0);
    });
    unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        let video = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            video_class.as_ptr(),
            wide("AbsoluteCinema video").as_ptr(),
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
        if video == 0 {
            return None;
        }
        // Owned by the video window, so it stays right above it.
        let ui = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT,
            ui_class.as_ptr(),
            wide("AbsoluteCinema controls").as_ptr(),
            WS_POPUP,
            0,
            0,
            16,
            16,
            video,
            0,
            instance,
            std::ptr::null(),
        );
        if ui == 0 {
            DestroyWindow(video);
            return None;
        }
        Some((video, ui))
    }
}

/// mpv draws into a native window with HDR output.
pub fn enter() {
    if active() {
        return;
    }
    let Some(player) = crate::ready_player() else { return };
    let Some(app) = app_hwnd() else { return };
    let (video, ui) = match (VIDEO.load(Ordering::Relaxed), UI.load(Ordering::Relaxed)) {
        (0, _) | (_, 0) => match create_windows() {
            Some(w) => w,
            None => return,
        },
        w => w,
    };
    VIDEO.store(video, Ordering::Relaxed);
    UI.store(ui, Ordering::Relaxed);
    APP.store(app, Ordering::Relaxed);
    unsafe {
        SetWindowLongPtrW(video, GWLP_HWNDPARENT, app);
        SetWindowSubclass(app, app_proc, SUBCLASS_ID, 0);
    }
    ACTIVE.store(true, Ordering::Relaxed);
    sync();
    unsafe { ShowWindow(ui, SW_SHOWNOACTIVATE) };
    CHILD_TIMER.with(|t| t.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(250), disable_mpv_child));
    crate::with_ui(|ui| {
        use slint::ComponentHandle;
        ui.set_hdr_out(true);
        ui.window().request_redraw();
    });
    player.set_property("wid", &video.to_string());
    player.set_property("gpu-api", "d3d11");
    player.set_property("target-colorspace-hint", "yes");
    // The sRGB encoding for SDR output (see hdr.rs) would force SDR here.
    player.set_property("target-trc", "auto");
    player.set_property("vo", "gpu-next");
    // Diagnostics: mpv's own log of the D3D11 output (swap chain, color
    // space, errors) next to playback.log while the HDR window is in use.
    let log = crate::store::data_dir().join("mpv-hdr.log");
    player.set_property("msg-level", "all=v");
    player.set_property("log-file", &log.to_string_lossy());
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
    CHILD_TIMER.with(|t| t.stop());
    if let Some(player) = crate::ready_player() {
        player.set_property("vo", "libmpv");
        player.set_property("wid", "-1");
        player.set_property("log-file", "");
        player.set_property("msg-level", crate::mpv::MSG_LEVEL);
        reopen_video(player);
    }
    crate::hdr::apply();
    crate::with_ui(|ui| ui.set_hdr_out(false));
    DIB.with(|d| *d.borrow_mut() = None);
    let (video, ui, app) = (
        VIDEO.swap(0, Ordering::Relaxed),
        UI.swap(0, Ordering::Relaxed),
        APP.swap(0, Ordering::Relaxed),
    );
    unsafe {
        if app != 0 {
            RemoveWindowSubclass(app, app_proc, SUBCLASS_ID);
        }
        if ui != 0 {
            ShowWindow(ui, SW_HIDE);
        }
        if video != 0 {
            ShowWindow(video, SW_HIDE);
            SetWindowLongPtrW(video, GWLP_HWNDPARENT, 0);
        }
    }
    // mpv takes down its own child window on its thread first.
    if video != 0 {
        slint::Timer::single_shot(std::time::Duration::from_millis(800), move || unsafe {
            if ui != 0 {
                DestroyWindow(ui);
            }
            DestroyWindow(video);
        });
    }
    crate::playlog::note("HDR output: off (inside the app window)");
}
