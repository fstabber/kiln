//! Bundled palettes, each with a light and a dark side. Kiln, the default, is
//! drawn from the Kiln mark: warm stone neutrals and a clay accent.
use gpui::{rgb, rgba, Rgba, WindowAppearance};
use kiln_core::{Appearance, Palette};

pub const MONO: &str = if cfg!(target_os = "macos") { "Menlo" } else { "DejaVu Sans Mono" };

/// The family for interface text, given the installed ones.
///
/// GPUI's default on Linux names a font that is often missing, and its fallback
/// has no bold or italic, so pick an installed family that does.
pub fn ui_font(installed: &[String]) -> &'static str {
    const SYSTEM: &str = ".SystemUIFont";
    if cfg!(target_os = "macos") {
        return SYSTEM;
    }
    ["Inter", "Adwaita Sans", "Cantarell", "Noto Sans", "Liberation Sans", "DejaVu Sans"]
        .into_iter()
        .find(|family| installed.iter().any(|name| name == family))
        .unwrap_or(SYSTEM)
}

#[derive(Clone, Copy, PartialEq)]
pub struct Theme {
    /// Interface font family.
    pub font: &'static str,
    pub dark: bool,
    pub window: Rgba,
    /// Slightly see-through on macOS so the blurred desktop shows behind it.
    pub sidebar: Rgba,
    /// Raised surfaces: composer and approval cards.
    pub card: Rgba,
    /// Quiet fill for tool calls, code and control tracks.
    pub fill: Rgba,
    pub border: Rgba,
    pub hover: Rgba,
    pub selected: Rgba,
    pub text: Rgba,
    pub muted: Rgba,
    pub accent: Rgba,
    pub on_accent: Rgba,
    pub ok: Rgba,
    pub warn: Rgba,
    /// Removed lines and other destructive changes.
    pub danger: Rgba,
    /// The Kiln mark and lockup assets that read on this palette.
    pub logo: &'static str,
    pub lockup: &'static str,
}

impl Theme {
    pub fn new(
        system: WindowAppearance,
        preference: Appearance,
        palette: Palette,
        font: &'static str,
    ) -> Self {
        let dark = match preference {
            Appearance::System => {
                matches!(system, WindowAppearance::Dark | WindowAppearance::VibrantDark)
            }
            Appearance::Light => false,
            Appearance::Dark => true,
        };
        Self::of(palette, dark, font)
    }

    /// The light or dark side of a palette.
    pub fn of(palette: Palette, dark: bool, font: &'static str) -> Self {
        let sidebar_alpha = if cfg!(target_os = "macos") { 0xd8 } else { 0xff };
        // Neutrals: window, sidebar (before alpha), card, fill, then the ink
        // that borders, hover and selection are tinted from, text and muted.
        // Accents: accent, on accent, ok, warn, danger.
        let ([window, sidebar, card, fill, ink, text, muted], [accent, on_accent, ok, warn, danger]) =
            match (palette, dark) {
                (Palette::Kiln, false) => (
                    [0xfbfaf8, 0xf2f0ec, 0xffffff, 0xf4f2ee, 0x1c1917, 0x292524, 0x78716c],
                    [0xb4593a, 0xffffff, 0x3f7a4a, 0x96661c, 0xb3443b],
                ),
                (Palette::Kiln, true) => (
                    [0x1b1918, 0x232020, 0x2a2725, 0x211f1d, 0xeee7dd, 0xe8e2d9, 0x9c958e],
                    [0xd68664, 0x1b1918, 0x86bd8f, 0xd8b465, 0xe08277],
                ),
                (Palette::Graphite, false) => (
                    [0xfafafa, 0xf0f1f3, 0xffffff, 0xf3f4f6, 0x18181b, 0x1f2023, 0x71727a],
                    [0x46679a, 0xffffff, 0x3a7a55, 0x93681a, 0xb3443f],
                ),
                (Palette::Graphite, true) => (
                    [0x18191b, 0x202124, 0x27282c, 0x1e1f22, 0xe4e6eb, 0xe4e5e9, 0x9a9ca3],
                    [0x8aa8d6, 0x18191b, 0x80c49e, 0xd8b45c, 0xe2827a],
                ),
                (Palette::Sage, false) => (
                    [0xf9faf7, 0xeef0ea, 0xffffff, 0xf2f4ee, 0x1d231c, 0x232a24, 0x6e766c],
                    [0x4c7a59, 0xffffff, 0x3c7a4f, 0x93681f, 0xb2463e],
                ),
                (Palette::Sage, true) => (
                    [0x181b18, 0x1f231f, 0x262b26, 0x1d211d, 0xe3eadf, 0xe1e6dd, 0x979f94],
                    [0x93c09c, 0x181b18, 0x8cc49a, 0xd6b65e, 0xe0857a],
                ),
            };
        // Alphas of the ink for borders, hover and selection.
        let [border, hover, selected] = if dark { [0x14, 0x0b, 0x17] } else { [0x14, 0x09, 0x12] };
        Self {
            font,
            dark,
            window: rgb(window),
            sidebar: rgba(sidebar << 8 | sidebar_alpha),
            card: rgb(card),
            fill: rgb(fill),
            border: rgba(ink << 8 | border),
            hover: rgba(ink << 8 | hover),
            selected: rgba(ink << 8 | selected),
            text: rgb(text),
            muted: rgb(muted),
            accent: rgb(accent),
            on_accent: rgb(on_accent),
            ok: rgb(ok),
            warn: rgb(warn),
            danger: rgb(danger),
            logo: if dark { crate::assets::LOGO_DARK } else { crate::assets::LOGO_LIGHT },
            lockup: if dark { crate::assets::LOCKUP_DARK } else { crate::assets::LOCKUP_LIGHT },
        }
    }
}
