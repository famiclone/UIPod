//! Declarative `MahjongLayoutSpec` and high-contrast 4-shade `1024x768` 3D tile renderer:
//! - Crisp 3D stacked bevels + drop shadows (`z = 0..=4`)
//! - Bright free tiles (`t.bg` + `t.fg`) vs Bayer-dithered blocked tiles so playable edges pop
//! - Distinct vector suit art + top-left micro-badges (`1..9`+pip, `E/S/W/N`, `D1..D3`, `FL`, `SN`)
//! - Pair-match pop animation, non-intrusive `No Moves Left` banner, and shared
//!   `uipod_plugin_sdk::puzzle_kit::draw_modal_menu` overlay.

use uipod_plugin_sdk::puzzle_kit::{
    build_bayer_rgba, draw_hud_footer, draw_hud_header, fmt_clock_sec, theme_hash, HudAudioState,
    PluginCanvas, HUD_LAYOUT,
};
use uipod_plugin_sdk::{FontWeight, PluginTheme, TextAlign};

use crate::layouts::{TileCoord, TILE_COUNT};
use crate::solver::{compute_free_mask, SuitVisual, TileKind};
use crate::MahjongApp;

pub struct MahjongLayoutSpec {
    pub board_origin_x: f32,
    pub board_origin_y: f32,
    pub half_w: f32,
    pub half_h: f32,
    pub tile_w: f32,
    pub tile_h: f32,
    pub layer_shift_x: f32,
    pub layer_shift_y: f32,
    pub bevel_dx: f32,
    pub bevel_dy: f32,
    pub shadow_dx: f32,
    pub shadow_dy: f32,
    pub tile_radius: f32,
    pub badge_fsz: f32,
    pub banner_h: f32,
}

pub const LAYOUT: MahjongLayoutSpec = MahjongLayoutSpec {
    board_origin_x: 54.0,
    board_origin_y: HUD_LAYOUT.playfield_top + 34.0,
    half_w: 30.0,
    half_h: 37.0,
    tile_w: 58.0,
    tile_h: 72.0,
    layer_shift_x: -5.0,
    layer_shift_y: -5.0,
    bevel_dx: 5.0,
    bevel_dy: 5.5,
    shadow_dx: 8.0,
    shadow_dy: 8.0,
    tile_radius: 6.0,
    badge_fsz: 13.5,
    banner_h: 36.0,
};

impl MahjongLayoutSpec {
    #[inline]
    pub fn tile_screen_xy(&self, c: TileCoord) -> (f32, f32) {
        let x = self.board_origin_x + (c.x as f32) * self.half_w + (c.z as f32) * self.layer_shift_x;
        let y = self.board_origin_y + (c.y as f32) * self.half_h + (c.z as f32) * self.layer_shift_y;
        (x, y)
    }
}

pub struct MahjongRenderCache {
    theme_key: u64,
    blocked_face_rgba: Vec<u8>,
    shadow_tile_rgba: Vec<u8>,
    pub modal_shadow: (u64, u32, u32, Vec<u8>),
}

impl Default for MahjongRenderCache {
    fn default() -> Self {
        Self {
            theme_key: 0,
            blocked_face_rgba: Vec::new(),
            shadow_tile_rgba: Vec::new(),
            modal_shadow: (0, 0, 0, Vec::new()),
        }
    }
}

impl MahjongRenderCache {
    fn ensure_theme(&mut self, t: PluginTheme) {
        let th = theme_hash(t);
        if self.theme_key == th && !self.blocked_face_rgba.is_empty() {
            return;
        }
        self.theme_key = th;
        build_bayer_rgba(&mut self.blocked_face_rgba, 28, 36, t.bg, t.fg1, 9, 255);
        build_bayer_rgba(&mut self.shadow_tile_rgba, 28, 36, t.bg, t.fg, 10, 255);
    }
}

