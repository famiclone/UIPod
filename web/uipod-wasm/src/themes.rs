use uipod_core::themes::{derive_4shade_palette, ThemePalette, THEME_PRESETS as CORE_THEMES};
use uipod_ui::ThemeColors;

#[derive(Debug, Clone, Copy)]
pub struct ThemePreset {
    pub name: &'static str,
    pub colors: ThemeColors,
}

#[inline]
pub const fn palette_to_ui_colors(p: ThemePalette) -> ThemeColors {
    ThemeColors {
        bg_rgb: p.bg_rgb,
        fg_rgb: p.fg_rgb,
        fg1_rgb: p.fg1_rgb,
        fg2_rgb: p.fg2_rgb,
    }
}

#[allow(dead_code)]
#[inline]
pub const fn derive_4shade(bg: u32, fg: u32) -> ThemeColors {
    palette_to_ui_colors(derive_4shade_palette(bg, fg))
}

const fn build_ui_presets() -> [ThemePreset; CORE_THEMES.len()] {
    let mut out = [ThemePreset {
        name: "",
        colors: ThemeColors {
            bg_rgb: 0,
            fg_rgb: 0,
            fg1_rgb: 0,
            fg2_rgb: 0,
        },
    }; CORE_THEMES.len()];
    let mut i = 0;
    while i < CORE_THEMES.len() {
        let t = CORE_THEMES[i];
        out[i] = ThemePreset {
            name: t.name,
            colors: palette_to_ui_colors(t.palette()),
        };
        i += 1;
    }
    out
}

/// Exact 38 built-in 4-shade iPod Mini themes sourced from `uipod_core::themes::THEME_PRESETS`.
pub static THEME_PRESETS_ARR: [ThemePreset; CORE_THEMES.len()] = build_ui_presets();
pub const THEME_PRESETS: &[ThemePreset] = &THEME_PRESETS_ARR;
