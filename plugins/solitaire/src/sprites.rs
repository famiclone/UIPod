//! Multi-size `4x` supersampled SVG card suit sprite bank for `Solitaire` (`Пасьянс`),
//! generated directly from `assets/icons/cards_{spades,clubs,hearts,diamonds}.svg` via
//! the shared `uipod_plugin_sdk::svg_sprite` 4-shade silhouette-to-polarity pipeline.
//!
//! Polarity rules:
//! - Black suits (`Spades ♠`, `Clubs ♣`): Solid `PAL_FG` body + `PAL_DARK` edge AA + `PAL_BG` guard halo.
//! - Red suits (`Hearts ♥`, `Diamonds ♦`): Un-eroded `PAL_BG` interior + outward `PAL_FG` contour + 4-shade AA.
//! - Empty Foundation watermarks (`36x36`): Subtle muted `PAL_DARK` / `PAL_LIGHT` shades preserving
//!   solid (Black) vs hollow (`PAL_BG` interior + `PAL_DARK` contour, Red) suit identity.

use std::sync::OnceLock;

use uipod_plugin_sdk::svg_sprite::{
    parse_svg_silhouette, rasterize_svg_dual_polarity, resolve_roles_rgba, PaletteRole, SvgAnchor,
    SvgPolaritySpec,
};
use uipod_plugin_sdk::PluginTheme;

use crate::cards::Suit;

pub const CORNER_PIP_DIM: u32 = 20;
pub const FOUNDATION_PIP_DIM: u32 = 36;
pub const CENTER_PIP_TP_DIM: u32 = 40;
pub const CENTER_PIP_KL_DIM: u32 = 48;

pub const CORNER_PIP_PIXELS: usize = (CORNER_PIP_DIM * CORNER_PIP_DIM) as usize;
pub const FOUNDATION_PIP_PIXELS: usize = (FOUNDATION_PIP_DIM * FOUNDATION_PIP_DIM) as usize;
pub const CENTER_PIP_TP_PIXELS: usize = (CENTER_PIP_TP_DIM * CENTER_PIP_TP_DIM) as usize;
pub const CENTER_PIP_KL_PIXELS: usize = (CENTER_PIP_KL_DIM * CENTER_PIP_KL_DIM) as usize;

/// Canonical `0 0 512 512` SVG icons indexed by [`Suit`] (`0=Spades, 1=Hearts, 2=Clubs, 3=Diamonds`).
pub const RAW_CARD_SUIT_SVGS: [&str; 4] = [
    include_str!("../../../assets/icons/cards_spades.svg"),
    include_str!("../../../assets/icons/cards_hearts.svg"),
    include_str!("../../../assets/icons/cards_clubs.svg"),
    include_str!("../../../assets/icons/cards_diamonds.svg"),
];

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PipVariant {
    Corner = 0,
    Foundation = 1,
    CenterTp = 2,
    CenterKl = 3,
}

impl PipVariant {
    pub const ALL: [PipVariant; 4] = [
        Self::Corner,
        Self::Foundation,
        Self::CenterTp,
        Self::CenterKl,
    ];

    #[inline]
    pub const fn dim(self) -> u32 {
        match self {
            Self::Corner => CORNER_PIP_DIM,
            Self::Foundation => FOUNDATION_PIP_DIM,
            Self::CenterTp => CENTER_PIP_TP_DIM,
            Self::CenterKl => CENTER_PIP_KL_DIM,
        }
    }

    #[inline]
    pub const fn pixel_count(self) -> usize {
        let d = self.dim() as usize;
        d * d
    }

    #[inline]
    pub const fn rgba_len(self) -> usize {
        self.pixel_count() * 4
    }
}

const SVG_ORIGIN: SvgAnchor = SvgAnchor::Center {
    origin_x: 256.0,
    origin_y: 256.0,
};

const CORNER_SPEC: SvgPolaritySpec = SvgPolaritySpec {
    sprite_dim: CORNER_PIP_DIM,
    scale: 0.032, // 449.6u -> 14.39px silhouette inside 20x20 (>=1.2px unclipped margin with contour)
    anchor: SVG_ORIGIN,
    solid_halo_px: 1.15,
    hollow_outline_px: [1.55, 1.85, 2.05],
};

const FOUNDATION_SPEC: SvgPolaritySpec = SvgPolaritySpec {
    sprite_dim: FOUNDATION_PIP_DIM,
    scale: 0.065, // 449.6u -> 29.22px silhouette inside 36x36
    anchor: SVG_ORIGIN,
    solid_halo_px: 0.0,
    hollow_outline_px: [1.75, 2.10, 2.35],
};

