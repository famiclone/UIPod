//! Declarative `LayoutSpec` and 4-shade vector + custom pixel-pip card renderer
//! for `Solitaire` (`Klondike Draw 1/3` & `TriPeaks`).

use uipod_plugin_sdk::puzzle_kit::{
    draw_hud_footer, draw_hud_header, fmt_clock_sec, rgb_to_rgba, theme_hash, HudAudioState,
    PluginCanvas, HUD_LAYOUT,
};
use uipod_plugin_sdk::{FontWeight, PluginTheme, TextAlign};

use crate::cards::{Card, Suit};
use crate::klondike::{GrabSource, KlondikeCursor, KlondikeGame};
use crate::tripeaks::{TriPeaksCursor, TriPeaksGame, PYRAMID_COUNT, PYRAMID_SLOTS};
use crate::{SolitaireMode, SolitaireSuite};

pub struct SolitaireLayoutSpec {
    // Klondike geometry (`1024x768`)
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
    // TriPeaks geometry (`1024x768`)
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
    kl_card_h: 146.0,
    kl_card_r: 8.0,
    kl_col_gap: 26.0,
    kl_left_x: 56.0, // 7 * 108 + 6 * 26 = 912 -> (1024 - 912)/2 = 56
    kl_top_y: HUD_LAYOUT.playfield_top + 14.0,
    kl_tableau_y: HUD_LAYOUT.playfield_top + 178.0,
    kl_waste_fan_dx: 26.0,
    kl_down_step_y: 16.0,
    kl_up_step_y: 28.0,

    tp_card_w: 88.0,
    tp_card_h: 124.0,
    tp_card_r: 7.0,
    tp_half_step_x: 48.0, // 18 * 48 + 88 = 952 -> (1024 - 952)/2 = 36
    tp_left_x: 36.0,
    tp_top_y: HUD_LAYOUT.playfield_top + 18.0,
    tp_row_step_y: 72.0,
    tp_bottom_y: HUD_LAYOUT.playfield_top + 486.0,