pub fn render_mahjong_app(
    c: &mut dyn PluginCanvas,
    t: PluginTheme,
    app: &MahjongApp,
    audio: &HudAudioState,
    cache: &mut MahjongRenderCache,
    now_ms: u64,
    uk: bool,
) {
    cache.ensure_theme(t);
    let l = &LAYOUT;

    c.fill_rect(0.0, 0.0, HUD_LAYOUT.screen_w, HUD_LAYOUT.screen_h, 0.0, t.bg);

    let title = if uk { "МАДЖОНГ" } else { "MAHJONG" };
    let badge = app.layout.title(uk);
    let rem = app.remaining_count();
    let open_cnt = app.open_pairs.len();
    let clock = fmt_clock_sec(app.elapsed_sec);
    let stats = if uk {
        format!("Плитки: {rem} • Пари: {open_cnt} • {clock}")
    } else {
        format!("Tiles: {rem} • Open: {open_cnt} • {clock}")
    };
    draw_hud_header(c, t, title, badge, audio, &stats, now_ms, uk);

    let free_mask = compute_free_mask(&app.coords, &app.present);
    let blocked_key = 0x4D4A_424C_0000_0000 ^ cache.theme_key;
    let shadow_key = 0x4D4A_5348_0000_0000 ^ cache.theme_key;

    let hinted_pair = app.current_hint_pair();

    // ---- 1. 3D Stacked Tiles (`coords` are pre-sorted `(z ASC, y ASC, x ASC)`) ----
    for idx in 0..TILE_COUNT {
        if !app.present[idx] {
            continue;
        }
        let tc = app.coords[idx];
        let (tx, ty) = l.tile_screen_xy(tc);
        let tw = l.tile_w;
        let th = l.tile_h;
        let is_free = free_mask[idx];
        let is_selected = app.selected_slot == Some(idx);
        let is_cursor = !app.solved && app.active_game && app.cursor_slot == idx && is_free;
        let is_hint = hinted_pair
            .map(|(a, b)| idx == a || idx == b)
            .unwrap_or(false);

        // Drop shadow on elevated / base tiles
        if tc.z > 0 {
            c.draw_rgba_image(
                shadow_key,
                28,
                36,
                &cache.shadow_tile_rgba,
                tx + l.shadow_dx,
                ty + l.shadow_dy,
                tw,
                th,
                l.tile_radius,
            );
        }

        // 3D extruded tile body (bottom-right & bottom-left bevel skirt)
        let bx = tx + l.bevel_dx;
        let by = ty + l.bevel_dy;
        c.fill_rect(bx, by, tw, th, l.tile_radius, t.fg2);
        c.stroke_rect(bx, by, tw, th, l.tile_radius, 1.8, t.fg);
        // Side bevel corner crease lines connecting face corners to base slab
        c.draw_line(
            tx + tw - 2.0,
            ty + th - 2.0,
            bx + tw - 2.0,
            by + th - 2.0,
            1.6,
            t.fg,
        );
        c.draw_line(tx + 3.0, ty + th - 1.5, bx + 3.0, by + th - 1.5, 1.5, t.fg);

        // Tile top face: bright for Free, inverted for Selected, shaded Bayer dither for Blocked
        if is_selected {
            c.fill_rect(tx, ty, tw, th, l.tile_radius, t.fg);
            c.stroke_rect(tx, ty, tw, th, l.tile_radius, 2.8, t.fg);
            c.stroke_rect(tx + 3.0, ty + 3.0, tw - 6.0, th - 6.0, l.tile_radius - 2.0, 1.5, t.bg);
        } else if is_free {
            c.fill_rect(tx, ty, tw, th, l.tile_radius, t.bg);
            // Crisp top/left specular highlight rim so free tiles pop off blocked stacks
            c.draw_line(tx + 4.0, ty + 2.0, tx + tw - 4.0, ty + 2.0, 1.5, t.bg);
            c.stroke_rect(tx, ty, tw, th, l.tile_radius, 2.2, t.fg);
        } else {
            c.draw_rgba_image(
                blocked_key,
                28,
                36,
                &cache.blocked_face_rgba,
                tx,
                ty,
                tw,
                th,
                l.tile_radius,
            );
            c.stroke_rect(tx, ty, tw, th, l.tile_radius, 1.6, t.fg2);
        }

        // Layer elevation ticks on top-right edge (`1..=4` dots for `z = 1..=4`)
        if tc.z > 0 {
            let dot_col = if is_selected {
                t.bg
            } else if is_free {
                t.fg2
            } else {
                t.fg2
            };
            for lz in 0..(tc.z as usize).min(4) {
                let dx = tx + tw - 7.0 - (lz as f32) * 5.0;
                c.fill_circle(dx, ty + 8.0, 1.7, dot_col);
            }
        }

        // Draw top-left micro-badge + suit artwork
        let ink = if is_selected {
            t.bg
        } else if is_free {
            t.fg
        } else {
            t.fg2
        };
        let accent = if is_selected {
            t.fg1
        } else if is_free {
            t.fg2
        } else {
            t.fg2
        };
        let face_bg = if is_selected { t.fg } else { t.bg };

        draw_tile_face_glyphs(c, app.tiles[idx], tx, ty, tw, th, ink, accent, face_bg, is_free || is_selected);

        // Cycle Pair Hint indicator
        if is_hint && !is_selected {
            c.stroke_rect(tx - 2.0, ty - 2.0, tw + 4.0, th + 4.0, l.tile_radius + 2.0, 3.5, t.fg);
            c.fill_rect(tx + tw - 18.0, ty + 2.0, 16.0, 15.0, 4.0, t.fg);
            c.draw_text(
                tx + tw - 10.0,
                ty + 9.5,
                "★",
                11.0,
                FontWeight::Bold,
                TextAlign::Center,
                t.bg,
            );
        }

        // Active D-Pad Cursor frame (drawn cleanly around current free tile)
        if is_cursor {
            c.stroke_rect(
                tx - 3.0,
                ty - 3.0,
                tw + 6.0,
                th + 6.0,
                l.tile_radius + 3.0,
                4.0,
                t.fg,
            );
            c.stroke_rect(
                tx + 1.5,
                ty + 1.5,
                tw - 3.0,
                th - 3.0,
                l.tile_radius - 1.0,
                2.0,
                if is_selected { t.bg } else { t.fg },
            );
        }
    }

    // ---- 2. Brief Pair-Clear Pop Animation ----
    if let Some(ref pop) = app.pop_anim {
        let prog = (1.0 - (pop.rem_ms as f32 / 190.0)).clamp(0.0, 1.0);
        let expand = prog * 10.0;
        for tc in [pop.coord_a, pop.coord_b] {
            let (px, py) = l.tile_screen_xy(tc);
            c.stroke_rect(
                px - expand,
                py - expand,
                l.tile_w + expand * 2.0,
                l.tile_h + expand * 2.0,
                l.tile_radius + 3.0,
                2.5 * (1.0 - prog * 0.5),
                t.fg,
            );
        }
    }

    // ---- 3. Non-Intrusive Status Banner (`No Moves Left` or `Board Cleared!`) ----
    if app.active_game && !app.menu_open {
        if app.solved {
            let msg = if uk {
                format!(
                    "ДОШКУ ОЧИЩЕНО! Час: {}  •  A / START / B : Меню",
                    fmt_clock_sec(app.elapsed_sec)
                )
            } else {
                format!(
                    "BOARD CLEARED! Time: {}  •  A / START / B : Menu",
                    fmt_clock_sec(app.elapsed_sec)
                )
            };
            let bw = 640.0;
            let bx = (HUD_LAYOUT.screen_w - bw) * 0.5;
            let by = (HUD_LAYOUT.screen_h - 68.0) * 0.5;
            c.fill_rect(bx, by, bw, 68.0, 10.0, t.fg);
            c.stroke_rect(bx, by, bw, 68.0, 10.0, 3.0, t.bg);
            c.draw_text(
                bx + bw * 0.5,
                by + 34.0,
                &msg,
                21.0,
                FontWeight::Bold,
                TextAlign::Center,
                t.bg,
            );
        } else if open_cnt == 0 && rem > 0 {
            let banner = if uk {
                "Немає доступних пар — Y: Скасувати · R1: Перемішати"
            } else {
                "No Moves Left — Y: Undo · R1: Shuffle"
            };
            let bw = 590.0;
            let bx = (HUD_LAYOUT.screen_w - bw) * 0.5;
            let by = HUD_LAYOUT.playfield_bottom - l.banner_h - 6.0;
            c.fill_rect(bx, by, bw, l.banner_h, 8.0, t.fg);
            c.draw_text(
                bx + bw * 0.5,
                by + l.banner_h * 0.5,
                banner,
                18.0,
                FontWeight::Bold,
                TextAlign::Center,
                t.bg,
            );
        }
    }

    // Footer Legend
    let footer = if uk {
        "Хрестовина: Вільні плитки • A: Вибір/Пара • B: Скинути/Меню • X: Підказка • Y/L1: Undo • R1: Перемішати"
    } else {
        "D-Pad: Free Tiles • A: Select/Match • B: Deselect/Menu • X: Hint • Y/L1: Undo • R1: Shuffle"
    };
    draw_hud_footer(c, t, footer);
}