const CENTER_TP_SPEC: SvgPolaritySpec = SvgPolaritySpec {
    sprite_dim: CENTER_PIP_TP_DIM,
    scale: 0.072, // 449.6u -> 32.37px silhouette inside 40x40
    anchor: SVG_ORIGIN,
    solid_halo_px: 1.25,
    hollow_outline_px: [2.00, 2.35, 2.65],
};

const CENTER_KL_SPEC: SvgPolaritySpec = SvgPolaritySpec {
    sprite_dim: CENTER_PIP_KL_DIM,
    scale: 0.088, // 449.6u -> 39.56px silhouette inside 48x48
    anchor: SVG_ORIGIN,
    solid_halo_px: 1.35,
    hollow_outline_px: [2.15, 2.55, 2.85],
};

pub struct SolitaireSpriteBank {
    pub corner: [[PaletteRole; CORNER_PIP_PIXELS]; 4],
    pub foundation: [[PaletteRole; FOUNDATION_PIP_PIXELS]; 4],
    pub center_tp: [[PaletteRole; CENTER_PIP_TP_PIXELS]; 4],
    pub center_kl: [[PaletteRole; CENTER_PIP_KL_PIXELS]; 4],
}

static SOLITAIRE_SPRITE_BANK: OnceLock<SolitaireSpriteBank> = OnceLock::new();

pub fn solitaire_sprite_bank() -> &'static SolitaireSpriteBank {
    SOLITAIRE_SPRITE_BANK.get_or_init(SolitaireSpriteBank::build)
}

fn demote_foundation_role(role: PaletteRole, is_red: bool) -> PaletteRole {
    if is_red {
        // Hollow watermark: preserve opaque `PAL_BG` interior + step `PAL_FG` contour down to `PAL_DARK`/`PAL_LIGHT`
        match role {
            PaletteRole::FillBg => PaletteRole::FillBg,
            PaletteRole::FillFg => PaletteRole::FillDark,
            PaletteRole::FillDark | PaletteRole::FillLight => PaletteRole::FillLight,
            PaletteRole::Transparent => PaletteRole::Transparent,
        }
    } else {
        // Solid watermark: step `PAL_FG` body down to `PAL_DARK` with soft `PAL_LIGHT` edge AA
        match role {
            PaletteRole::FillFg => PaletteRole::FillDark,
            PaletteRole::FillDark | PaletteRole::FillLight => PaletteRole::FillLight,
            PaletteRole::FillBg | PaletteRole::Transparent => PaletteRole::Transparent,
        }
    }
}

impl SolitaireSpriteBank {
    fn build() -> Self {
        let mut corner = [[PaletteRole::Transparent; CORNER_PIP_PIXELS]; 4];
        let mut foundation = [[PaletteRole::Transparent; FOUNDATION_PIP_PIXELS]; 4];
        let mut center_tp = [[PaletteRole::Transparent; CENTER_PIP_TP_PIXELS]; 4];
        let mut center_kl = [[PaletteRole::Transparent; CENTER_PIP_KL_PIXELS]; 4];

        for suit in Suit::ALL {
            let si = suit as usize;
            let red = suit.is_red();
            let parsed = parse_svg_silhouette(RAW_CARD_SUIT_SVGS[si]);

            let r_corner = rasterize_svg_dual_polarity(&parsed, &CORNER_SPEC);
            corner[si].copy_from_slice(if red { &r_corner.hollow } else { &r_corner.solid });

            let r_tp = rasterize_svg_dual_polarity(&parsed, &CENTER_TP_SPEC);
            center_tp[si].copy_from_slice(if red { &r_tp.hollow } else { &r_tp.solid });

            let r_kl = rasterize_svg_dual_polarity(&parsed, &CENTER_KL_SPEC);
            center_kl[si].copy_from_slice(if red { &r_kl.hollow } else { &r_kl.solid });

            let r_fnd = rasterize_svg_dual_polarity(&parsed, &FOUNDATION_SPEC);
            let fnd_src = if red { &r_fnd.hollow } else { &r_fnd.solid };
            for (dst, &role) in foundation[si].iter_mut().zip(fnd_src.iter()) {
                *dst = demote_foundation_role(role, red);
            }
        }

        Self {
            corner,
            foundation,
            center_tp,
            center_kl,
        }
    }

