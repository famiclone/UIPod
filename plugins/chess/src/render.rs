//! Declarative `ChessLayoutSpec` and crisp centered 4-shade Staunton board, native
//! Pawn Promotion popup, and `NativeConfirmPopup` / `PluginHelpModal` renderer (`1024x768`)
//! for `Chess` (`Шахи`).

use uipod_plugin_sdk::puzzle_kit::{
    build_bayer_rgba, fmt_clock_sec, rgb_to_rgba, theme_hash, HudAudioState, PluginCanvas,
};
use uipod_plugin_sdk::ui::{
    draw_header, draw_popup_card_frame, draw_status_strip, UI_SPEC,
};
use uipod_plugin_sdk::{FontWeight, PluginTheme, TextAlign};

use crate::board::{file_of, rank_of, Color, GameStatus, Piece, PieceKind};
use crate::{ChessApp, CHESS_HELP};

pub struct ChessLayoutSpec {
    pub board_x: f32,
    pub board_y: f32,
    pub sq_size: f32,
    pub board_px: f32,
    pub coord_fsz: f32,
    pub coord_offset: f32,
    pub piece_px: f32,
    pub promo_w: f32,
    pub promo_h: f32,
    pub promo_slot_w: f32,
    pub promo_slot_h: f32,
    pub promo_gap: f32,
    pub promo_title_fsz: f32,
    pub promo_lbl_fsz: f32,
}

pub const LAYOUT: ChessLayoutSpec = ChessLayoutSpec {
    board_x: (UI_SPEC.screen_w - 544.0) * 0.5, // 240.0 (left=240, right=240 -> centered 0px delta)
    board_y: 176.0,
    sq_size: 68.0,
    board_px: 544.0, // 8 * 68
    coord_fsz: 24.0,
    coord_offset: 24.0,
    piece_px: 60.0, // 20x20 * 3x integer nearest-neighbor scale
    promo_w: 560.0,
    promo_h: 208.0,
    promo_slot_w: 104.0,
    promo_slot_h: 114.0,
    promo_gap: 16.0,
    promo_title_fsz: 28.0,
    promo_lbl_fsz: 24.0,
};

const SPRITE_DIM: u32 = 20;

// 20x20 Staunton silhouettes: `.` = transparent, `#` = stroke, `f` = body fill, `d` = interior detail
// A 1px contrast halo is generated automatically around `#` so both White & Black pieces pop on any square!
const PAWN_ART: [&str; 20] = [
    "....................",
    ".......######.......",
    "......#ffffff#......",
    ".....#ffffffff#.....",
    ".....#ffffffff#.....",
    "......#ffffff#......",
    ".......######.......",
    "......#ffffff#......",
    ".......#ffff#.......",
    ".......#ffff#.......",
    "......#ffffff#......",
    ".....#ffffffff#.....",
    "....#ffffddffff#....",
    "....############....",
    "...#ffffffffffff#...",
    "..#ffffffffffffff#..",
    "..################..",
    "....................",
    "....................",
    "....................",
];

const ROOK_ART: [&str; 20] = [
    "....................",
    "...###..####..###...",
    "...#f#..#ff#..#f#...",
    "...#f####ff####f#...",
    "...#ffffffffffff#...",
    "...##############...",
    ".....#ffffffff#.....",
    ".....#ffddddff#.....",
    ".....#ffffffff#.....",
    ".....#ffffffff#.....",
    ".....#ffffffff#.....",
    "....#ffffddffff#....",
    "....############....",
    "...#ffffffffffff#...",
    "..#ffffffffffffff#..",
    "..################..",
    "....................",
    "....................",
    "....................",
    "....................",
];

const KNIGHT_ART: [&str; 20] = [
    "....................",
    "......#####.........",
    ".....#fffff###......",
    "....#ff#ffffff#.....",
    "...#fffffffffff#....",
    "..#fffff###ffff#....",
    "..#ffff#...#fff#....",
    "...####....#fff#....",
    ".........##ffff#....",
    ".......##ffffff#....",
    "......#ffffffff#....",
    ".....#ffffddfff#....",
    "....############....",
    "...#ffffffffffff#...",
    "..#ffffffffffffff#..",
    "..################..",
    "....................",
    "....................",
    "....................",
    "....................",
];