#[allow(clippy::too_many_arguments)]
fn draw_tile_face_glyphs(
    c: &mut dyn PluginCanvas,
    kind: TileKind,
    tx: f32,
    ty: f32,
    tw: f32,
    th: f32,
    ink: u32,
    accent: u32,
    face_bg: u32,
    crisp: bool,
) {
    // 1. Top-Left Micro-Badge (`1..9`+suit, `E/S/W/N`, `D1/D2/D3`, `FL`, `SN`)
    let badge = kind.micro_badge();
    c.draw_text(
        tx + 6.0,
        ty + 11.5,
        badge,
        LAYOUT.badge_fsz,
        if crisp {
            FontWeight::Bold
        } else {
            FontWeight::SemiBold
        },
        TextAlign::Left,
        ink,
    );

    // Artwork bounding box (`y = ty + 22 .. ty + th - 6`)
    let ax = tx + 8.0;
    let ay = ty + 23.0;
    let aw = tw - 16.0;
    let ah = th - 30.0;
    let acx = ax + aw * 0.5;
    let acy = ay + ah * 0.5;

    match kind.visual() {
        SuitVisual::Dots(rank) => draw_dots_art(c, rank, ax, ay, aw, ah, ink, accent, face_bg),
        SuitVisual::Bamboo(rank) => draw_bamboo_art(c, rank, ax, ay, aw, ah, ink, accent),
        SuitVisual::Characters(rank) => draw_char_art(c, rank, acx, acy, aw, ah, ink, accent),
        SuitVisual::Wind(w) => {
            let (ltr, arrow) = match w {
                0 => ("E", "►"),
                1 => ("S", "▼"),
                2 => ("W", "◄"),
                _ => ("N", "▲"),
            };
            c.stroke_rect(acx - 16.0, acy - 16.0, 32.0, 32.0, 6.0, 2.0, accent);
            c.draw_text(acx, acy - 4.0, ltr, 20.0, FontWeight::Bold, TextAlign::Center, ink);
            c.draw_text(acx, acy + 11.0, arrow, 11.0, FontWeight::Bold, TextAlign::Center, accent);
        }
        SuitVisual::Dragon(d) => match d {
            0 => {
                // Red Dragon (`Chun` — central框 + vertical lance)
                c.stroke_rect(acx - 14.0, acy - 8.0, 28.0, 16.0, 2.0, 2.4, ink);
                c.draw_line(acx, acy - 17.0, acx, acy + 17.0, 2.8, ink);
            }
            1 => {
                // Green Dragon (`Fa` — twin chevron crest)
                c.fill_rect(acx - 15.0, acy - 14.0, 30.0, 28.0, 5.0, ink);
                c.draw_text(acx, acy, "發", 19.0, FontWeight::Bold, TextAlign::Center, face_bg);
            }
            _ => {
                // White Dragon (`Bai` — classic ornate double-framed hollow tablet)
                c.stroke_rect(acx - 15.0, acy - 16.0, 30.0, 32.0, 4.0, 2.4, ink);
                c.stroke_rect(acx - 10.0, acy - 11.0, 20.0, 22.0, 2.0, 1.5, accent);
            }
        },
        SuitVisual::Flower(sub) => {
            // 5-petal blossom + sub-index pip so wildcard Flower family is unmistakable
            let r_pet = 5.2;
            for &(ox, oy) in &[
                (0.0, -7.5),
                (7.2, -2.3),
                (4.4, 6.2),
                (-4.4, 6.2),
                (-7.2, -2.3),
            ] {
                c.fill_circle(acx + ox, acy + oy, r_pet, ink);
            }
            c.fill_circle(acx, acy, 4.2, face_bg);
            c.fill_circle(acx, acy, 2.0, accent);
            let s = sub.to_string();
            c.draw_text(tx + tw - 8.0, ty + 11.5, &s, 11.0, FontWeight::SemiBold, TextAlign::Right, accent);
        }
        SuitVisual::Season(sub) => {
            // 8-ray sun/season star emblem + sub-index
            c.draw_line(acx - 12.0, acy, acx + 12.0, acy, 2.2, ink);
            c.draw_line(acx, acy - 12.0, acx, acy + 12.0, 2.2, ink);
            c.draw_line(acx - 8.5, acy - 8.5, acx + 8.5, acy + 8.5, 2.0, accent);
            c.draw_line(acx + 8.5, acy - 8.5, acx - 8.5, acy + 8.5, 2.0, accent);
            c.fill_circle(acx, acy, 5.5, ink);
            c.fill_circle(acx, acy, 2.5, face_bg);
            let s = sub.to_string();
            c.draw_text(tx + tw - 8.0, ty + 11.5, &s, 11.0, FontWeight::SemiBold, TextAlign::Right, accent);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_dots_art(
    c: &mut dyn PluginCanvas,
    rank: u8,
    ax: f32,
    ay: f32,
    aw: f32,
    ah: f32,
    ink: u32,
    accent: u32,
    face_bg: u32,
) {
    let cx = ax + aw * 0.5;
    let cy = ay + ah * 0.5;
    if rank == 1 {
        c.fill_circle(cx, cy, 13.0, ink);
        c.fill_circle(cx, cy, 9.0, face_bg);
        c.fill_circle(cx, cy, 5.5, accent);
        return;
    }

    let coords: &[(f32, f32)] = match rank {
        2 => &[(0.5, 0.27), (0.5, 0.73)],
        3 => &[(0.26, 0.22), (0.5, 0.5), (0.74, 0.78)],
        4 => &[(0.3, 0.28), (0.7, 0.28), (0.3, 0.72), (0.7, 0.72)],
        5 => &[
            (0.26, 0.24),
            (0.74, 0.24),
            (0.5, 0.5),
            (0.26, 0.76),
            (0.74, 0.76),
        ],
        6 => &[
            (0.3, 0.20),
            (0.7, 0.20),
            (0.3, 0.52),
            (0.7, 0.52),
            (0.3, 0.80),
            (0.7, 0.80),
        ],
        7 => &[
            (0.24, 0.18),
            (0.50, 0.25),
            (0.76, 0.32),
            (0.32, 0.60),
            (0.68, 0.60),
            (0.32, 0.84),
            (0.68, 0.84),
        ],
        8 => &[
            (0.32, 0.16),
            (0.68, 0.16),
            (0.32, 0.39),
            (0.68, 0.39),
            (0.32, 0.62),
            (0.68, 0.62),
            (0.32, 0.85),
            (0.68, 0.85),
        ],
        _ => &[
            (0.24, 0.20),
            (0.50, 0.20),
            (0.76, 0.20),
            (0.24, 0.50),
            (0.50, 0.50),
            (0.76, 0.50),
            (0.24, 0.80),
            (0.50, 0.80),
            (0.76, 0.80),
        ],
    };
    let r = if rank >= 7 { 4.2 } else { 5.0 };
    for &(ux, uy) in coords {
        let px = ax + ux * aw;
        let py = ay + uy * ah;
        c.fill_circle(px, py, r, ink);
        c.fill_circle(px, py, r * 0.42, face_bg);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_bamboo_art(
    c: &mut dyn PluginCanvas,
    rank: u8,
    ax: f32,
    ay: f32,
    aw: f32,
    ah: f32,
    ink: u32,
    accent: u32,
) {
    let draw_stalk = |c: &mut dyn PluginCanvas, sx: f32, sy0: f32, sh: f32, col: u32| {
        c.fill_rect(sx - 2.0, sy0, 4.0, sh, 1.5, col);
        c.draw_line(sx - 3.5, sy0 + sh * 0.5, sx + 3.5, sy0 + sh * 0.5, 1.4, accent);
    };

    if rank == 1 {
        // Classic 1-Bamboo crested stalk
        let cx = ax + aw * 0.5;
        c.fill_rect(cx - 3.0, ay + 6.0, 6.0, ah - 10.0, 2.5, ink);
        c.draw_line(cx - 9.0, ay + ah * 0.45, cx, ay + 8.0, 2.2, accent);
        c.draw_line(cx + 9.0, ay + ah * 0.45, cx, ay + 8.0, 2.2, accent);
        c.fill_circle(cx, ay + 6.0, 3.5, ink);
        return;
    }

    let stalks: &[(f32, f32, f32)] = match rank {
        2 => &[(0.5, 0.08, 0.38), (0.5, 0.54, 0.38)],
        3 => &[(0.5, 0.06, 0.38), (0.30, 0.54, 0.38), (0.70, 0.54, 0.38)],
        4 => &[
            (0.32, 0.08, 0.38),
            (0.68, 0.08, 0.38),
            (0.32, 0.54, 0.38),
            (0.68, 0.54, 0.38),
        ],
        5 => &[
            (0.24, 0.08, 0.38),
            (0.76, 0.08, 0.38),
            (0.50, 0.31, 0.38),
            (0.24, 0.54, 0.38),
            (0.76, 0.54, 0.38),
        ],
        6 => &[
            (0.25, 0.08, 0.38),
            (0.50, 0.08, 0.38),
            (0.75, 0.08, 0.38),
            (0.25, 0.54, 0.38),
            (0.50, 0.54, 0.38),
            (0.75, 0.54, 0.38),
        ],
        7 => &[
            (0.50, 0.03, 0.27),
            (0.25, 0.36, 0.27),
            (0.50, 0.36, 0.27),
            (0.75, 0.36, 0.27),
            (0.25, 0.68, 0.27),
            (0.50, 0.68, 0.27),
            (0.75, 0.68, 0.27),
        ],
        8 => &[
            (0.22, 0.08, 0.38),
            (0.41, 0.08, 0.38),
            (0.59, 0.08, 0.38),
            (0.78, 0.08, 0.38),
            (0.22, 0.54, 0.38),
            (0.41, 0.54, 0.38),
            (0.59, 0.54, 0.38),
            (0.78, 0.54, 0.38),
        ],
        _ => &[
            (0.25, 0.04, 0.27),
            (0.50, 0.04, 0.27),
            (0.75, 0.04, 0.27),
            (0.25, 0.36, 0.27),
            (0.50, 0.36, 0.27),
            (0.75, 0.36, 0.27),
            (0.25, 0.68, 0.27),
            (0.50, 0.68, 0.27),
            (0.75, 0.68, 0.27),
        ],
    };
    for &(ux, uy, uh) in stalks {
        draw_stalk(c, ax + ux * aw, ay + uy * ah, uh * ah, ink);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_char_art(
    c: &mut dyn PluginCanvas,
    rank: u8,
    acx: f32,
    acy: f32,
    aw: f32,
    ah: f32,
    ink: u32,
    accent: u32,
) {
    // Bold rank numeral on top + classic `萬` scroll bar base below
    let num_s = rank.to_string();
    c.draw_text(
        acx,
        acy - ah * 0.16,
        &num_s,
        21.0,
        FontWeight::Bold,
        TextAlign::Center,
        ink,
    );
    let by = acy + ah * 0.24;
    let bw = aw * 0.72;
    c.draw_line(acx - bw * 0.5, by - 5.0, acx + bw * 0.5, by - 5.0, 2.0, accent);
    c.stroke_rect(acx - bw * 0.38, by - 1.0, bw * 0.76, 9.0, 1.5, 1.8, ink);
    c.draw_line(acx, by - 7.0, acx, by + 10.0, 1.8, ink);
}
