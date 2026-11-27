//! Shared 4-shade iPod Mini theme definitions (`38` built-in themes) and color math.

pub const UIPOD_INK_DARK: u32 = 0x181C18;
pub const UIPOD_INK_LIGHT: u32 = 0xFFFFFF;

/// 4-shade RGB24 color palette (`0xRRGGBB`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemePalette {
    pub bg_rgb: u32,
    pub fg_rgb: u32,
    pub fg1_rgb: u32,
    pub fg2_rgb: u32,
}

impl Default for ThemePalette {
    fn default() -> Self {
        THEME_PRESETS[0].palette()
    }
}

/// Named built-in 4-shade UIPod theme definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    pub id: &'static str,
    pub name: &'static str,
    pub bg_rgb: u32,
    pub fg_rgb: u32,
    pub fg1_rgb: u32,
    pub fg2_rgb: u32,
}

impl Theme {
    #[inline]
    pub const fn palette(&self) -> ThemePalette {
        ThemePalette {
            bg_rgb: self.bg_rgb,
            fg_rgb: self.fg_rgb,
            fg1_rgb: self.fg1_rgb,
            fg2_rgb: self.fg2_rgb,
        }
    }
}

#[inline]
pub const fn lerp_rgb(c0: u32, c1: u32, pct: u32) -> u32 {
    let r0 = (c0 >> 16) & 0xFF;
    let g0 = (c0 >> 8) & 0xFF;
    let b0 = c0 & 0xFF;
    let r1 = (c1 >> 16) & 0xFF;
    let g1 = (c1 >> 8) & 0xFF;
    let b1 = c1 & 0xFF;
    let r = (r0 * (100 - pct) + r1 * pct + 50) / 100;
    let g = (g0 * (100 - pct) + g1 * pct + 50) / 100;
    let b = (b0 * (100 - pct) + b1 * pct + 50) / 100;
    (r << 16) | (g << 8) | b
}

#[inline]
pub const fn derive_4shade_palette(bg: u32, fg: u32) -> ThemePalette {
    let bg = bg & 0xFFFFFF;
    let fg = fg & 0xFFFFFF;
    ThemePalette {
        bg_rgb: bg,
        fg_rgb: fg,
        fg1_rgb: lerp_rgb(bg, fg, 30),
        fg2_rgb: lerp_rgb(bg, fg, 78),
    }
}

const fn auto(id: &'static str, name: &'static str, bg: u32, fg: u32) -> Theme {
    let p = derive_4shade_palette(bg, fg);
    Theme {
        id,
        name,
        bg_rgb: p.bg_rgb,
        fg_rgb: p.fg_rgb,
        fg1_rgb: p.fg1_rgb,
        fg2_rgb: p.fg2_rgb,
    }
}