    #[inline]
    pub fn role_slice(&self, variant: PipVariant, suit: Suit) -> &[PaletteRole] {
        let si = suit as usize;
        match variant {
            PipVariant::Corner => &self.corner[si],
            PipVariant::Foundation => &self.foundation[si],
            PipVariant::CenterTp => &self.center_tp[si],
            PipVariant::CenterKl => &self.center_kl[si],
        }
    }

    #[inline]
    pub fn resolve_rgba(
        &self,
        variant: PipVariant,
        suit: Suit,
        theme: PluginTheme,
        out_rgba: &mut [u8],
    ) {
        resolve_roles_rgba(self.role_slice(variant, suit), theme, out_rgba);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use uipod_plugin_sdk::puzzle_kit::{rgb_to_rgba, HudAudioState, PluginCanvas};

    #[test]
    fn all_four_card_suit_svgs_loaded_unclipped_and_distinct_at_all_sizes() {
        let bank = solitaire_sprite_bank();

        for suit in Suit::ALL {
            let parsed = parse_svg_silhouette(RAW_CARD_SUIT_SVGS[suit as usize]);
            assert_eq!(parsed.view_box, [0.0, 0.0, 512.0, 512.0]);
            assert!(
                parsed.segs.len() >= 24,
                "{suit:?} SVG should flatten into smooth curve segments (got {})",
                parsed.segs.len()
            );

            for variant in PipVariant::ALL {
                let d = variant.dim() as usize;
                let grid = bank.role_slice(variant, suit);
                let non_transparent = grid
                    .iter()
                    .filter(|&&r| r != PaletteRole::Transparent)
                    .count();
                let min_expected = match variant {
                    PipVariant::Corner => 80,
                    PipVariant::Foundation => 250,
                    PipVariant::CenterTp => 350,
                    PipVariant::CenterKl => 500,
                };
                assert!(
                    non_transparent >= min_expected,
                    "{suit:?} {variant:?} unexpectedly sparse ({non_transparent} px < {min_expected})"
                );

                // 1px outer sprite perimeter must remain 100% unclipped
                for t in 0..d {
                    assert_eq!(
                        grid[t],
                        PaletteRole::Transparent,
                        "{suit:?} {variant:?} clipped top edge at x={t}"
                    );
                    assert_eq!(
                        grid[(d - 1) * d + t],
                        PaletteRole::Transparent,
                        "{suit:?} {variant:?} clipped bottom edge at x={t}"
                    );
                    assert_eq!(
                        grid[t * d],
                        PaletteRole::Transparent,
                        "{suit:?} {variant:?} clipped left edge at y={t}"
                    );
                    assert_eq!(
                        grid[t * d + (d - 1)],
                        PaletteRole::Transparent,
                        "{suit:?} {variant:?} clipped right edge at y={t}"
                    );
                }
            }
        }

        // All 6 pairs across {Spades, Hearts, Clubs, Diamonds} must be pairwise distinct at every size
        for variant in PipVariant::ALL {
            for a in 0..Suit::ALL.len() {
                for b in (a + 1)..Suit::ALL.len() {
                    assert_ne!(
                        bank.role_slice(variant, Suit::ALL[a]),
                        bank.role_slice(variant, Suit::ALL[b]),
                        "{variant:?}: {:?} and {:?} produced identical sprite masks",
                        Suit::ALL[a],
                        Suit::ALL[b]
                    );
                }
            }
        }
    }

    /// Flood-fills from the outer border through any pixel that is NOT `PaletteRole::FillFg`,
    /// proving that `FillFg` forms an unbroken closed ring around the `FillBg` interior core!
    fn assert_closed_fg_ring_around_bg_interior(
        grid: &[PaletteRole],
        dim: usize,
        label: &str,
        min_bg_pixels: usize,
    ) {
        let c0 = dim / 2 - 1;
        let c1 = dim / 2;
        for cy in [c0, c1] {
            for cx in [c0, c1] {
                assert_eq!(
                    grid[cy * dim + cx],
                    PaletteRole::FillBg,
                    "{label}: center core pixel ({cx},{cy}) must be PAL_BG"
                );
            }
        }

        let bg_count = grid.iter().filter(|&&r| r == PaletteRole::FillBg).count();
        assert!(
            bg_count >= min_bg_pixels,
            "{label}: PAL_BG interior choked ({bg_count} px < {min_bg_pixels})"
        );

        let fg_count = grid.iter().filter(|&&r| r == PaletteRole::FillFg).count();
        assert!(fg_count >= dim, "{label}: missing PAL_FG outline ({fg_count} px)");

        let mut visited = vec![false; dim * dim];
        let mut q = VecDeque::new();
        let try_push = |x: usize, y: usize, vis: &mut [bool], q: &mut VecDeque<(usize, usize)>| {
            let idx = y * dim + x;
            if !vis[idx] && grid[idx] != PaletteRole::FillFg {
                vis[idx] = true;
                q.push_back((x, y));
            }
        };
        for i in 0..dim {
            try_push(i, 0, &mut visited, &mut q);
            try_push(i, dim - 1, &mut visited, &mut q);
            try_push(0, i, &mut visited, &mut q);
            try_push(dim - 1, i, &mut visited, &mut q);
        }
        while let Some((x, y)) = q.pop_front() {
            assert_ne!(
                grid[y * dim + x],
                PaletteRole::FillBg,
                "{label}: exterior flood-fill leaked into PAL_BG interior at ({x},{y}) — broken PAL_FG outline ring!"
            );
            if x > 0 {
                try_push(x - 1, y, &mut visited, &mut q);
            }
            if x + 1 < dim {
                try_push(x + 1, y, &mut visited, &mut q);
            }
            if y > 0 {
                try_push(x, y - 1, &mut visited, &mut q);
            }
            if y + 1 < dim {
                try_push(x, y + 1, &mut visited, &mut q);
            }
        }
    }

    #[test]
    fn black_vs_red_polarity_center_and_corner_pip_non_choked_interior_and_continuous_ring() {
        let bank = solitaire_sprite_bank();

        for variant in [PipVariant::Corner, PipVariant::CenterTp, PipVariant::CenterKl] {
            let dim = variant.dim() as usize;
            let c0 = dim / 2 - 1;
            let c1 = dim / 2;

            // 1. Black suits (`Spades`, `Clubs`) -> Solid `PAL_FG` center core + `PAL_BG` separation halo
            for black_suit in [Suit::Spades, Suit::Clubs] {
                let grid = bank.role_slice(variant, black_suit);
                for cy in [c0, c1] {
                    for cx in [c0, c1] {
                        assert_eq!(
                            grid[cy * dim + cx],
                            PaletteRole::FillFg,
                            "{black_suit:?} {variant:?} center core ({cx},{cy}) must resolve to PAL_FG"
                        );
                    }
                }
                let halo_px = grid.iter().filter(|&&r| r == PaletteRole::FillBg).count();
                assert!(
                    halo_px >= dim,
                    "{black_suit:?} {variant:?} must include outer PAL_BG guard halo (got {halo_px} px)"
                );
            }

            // 2. Red suits (`Hearts`, `Diamonds`) -> Opaque `PAL_BG` interior + continuous `PAL_FG` outline ring
            let min_bg = match variant {
                PipVariant::Corner => 24,   // Proves 20x20 corner pip retains wide non-empty PAL_BG core!
                PipVariant::CenterTp => 140,
                PipVariant::CenterKl => 220,
                PipVariant::Foundation => unreachable!(),
            };
            for red_suit in [Suit::Hearts, Suit::Diamonds] {
                let grid = bank.role_slice(variant, red_suit);
                let lbl = format!("{red_suit:?} {variant:?} ({dim}x{dim})");
                assert_closed_fg_ring_around_bg_interior(grid, dim, &lbl, min_bg);
            }
        }

        // 3. Foundation watermarks (`36x36`): muted `PAL_DARK`/`PAL_LIGHT`, solid Black vs hollow Red
        let fdim = FOUNDATION_PIP_DIM as usize;
        let fc = fdim / 2;
        for black_suit in [Suit::Spades, Suit::Clubs] {
            let g = bank.role_slice(PipVariant::Foundation, black_suit);
            assert_eq!(g[fc * fdim + fc], PaletteRole::FillDark);
            assert!(g.iter().all(|&r| r != PaletteRole::FillFg));
        }
        for red_suit in [Suit::Hearts, Suit::Diamonds] {
            let g = bank.role_slice(PipVariant::Foundation, red_suit);
            assert_eq!(g[fc * fdim + fc], PaletteRole::FillBg);
            assert!(g.iter().any(|&r| r == PaletteRole::FillDark));
            assert!(g.iter().all(|&r| r != PaletteRole::FillFg));
        }
    }

    #[test]
    fn theme_inversion_swaps_sprites_and_rendered_cards_with_zero_hardcoded_grayscale() {
        let bank = solitaire_sprite_bank();
        // Distinct non-grayscale 4-shade palette so any hardcoded grey immediately fails
        let theme_a = PluginTheme {
            bg: 0xF5EBE0,  // warm cream
            fg1: 0x84A59D, // muted teal light
            fg2: 0x52796F, // slate green dark
            fg: 0x2F3E46,  // charcoal ink
        };
        // Full 4-shade ramp inversion (`PAL_BG <-> PAL_FG`, `PAL_LIGHT <-> PAL_DARK`)
        let theme_b = PluginTheme {
            bg: theme_a.fg,
            fg1: theme_a.fg2,
            fg2: theme_a.fg1,
            fg: theme_a.bg,
        };
        // Direct endpoint swap (`PAL_BG <-> PAL_FG` only)
        let theme_bg_fg_swap = PluginTheme {
            bg: theme_a.fg,
            fg1: theme_a.fg1,
            fg2: theme_a.fg2,
            fg: theme_a.bg,
        };

        let allowed_a = [
            [0, 0, 0, 0],
            rgb_to_rgba(theme_a.bg, 255),
            rgb_to_rgba(theme_a.fg1, 255),
            rgb_to_rgba(theme_a.fg2, 255),
            rgb_to_rgba(theme_a.fg, 255),
        ];

        for variant in PipVariant::ALL {
            let mut buf_a = vec![0u8; variant.rgba_len()];
            let mut buf_b = vec![0u8; variant.rgba_len()];
            let mut buf_swap = vec![0u8; variant.rgba_len()];

            for suit in Suit::ALL {
                bank.resolve_rgba(variant, suit, theme_a, &mut buf_a);
                bank.resolve_rgba(variant, suit, theme_b, &mut buf_b);
                bank.resolve_rgba(variant, suit, theme_bg_fg_swap, &mut buf_swap);

                for i in 0..variant.pixel_count() {
                    let pa: [u8; 4] = buf_a[i * 4..i * 4 + 4].try_into().unwrap();
                    let pb: [u8; 4] = buf_b[i * 4..i * 4 + 4].try_into().unwrap();
                    let ps: [u8; 4] = buf_swap[i * 4..i * 4 + 4].try_into().unwrap();
                    assert!(
                        allowed_a.contains(&pa),
                        "hardcoded non-palette color {pa:?} in {suit:?} {variant:?}"
                    );
                    let expected_pb = if pa == [0, 0, 0, 0] {
                        [0, 0, 0, 0]
                    } else if pa == allowed_a[1] {
                        allowed_a[4]
                    } else if pa == allowed_a[2] {
                        allowed_a[3]
                    } else if pa == allowed_a[3] {
                        allowed_a[2]
                    } else {
                        allowed_a[1]
                    };
                    assert_eq!(pb, expected_pb, "4-shade inversion mismatch at px {i}");

                    let expected_ps = if pa == allowed_a[1] {
                        allowed_a[4]
                    } else if pa == allowed_a[4] {
                        allowed_a[1]
                    } else {
                        pa
                    };
                    assert_eq!(ps, expected_ps, "PAL_BG<->PAL_FG swap mismatch at px {i}");
                }
            }
        }

        // Full rendered Solitaire (`Klondike Draw 3` with Waste + Foundations + Tableau & `TriPeaks`) framebuffer check
        struct FbCanvas {
            fb: Vec<u32>,
        }
        impl FbCanvas {
            fn new(clear: u32) -> Self {
                Self {
                    fb: vec![clear; 1024 * 768],
                }
            }
            fn plot(&mut self, x: i32, y: i32, rgb: u32) {
                if (0..1024).contains(&x) && (0..768).contains(&y) {
                    self.fb[(y as usize) * 1024 + (x as usize)] = rgb;
                }
            }
        }
        impl PluginCanvas for FbCanvas {
            fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, _: f32, rgb: u32) {
                let x0 = x.round().max(0.0) as usize;
                let y0 = y.round().max(0.0) as usize;
                let x1 = ((x + w).round() as usize).min(1024);
                let y1 = ((y + h).round() as usize).min(768);
                for py in y0..y1 {
                    for px in x0..x1 {
                        self.fb[py * 1024 + px] = rgb;
                    }
                }
            }
            fn stroke_rect(&mut self, x: f32, y: f32, w: f32, h: f32, _: f32, sw: f32, rgb: u32) {
                let x0 = x.round() as i32;
                let y0 = y.round() as i32;
                let x1 = (x + w).round() as i32;
                let y1 = (y + h).round() as i32;
                let t = (sw.round() as i32).max(1);
                for k in 0..t {
                    for px in x0..x1 {
                        self.plot(px, y0 + k, rgb);
                        self.plot(px, y1 - 1 - k, rgb);
                    }
                    for py in y0..y1 {
                        self.plot(x0 + k, py, rgb);
                        self.plot(x1 - 1 - k, py, rgb);
                    }
                }
            }
            fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, rgb: u32) {
                let r_i = r.ceil() as i32;
                let cx_i = cx.round() as i32;
                let cy_i = cy.round() as i32;
                for dy in -r_i..=r_i {
                    for dx in -r_i..=r_i {
                        if (dx * dx + dy * dy) as f32 <= r * r {
                            self.plot(cx_i + dx, cy_i + dy, rgb);
                        }
                    }
                }
            }
            fn draw_line(&mut self, x0: f32, y0: f32, _: f32, _: f32, _: f32, rgb: u32) {
                self.plot(x0.round() as i32, y0.round() as i32, rgb);
            }
            fn draw_text(
                &mut self,
                x: f32,
                y: f32,
                text: &str,
                font_size: f32,
                _: uipod_plugin_sdk::FontWeight,
                _: uipod_plugin_sdk::TextAlign,
                rgb: u32,
            ) -> f32 {
                self.plot(x.round() as i32, y.round() as i32, rgb);
                (text.len() as f32) * font_size * 0.5
            }
            fn measure_text(
                &mut self,
                text: &str,
                font_size: f32,
                _: uipod_plugin_sdk::FontWeight,
            ) -> f32 {
                (text.len() as f32) * font_size * 0.5
            }
            fn draw_rgba_image(
                &mut self,
                _: u64,
                src_w: u32,
                src_h: u32,
                rgba: &[u8],
                dst_x: f32,
                dst_y: f32,
                dst_w: f32,
                dst_h: f32,
                _: f32,
            ) {
                let dw = dst_w.round() as usize;
                let dh = dst_h.round() as usize;
                let ox = dst_x.round() as i32;
                let oy = dst_y.round() as i32;
                for dy in 0..dh {
                    let sy = (dy * (src_h as usize)) / dh;
                    for dx in 0..dw {
                        let sx = (dx * (src_w as usize)) / dw;
                        let off = (sy * (src_w as usize) + sx) * 4;
                        if rgba[off + 3] != 0 {
                            self.plot(
                                ox + (dx as i32),
                                oy + (dy as i32),
                                ((rgba[off] as u32) << 16)
                                    | ((rgba[off + 1] as u32) << 8)
                                    | (rgba[off + 2] as u32),
                            );
                        }
                    }
                }
            }
        }

