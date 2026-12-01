//! Canonical SVG silhouette bank for `Chess` (`Шахи`), powered by the shared
//! `uipod_plugin_sdk::svg_sprite` `4x` supersampled flood-fill + 4-shade `PaletteRole` pipeline
//! generated directly from `assets/icons/chess_{king,queen,rook,bishop,knight,pawn}.svg`.

use std::sync::OnceLock;

use uipod_plugin_sdk::svg_sprite::{
    parse_svg_silhouette, rasterize_svg_dual_polarity, resolve_roles_rgba, SvgAnchor,
    SvgPolaritySpec,
};
pub use uipod_plugin_sdk::svg_sprite::{
    FillRule, PaletteRole, ParsedSvgSilhouette as ParsedChessSvg, SubRegion,
};
use uipod_plugin_sdk::PluginTheme;

use crate::board::{Color, PieceKind};

pub const SPRITE_DIM: u32 = 64;
pub const SPRITE_PIXELS: usize = (SPRITE_DIM * SPRITE_DIM) as usize;
pub const SPRITE_RGBA_LEN: usize = SPRITE_PIXELS * 4;

const CHESS_RASTER_SPEC: SvgPolaritySpec = SvgPolaritySpec {
    sprite_dim: SPRITE_DIM,
    scale: 2.55, // 21u -> 53.55px (~79%-85% of 68px square with contour, >=3.3px safe margin)
    anchor: SvgAnchor::Baseline { baseline_y: 59.0 },
    solid_halo_px: 1.85,
    hollow_outline_px: [1.95, 2.35, 2.60],
};

pub const RAW_CHESS_SVGS: [&str; 6] = [
    include_str!("../../../assets/icons/chess_pawn.svg"),
    include_str!("../../../assets/icons/chess_knight.svg"),
    include_str!("../../../assets/icons/chess_bishop.svg"),
    include_str!("../../../assets/icons/chess_rook.svg"),
    include_str!("../../../assets/icons/chess_queen.svg"),
    include_str!("../../../assets/icons/chess_king.svg"),
];

#[inline]
pub fn parse_chess_svg(svg: &str) -> ParsedChessSvg {
    parse_svg_silhouette(svg)
}

pub struct ChessSpriteBank {
    /// `[color: 0=White, 1=Black][kind: 0..6][y * 64 + x]`
    pub roles: [[[PaletteRole; SPRITE_PIXELS]; 6]; 2],
    /// Count of `SubRegion::InteriorHole` `4x` subpixels per `PieceKind` (`> 0` for `Bishop`).
    pub interior_hole_subpixels: [usize; 6],
}

static SPRITE_BANK: OnceLock<ChessSpriteBank> = OnceLock::new();

pub fn sprite_bank() -> &'static ChessSpriteBank {
    SPRITE_BANK.get_or_init(ChessSpriteBank::build)
}

impl ChessSpriteBank {
    fn build() -> Self {
        let mut roles = [[[PaletteRole::Transparent; SPRITE_PIXELS]; 6]; 2];
        let mut interior_hole_subpixels = [0usize; 6];

        for kind_idx in 0..6 {
            let parsed = parse_chess_svg(RAW_CHESS_SVGS[kind_idx]);
            let ras = rasterize_svg_dual_polarity(&parsed, &CHESS_RASTER_SPEC);
            roles[Color::White as usize][kind_idx].copy_from_slice(&ras.hollow);
            roles[Color::Black as usize][kind_idx].copy_from_slice(&ras.solid);
            interior_hole_subpixels[kind_idx] = ras.interior_hole_subpixels;
        }

        Self {
            roles,
            interior_hole_subpixels,
        }
    }

    #[inline]
    pub fn role_grid(&self, color: Color, kind: PieceKind) -> &[PaletteRole; SPRITE_PIXELS] {
        &self.roles[color as usize][kind as usize]
    }

