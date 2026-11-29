//! Declarative `SolitaireLayoutSpec` and centered 4-shade vector + custom pixel-pip card renderer
//! for `Solitaire` (`Klondike Draw 1/3` & `TriPeaks`), using `sdk::ui` system header, status strip,
//! `NativeToastPopup`, `NativeConfirmPopup`, and `PluginHelpModal`.

use uipod_plugin_sdk::puzzle_kit::{
    fmt_clock_sec, rgb_to_rgba, theme_hash, HudAudioState, PluginCanvas,
};
use uipod_plugin_sdk::ui::{
    draw_header, draw_status_strip, draw_toast_popup, ToastPosition, UI_SPEC,
};
use uipod_plugin_sdk::{FontWeight, PluginTheme, TextAlign};

use crate::cards::{Card, Suit};
use crate::klondike::{GrabSource, KlondikeCursor, KlondikeGame};
use crate::tripeaks::{TriPeaksCursor, TriPeaksGame, PYRAMID_COUNT, PYRAMID_SLOTS};
use crate::{SolitaireMode, SolitaireSuite, SOLITAIRE_HELP};

pub struct SolitaireLayoutSpec {
    // Klondike geometry (`1024x768`, centered: 7 * 108 + 6 * 26 = 912 -> left = 56, right = 56)
    pub kl_card_w: f32,
    pub kl_card_h: f32,
    pub kl_card_r: f32,
    pub kl_col_gap: f32,
    pub kl_left_x: f32,
    pub kl_top_y: f32,
    pub kl_tableau_y: f32,
    pub kl_waste_fan_dx: f32,
    pub kl_down_step_y: f32,
    pub kl_up_step_y: f32,
    // TriPeaks geometry (`1024x768`, centered: 18 * 48 + 88 = 952 -> left = 36, right = 36)
    pub tp_card_w: f32,
    pub tp_card_h: f32,
    pub tp_card_r: f32,
    pub tp_half_step_x: f32,
    pub tp_left_x: f32,
    pub tp_top_y: f32,
    pub tp_row_step_y: f32,
    pub tp_bottom_y: f32,
    // Typography & pips
    pub rank_fsz_kl: f32,
    pub rank_fsz_tp: f32,
    pub small_pip_sz: f32,
    pub center_pip_kl: f32,
    pub center_pip_tp: f32,
}

pub const LAYOUT: SolitaireLayoutSpec = SolitaireLayoutSpec {
    kl_card_w: 108.0,
    kl_card_h: 142.0,
    kl_card_r: 8.0,
    kl_col_gap: 26.0,
    kl_left_x: 56.0, // 7 * 108 + 6 * 26 = 912 -> (1024 - 912)/2 = 56
    kl_top_y: 174.0,
    kl_tableau_y: 332.0,
    kl_waste_fan_dx: 26.0,
    kl_down_step_y: 14.0,
    kl_up_step_y: 26.0,

    tp_card_w: 88.0,
    tp_card_h: 120.0,
    tp_card_r: 7.0,
    tp_half_step_x: 48.0, // 18 * 48 + 88 = 952 -> (1024 - 952)/2 = 36
    tp_left_x: 36.0,
    tp_top_y: 176.0,
    tp_row_step_y: 66.0,
    tp_bottom_y: 616.0,

    rank_fsz_kl: 24.0,
    rank_fsz_tp: 22.0,
    small_pip_sz: 15.0,
    center_pip_kl: 45.0,
    center_pip_tp: 38.0,
};

const PIP_DIM: u32 = 15;

// 15x15 pixel templates: `.` = transparent, `#` = border/solid `fg`, `o` = light interior `fg1`, `+` = highlight `bg`
const SPADE_ART: [&str; 15] = [
    ".......#.......",
    "......###......",
    ".....#####.....",
    "....#######....",
    "...#########...",
    "..###########..",
    ".#############.",
    ".#############.",
    ".#############.",
    "..####.#.####..",
    "...##..#..##...",
    "......###......",
    ".....#####.....",
    "....#######....",
    "...............",
];

