// SPDX-License-Identifier: GPL-3.0-only
//! Windows HDR mode. The app draws an 8-bit SDR surface; with HDR on,
//! Windows decodes such surfaces with the piecewise sRGB curve, which lifts
//! the shadows of video encoded for a gamma display (the "washed out" look).
//! While HDR is on, mpv encodes its output for exactly that curve, so the
//! picture keeps its contrast.

use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

#[repr(C)]
#[derive(Default)]
struct Header {
    kind: u32,
    size: u32,
    adapter_low: u32,
    adapter_high: i32,
    id: u32,
}

#[repr(C)]
#[derive(Default)]
struct AdvancedColorInfo {
    header: Header,
    value: u32,
    color_encoding: u32,
    bits_per_channel: u32,
}

const GET_ADVANCED_COLOR_INFO: u32 = 9;
const ENABLED: u32 = 1 << 1;
/// Set for Auto Color Management on SDR displays (not HDR).
const WIDE_COLOR_ENFORCED: u32 = 1 << 2;

#[link(name = "user32")]
unsafe extern "system" {
    fn GetDisplayConfigBufferSizes(flags: u32, paths: *mut u32, modes: *mut u32) -> i32;
    fn QueryDisplayConfig(flags: u32, npaths: *mut u32, paths: *mut u8, nmodes: *mut u32, modes: *mut u8, topology: *mut u32) -> i32;
    fn DisplayConfigGetDeviceInfo(packet: *mut Header) -> i32;
}

/// DISPLAYCONFIG_PATH_INFO: 72 bytes; the target's adapter LUID and id sit at 20..32.
const PATH_SIZE: usize = 72;
const MODE_SIZE: usize = 64;
const QDC_ONLY_ACTIVE_PATHS: u32 = 2;

/// Whether HDR is on for any active display.
pub fn windows_hdr_on() -> bool {
    unsafe {
        let (mut np, mut nm) = (0u32, 0u32);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) != 0 || np == 0 {
            return false;
        }
        let mut paths = vec![0u8; np as usize * PATH_SIZE];
        let mut modes = vec![0u8; nm.max(1) as usize * MODE_SIZE];
        if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), std::ptr::null_mut()) != 0 {
            return false;
        }
        let u32_at = |b: &[u8], o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        (0..np as usize).any(|i| {
            let p = &paths[i * PATH_SIZE..(i + 1) * PATH_SIZE];
            let mut info = AdvancedColorInfo {
                header: Header {
                    kind: GET_ADVANCED_COLOR_INFO,
                    size: std::mem::size_of::<AdvancedColorInfo>() as u32,
                    adapter_low: u32_at(p, 20),
                    adapter_high: u32_at(p, 24) as i32,
                    id: u32_at(p, 28),
                },
                ..Default::default()
            };
            DisplayConfigGetDeviceInfo(&mut info.header) == 0
                && info.value & ENABLED != 0
                && info.value & WIDE_COLOR_ENFORCED == 0
        })
    }
}

/// 0 = not checked yet, 1 = off, 2 = on.
static ON: AtomicU8 = AtomicU8::new(0);

thread_local! {
    static TIMER: slint::Timer = slint::Timer::default();
}

pub fn is_on() -> bool {
    ON.load(Ordering::Relaxed) == 2
}

/// Checks now and every 2 s (HDR can be switched while the app runs).
pub fn start() {
    check();
    TIMER.with(|t| t.start(slint::TimerMode::Repeated, Duration::from_secs(2), check));
}

fn check() {
    let on = std::env::var("ACINEMA_HDR").map(|v| v == "1").unwrap_or_else(|_| windows_hdr_on());
    if ON.swap(if on { 2 } else { 1 }, Ordering::Relaxed) != if on { 2 } else { 1 } {
        apply();
        crate::update_hdr_out();
    }
}

/// mpv output encoding for the current mode (also called when mpv starts).
pub fn apply() {
    if crate::hdrwin::active() {
        return;
    }
    if let Some(p) = crate::ready_player() {
        p.set_property("target-trc", if is_on() { "srgb" } else { "auto" });
    }
}