const BISHOP_ART: [&str; 20] = [
    ".........##.........",
    "........#ff#........",
    "........####........",
    "......##ffff##......",
    ".....#ffffdfff#.....",
    "....#ffffddffff#....",
    "....#fffdddffff#....",
    "....#ffffdfffff#....",
    ".....#ffffffff#.....",
    "......#ffffff#......",
    "......########......",
    ".....#ffffffff#.....",
    "....############....",
    "...#ffffffffffff#...",
    "..#ffffffffffffff#..",
    "..################..",
    "....................",
    "....................",
    "....................",
    "....................",
];

const QUEEN_ART: [&str; 20] = [
    "..##....####....##..",
    "..##...#ffff#...##..",
    "...#..##ffff##..#...",
    "...#.#ffffffff#.#...",
    "...##ff#ffff#ff##...",
    "...#fff#ffff#fff#...",
    "....#ffffddffff#....",
    "....#ffffffffff#....",
    ".....#ffffffff#.....",
    ".....#ffddddff#.....",
    ".....##########.....",
    "....#ffffffffff#....",
    "....############....",
    "...#ffffffffffff#...",
    "..#ffffffffffffff#..",
    "..################..",
    "....................",
    "....................",
    "....................",
    "....................",
];

const KING_ART: [&str; 20] = [
    ".........##.........",
    ".......######.......",
    ".........##.........",
    ".....####ff####.....",
    "....#ffff##ffff#....",
    "...#fffff##fffff#...",
    "...#ffff####ffff#...",
    "....#ffff##ffff#....",
    ".....#ffffffff#.....",
    ".....#ffddddff#.....",
    ".....##########.....",
    "....#ffffffffff#....",
    "....############....",
    "...#ffffffffffff#...",
    "..#ffffffffffffff#..",
    "..################..",
    "....................",
    "....................",
    "....................",
    "....................",
];

pub struct ChessRenderCache {
    theme_key: u64,
    /// `[color 0..2][kind 0..6]` RGBA `20x20` sprites
    sprites: [[[u8; (SPRITE_DIM * SPRITE_DIM * 4) as usize]; 6]; 2],
    dark_sq_rgba: Vec<u8>,
    last_mv_rgba: Vec<u8>,
    pub modal_shadow: (u64, u32, u32, Vec<u8>),
}

impl Default for ChessRenderCache {
    fn default() -> Self {
        Self {
            theme_key: 0,
            sprites: [[[0; (SPRITE_DIM * SPRITE_DIM * 4) as usize]; 6]; 2],
            dark_sq_rgba: Vec::new(),
            last_mv_rgba: Vec::new(),
            modal_shadow: (0, 0, 0, Vec::new()),
        }
    }
}

impl ChessRenderCache {
    fn ensure_theme(&mut self, t: PluginTheme) {
        let th = theme_hash(t);
        if self.theme_key == th && !self.dark_sq_rgba.is_empty() {
            return;
        }
        self.theme_key = th;

        let c_fg = rgb_to_rgba(t.fg, 255);
        let c_bg = rgb_to_rgba(t.bg, 255);
        let c_fg1 = rgb_to_rgba(t.fg1, 255);

        let arts = [
            &PAWN_ART,
            &KNIGHT_ART,
            &BISHOP_ART,
            &ROOK_ART,
            &QUEEN_ART,
            &KING_ART,
        ];

        for color_idx in 0..2 {
            let is_white = color_idx == 0;
            let stroke = c_fg;
            let fill = if is_white { c_bg } else { c_fg };
            let detail = if is_white { c_fg } else { c_bg };
            let halo = if is_white { c_bg } else { c_bg };

            for (k_idx, art) in arts.iter().enumerate() {
                let mut mask = [[b'.'; 20]; 20];
                for (y, row) in art.iter().enumerate() {
                    for (x, b) in row.bytes().enumerate() {
                        mask[y][x] = b;
                    }
                }
                let dst = &mut self.sprites[color_idx][k_idx];
                dst.fill(0);
                for y in 0..20usize {
                    for x in 0..20usize {
                        let px = match mask[y][x] {
                            b'#' => stroke,
                            b'f' => fill,
                            b'd' => detail,
                            _ => {
                                // 1px contrast halo around piece silhouette so Black pieces pop on dark squares!
                                let mut near = false;
                                for dy in -1i32..=1 {
                                    for dx in -1i32..=1 {
                                        let nx = x as i32 + dx;
                                        let ny = y as i32 + dy;
                                        if (0..20).contains(&nx)
                                            && (0..20).contains(&ny)
                                            && mask[ny as usize][nx as usize] != b'.'
                                        {
                                            near = true;
                                        }
                                    }
                                }
                                if near {
                                    if is_white {
                                        c_fg1
                                    } else {
                                        halo
                                    }
                                } else {
                                    [0, 0, 0, 0]
                                }
                            }
                        };
                        let off = (y * 20 + x) * 4;
                        dst[off..off + 4].copy_from_slice(&px);
                    }
                }
            }
        }

        // 34x34 -> 68x68 2x2 pixel-locked Bayer dither for dark squares & last-move highlight
        build_bayer_rgba(&mut self.dark_sq_rgba, 34, 34, t.bg, t.fg2, 8, 255);
        build_bayer_rgba(&mut self.last_mv_rgba, 34, 34, t.fg1, t.fg2, 6, 255);
    }