const CLUB_ART: [&str; 15] = [
    ".....#####.....",
    "....#######....",
    "....#######....",
    ".....#####.....",
    "..###.###.###..",
    ".#############.",
    ".#############.",
    ".#############.",
    "..###.###.###..",
    "......###......",
    "......###......",
    ".....#####.....",
    "....#######....",
    "...............",
    "...............",
];

// Red suits use crisp 2px dark outline + light interior (`o` = fg1, `+` = bg) for unmistakable 4-shade polarity!
const HEART_ART: [&str; 15] = [
    "..####...####..",
    ".######.######.",
    "##++oo###oooo##",
    "##+oooooooooo##",
    "##ooooooooooo##",
    "##ooooooooooo##",
    ".##ooooooooo##.",
    "..##ooooooo##..",
    "...##ooooo##...",
    "....##ooo##....",
    ".....##o##.....",
    "......###......",
    ".......#.......",
    "...............",
    "...............",
];

const DIAMOND_ART: [&str; 15] = [
    ".......#.......",
    "......###......",
    ".....##+##.....",
    "....##+oo##....",
    "...##+oooo##...",
    "..##ooooooo##..",
    ".##ooooooooo##.",
    "##ooooooooooo##",
    ".##ooooooooo##.",
    "..##ooooooo##..",
    "...##ooooo##...",
    "....##ooo##....",
    ".....##o##.....",
    "......###......",
    ".......#.......",
];

pub struct SolitaireRenderCache {
    theme_key: u64,
    pip_rgba: [[u8; (PIP_DIM * PIP_DIM * 4) as usize]; 4],
    back_w: u32,
    back_h: u32,
    back_rgba: Vec<u8>,
    pub modal_shadow: (u64, u32, u32, Vec<u8>),
}

impl Default for SolitaireRenderCache {
    fn default() -> Self {
        Self {
            theme_key: 0,
            pip_rgba: [[0; (PIP_DIM * PIP_DIM * 4) as usize]; 4],
            back_w: 44,
            back_h: 64,
            back_rgba: Vec::new(),
            modal_shadow: (0, 0, 0, Vec::new()),
        }
    }
}

impl SolitaireRenderCache {
    fn ensure_theme(&mut self, t: PluginTheme) {
        let th = theme_hash(t);
        if self.theme_key == th && !self.back_rgba.is_empty() {
            return;
        }
        self.theme_key = th;
        let c_fg = rgb_to_rgba(t.fg, 255);
        let c_fg1 = rgb_to_rgba(t.fg1, 255);
        let c_fg2 = rgb_to_rgba(t.fg2, 255);
        let c_bg = rgb_to_rgba(t.bg, 255);

        let arts = [&SPADE_ART, &HEART_ART, &CLUB_ART, &DIAMOND_ART];
        for (s_idx, art) in arts.iter().enumerate() {
            let dst = &mut self.pip_rgba[s_idx];
            dst.fill(0);
            for (y, row) in art.iter().enumerate() {
                for (x, ch) in row.bytes().enumerate() {
                    let px = match ch {
                        b'#' => c_fg,
                        b'o' => c_fg1,
                        b'+' => c_bg,
                        _ => [0, 0, 0, 0],
                    };
                    let off = (y * (PIP_DIM as usize) + x) * 4;
                    dst[off..off + 4].copy_from_slice(&px);
                }
            }
        }

        // Woven diamond lattice back texture (`44 x 64`)
        let bw = self.back_w as usize;
        let bh = self.back_h as usize;
        self.back_rgba.resize(bw * bh * 4, 0);
        for y in 0..bh {
            for x in 0..bw {
                let d = ((x as i32 - (y as i32)).rem_euclid(6) == 0)
                    || ((x as i32 + (y as i32)).rem_euclid(6) == 0);
                let dot = (x % 6 == 3) && (y % 6 == 3);
                let px = if d {
                    c_fg2
                } else if dot {
                    c_fg
                } else {
                    c_fg1
                };
                let off = (y * bw + x) * 4;
                self.back_rgba[off..off + 4].copy_from_slice(&px);
            }
        }
    }

