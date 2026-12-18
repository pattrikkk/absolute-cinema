// SPDX-License-Identifier: GPL-3.0-only
//! Colors: the light and dark schemes come from one seed color through the
//! Material color system (HCT tonal palettes, M3 Expressive color spec), and
//! "follow the system" reads the Windows app theme. Both are checked again
//! every few seconds, so changing the Windows theme or accent color applies
//! without a restart.

use crate::store;
use crate::{AppWindow, Scheme, Theme, with_ui};
use material_colors::color::Rgb;
use material_colors::dynamic_color::SpecVersion;
use material_colors::dynamic_color::variant::Variant;
use material_colors::theme::ThemeBuilder;
use slint::{Color, ComponentHandle};
use std::cell::Cell;

/// The brand seed, used when no color was chosen.
pub const DEFAULT_SEED: u32 = 0x8b6cff;

thread_local! {
    /// Seed, style and system theme the schemes were last built for.
    static APPLIED: Cell<Option<(u32, i32, bool)>> = const { Cell::new(None) };
    /// ACINEMA_THEME: a theme mode for this run only, never saved.
    static OVERRIDE: Cell<Option<i32>> = const { Cell::new(None) };
}

fn variant(style: i32) -> Variant {
    match style {
        1 => Variant::Vibrant,
        2 => Variant::Expressive,
        _ => Variant::TonalSpot,
    }
}

fn c(rgb: Rgb) -> Color {
    Color::from_rgb_u8(rgb.red, rgb.green, rgb.blue)
}

fn to_scheme(s: &material_colors::scheme::Scheme) -> Scheme {
    Scheme {
        primary: c(s.primary),
        on_primary: c(s.on_primary),
        primary_container: c(s.primary_container),
        on_primary_container: c(s.on_primary_container),
        secondary: c(s.secondary),
        on_secondary: c(s.on_secondary),
        secondary_container: c(s.secondary_container),
        on_secondary_container: c(s.on_secondary_container),
        tertiary: c(s.tertiary),
        on_tertiary: c(s.on_tertiary),
        tertiary_container: c(s.tertiary_container),
        on_tertiary_container: c(s.on_tertiary_container),
        error: c(s.error),
        on_error: c(s.on_error),
        error_container: c(s.error_container),
        on_error_container: c(s.on_error_container),
        surface: c(s.surface),
        surface_bright: c(s.surface_bright),
        surface_container_lowest: c(s.surface_container_lowest),
        surface_container_low: c(s.surface_container_low),
        surface_container: c(s.surface_container),
        surface_container_high: c(s.surface_container_high),
        surface_container_highest: c(s.surface_container_highest),
        on_surface: c(s.on_surface),
        on_surface_variant: c(s.on_surface_variant),
        outline: c(s.outline),
        outline_variant: c(s.outline_variant),
        inverse_surface: c(s.inverse_surface),
        inverse_on_surface: c(s.inverse_on_surface),
        inverse_primary: c(s.inverse_primary),
    }
}

/// Light and dark schemes for a seed (0xRRGGBB) and style.
pub fn schemes(seed: u32, style: i32) -> (Scheme, Scheme) {
    let rgb = Rgb::new((seed >> 16) as u8, (seed >> 8) as u8, seed as u8);
    let theme = ThemeBuilder::with_source(rgb)
        .variant(variant(style))
        .spec_version(SpecVersion::Spec2025)
        .build();
    (to_scheme(&theme.schemes.light), to_scheme(&theme.schemes.dark))
}

/// Parses "#RRGGBB" or "RRGGBB".
pub fn parse_hex(text: &str) -> Option<u32> {
    let t = text.trim().trim_start_matches('#');
    if t.len() != 6 {
        return None;
    }
    u32::from_str_radix(t, 16).ok()
}

pub fn hex(seed: u32) -> String {
    format!("#{seed:06X}")
}

/// The seed in effect: the Windows accent color, the chosen one or the brand's.
fn current_seed() -> u32 {
    let s = store::get();
    if s.seed_windows {
        if let Some(accent) = windows_accent() {
            return accent;
        }
    }
    parse_hex(&s.seed).unwrap_or(DEFAULT_SEED)
}

/// Applies the saved theme mode, seed and style; cheap when nothing changed.
pub fn apply(ui: &AppWindow) {
    let (mode, style, seed_windows, seed_text) = {
        let s = store::get();
        (s.theme_mode.clamp(0, 2), s.style.clamp(0, 2), s.seed_windows, s.seed.clone())
    };
    let mode = OVERRIDE.with(|o| o.get()).unwrap_or(mode);
    let system_dark = system_dark().unwrap_or(true);
    let seed = current_seed();
    if APPLIED.with(|a| a.get()) != Some((seed, style, system_dark)) {
        APPLIED.with(|a| a.set(Some((seed, style, system_dark))));
        let (light, dark) = schemes(seed, style);
        let theme = ui.global::<Theme>();
        theme.set_light_scheme(light);
        theme.set_dark_scheme(dark);
    }
    ui.set_system_dark(system_dark);
    ui.set_theme_mode(mode);
    ui.set_scheme_style(style);
    ui.set_seed_windows(seed_windows);
    ui.set_seed_color(Color::from_argb_encoded(0xff00_0000 | seed));
    ui.set_seed_text(if seed_windows { "".into() } else { seed_text.into() });
    ui.set_has_windows_accent(windows_accent().is_some());
}