/// All 38 built-in 4-shade iPod Mini themes (single source of truth across Native & WASM).
pub const THEME_PRESETS: [Theme; 38] = [
    Theme {
        id: "uipod-classic",
        name: "UIPod Classic",
        bg_rgb: 0xD6D8D5,
        fg1_rgb: 0xA8A8A8,
        fg2_rgb: 0x595959,
        fg_rgb: 0x3C3637,
    },
    Theme {
        id: "uipod-classic-dark",
        name: "UIPod Classic Dark",
        bg_rgb: 0x1E1B1C,
        fg1_rgb: 0x555253,
        fg2_rgb: 0xAEAFAD,
        fg_rgb: 0xD6D8D5,
    },
    auto("classic-dark", "Classic Dark", 0xD8DCD0, UIPOD_INK_DARK),
    auto("classic-light", "Classic Light", 0xD8DCD0, UIPOD_INK_LIGHT),
    auto("classic-sepia", "Classic Sepia", 0xD8DCD0, 0x5D4037),
    auto("silver-dark", "Silver Dark", 0xC4C7CC, UIPOD_INK_DARK),
    auto("silver-light", "Silver Light", 0xC4C7CC, UIPOD_INK_LIGHT),
    auto("silver-slate", "Silver Slate", 0xC4C7CC, 0x37474F),
    auto("slate-dark", "Slate Dark", 0x637D8C, UIPOD_INK_DARK),
    auto("slate-light", "Slate Light", 0x637D8C, UIPOD_INK_LIGHT),
    auto("slate-gold", "Slate Gold", 0x637D8C, 0xFFD97D),
    auto("blue-dark", "Blue Dark", 0x0094E1, UIPOD_INK_DARK),
    auto("blue-light", "Blue Light", 0x0094E1, UIPOD_INK_LIGHT),
    auto("blue-navy", "Blue Navy", 0x0094E1, 0x002B4A),
    auto("green-dark", "Green Dark", 0xA0CB3B, UIPOD_INK_DARK),
    auto("green-light", "Green Light", 0xA0CB3B, UIPOD_INK_LIGHT),
    auto("green-forest", "Green Forest", 0xA0CB3B, 0x2E4A1C),
    auto("yellow-dark", "Yellow Dark", 0xFFD400, UIPOD_INK_DARK),
    auto("yellow-light", "Yellow Light", 0xFFD400, UIPOD_INK_LIGHT),
    auto("yellow-navy", "Yellow Navy", 0xFFD400, 0x1D3557),
    auto("gold-dark", "Gold Dark", 0xFAB71F, UIPOD_INK_DARK),
    auto("gold-light", "Gold Light", 0xFAB71F, UIPOD_INK_LIGHT),
    auto("gold-espresso", "Gold Espresso", 0xFAB71F, 0x4E342E),
    auto("orange-dark", "Orange Dark", 0xF08A1C, UIPOD_INK_DARK),
    auto("orange-light", "Orange Light", 0xF08A1C, UIPOD_INK_LIGHT),
    auto("orange-navy", "Orange Navy", 0xF08A1C, 0x1D3557),
    auto("red-dark", "Red Dark", 0xEA323C, UIPOD_INK_DARK),
    auto("red-light", "Red Light", 0xEA323C, UIPOD_INK_LIGHT),
    auto("red-cream", "Red Cream", 0xEA323C, 0xFFF3E0),
    auto("pink-dark", "Pink Dark", 0xEC5298, UIPOD_INK_DARK),
    auto("pink-light", "Pink Light", 0xEC5298, UIPOD_INK_LIGHT),
    auto("pink-berry", "Pink Berry", 0xEC5298, 0x4A0728),
    auto("purple-dark", "Purple Dark", 0x9B72B0, UIPOD_INK_DARK),
    auto("purple-light", "Purple Light", 0x9B72B0, UIPOD_INK_LIGHT),
    auto("purple-plum", "Purple Plum", 0x9B72B0, 0x2A1438),
    auto("mono-green-dark", "Mono Green Dark", 0xBFCBB0, UIPOD_INK_DARK),
    auto("mono-green-light", "Mono Green Light", 0xBFCBB0, UIPOD_INK_LIGHT),
    Theme {
        id: "mono-green-pixel",
        name: "Mono Green Pixel",
        bg_rgb: 0xBFCBB0,
        fg1_rgb: 0x8BAC0F,
        fg2_rgb: 0x306230,
        fg_rgb: 0x0F380F,
    },
];

pub fn parse_hex_rgb(input: &str) -> Option<u32> {
    let cleaned = input.trim().trim_start_matches('#');
    if cleaned.len() != 6 || !cleaned.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(cleaned, 16).ok()
}

pub fn format_hex_rgb(rgb: u32) -> String {
    format!("{:06X}", rgb & 0xFFFFFF)
}

pub fn find_theme_index(palette: ThemePalette) -> Option<usize> {
    THEME_PRESETS.iter().position(|t| {
        t.bg_rgb == (palette.bg_rgb & 0xFFFFFF)
            && t.fg_rgb == (palette.fg_rgb & 0xFFFFFF)
            && t.fg1_rgb == (palette.fg1_rgb & 0xFFFFFF)
            && t.fg2_rgb == (palette.fg2_rgb & 0xFFFFFF)
    })
}

pub fn find_theme_by_id_or_name(query: &str) -> Option<(usize, &'static Theme)> {
    let q = query.trim();
    THEME_PRESETS
        .iter()
        .enumerate()
        .find(|(_, t)| t.id.eq_ignore_ascii_case(q) || t.name.eq_ignore_ascii_case(q))
}

/// Migrates legacy 2-color `config.cfg` palettes where `fg1_rgb` and `fg2_rgb` were left
/// at the `UIPod Classic` defaults (`0xA8A8A8`, `0x595959`) while `bg_rgb`/`fg_rgb` changed.
pub fn migrate_legacy_2color(mut p: ThemePalette) -> ThemePalette {
    p.bg_rgb &= 0xFFFFFF;
    p.fg_rgb &= 0xFFFFFF;
    p.fg1_rgb &= 0xFFFFFF;
    p.fg2_rgb &= 0xFFFFFF;
    if p.fg1_rgb == 0xA8A8A8
        && p.fg2_rgb == 0x595959
        && (p.bg_rgb != 0xD6D8D5 || p.fg_rgb != 0x3C3637)
    {
        if let Some(preset) = THEME_PRESETS
            .iter()
            .find(|t| t.bg_rgb == p.bg_rgb && t.fg_rgb == p.fg_rgb)
        {
            return preset.palette();
        }
        return derive_4shade_palette(p.bg_rgb, p.fg_rgb);
    }
    p
}