        let invert_rgb = |rgb: u32| -> u32 {
            if rgb == theme_a.bg {
                theme_a.fg
            } else if rgb == theme_a.fg1 {
                theme_a.fg2
            } else if rgb == theme_a.fg2 {
                theme_a.fg1
            } else if rgb == theme_a.fg {
                theme_a.bg
            } else {
                panic!("unexpected hardcoded RGB color 0x{rgb:06X}");
            }
        };

        for mode in [crate::SolitaireMode::KlondikeDraw3, crate::SolitaireMode::TriPeaks] {
            let mut suite = crate::SolitaireSuite::new(2026);
            suite.start_mode(mode, 7);
            if mode == crate::SolitaireMode::KlondikeDraw3 {
                suite.klondike.cursor = crate::klondike::KlondikeCursor::Top(0);
                let _ = suite.step(0, uipod_plugin_sdk::btn::A, false, 1);
                // Also populate one foundation card (`A♥`) while leaving 3 foundations empty for watermark coverage
                suite.klondike.foundations[Suit::Hearts as usize]
                    .push(crate::cards::Card::new(Suit::Hearts, 1));
            }

            let mut cache = crate::render::SolitaireRenderCache::default();
            let audio = HudAudioState::default();
            let mut c_a = FbCanvas::new(theme_a.bg);
            suite.render(&mut c_a, theme_a, &audio, &mut cache, 0, false);
            let mut c_b = FbCanvas::new(theme_b.bg);
            suite.render(&mut c_b, theme_b, &audio, &mut cache, 0, false);

            for i in 0..(1024 * 768) {
                assert_eq!(
                    c_b.fb[i],
                    invert_rgb(c_a.fb[i]),
                    "{mode:?}: pixel {i} failed clean 4-shade theme inversion"
                );
            }
        }
    }
}