pub fn install(ui: &AppWindow) {
    if let Ok(theme) = std::env::var("ACINEMA_THEME") {
        // Development aid: preview a theme without changing the saved setting.
        OVERRIDE.with(|o| o.set(Some(if theme == "light" { 1 } else { 0 })));
    }
    apply(ui);
    ui.on_set_theme_mode(|mode| {
        OVERRIDE.with(|o| o.set(None));
        store::update(|s| s.theme_mode = mode);
        with_ui(apply);
    });
    ui.on_set_scheme_style(|style| {
        store::update(|s| s.style = style);
        with_ui(apply);
    });
    ui.on_set_seed(|color| {
        let seed = (color.red() as u32) << 16 | (color.green() as u32) << 8 | color.blue() as u32;
        store::update(|s| {
            s.seed = hex(seed);
            s.seed_windows = false;
        });
        with_ui(apply);
    });
    ui.on_set_seed_windows(|| {
        store::update(|s| s.seed_windows = true);
        with_ui(apply);
    });
    ui.on_set_seed_hex(|text| {
        match parse_hex(&text) {
            Some(seed) => {
                store::update(|s| {
                    s.seed = hex(seed);
                    s.seed_windows = false;
                });
                with_ui(|ui| {
                    ui.set_seed_error("".into());
                    apply(ui);
                });
            }
            None => with_ui(|ui| ui.set_seed_error(crate::i18n::t("Zadaj farbu v tvare #RRGGBB.").into())),
        }
    });
    // Follow changes of the Windows theme and accent color.
    let timer = Box::leak(Box::new(slint::Timer::default()));
    timer.start(slint::TimerMode::Repeated, std::time::Duration::from_secs(2), || with_ui(apply));
}

#[cfg(windows)]
fn read_dword(key: &str, value: &str) -> Option<u32> {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let (key, value) = (wide(key), wide(value));
    let mut data: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: valid NUL-terminated strings and a u32 buffer of the given size.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut data as *mut u32).cast(),
            &mut size,
        )
    };
    (status == 0).then_some(data)
}

/// Whether Windows apps use the dark theme.
#[cfg(windows)]
pub fn system_dark() -> Option<bool> {
    read_dword(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", "AppsUseLightTheme").map(|v| v == 0)
}

/// The Windows accent color as 0xRRGGBB (the registry keeps 0xAABBGGRR).
#[cfg(windows)]
pub fn windows_accent() -> Option<u32> {
    read_dword(r"Software\Microsoft\Windows\DWM", "AccentColor")
        .map(|abgr| (abgr & 0xff) << 16 | (abgr & 0xff00) | (abgr >> 16 & 0xff))
}

#[cfg(not(windows))]
pub fn system_dark() -> Option<bool> {
    None
}

#[cfg(not(windows))]
pub fn windows_accent() -> Option<u32> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_parsing() {
        assert_eq!(parse_hex("#8b6cff"), Some(0x8b6cff));
        assert_eq!(parse_hex(" 00FF00 "), Some(0x00ff00));
        assert_eq!(parse_hex("#fff"), None);
        assert_eq!(parse_hex("zzzzzz"), None);
        assert_eq!(hex(0x0a0b0c), "#0A0B0C");
    }

    #[test]
    fn schemes_have_readable_pairs() {
        fn lum(c: Color) -> f64 {
            let f = |v: u8| {
                let v = v as f64 / 255.0;
                if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * f(c.red()) + 0.7152 * f(c.green()) + 0.0722 * f(c.blue())
        }
        fn contrast(a: Color, b: Color) -> f64 {
            let (x, y) = (lum(a), lum(b));
            (x.max(y) + 0.05) / (x.min(y) + 0.05)
        }
        for seed in [DEFAULT_SEED, 0xef4444, 0x22c55e, 0xeab308] {
            for style in 0..3 {
                let (light, dark) = schemes(seed, style);
                for s in [light, dark] {
                    assert!(contrast(s.primary, s.on_primary) >= 4.5, "{seed:06x}/{style}");
                    assert!(contrast(s.primary_container, s.on_primary_container) >= 4.5);
                    assert!(contrast(s.surface, s.on_surface) >= 4.5);
                    assert!(contrast(s.secondary_container, s.on_secondary_container) >= 4.5);
                }
            }
        }
    }
}