    fn draw_piece(&self, c: &mut dyn PluginCanvas, p: Piece, x: f32, y: f32, sz: f32) {
        let ci = p.color as usize;
        let ki = p.kind as usize;
        let key =
            0x4348_5350_0000_0000 ^ self.theme_key ^ ((ci as u64) << 12) ^ ((ki as u64) << 4);
        c.draw_rgba_image(
            key,
            SPRITE_DIM,
            SPRITE_DIM,
            &self.sprites[ci][ki],
            x,
            y,
            sz,
            sz,
            0.0,
        );
    }
}

fn sq_screen_xy(sq: u8, flipped: bool) -> (f32, f32) {
    let f = file_of(sq);
    let r = rank_of(sq);
    let col = if flipped { 7 - f } else { f };
    let row = if flipped { r } else { 7 - r };
    (
        LAYOUT.board_x + (col as f32) * LAYOUT.sq_size,
        LAYOUT.board_y + (row as f32) * LAYOUT.sq_size,
    )
}

pub fn render_chess_app(
    c: &mut dyn PluginCanvas,
    t: PluginTheme,
    app: &ChessApp,
    audio: &HudAudioState,
    cache: &mut ChessRenderCache,
    now_ms: u64,
    uk: bool,
) {
    if app.help_modal.open {
        app.help_modal.draw(c, t, &CHESS_HELP, uk, audio.status);
        return;
    }

    cache.ensure_theme(t);
    let l = &LAYOUT;

    c.fill_rect(
        0.0,
        UI_SPEC.header_band_h,
        UI_SPEC.screen_w,
        UI_SPEC.screen_h - UI_SPEC.header_band_h,
        0.0,
        t.bg,
    );

    let title = if uk { "Шахи" } else { "Chess" };
    draw_header(c, t, title, audio.status);

    let (_cap_w, _cap_b, white_adv) = app.captured_and_advantage();
    let adv_suffix = if white_adv > 0 {
        format!("  •  +{white_adv}W")
    } else if white_adv < 0 {
        format!("  •  +{}B", -white_adv)
    } else {
        String::new()
    };

    let ai_thinking = app.is_ai_thinking();
    let base_turn = match app.status {
        GameStatus::Checkmate { winner } => match (winner, uk) {
            (Color::White, false) => "Checkmate  •  White (1–0)",
            (Color::White, true) => "Шах і мат  •  Білі (1–0)",
            (Color::Black, false) => "Checkmate  •  Black (0–1)",
            (Color::Black, true) => "Шах і мат  •  Чорні (0–1)",
        }
        .to_string(),
        GameStatus::Stalemate => (if uk {
            "Пат  •  Нічия (½–½)"
        } else {
            "Stalemate  •  Draw (½–½)"
        })
        .to_string(),
        GameStatus::DrawFiftyMove | GameStatus::DrawThreefold | GameStatus::DrawInsufficientMaterial => {
            (if uk {
                "Нічия (½–½)"
            } else {
                "Draw (½–½)"
            })
            .to_string()
        }
        GameStatus::Ongoing { in_check } => {
            if ai_thinking {
                let dots = match (now_ms / 260) % 3 {
                    0 => ".",
                    1 => "..",
                    _ => "...",
                };
                if uk {
                    format!("Хід ШІ{dots}")
                } else {
                    format!("Thinking{dots}")
                }
            } else {
                let turn_txt = match (app.pos.side, uk) {
                    (Color::White, false) => "White to Move",
                    (Color::White, true) => "Хід білих",
                    (Color::Black, false) => "Black to Move",
                    (Color::Black, true) => "Хід чорних",
                };
                if in_check {
                    if uk {
                        format!("{turn_txt}  •  Шах!")
                    } else {
                        format!("{turn_txt}  •  Check!")
                    }
                } else {
                    turn_txt.to_string()
                }
            }
        }
    };
    let left_status = format!("{base_turn}{adv_suffix}");

    let badge = app.mode_badge(uk);
    let clock = fmt_clock_sec(app.elapsed_sec);
    let ply_cnt = app.san_history.len();
    let full_mv = (ply_cnt / 2) + 1;
    let right_status = if uk {
        format!("{badge}  •  Хід {full_mv}  •  {clock}")
    } else {
        format!("{badge}  •  Move {full_mv}  •  {clock}")
    };
    draw_status_strip(c, t, &left_status, &right_status);

    // Outer board frame
    c.stroke_rect(
        l.board_x - 4.0,
        l.board_y - 4.0,
        l.board_px + 8.0,
        l.board_px + 8.0,
        4.0,
        4.0,
        t.fg,
    );

    let checked_king_sq = match app.status {
        GameStatus::Ongoing { in_check: true } => app.pos.king_square(app.pos.side),
        GameStatus::Checkmate { winner } => app.pos.king_square(winner.opposite()),
        _ => None,
    };

    // Squares + coordinates + pieces
    let dark_key = 0x4348_4453_0000_0000 ^ cache.theme_key;
    let lmv_key = 0x4348_4C4D_0000_0000 ^ cache.theme_key;

    for sq in 0..64u8 {
        let (sx, sy) = sq_screen_xy(sq, app.flipped);
        let is_dark = ((file_of(sq) + rank_of(sq)) & 1) == 0;
        let is_last = app
            .last_move
            .map(|m| m.from == sq || m.to == sq)
            .unwrap_or(false);

        if is_last {
            c.draw_rgba_image(
                lmv_key,
                34,
                34,
                &cache.last_mv_rgba,
                sx,
                sy,
                l.sq_size,
                l.sq_size,
                0.0,
            );
            c.stroke_rect(
                sx + 1.5,
                sy + 1.5,
                l.sq_size - 3.0,
                l.sq_size - 3.0,
                0.0,
                2.0,
                t.fg2,
            );
        } else if is_dark {
            c.draw_rgba_image(
                dark_key,
                34,
                34,
                &cache.dark_sq_rgba,
                sx,
                sy,
                l.sq_size,
                l.sq_size,
                0.0,
            );
        } else {
            c.fill_rect(sx, sy, l.sq_size, l.sq_size, 0.0, t.bg);
        }

        // Check warning border around King
        if checked_king_sq == Some(sq) {
            c.stroke_rect(
                sx + 3.0,
                sy + 3.0,
                l.sq_size - 6.0,
                l.sq_size - 6.0,
                6.0,
                4.0,
                t.fg,
            );
            c.stroke_rect(
                sx + 7.0,
                sy + 7.0,
                l.sq_size - 14.0,
                l.sq_size - 14.0,
                4.0,
                2.0,
                t.bg,
            );
        }

        if let Some(p) = app.pos.squares[sq as usize] {
            let off = (l.sq_size - l.piece_px) * 0.5;
            cache.draw_piece(c, p, sx + off, sy + off, l.piece_px);
        }
    }

    // Legal destination markers for selected piece
    if let Some(sel_sq) = app.selected_sq {
        let (sel_x, sel_y) = sq_screen_xy(sel_sq, app.flipped);
        c.stroke_rect(
            sel_x + 2.0,
            sel_y + 2.0,
            l.sq_size - 4.0,
            l.sq_size - 4.0,
            4.0,
            3.5,
            t.fg,
        );

        for mv in app.legal_for_selected() {
            let (tx, ty) = sq_screen_xy(mv.to, app.flipped);
            let cx = tx + l.sq_size * 0.5;
            let cy = ty + l.sq_size * 0.5;
            if mv.is_capture() {
                c.stroke_rect(
                    tx + 5.0,
                    ty + 5.0,
                    l.sq_size - 10.0,
                    l.sq_size - 10.0,
                    10.0,
                    3.5,
                    t.fg,
                );
                c.stroke_rect(
                    tx + 8.0,
                    ty + 8.0,
                    l.sq_size - 16.0,
                    l.sq_size - 16.0,
                    8.0,
                    1.5,
                    t.bg,
                );
            } else {
                c.fill_circle(cx, cy, 9.5, t.fg);
                c.fill_circle(cx, cy, 5.0, t.bg);
                c.fill_circle(cx, cy, 3.0, t.fg2);
            }
        }
    }

    // Cursor double-ring
    {
        let (cx, cy) = sq_screen_xy(app.cursor_sq, app.flipped);
        c.stroke_rect(
            cx + 2.0,
            cy + 2.0,
            l.sq_size - 4.0,
            l.sq_size - 4.0,
            4.0,
            4.0,
            t.fg,
        );
        c.stroke_rect(
            cx + 5.5,
            cy + 5.5,
            l.sq_size - 11.0,
            l.sq_size - 11.0,
            2.0,
            2.0,
            t.bg,
        );
    }

    // Rank `1..8` & File `a..h` coordinates at main-app font scale (`24px Bold`)
    for i in 0..8usize {
        let rank_idx = if app.flipped { i } else { 7 - i };
        let rank_ch = ((b'1' + rank_idx as u8) as char).to_string();
        let ry = l.board_y + (i as f32 + 0.5) * l.sq_size;
        c.draw_text(
            l.board_x - l.coord_offset,
            ry,
            &rank_ch,
            l.coord_fsz,
            FontWeight::Bold,
            TextAlign::Center,
            t.fg2,
        );

        let file_idx = if app.flipped { 7 - i } else { i };
        let file_ch = ((b'a' + file_idx as u8) as char).to_string();
        let fx = l.board_x + (i as f32 + 0.5) * l.sq_size;
        c.draw_text(
            fx,
            l.board_y + l.board_px + l.coord_offset,
            &file_ch,
            l.coord_fsz,
            FontWeight::Bold,
            TextAlign::Center,
            t.fg2,
        );
    }

    // Native Pawn Promotion Popup (`draw_popup_card_frame`)
    if let Some(promo) = app.pending_promo {
        let pw = l.promo_w;
        let ph = l.promo_h;
        let px = ((UI_SPEC.screen_w - pw) * 0.5).round();
        let py = (UI_SPEC.playfield_top_y
            + ((UI_SPEC.screen_h - UI_SPEC.playfield_top_y) - ph) * 0.5)
            .round();
        draw_popup_card_frame(c, t, px, py, pw, ph);
        c.draw_text(
            px + pw * 0.5,
            py + 36.0,
            if uk {
                "Перетворення пішака"
            } else {
                "Promote Pawn"
            },
            l.promo_title_fsz,
            FontWeight::Bold,
            TextAlign::Center,
            t.fg,
        );
        let total_w = 4.0 * l.promo_slot_w + 3.0 * l.promo_gap;
        let x0 = px + (pw - total_w) * 0.5;
        let y0 = py + 68.0;
        for (i, &pk) in PieceKind::PROMO_CHOICES.iter().enumerate() {
            let bx = x0 + (i as f32) * (l.promo_slot_w + l.promo_gap);
            let is_sel = i == promo.sel;
            c.fill_rect(
                bx,
                y0,
                l.promo_slot_w,
                l.promo_slot_h,
                12.0,
                if is_sel { t.fg1 } else { t.bg },
            );
            c.stroke_rect(
                bx,
                y0,
                l.promo_slot_w,
                l.promo_slot_h,
                12.0,
                if is_sel { 3.5 } else { 2.0 },
                if is_sel { t.fg } else { t.fg2 },
            );
            cache.draw_piece(
                c,
                Piece::new(app.pos.side, pk),
                bx + (l.promo_slot_w - l.piece_px) * 0.5,
                y0 + 10.0,
                l.piece_px,
            );
            c.draw_text(
                bx + l.promo_slot_w * 0.5,
                y0 + l.promo_slot_h - 18.0,
                pk.san_letter(),
                l.promo_lbl_fsz,
                FontWeight::Bold,
                TextAlign::Center,
                t.fg,
            );
        }
    }

    // Native Checkmate / Stalemate / Draw Confirm Popup
    app.result_popup.draw(c, t);
}
