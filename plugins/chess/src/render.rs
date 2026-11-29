//! Declarative `ChessLayoutSpec` and crisp 4-shade Staunton board + side-panel renderer
//! (`1024x768`) for `Chess` (`Шахи`).

use uipod_plugin_sdk::puzzle_kit::{
    build_bayer_rgba, draw_hud_footer, draw_hud_header, fmt_clock_sec, rgb_to_rgba, theme_hash,
    HudAudioState, PluginCanvas, HUD_LAYOUT,
};
use uipod_plugin_sdk::{FontWeight, PluginTheme, TextAlign};

use crate::board::{file_of, rank_of, Color, GameStatus, Piece, PieceKind};
use crate::ChessApp;

pub struct ChessLayoutSpec {
    pub board_x: f32,
    pub board_y: f32,
    pub sq_size: f32,
    pub board_px: f32,
    pub coord_gutter: f32,
    pub piece_px: f32,
    pub mini_piece_px: f32,
    pub side_x: f32,
    pub side_w: f32,
    pub status_card_h: f32,
    pub cap_card_h: f32,
    pub hist_row_h: f32,
    pub promo_w: f32,
    pub promo_h: f32,
    pub promo_slot: f32,
}

pub const LAYOUT: ChessLayoutSpec = ChessLayoutSpec {
    board_x: 52.0,
    board_y: HUD_LAYOUT.playfield_top + 22.0,
    sq_size: 72.0,
    board_px: 576.0, // 8 * 72
    coord_gutter: 22.0,
    piece_px: 60.0, // 20x20 * 3x integer nearest-neighbor scale
    mini_piece_px: 22.0,
    side_x: 656.0,
    side_w: 344.0,
    status_card_h: 92.0,
    cap_card_h: 118.0,
    hist_row_h: 28.0,
    promo_w: 448.0,
    promo_h: 176.0,
    promo_slot: 88.0,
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

        // 36x36 -> 72x72 2x2 pixel-locked Bayer dither for dark squares & last-move highlight
        build_bayer_rgba(&mut self.dark_sq_rgba, 36, 36, t.bg, t.fg2, 8, 255);
        build_bayer_rgba(&mut self.last_mv_rgba, 36, 36, t.fg1, t.fg2, 6, 255);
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
    cache.ensure_theme(t);
    let l = &LAYOUT;

    c.fill_rect(0.0, 0.0, HUD_LAYOUT.screen_w, HUD_LAYOUT.screen_h, 0.0, t.bg);

    let title = if uk { "ШАХИ" } else { "CHESS" };
    let badge = app.mode_badge(uk);
    let clock = fmt_clock_sec(app.elapsed_sec);
    let ply_cnt = app.san_history.len();
    let full_mv = (ply_cnt / 2) + 1;
    let stats = if uk {
        format!("{clock}  •  Хід {full_mv}")
    } else {
        format!("{clock}  •  Move {full_mv}")
    };
    draw_hud_header(c, t, title, badge, audio, &stats, now_ms, uk);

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
                36,
                36,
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
                36,
                36,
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

    // Rank `1..8` & File `a..h` coordinates
    for i in 0..8usize {
        let rank_idx = if app.flipped { i } else { 7 - i };
        let rank_ch = ((b'1' + rank_idx as u8) as char).to_string();
        let ry = l.board_y + (i as f32 + 0.5) * l.sq_size;
        c.draw_text(
            l.board_x - 18.0,
            ry,
            &rank_ch,
            17.0,
            FontWeight::Bold,
            TextAlign::Center,
            t.fg2,
        );

        let file_idx = if app.flipped { 7 - i } else { i };
        let file_ch = ((b'a' + file_idx as u8) as char).to_string();
        let fx = l.board_x + (i as f32 + 0.5) * l.sq_size;
        c.draw_text(
            fx,
            l.board_y + l.board_px + 18.0,
            &file_ch,
            17.0,
            FontWeight::Bold,
            TextAlign::Center,
            t.fg2,
        );
    }

    // ---- Right Side Panel (`x = 656..1000`) ----
    let sx = l.side_x;
    let sw = l.side_w;
    let sy0 = l.board_y - 4.0;

    // 1. Turn / Status / AI Thinking Card
    let ai_thinking = app.is_ai_thinking();
    let (hdr_txt, sub_txt, inv) = match app.status {
        GameStatus::Checkmate { winner } => (
            if uk { "ШАХ І МАТ!" } else { "CHECKMATE!" },
            match (winner, uk) {
                (Color::White, false) => "White wins (1-0)",
                (Color::White, true) => "Білі перемогли (1-0)",
                (Color::Black, false) => "Black wins (0-1)",
                (Color::Black, true) => "Чорні перемогли (0-1)",
            },
            true,
        ),
        GameStatus::Stalemate => (
            if uk { "ПАТ — НІЧИЯ" } else { "STALEMATE" },
            "½ — ½",
            true,
        ),
        GameStatus::DrawFiftyMove => (
            if uk { "НІЧИЯ (50 ХОДІВ)" } else { "DRAW (50-MOVE)" },
            "½ — ½",
            true,
        ),
        GameStatus::DrawThreefold => (
            if uk { "НІЧИЯ (ПОВТОР)" } else { "3-FOLD DRAW" },
            "½ — ½",
            true,
        ),
        GameStatus::DrawInsufficientMaterial => (
            if uk { "НІЧИЯ (МАТЕРІАЛ)" } else { "INSUFFICIENT MAT." },
            "½ — ½",
            true,
        ),
        GameStatus::Ongoing { in_check } => {
            if ai_thinking {
                let dots = match (now_ms / 240) % 4 {
                    0 => ".",
                    1 => "..",
                    2 => "...",
                    _ => "",
                };
                (
                    if uk { "ШІ ОБДУМУЄ ХІД" } else { "AI THINKING" },
                    if dots == "..." { "•••" } else { "••" },
                    true,
                )
            } else {
                let side_lbl = match (app.pos.side, uk) {
                    (Color::White, false) => "WHITE TO MOVE",
                    (Color::White, true) => "ХІД БІЛИХ",
                    (Color::Black, false) => "BLACK TO MOVE",
                    (Color::Black, true) => "ХІД ЧОРНИХ",
                };
                let sub = if in_check {
                    if uk { "ШАХ КОРОЛЮ!" } else { "CHECK!" }
                } else {
                    ""
                };
                (side_lbl, sub, in_check)
            }
        }
    };

    c.fill_rect(
        sx,
        sy0,
        sw,
        l.status_card_h,
        8.0,
        if inv { t.fg } else { t.bg },
    );
    c.stroke_rect(sx, sy0, sw, l.status_card_h, 8.0, 2.5, t.fg);
    let sq_lbl = crate::board::sq_name(app.cursor_sq);
    c.draw_text(
        sx + 16.0,
        sy0 + (if sub_txt.is_empty() { 46.0 } else { 32.0 }),
        hdr_txt,
        21.0,
        FontWeight::Bold,
        TextAlign::Left,
        if inv { t.bg } else { t.fg },
    );
    if !sub_txt.is_empty() {
        c.draw_text(
            sx + 16.0,
            sy0 + 64.0,
            sub_txt,
            18.0,
            FontWeight::SemiBold,
            TextAlign::Left,
            if inv { t.fg1 } else { t.fg2 },
        );
    }
    // Cursor coordinate pill in top-right of status card
    c.fill_rect(
        sx + sw - 62.0,
        sy0 + 14.0,
        48.0,
        30.0,
        6.0,
        if inv { t.bg } else { t.fg2 },
    );
    c.draw_text(
        sx + sw - 38.0,
        sy0 + 29.0,
        &sq_lbl,
        18.0,
        FontWeight::Bold,
        TextAlign::Center,
        if inv { t.fg } else { t.bg },
    );

    // 2. Captured Pieces + Material Advantage Card
    let cap_y = sy0 + l.status_card_h + 12.0;
    c.fill_rect(sx, cap_y, sw, l.cap_card_h, 8.0, t.bg);
    c.stroke_rect(sx, cap_y, sw, l.cap_card_h, 8.0, 2.0, t.fg1);

    let (cap_by_white, cap_by_black, white_adv) = app.captured_and_advantage();
    c.draw_text(
        sx + 14.0,
        cap_y + 20.0,
        if uk { "МАТЕРІАЛ" } else { "CAPTURED" },
        15.0,
        FontWeight::Bold,
        TextAlign::Left,
        t.fg2,
    );
    if white_adv != 0 {
        let adv_txt = if white_adv > 0 {
            format!("+{white_adv} W")
        } else {
            format!("+{} B", -white_adv)
        };
        c.draw_text(
            sx + sw - 14.0,
            cap_y + 20.0,
            &adv_txt,
            16.0,
            FontWeight::Bold,
            TextAlign::Right,
            t.fg,
        );
    }

    // White's captures (Black pieces)
    c.draw_text(
        sx + 14.0,
        cap_y + 52.0,
        "W:",
        16.0,
        FontWeight::Bold,
        TextAlign::Left,
        t.fg,
    );
    for (i, &pk) in cap_by_white.iter().take(13).enumerate() {
        cache.draw_piece(
            c,
            Piece::new(Color::Black, pk),
            sx + 44.0 + (i as f32) * 21.0,
            cap_y + 41.0,
            l.mini_piece_px,
        );
    }

    // Black's captures (White pieces)
    c.draw_text(
        sx + 14.0,
        cap_y + 90.0,
        "B:",
        16.0,
        FontWeight::Bold,
        TextAlign::Left,
        t.fg,
    );
    for (i, &pk) in cap_by_black.iter().take(13).enumerate() {
        cache.draw_piece(
            c,
            Piece::new(Color::White, pk),
            sx + 44.0 + (i as f32) * 21.0,
            cap_y + 79.0,
            l.mini_piece_px,
        );
    }

    // 3. Algebraic Move History Card
    let hist_y = cap_y + l.cap_card_h + 12.0;
    let hist_h = (l.board_y + l.board_px + 4.0) - hist_y;
    c.fill_rect(sx, hist_y, sw, hist_h, 8.0, t.bg);
    c.stroke_rect(sx, hist_y, sw, hist_h, 8.0, 2.0, t.fg1);
    c.draw_text(
        sx + 14.0,
        hist_y + 22.0,
        if uk { "ІСТОРІЯ ХОДІВ" } else { "MOVE HISTORY" },
        16.0,
        FontWeight::Bold,
        TextAlign::Left,
        t.fg2,
    );
    c.fill_rect(sx + 12.0, hist_y + 38.0, sw - 24.0, 1.5, 0.0, t.fg1);

    let full_rows = app.san_history.chunks(2).len();
    let vis_rows = (((hist_h - 48.0) / l.hist_row_h).floor() as usize).max(1);
    let start_row = full_rows.saturating_sub(vis_rows);
    for (ri, pair) in app
        .san_history
        .chunks(2)
        .enumerate()
        .skip(start_row)
        .take(vis_rows)
    {
        let y = hist_y + 56.0 + ((ri - start_row) as f32) * l.hist_row_h;
        let num = format!("{}.", ri + 1);
        c.draw_text(
            sx + 16.0,
            y,
            &num,
            17.0,
            FontWeight::SemiBold,
            TextAlign::Left,
            t.fg2,
        );
        c.draw_text(
            sx + 68.0,
            y,
            &pair[0],
            18.0,
            FontWeight::Bold,
            TextAlign::Left,
            t.fg,
        );
        if let Some(b_san) = pair.get(1) {
            c.draw_text(
                sx + 196.0,
                y,
                b_san,
                18.0,
                FontWeight::Bold,
                TextAlign::Left,
                t.fg,
            );
        }
    }

    // Footer Legend
    let legend = if app.selected_sq.is_some() {
        if uk {
            "A: Зробити хід  •  B: Скасувати вибір  •  X: Повернути дошку  •  START: Меню"
        } else {
            "A: Move Piece  •  B: Cancel  •  X: Flip Board  •  START: Menu"
        }
    } else if uk {
        "Хрестовина: Поле  •  A: Обрати фігуру  •  Y/L1: Назад  •  X: Розворот  •  START: Меню"
    } else {
        "D-Pad: Cursor  •  A: Select  •  Y/L1: Undo  •  X: Flip Board  •  START: Menu"
    };
    draw_hud_footer(c, t, legend);

    // Promotion Picker Overlay
    if let Some(promo) = app.pending_promo {
        let pw = l.promo_w;
        let ph = l.promo_h;
        let px = (HUD_LAYOUT.screen_w - pw) * 0.5;
        let py = (HUD_LAYOUT.screen_h - ph) * 0.5;
        c.fill_rect(px + 6.0, py + 6.0, pw, ph, 10.0, t.fg2);
        c.fill_rect(px, py, pw, ph, 10.0, t.bg);
        c.stroke_rect(px, py, pw, ph, 10.0, 3.0, t.fg);
        c.draw_text(
            px + pw * 0.5,
            py + 28.0,
            if uk {
                "ПЕРЕТВОРЕННЯ ПІШАКА (◀▶ + A)"
            } else {
                "PAWN PROMOTION (◀▶ + A)"
            },
            20.0,
            FontWeight::Bold,
            TextAlign::Center,
            t.fg,
        );
        let total_w = 4.0 * l.promo_slot + 3.0 * 14.0;
        let x0 = px + (pw - total_w) * 0.5;
        let y0 = py + 56.0;
        for (i, &pk) in PieceKind::PROMO_CHOICES.iter().enumerate() {
            let bx = x0 + (i as f32) * (l.promo_slot + 14.0);
            let is_sel = i == promo.sel;
            c.fill_rect(
                bx,
                y0,
                l.promo_slot,
                l.promo_slot + 14.0,
                8.0,
                if is_sel { t.fg1 } else { t.bg },
            );
            c.stroke_rect(
                bx,
                y0,
                l.promo_slot,
                l.promo_slot + 14.0,
                8.0,
                if is_sel { 3.5 } else { 1.5 },
                t.fg,
            );
            cache.draw_piece(
                c,
                Piece::new(app.pos.side, pk),
                bx + (l.promo_slot - l.piece_px) * 0.5,
                y0 + 8.0,
                l.piece_px,
            );
            c.draw_text(
                bx + l.promo_slot * 0.5,
                y0 + l.promo_slot + 2.0,
                pk.san_letter(),
                17.0,
                FontWeight::Bold,
                TextAlign::Center,
                t.fg,
            );
        }
    }
}