    /// Resolves cached semantic `PaletteRole` codes into an `RGBA8` buffer for active `theme`.
    #[inline]
    pub fn resolve_rgba(
        &self,
        color: Color,
        kind: PieceKind,
        theme: PluginTheme,
        out_rgba: &mut [u8],
    ) {
        resolve_roles_rgba(self.role_grid(color, kind), theme, out_rgba);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uipod_plugin_sdk::puzzle_kit::{build_bayer_rgba, rgb_to_rgba};

    const ALL_KINDS: [PieceKind; 6] = [
        PieceKind::Pawn,
        PieceKind::Knight,
        PieceKind::Bishop,
        PieceKind::Rook,
        PieceKind::Queen,
        PieceKind::King,
    ];

    fn composite_onto_square(sprite_rgba: &[u8], sq_rgba_68: &[u8], off_xy: usize) -> Vec<[u8; 3]> {
        let sq_dim = 68usize;
        let sp_dim = SPRITE_DIM as usize;
        let mut fb = vec![[0u8; 3]; sq_dim * sq_dim];
        for y in 0..sq_dim {
            for x in 0..sq_dim {
                let so = (y * sq_dim + x) * 4;
                fb[y * sq_dim + x] = [sq_rgba_68[so], sq_rgba_68[so + 1], sq_rgba_68[so + 2]];
            }
        }
        for py in 0..sp_dim {
            for px in 0..sp_dim {
                let off = (py * sp_dim + px) * 4;
                if sprite_rgba[off + 3] != 0 {
                    let dx = off_xy + px;
                    let dy = off_xy + py;
                    fb[dy * sq_dim + dx] = [
                        sprite_rgba[off],
                        sprite_rgba[off + 1],
                        sprite_rgba[off + 2],
                    ];
                }
            }
        }
        fb
    }

    #[test]
    fn all_six_chess_svgs_parsed_non_empty_unclipped_and_distinct() {
        let bank = sprite_bank();
        for (i, &kind) in ALL_KINDS.iter().enumerate() {
            let parsed = parse_chess_svg(RAW_CHESS_SVGS[i]);
            assert_eq!(parsed.view_box, [0.0, 0.0, 24.0, 24.0]);
            assert!(!parsed.segs.is_empty(), "{kind:?} must yield SVG path segments");

            for color in [Color::White, Color::Black] {
                let grid = bank.role_grid(color, kind);
                let non_transparent = grid
                    .iter()
                    .filter(|&&r| r != PaletteRole::Transparent)
                    .count();
                assert!(
                    non_transparent > 600,
                    "{color:?} {kind:?} mask unexpectedly sparse ({non_transparent} px)"
                );

                // Verify outer ~3px margin: 1px sprite perimeter never clips any stroke or halo
                let d = SPRITE_DIM as usize;
                for t in 0..d {
                    assert_eq!(grid[t], PaletteRole::Transparent, "{color:?} {kind:?} clipped top");
                    assert_eq!(
                        grid[(d - 1) * d + t],
                        PaletteRole::Transparent,
                        "{color:?} {kind:?} clipped bottom"
                    );
                    assert_eq!(
                        grid[t * d],
                        PaletteRole::Transparent,
                        "{color:?} {kind:?} clipped left"
                    );
                    assert_eq!(
                        grid[t * d + (d - 1)],
                        PaletteRole::Transparent,
                        "{color:?} {kind:?} clipped right"
                    );
                }
            }
        }

        // All 15 pairs across the 6 piece types must produce distinct silhouettes for both colors
        for color in [Color::White, Color::Black] {
            for a in 0..ALL_KINDS.len() {
                for b in (a + 1)..ALL_KINDS.len() {
                    assert_ne!(
                        bank.role_grid(color, ALL_KINDS[a]),
                        bank.role_grid(color, ALL_KINDS[b]),
                        "{color:?} {:?} and {:?} produced identical masks",
                        ALL_KINDS[a],
                        ALL_KINDS[b]
                    );
                }
            }
        }
    }

    #[test]
    fn bishop_white_and_black_polarity_interior_cutout_and_square_contrast() {
        let bank = sprite_bank();
        assert!(
            bank.interior_hole_subpixels[PieceKind::Bishop as usize] >= 100,
            "Bishop mitre circular cutout must be classified as enclosed InteriorHole"
        );

        let dim = SPRITE_DIM as usize;
        // SVG `(12, 7)` mitre hole center -> `(32, 59.0 - (22.0 - 7.0) * 2.55) = (32, 20.75)` -> pixel `(32, 20)`
        let hole_idx = 20 * dim + 32;
        // SVG `(12, 15)` lower body core -> `(32, 59.0 - (22.0 - 15.0) * 2.55) = (32, 41.15)` -> pixel `(32, 41)`
        let body_idx = 41 * dim + 32;
        // SVG `(12, 22)` base sits at `y = 59.0`; `y = 60` (`cy = 60.5`, `d_ext = 1.5px`) is inside the outer halo/outline!
        let outer_border_idx = 60 * dim + 32;

        let black_bishop = bank.role_grid(Color::Black, PieceKind::Bishop);
        assert_eq!(black_bishop[body_idx], PaletteRole::FillFg, "Black Bishop body core must be PAL_FG");
        assert_eq!(
            black_bishop[hole_idx],
            PaletteRole::FillBg,
            "Black Bishop enclosed mitre cutout must be opaque PAL_BG"
        );
        assert_eq!(
            black_bishop[outer_border_idx],
            PaletteRole::FillBg,
            "Black Bishop outer border halo must be PAL_BG"
        );

        let white_bishop = bank.role_grid(Color::White, PieceKind::Bishop);
        assert_eq!(white_bishop[body_idx], PaletteRole::FillBg, "White Bishop body core must be PAL_BG");
        assert_eq!(
            white_bishop[hole_idx],
            PaletteRole::FillFg,
            "White Bishop enclosed mitre cutout must invert to PAL_FG"
        );
        assert_eq!(
            white_bishop[outer_border_idx],
            PaletteRole::FillFg,
            "White Bishop outer outline must be PAL_FG"
        );

        // Verify King top cross (`x=12, y=2.5` -> `(32, 9)`) preserves opaque PAL_BG body on White King
        let white_king = bank.role_grid(Color::White, PieceKind::King);
        assert_eq!(
            white_king[9 * dim + 32],
            PaletteRole::FillBg,
            "White King top cross must preserve PAL_BG body without erosion"
        );

        // Blit contrast verification onto solid `PAL_BG` light square & dithered dark squares
        let theme = PluginTheme {
            bg: 0xD6D8D5,
            fg1: 0xA8A8A8,
            fg2: 0x595959,
            fg: 0x3C3637,
        };
        let mut white_rgba = vec![0u8; SPRITE_RGBA_LEN];
        let mut black_rgba = vec![0u8; SPRITE_RGBA_LEN];
        bank.resolve_rgba(Color::White, PieceKind::Bishop, theme, &mut white_rgba);
        bank.resolve_rgba(Color::Black, PieceKind::Bishop, theme, &mut black_rgba);

        let mut light_sq = Vec::new();
        build_bayer_rgba(&mut light_sq, 68, 68, theme.bg, theme.bg, 0, 255);
        let mut dark_sq_bg_dark = Vec::new();
        build_bayer_rgba(&mut dark_sq_bg_dark, 68, 68, theme.bg, theme.fg2, 8, 255);
        let mut dark_sq_fg_dark = Vec::new();
        build_bayer_rgba(&mut dark_sq_fg_dark, 68, 68, theme.fg, theme.fg2, 8, 255);

        let bg_rgb = [0xD6, 0xD8, 0xD5];
        let fg_rgb = [0x3C, 0x36, 0x37];

        // White Bishop on `PAL_BG` light square: outline & mitre hole stand out in `PAL_FG` != `PAL_BG`
        let wb_light = composite_onto_square(&white_rgba, &light_sq, 2);
        assert_eq!(wb_light[(2 + 41) * 68 + (2 + 32)], bg_rgb);
        assert_eq!(wb_light[(2 + 20) * 68 + (2 + 32)], fg_rgb);
        assert_eq!(wb_light[(2 + 60) * 68 + (2 + 32)], fg_rgb);
        assert!(wb_light.iter().filter(|&&px| px != bg_rgb).count() > 250);

        // Black Bishop on `PAL_BG` light square AND dithered `PAL_FG`/`PAL_DARK` + `PAL_BG`/`PAL_DARK` dark squares
        let bb_light = composite_onto_square(&black_rgba, &light_sq, 2);
        assert_eq!(bb_light[(2 + 41) * 68 + (2 + 32)], fg_rgb);
        assert_eq!(bb_light[(2 + 20) * 68 + (2 + 32)], bg_rgb);

        for dark_sq in [&dark_sq_bg_dark, &dark_sq_fg_dark] {
            let bb_dark = composite_onto_square(&black_rgba, dark_sq, 2);
            assert_eq!(bb_dark[(2 + 41) * 68 + (2 + 32)], fg_rgb);
            assert_eq!(
                bb_dark[(2 + 20) * 68 + (2 + 32)],
                bg_rgb,
                "Black Bishop mitre hole must be solid PAL_BG with zero checkerboard leak"
            );
            assert_eq!(
                bb_dark[(2 + 60) * 68 + (2 + 32)],
                bg_rgb,
                "Black Bishop outer halo must separate body from dark square"
            );
        }
    }

    #[test]
    fn theme_inversion_swaps_framebuffer_cleanly_with_zero_hardcoded_grayscale() {
        let bank = sprite_bank();
        // Deliberately vivid non-grayscale 4-shade palette so any hardcoded grey byte fails immediately
        let theme_a = PluginTheme {
            bg: 0xF2E8CF,  // warm parchment
            fg1: 0xA7C957, // sage light
            fg2: 0x386641, // forest dark
            fg: 0x1B263B,  // deep navy
        };
        let theme_b = PluginTheme {
            bg: theme_a.fg,
            fg1: theme_a.fg2,
            fg2: theme_a.fg1,
            fg: theme_a.bg,
        };

        let allowed_a = [
            [0, 0, 0, 0],
            rgb_to_rgba(theme_a.bg, 255),
            rgb_to_rgba(theme_a.fg1, 255),
            rgb_to_rgba(theme_a.fg2, 255),
            rgb_to_rgba(theme_a.fg, 255),
        ];

        let mut buf_a = vec![0u8; SPRITE_RGBA_LEN];
        let mut buf_b = vec![0u8; SPRITE_RGBA_LEN];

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

        for color in [Color::White, Color::Black] {
            for kind in ALL_KINDS {
                bank.resolve_rgba(color, kind, theme_a, &mut buf_a);
                bank.resolve_rgba(color, kind, theme_b, &mut buf_b);

                for i in 0..SPRITE_PIXELS {
                    let pa: [u8; 4] = buf_a[i * 4..i * 4 + 4].try_into().unwrap();
                    let pb: [u8; 4] = buf_b[i * 4..i * 4 + 4].try_into().unwrap();
                    assert!(
                        allowed_a.contains(&pa),
                        "hardcoded non-palette color {pa:?} found in {color:?} {kind:?}"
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
                    assert_eq!(
                        pb, expected_pb,
                        "theme inversion mismatch at pixel {i} of {color:?} {kind:?}"
                    );
                }
            }
        }

        // Full rendered Chess framebuffer check through `ChessApp::render`
        struct FbCanvas {
            fb: Vec<u32>,
        }
        impl FbCanvas {
            fn new(clear: u32) -> Self {
                Self {
                    fb: vec![clear; 1024 * 768],
                }
            }
        }
        impl uipod_plugin_sdk::puzzle_kit::PluginCanvas for FbCanvas {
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
            fn stroke_rect(&mut self, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32, _: u32) {}
            fn fill_circle(&mut self, _: f32, _: f32, _: f32, _: u32) {}
            fn draw_line(&mut self, _: f32, _: f32, _: f32, _: f32, _: f32, _: u32) {}
            fn draw_text(
                &mut self,
                _: f32,
                _: f32,
                text: &str,
                font_size: f32,
                _: uipod_plugin_sdk::FontWeight,
                _: uipod_plugin_sdk::TextAlign,
                _: u32,
            ) -> f32 {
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
                let ox = dst_x.round() as usize;
                let oy = dst_y.round() as usize;
                for dy in 0..dh {
                    let sy = (dy * (src_h as usize)) / dh;
                    for dx in 0..dw {
                        let sx = (dx * (src_w as usize)) / dw;
                        let off = (sy * (src_w as usize) + sx) * 4;
                        if rgba[off + 3] != 0 {
                            let px = ox + dx;
                            let py = oy + dy;
                            if px < 1024 && py < 768 {
                                self.fb[py * 1024 + px] = ((rgba[off] as u32) << 16)
                                    | ((rgba[off + 1] as u32) << 8)
                                    | (rgba[off + 2] as u32);
                            }
                        }
                    }
                }
            }
        }

        let app = crate::ChessApp::new(2026);
        let mut cache = crate::render::ChessRenderCache::default();
        let audio = uipod_plugin_sdk::puzzle_kit::HudAudioState::default();
        let mut c_a = FbCanvas::new(theme_a.bg);
        app.render(&mut c_a, theme_a, &audio, &mut cache, 0, false);
        let mut c_b = FbCanvas::new(theme_b.bg);
        app.render(&mut c_b, theme_b, &audio, &mut cache, 0, false);

        for i in 0..(1024 * 768) {
            assert_eq!(c_b.fb[i], invert_rgb(c_a.fb[i]), "fb pixel {i} failed theme inversion");
        }
    }
}