    fn draw_pip(&self, c: &mut dyn PluginCanvas, suit: Suit, x: f32, y: f32, sz: f32) {
        let key = 0x534F_4C50_0000_0000 ^ self.theme_key ^ ((suit as u64) << 8);
        c.draw_rgba_image(
            key,
            PIP_DIM,
            PIP_DIM,
            &self.pip_rgba[suit as usize],
            x,
            y,
            sz,
            sz,
            0.0,
        );
    }

    fn draw_card_back(
        &self,
        c: &mut dyn PluginCanvas,
        t: PluginTheme,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
    ) {
        c.fill_rect(x, y, w, h, r, t.bg);
        let pad = 5.0;
        let key = 0x534F_4C42_0000_0000 ^ self.theme_key;
        c.draw_rgba_image(
            key,
            self.back_w,
            self.back_h,
            &self.back_rgba,
            x + pad,
            y + pad,
            w - pad * 2.0,
            h - pad * 2.0,
            (r - 3.0).max(2.0),
        );
        c.stroke_rect(x, y, w, h, r, 2.0, t.fg);
        c.stroke_rect(
            x + pad,
            y + pad,
            w - pad * 2.0,
            h - pad * 2.0,
            (r - 3.0).max(2.0),
            1.5,
            t.fg2,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_card_face(
        &self,
        c: &mut dyn PluginCanvas,
        t: PluginTheme,
        card: Card,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        compact: bool,
        playable_badge: bool,
    ) {
        let l = &LAYOUT;
        let red = card.is_red();
        c.fill_rect(x, y, w, h, r, t.bg);
        c.stroke_rect(x, y, w, h, r, 2.0, t.fg);

        let fsz = if compact { l.rank_fsz_tp } else { l.rank_fsz_kl };
        let r_str = card.rank_str();

        // Top-left rank: red cards get a crisp light-interior outlined pill so Red vs Black is unmistakable even in cascades!
        if red {
            let pill_w = if card.rank() == 10 { 38.0 } else { 28.0 };
            let pill_h = 27.0;
            c.fill_rect(x + 5.0, y + 4.0, pill_w, pill_h, 4.0, t.fg1);
            c.stroke_rect(x + 5.0, y + 4.0, pill_w, pill_h, 4.0, 1.5, t.fg);
            c.draw_text(
                x + 5.0 + pill_w * 0.5,
                y + 4.0 + pill_h * 0.5,
                r_str,
                (fsz - 1.0).max(22.0),
                FontWeight::Bold,
                TextAlign::Center,
                t.fg,
            );
        } else {
            c.draw_text(
                x + 8.0,
                y + 16.0,
                r_str,
                fsz,
                FontWeight::Bold,
                TextAlign::Left,
                t.fg,
            );
        }

        // Top-right small suit pip
        let sp = l.small_pip_sz;
        self.draw_pip(c, card.suit(), x + w - sp - 7.0, y + 7.0, sp);

        // Center large suit pip (or Royal court frame for J/Q/K)
        let cp = if compact {
            l.center_pip_tp
        } else {
            l.center_pip_kl
        };
        if card.rank() >= 11 {
            let inset_x = 12.0;
            let inset_y = 32.0;
            c.stroke_rect(
                x + inset_x,
                y + inset_y,
                w - inset_x * 2.0,
                h - inset_y - 14.0,
                4.0,
                1.5,
                if red { t.fg1 } else { t.fg2 },
            );
        }
        self.draw_pip(
            c,
            card.suit(),
            (x + (w - cp) * 0.5).round(),
            (y + (h - cp) * 0.5 + 8.0).round(),
            cp,
        );

        // Bottom-right rank echo
        c.draw_text(
            x + w - 8.0,
            y + h - 15.0,
            r_str,
            (fsz - 2.0).max(22.0),
            FontWeight::SemiBold,
            TextAlign::Right,
            if red { t.fg2 } else { t.fg },
        );

        // Optional TriPeaks playable `±1` corner tick
        if playable_badge {
            c.fill_circle(x + 12.0, y + h - 12.0, 4.5, t.fg);
            c.fill_circle(x + 12.0, y + h - 12.0, 2.0, t.bg);
        }
    }
}

fn draw_cursor_ring(
    c: &mut dyn PluginCanvas,
    t: PluginTheme,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    grabbed_style: bool,
) {
    if grabbed_style {
        c.stroke_rect(x - 4.0, y - 4.0, w + 8.0, h + 8.0, r + 3.0, 3.5, t.fg);
        c.stroke_rect(x - 1.5, y - 1.5, w + 3.0, h + 3.0, r + 1.0, 2.0, t.bg);
    } else {
        c.stroke_rect(x - 4.0, y - 4.0, w + 8.0, h + 8.0, r + 3.0, 3.5, t.fg);
        c.stroke_rect(x - 7.0, y - 7.0, w + 14.0, h + 14.0, r + 5.0, 1.5, t.fg2);
    }
}

fn draw_empty_slot(
    c: &mut dyn PluginCanvas,
    t: PluginTheme,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    glyph: Option<&str>,
) {
    c.fill_rect(x, y, w, h, r, t.bg);
    c.stroke_rect(x, y, w, h, r, 2.0, t.fg1);
    if let Some(g) = glyph {
        c.draw_text(
            x + w * 0.5,
            y + h * 0.5,
            g,
            26.0,
            FontWeight::Bold,
            TextAlign::Center,
            t.fg1,
        );
    }
}

fn col_x_klondike(col: usize) -> f32 {
    LAYOUT.kl_left_x + (col as f32) * (LAYOUT.kl_card_w + LAYOUT.kl_col_gap)
}

fn render_klondike(
    c: &mut dyn PluginCanvas,
    t: PluginTheme,
    g: &KlondikeGame,
    cache: &SolitaireRenderCache,
) {
    let l = &LAYOUT;
    let cw = l.kl_card_w;
    let ch = l.kl_card_h;
    let cr = l.kl_card_r;
    let shake_dx = if g.shake_ms > 0 {
        if (g.shake_ms / 40) % 2 == 0 {
            -4.0
        } else {
            4.0
        }
    } else {
        0.0
    };

    // 1. Stock (`col 0`)
    let sx = col_x_klondike(0);
    let sy = l.kl_top_y;
    if g.stock.is_empty() {
        draw_empty_slot(c, t, sx, sy, cw, ch, cr, Some("↻"));
    } else {
        if g.stock.len() > 4 {
            c.fill_rect(sx + 3.0, sy + 3.0, cw, ch, cr, t.fg2);
        }
        cache.draw_card_back(c, t, sx, sy, cw, ch, cr);
        // Stock count pill
        let cnt = g.stock.len().to_string();
        c.fill_rect(sx + cw - 46.0, sy + ch - 34.0, 40.0, 28.0, 6.0, t.bg);
        c.stroke_rect(sx + cw - 46.0, sy + ch - 34.0, 40.0, 28.0, 6.0, 2.0, t.fg);
        c.draw_text(
            sx + cw - 26.0,
            sy + ch - 20.0,
            &cnt,
            22.0,
            FontWeight::Bold,
            TextAlign::Center,
            t.fg,
        );
    }
    if g.cursor == KlondikeCursor::Top(0) {
        draw_cursor_ring(c, t, sx + shake_dx, sy, cw, ch, cr, false);
    }

    // 2. Waste (`col 1`, fanned up to 3 in Draw 3)
    let wx = col_x_klondike(1);
    let wy = l.kl_top_y;
    if g.waste.is_empty() {
        draw_empty_slot(c, t, wx, wy, cw, ch, cr, None);
        if g.cursor == KlondikeCursor::Top(1) {
            draw_cursor_ring(c, t, wx + shake_dx, wy, cw, ch, cr, false);
        }
    } else {
        let vis = if g.draw_count == 3 {
            g.waste.len().min(3)
        } else {
            1
        };
        let start = g.waste.len() - vis;
        for (i, &card) in g.waste[start..].iter().enumerate() {
            let fx = wx + (i as f32) * l.kl_waste_fan_dx;
            cache.draw_card_face(c, t, card, fx, wy, cw, ch, cr, false, false);
        }
        let top_fx = wx + ((vis - 1) as f32) * l.kl_waste_fan_dx;
        if matches!(g.grabbed, Some(GrabSource::Waste)) {
            draw_cursor_ring(c, t, top_fx, wy, cw, ch, cr, true);
        }
        if g.cursor == KlondikeCursor::Top(1) {
            draw_cursor_ring(c, t, top_fx + shake_dx, wy, cw, ch, cr, false);
        }
    }

    // 3. Foundations `0..4` (`cols 3..=6`)
    for f in 0..4 {
        let fx = col_x_klondike(3 + f);
        let fy = l.kl_top_y;
        if let Some(&top) = g.foundations[f].last() {
            cache.draw_card_face(c, t, top, fx, fy, cw, ch, cr, false, false);
        } else {
            draw_empty_slot(c, t, fx, fy, cw, ch, cr, Some("A"));
            let sp = 18.0;
            cache.draw_pip(
                c,
                Suit::ALL[f],
                fx + (cw - sp) * 0.5,
                fy + ch - 30.0,
                sp,
            );
        }
        if matches!(g.grabbed, Some(GrabSource::Foundation(gf)) if gf == f) {
            draw_cursor_ring(c, t, fx, fy, cw, ch, cr, true);
        }
        if g.cursor == KlondikeCursor::Top(2 + f) {
            draw_cursor_ring(c, t, fx + shake_dx, fy, cw, ch, cr, false);
        }
    }

    // 4. Seven Tableau Columns (`cols 0..7`)
    let max_col_h = UI_SPEC.playfield_bottom_y - l.kl_tableau_y;
    for col in 0..7 {
        let cx = col_x_klondike(col);
        let cy0 = l.kl_tableau_y;
        let pile = &g.tableau[col];
        if pile.is_empty() {
            draw_empty_slot(c, t, cx, cy0, cw, ch, cr, Some("K"));
            if matches!(g.cursor, KlondikeCursor::Tableau { col: cc, .. } if cc == col) {
                draw_cursor_ring(c, t, cx + shake_dx, cy0, cw, ch, cr, false);
            }
            continue;
        }

        // Compress vertical spacing dynamically if a cascade grows very tall
        let down_cnt = pile.iter().filter(|tc| !tc.face_up).count();
        let up_cnt = pile.len().saturating_sub(down_cnt).saturating_sub(1);
        let natural_span =
            (down_cnt as f32) * l.kl_down_step_y + (up_cnt as f32) * l.kl_up_step_y;
        let avail_span = (max_col_h - ch).max(40.0);
        let scale = if natural_span > avail_span {
            avail_span / natural_span
        } else {
            1.0
        };
        let step_down = (l.kl_down_step_y * scale).floor().max(8.0);
        let step_up = (l.kl_up_step_y * scale).floor().max(16.0);

        let mut ys = Vec::with_capacity(pile.len());
        let mut cur_y = cy0;
        for (idx, tc) in pile.iter().enumerate() {
            ys.push(cur_y);
            if tc.face_up {
                cache.draw_card_face(c, t, tc.card, cx, cur_y, cw, ch, cr, false, false);
            } else {
                cache.draw_card_back(c, t, cx, cur_y, cw, ch, cr);
            }
            if idx + 1 < pile.len() {
                cur_y += if tc.face_up { step_up } else { step_down };
            }
        }

        if let Some(GrabSource::Tableau {
            col: gcol,
            start_idx,
        }) = g.grabbed
        {
            if gcol == col && start_idx < ys.len() {
                let top_y = ys[start_idx];
                let bot_y = *ys.last().unwrap() + ch;
                draw_cursor_ring(c, t, cx, top_y, cw, bot_y - top_y, cr, true);
            }
        }

        if let KlondikeCursor::Tableau {
            col: ccol,
            card_idx,
        } = g.cursor
        {
            if ccol == col {
                let idx = card_idx.min(ys.len() - 1);
                let top_y = ys[idx];
                let bot_y = *ys.last().unwrap() + ch;
                draw_cursor_ring(c, t, cx + shake_dx, top_y, cw, bot_y - top_y, cr, false);
            }
        }
    }
}

fn pyramid_xy(idx: usize) -> (f32, f32) {
    let s = PYRAMID_SLOTS[idx];
    let x = LAYOUT.tp_left_x + (s.col_x2 as f32) * LAYOUT.tp_half_step_x;
    let y = LAYOUT.tp_top_y + (s.row as f32) * LAYOUT.tp_row_step_y;
    (x, y)
}

fn render_tripeaks(
    c: &mut dyn PluginCanvas,
    t: PluginTheme,
    g: &TriPeaksGame,
    cache: &SolitaireRenderCache,
    uk: bool,
) {
    let l = &LAYOUT;
    let cw = l.tp_card_w;
    let ch = l.tp_card_h;
    let cr = l.tp_card_r;
    let shake_dx = if g.shake_ms > 0 {
        if (g.shake_ms / 40) % 2 == 0 {
            -4.0
        } else {
            4.0
        }
    } else {
        0.0
    };

    // Draw apex peak pedestals where peaks were cleared
    for apex in 0..3 {
        if g.nodes[apex].removed {
            let (px, py) = pyramid_xy(apex);
            draw_empty_slot(c, t, px, py, cw, ch, cr, Some("★"));
        }
    }

    // Draw rows top-to-bottom (`0..=3`) so lower overlapping rows sit naturally in front
    for idx in 0..PYRAMID_COUNT {
        let node = g.nodes[idx];
        if node.removed {
            continue;
        }
        let (px, py) = pyramid_xy(idx);
        if node.face_up {
            let playable = g.is_playable(idx);
            cache.draw_card_face(c, t, node.card, px, py, cw, ch, cr, true, playable);
        } else {
            cache.draw_card_back(c, t, px, py, cw, ch, cr);
        }
    }

    // Highlight cursor on pyramid
    if let TriPeaksCursor::Pyramid(idx) = g.cursor {
        if idx < PYRAMID_COUNT && !g.nodes[idx].removed {
            let (px, py) = pyramid_xy(idx);
            draw_cursor_ring(c, t, px + shake_dx, py, cw, ch, cr, false);
        }
    }

    // Centered Bottom Stock + Active Waste Tray (`404..620` -> centered horizontally!)
    let by = l.tp_bottom_y;
    let stock_x = 404.0;
    if g.stock.is_empty() {
        draw_empty_slot(c, t, stock_x, by, cw, ch, cr, Some("0"));
    } else {
        if g.stock.len() > 2 {
            c.fill_rect(stock_x - 4.0, by + 4.0, cw, ch, cr, t.fg2);
        }
        cache.draw_card_back(c, t, stock_x, by, cw, ch, cr);
        let cnt = format!("{}", g.stock.len());
        c.fill_rect(stock_x + 14.0, by + ch * 0.5 - 17.0, cw - 28.0, 34.0, 6.0, t.bg);
        c.stroke_rect(
            stock_x + 14.0,
            by + ch * 0.5 - 17.0,
            cw - 28.0,
            34.0,
            6.0,
            2.0,
            t.fg,
        );
        c.draw_text(
            stock_x + cw * 0.5,
            by + ch * 0.5,
            &cnt,
            24.0,
            FontWeight::Bold,
            TextAlign::Center,
            t.fg,
        );
    }
    if matches!(g.cursor, TriPeaksCursor::Stock) {
        draw_cursor_ring(c, t, stock_x + shake_dx, by, cw, ch, cr, false);
    }

    // Arrow between Stock and Active Waste
    c.draw_text(
        512.0,
        by + ch * 0.5,
        "→",
        28.0,
        FontWeight::Bold,
        TextAlign::Center,
        t.fg2,
    );

    // Active Waste Pile (`±1` target)
    let waste_x = 532.0;
    if g.waste.len() > 1 {
        let prev = g.waste[g.waste.len() - 2];
        cache.draw_card_face(c, t, prev, waste_x - 10.0, by + 3.0, cw, ch, cr, true, false);
    }
    if let Some(top) = g.active_waste_card() {
        cache.draw_card_face(c, t, top, waste_x, by, cw, ch, cr, true, false);
        c.stroke_rect(waste_x - 2.0, by - 2.0, cw + 4.0, ch + 4.0, cr + 1.0, 2.5, t.fg);
    }

    // Peak bonus toast via shared NativeToastPopup
    if g.banner_ms > 0 {
        let msg = if uk {
            &g.banner_text_uk
        } else {
            &g.banner_text_en
        };
        draw_toast_popup(c, t, msg, "", ToastPosition::TopPlayfield);
    }
}

pub fn render_solitaire_suite(
    c: &mut dyn PluginCanvas,
    t: PluginTheme,
    suite: &SolitaireSuite,
    audio: &HudAudioState,
    cache: &mut SolitaireRenderCache,
    _now_ms: u64,
    uk: bool,
) {
    if suite.help_modal.open {
        suite.help_modal.draw(c, t, &SOLITAIRE_HELP, uk, audio.status);
        return;
    }

    cache.ensure_theme(t);

    c.fill_rect(
        0.0,
        UI_SPEC.header_band_h,
        UI_SPEC.screen_w,
        UI_SPEC.screen_h - UI_SPEC.header_band_h,
        0.0,
        t.bg,
    );

    let title = if uk { "Пасьянс" } else { "Solitaire" };
    draw_header(c, t, title, audio.status);

    let mode_lbl = suite.mode.short_badge(uk);
    let left_status = match suite.mode {
        SolitaireMode::KlondikeDraw1 | SolitaireMode::KlondikeDraw3 => {
            if suite.klondike.all_tableau_revealed() && !suite.klondike.won {
                if uk {
                    format!("{mode_lbl}  •  Автозбір готовий")
                } else {
                    format!("{mode_lbl}  •  Auto-Win Ready")
                }
            } else {
                mode_lbl.to_string()
            }
        }
        SolitaireMode::TriPeaks => {
            if uk {
                format!(
                    "{mode_lbl}  •  Роздача #{}  •  x{}",
                    suite.tripeaks.deal_number, suite.tripeaks.streak
                )
            } else {
                format!(
                    "{mode_lbl}  •  Deal #{}  •  x{}",
                    suite.tripeaks.deal_number, suite.tripeaks.streak
                )
            }
        }
    };

    let score = suite.current_score();
    let moves = suite.current_moves();
    let clock = fmt_clock_sec(suite.elapsed_sec);
    let right_status = if uk {
        format!("{score} очк  •  {moves} хід  •  {clock}")
    } else {
        format!("{score} pts  •  {moves} mv  •  {clock}")
    };
    draw_status_strip(c, t, &left_status, &right_status);

    match suite.mode {
        SolitaireMode::KlondikeDraw1 | SolitaireMode::KlondikeDraw3 => {
            render_klondike(c, t, &suite.klondike, cache);
        }
        SolitaireMode::TriPeaks => {
            render_tripeaks(c, t, &suite.tripeaks, cache, uk);
        }
    }

    // Native Victory / Round Cleared / Dead-End Confirm Popup
    suite.result_popup.draw(c, t);
}