    rank_fsz_kl: 22.0,
    rank_fsz_tp: 20.0,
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
            let pill_w = if card.rank() == 10 { 32.0 } else { 24.0 };
            let pill_h = 22.0;
            c.fill_rect(x + 5.0, y + 4.0, pill_w, pill_h, 4.0, t.fg1);
            c.stroke_rect(x + 5.0, y + 4.0, pill_w, pill_h, 4.0, 1.5, t.fg);
            c.draw_text(
                x + 5.0 + pill_w * 0.5,
                y + 4.0 + pill_h * 0.5,
                r_str,
                fsz - 2.0,
                FontWeight::Bold,
                TextAlign::Center,
                t.fg,
            );
        } else {
            c.draw_text(
                x + 8.0,
                y + 15.0,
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
            y + h - 14.0,
            r_str,
            fsz - 3.0,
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
    uk: bool,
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
        c.fill_rect(sx + cw - 36.0, sy + ch - 26.0, 30.0, 20.0, 5.0, t.bg);
        c.stroke_rect(sx + cw - 36.0, sy + ch - 26.0, 30.0, 20.0, 5.0, 1.5, t.fg);
        c.draw_text(
            sx + cw - 21.0,
            sy + ch - 16.0,
            &cnt,
            15.0,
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

    // 3. Auto-Complete hint badge in gap (`col 2`) when unlocked
    if g.all_tableau_revealed() && !g.autocompleting {
        let gx = col_x_klondike(2) + 8.0;
        let gy = l.kl_top_y + 46.0;
        c.fill_rect(gx - 8.0, gy, cw, 54.0, 8.0, t.fg);
        c.draw_text(
            gx - 8.0 + cw * 0.5,
            gy + 18.0,
            "R1",
            19.0,
            FontWeight::Bold,
            TextAlign::Center,
            t.bg,
        );
        c.draw_text(
            gx - 8.0 + cw * 0.5,
            gy + 39.0,
            if uk { "Автозбір" } else { "Auto-Win" },
            15.0,
            FontWeight::SemiBold,
            TextAlign::Center,
            t.fg1,
        );
    }

    // 4. Foundations `0..4` (`cols 3..=6`)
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

    // 5. Seven Tableau Columns (`cols 0..7`)
    let max_col_h = HUD_LAYOUT.playfield_bottom - l.kl_tableau_y - 10.0;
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

    // Bottom Tray: Deal Badge | Stock (`X` / `A`) | Active Waste Card | Streak Multiplier Panel
    let by = l.tp_bottom_y;

    // Left info card: Deal + Remaining Pyramid Cards
    let info_x = 36.0;
    let info_w = 248.0;
    c.fill_rect(info_x, by + 12.0, info_w, ch - 24.0, 8.0, t.bg);
    c.stroke_rect(info_x, by + 12.0, info_w, ch - 24.0, 8.0, 2.0, t.fg1);
    let deal_lbl = if uk {
        format!("РОЗДАЧА #{}", g.deal_number)
    } else {
        format!("DEAL #{}", g.deal_number)
    };
    let rem_lbl = if uk {
        format!("У піраміді: {} карт", g.remaining_pyramid_cards())
    } else {
        format!("Cards left: {}", g.remaining_pyramid_cards())
    };
    c.draw_text(
        info_x + info_w * 0.5,
        by + 42.0,
        &deal_lbl,
        20.0,
        FontWeight::Bold,
        TextAlign::Center,
        t.fg,
    );
    c.draw_text(
        info_x + info_w * 0.5,
        by + 78.0,
        &rem_lbl,
        18.0,
        FontWeight::Medium,
        TextAlign::Center,
        t.fg2,
    );

    // Center-left: Stock Pile
    let stock_x = 382.0;
    if g.stock.is_empty() {
        draw_empty_slot(c, t, stock_x, by, cw, ch, cr, Some("0"));
    } else {
        if g.stock.len() > 2 {
            c.fill_rect(stock_x - 4.0, by + 4.0, cw, ch, cr, t.fg2);
        }
        cache.draw_card_back(c, t, stock_x, by, cw, ch, cr);
        let cnt = format!("{}", g.stock.len());
        c.fill_rect(stock_x + 14.0, by + ch * 0.5 - 15.0, cw - 28.0, 30.0, 6.0, t.bg);
        c.stroke_rect(
            stock_x + 14.0,
            by + ch * 0.5 - 15.0,
            cw - 28.0,
            30.0,
            6.0,
            2.0,
            t.fg,
        );
        c.draw_text(
            stock_x + cw * 0.5,
            by + ch * 0.5,
            &cnt,
            20.0,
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
        494.0,
        by + ch * 0.5,
        "→",
        24.0,
        FontWeight::Bold,
        TextAlign::Center,
        t.fg2,
    );

    // Center-right: Active Waste Pile (`±1` target!)
    let waste_x = 520.0;
    if g.waste.len() > 1 {
        let prev = g.waste[g.waste.len() - 2];
        cache.draw_card_face(c, t, prev, waste_x - 10.0, by + 3.0, cw, ch, cr, true, false);
    }
    if let Some(top) = g.active_waste_card() {
        cache.draw_card_face(c, t, top, waste_x, by, cw, ch, cr, true, false);
        c.stroke_rect(waste_x - 2.0, by - 2.0, cw + 4.0, ch + 4.0, cr + 1.0, 2.5, t.fg);
    }

    // Right: Combo Streak Multiplier Card
    let str_x = 696.0;
    let str_w = 292.0;
    let active_combo = g.streak > 0;
    c.fill_rect(
        str_x,
        by + 12.0,
        str_w,
        ch - 24.0,
        8.0,
        if active_combo { t.fg } else { t.bg },
    );
    c.stroke_rect(str_x, by + 12.0, str_w, ch - 24.0, 8.0, 2.0, t.fg);
    let st_hdr = if uk { "СЕРІЯ (КОМБО)" } else { "STREAK MULTIPLIER" };
    let st_val = if g.streak > 0 {
        format!("x{}  (+{})", g.streak, g.streak * 100)
    } else if uk {
        "x0  •  ±1 або K↔A".to_string()
    } else {
        "x0  •  Play ±1 (K↔A)".to_string()
    };
    c.draw_text(
        str_x + str_w * 0.5,
        by + 40.0,
        st_hdr,
        16.0,
        FontWeight::SemiBold,
        TextAlign::Center,
        if active_combo { t.fg1 } else { t.fg2 },
    );
    c.draw_text(
        str_x + str_w * 0.5,
        by + 76.0,
        &st_val,
        24.0,
        FontWeight::Bold,
        TextAlign::Center,
        if active_combo { t.bg } else { t.fg },
    );

    // Peak bonus toast banner
    if g.banner_ms > 0 {
        let msg = if uk {
            &g.banner_text_uk
        } else {
            &g.banner_text_en
        };
        let bw = 420.0;
        let bh = 40.0;
        let bx = (HUD_LAYOUT.screen_w - bw) * 0.5;
        let b_y = l.tp_bottom_y - 48.0;
        c.fill_rect(bx, b_y, bw, bh, 8.0, t.fg);
        c.draw_text(
            bx + bw * 0.5,
            b_y + bh * 0.5,
            msg,
            19.0,
            FontWeight::Bold,
            TextAlign::Center,
            t.bg,
        );
    }
}

pub fn render_solitaire_suite(
    c: &mut dyn PluginCanvas,
    t: PluginTheme,
    suite: &SolitaireSuite,
    audio: &HudAudioState,
    cache: &mut SolitaireRenderCache,
    now_ms: u64,
    uk: bool,
) {
    cache.ensure_theme(t);

    c.fill_rect(0.0, 0.0, HUD_LAYOUT.screen_w, HUD_LAYOUT.screen_h, 0.0, t.bg);

    let title = if uk { "ПАСЬЯНС" } else { "SOLITAIRE" };
    let mode_lbl = suite.mode.short_badge(uk);
    let score = suite.current_score();
    let moves = suite.current_moves();
    let clock = fmt_clock_sec(suite.elapsed_sec);
    let stats = if uk {
        format!("{clock}  •  {score} очк  •  {moves} хід")
    } else {
        format!("{clock}  •  {score} pts  •  {moves} mv")
    };

    draw_hud_header(c, t, title, mode_lbl, audio, &stats, now_ms, uk);

    match suite.mode {
        SolitaireMode::KlondikeDraw1 | SolitaireMode::KlondikeDraw3 => {
            render_klondike(c, t, &suite.klondike, cache, uk);
        }
        SolitaireMode::TriPeaks => {
            render_tripeaks(c, t, &suite.tripeaks, cache, uk);
        }
    }

    let legend = match suite.mode {
        SolitaireMode::KlondikeDraw1 | SolitaireMode::KlondikeDraw3 => {
            if suite.klondike.grabbed.is_some() {
                if uk {
                    "A: Покласти  •  X: Авто-хід  •  B: Скасувати  •  Y/L1: Назад  •  START: Меню"
                } else {
                    "A: Place  •  X: Auto-Move  •  B: Cancel  •  Y/L1: Undo  •  START: Menu"
                }
            } else if uk {
                "A: Взяти/Колода  •  X: Авто-хід  •  Y/L1: Назад  •  R1: Автозбір  •  START: Меню"
            } else {
                "A: Pick/Draw  •  X: Auto-Move  •  Y/L1: Undo  •  R1: Auto-Win  •  START: Menu"
            }
        }
        SolitaireMode::TriPeaks => {
            if uk {
                "◀▶: Відкриті карти  •  A: Зіграти (±1)  •  X: З колоди  •  Y/L1: Назад  •  START: Меню"
            } else {
                "◀▶: Exposed Cards  •  A: Play (±1)  •  X: Draw Stock  •  Y/L1: Undo  •  START: Menu"
            }
        }
    };
    draw_hud_footer(c, t, legend);

    // Non-intrusive end-of-deal banner (matching Tetris / Snake style, zero modal menu box!)
    let status_banner: Option<(&str, String)> = match suite.mode {
        SolitaireMode::KlondikeDraw1 | SolitaireMode::KlondikeDraw3 if suite.klondike.won => Some((
            if uk { "ПЕРЕМОГА!" } else { "YOU WIN!" },
            if uk {
                "A: Нова роздача  •  START / B: Меню".to_string()
            } else {
                "A: Play Again  •  START / B: Menu".to_string()
            },
        )),
        SolitaireMode::TriPeaks if suite.tripeaks.round_cleared => Some((
            if uk {
                "УСІ 3 ПІКИ ОЧИЩЕНО!"
            } else {
                "ALL 3 PEAKS CLEARED!"
            },
            if uk {
                "A: Наступна роздача  •  START / B: Меню".to_string()
            } else {
                "A: Next Deal  •  START / B: Menu".to_string()
            },
        )),
        SolitaireMode::TriPeaks if suite.tripeaks.no_more_moves => Some((
            if uk {
                "ХОДІВ БІЛЬШЕ НЕМАЄ"
            } else {
                "NO MORE MOVES"
            },
            if uk {
                "Y/L1: Скасувати  •  A: Нова гра  •  START: Меню".to_string()
            } else {
                "Y/L1: Undo  •  A: New Game  •  START: Menu".to_string()
            },
        )),
        _ => None,
    };

    if let Some((hdr_msg, sub_msg)) = status_banner {
        let bw = 520.0;
        let bh = 108.0;
        let bx = (HUD_LAYOUT.screen_w - bw) * 0.5;
        let by = (HUD_LAYOUT.screen_h - bh) * 0.5;
        c.fill_rect(bx, by, bw, bh, 10.0, t.bg);
        c.stroke_rect(bx, by, bw, bh, 10.0, 4.0, t.fg);
        c.draw_text(
            HUD_LAYOUT.screen_w * 0.5,
            by + 36.0,
            hdr_msg,
            28.0,
            FontWeight::Bold,
            TextAlign::Center,
            t.fg,
        );
        c.draw_text(
            HUD_LAYOUT.screen_w * 0.5,
            by + 76.0,
            &sub_msg,
            19.0,
            FontWeight::SemiBold,
            TextAlign::Center,
            t.fg2,
        );
    }
}
