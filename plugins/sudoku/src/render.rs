//! Declarative `SudokuLayoutSpec` and crisp 4-shade `9x9` grid, `3x3` Pencil Marks,
//! `Hold A` `3x3` Quick-Dial popup, and side-panel renderer (`1024x768`) for `Sudoku`.

use uipod_plugin_sdk::puzzle_kit::{
    build_bayer_rgba, draw_hud_footer, draw_hud_header, fmt_clock_sec, theme_hash, HudAudioState,
    PluginCanvas, HUD_LAYOUT,
};
use uipod_plugin_sdk::{FontWeight, PluginTheme, TextAlign};

use crate::solver::box_index;
use crate::SudokuApp;

pub struct SudokuLayoutSpec {
    pub grid_x: f32,
    pub grid_y: f32,
    pub cell_px: f32,
    pub grid_px: f32,
    pub given_fsz: f32,
    pub player_fsz: f32,
    pub note_fsz: f32,
    pub side_x: f32,
    pub side_w: f32,
    pub mode_card_h: f32,
    pub palette_card_h: f32,
    pub digit_btn_w: f32,
    pub digit_btn_h: f32,
    pub digit_btn_gap: f32,
    pub dial_cell_px: f32,
    pub dial_gap: f32,
    pub dial_pad: f32,
}

pub const LAYOUT: SudokuLayoutSpec = SudokuLayoutSpec {
    grid_x: 34.0,
    grid_y: HUD_LAYOUT.playfield_top + 33.0,
    cell_px: 66.0,
    grid_px: 594.0, // 9 * 66
    given_fsz: 34.0,
    player_fsz: 33.0,
    note_fsz: 14.0,
    side_x: 654.0,
    side_w: 342.0,
    mode_card_h: 76.0,
    palette_card_h: 312.0,
    digit_btn_w: 98.0,
    digit_btn_h: 76.0,
    digit_btn_gap: 10.0,
    dial_cell_px: 54.0,
    dial_gap: 6.0,
    dial_pad: 10.0,
};

pub struct SudokuRenderCache {
    theme_key: u64,
    peer_rgba: Vec<u8>,
    match_rgba: Vec<u8>,
    pub modal_shadow: (u64, u32, u32, Vec<u8>),
}

impl Default for SudokuRenderCache {
    fn default() -> Self {
        Self {
            theme_key: 0,
            peer_rgba: Vec::new(),
            match_rgba: Vec::new(),
            modal_shadow: (0, 0, 0, Vec::new()),
        }
    }
}

impl SudokuRenderCache {
    fn ensure_theme(&mut self, t: PluginTheme) {
        let th = theme_hash(t);
        if self.theme_key == th && !self.peer_rgba.is_empty() {
            return;
        }
        self.theme_key = th;
        // 33x33 -> 66x66 2x2 pixel-locked Bayer dither for peer row/col/box & matching-digit cells
        build_bayer_rgba(&mut self.peer_rgba, 33, 33, t.bg, t.fg1, 4, 255);
        build_bayer_rgba(&mut self.match_rgba, 33, 33, t.fg1, t.fg2, 6, 255);
    }
}

pub fn render_sudoku_app(
    c: &mut dyn PluginCanvas,
    t: PluginTheme,
    app: &SudokuApp,
    audio: &HudAudioState,
    cache: &mut SudokuRenderCache,
    now_ms: u64,
    uk: bool,
) {
    cache.ensure_theme(t);
    let l = &LAYOUT;

    c.fill_rect(0.0, 0.0, HUD_LAYOUT.screen_w, HUD_LAYOUT.screen_h, 0.0, t.bg);

    let title = if uk { "СУДОКУ" } else { "SUDOKU" };
    let badge = app.difficulty.title(uk);
    let clock = fmt_clock_sec(app.elapsed_sec);
    let filled = app.grid.iter().filter(|&&v| v != 0).count();
    let stats = format!("{clock}  •  {filled}/81");
    draw_hud_header(c, t, title, badge, audio, &stats, now_ms, uk);

    let cur_idx = app.cursor_row * 9 + app.cursor_col;
    let cur_box = box_index(app.cursor_row, app.cursor_col);
    let highlight_digit = if app.grid[cur_idx] != 0 {
        app.grid[cur_idx]
    } else {
        app.brush_digit
    };

    let peer_key = 0x5355_4450_0000_0000 ^ cache.theme_key;
    let match_key = 0x5355_444D_0000_0000 ^ cache.theme_key;

    // 1. Cell backgrounds, digits, conflict badges, and 3x3 Pencil Notes
    for r in 0..9usize {
        for col in 0..9usize {
            let idx = r * 9 + col;
            let cx = l.grid_x + (col as f32) * l.cell_px;
            let cy = l.grid_y + (r as f32) * l.cell_px;
            let val = app.grid[idx];
            let is_given = app.given[idx] != 0;
            let is_conflict = app.conflicts[idx];
            let is_peer = r == app.cursor_row
                || col == app.cursor_col
                || box_index(r, col) == cur_box;
            let is_same_digit = val != 0 && val == highlight_digit;

            if is_conflict {
                c.fill_rect(cx + 2.0, cy + 2.0, l.cell_px - 4.0, l.cell_px - 4.0, 6.0, t.fg);
            } else if is_same_digit {
                c.draw_rgba_image(
                    match_key,
                    33,
                    33,
                    &cache.match_rgba,
                    cx,
                    cy,
                    l.cell_px,
                    l.cell_px,
                    0.0,
                );
            } else if is_peer {
                c.draw_rgba_image(
                    peer_key,
                    33,
                    33,
                    &cache.peer_rgba,
                    cx,
                    cy,
                    l.cell_px,
                    l.cell_px,
                    0.0,
                );
            } else {
                c.fill_rect(cx, cy, l.cell_px, l.cell_px, 0.0, t.bg);
            }

            if val != 0 {
                // Subtle corner anchor bar on Givens so Givens vs Player digits are unmistakable!
                if is_given && !is_conflict {
                    c.fill_rect(cx + 4.0, cy + l.cell_px - 7.0, l.cell_px - 8.0, 3.0, 1.0, t.fg2);
                }
                if is_conflict {
                    c.fill_circle(cx + l.cell_px - 11.0, cy + 11.0, 4.0, t.bg);
                }
                let s = (b'0' + val) as char;
                let mut buf = [0u8; 4];
                let txt = s.encode_utf8(&mut buf);
                c.draw_text(
                    cx + l.cell_px * 0.5,
                    cy + l.cell_px * 0.5 - (if is_given { 1.0 } else { 0.0 }),
                    txt,
                    if is_given { l.given_fsz } else { l.player_fsz },
                    if is_given {
                        FontWeight::Bold
                    } else {
                        FontWeight::Medium
                    },
                    TextAlign::Center,
                    if is_conflict {
                        t.bg
                    } else if is_given {
                        t.fg
                    } else {
                        t.fg2
                    },
                );
            } else {
                let notes = app.notes[idx];
                if notes != 0 {
                    let sub = (l.cell_px - 8.0) / 3.0;
                    for d in 1..=9u8 {
                        if (notes & (1u16 << d)) != 0 {
                            let nr = ((d - 1) / 3) as f32;
                            let nc = ((d - 1) % 3) as f32;
                            let nx = cx + 4.0 + (nc + 0.5) * sub;
                            let ny = cy + 4.0 + (nr + 0.5) * sub;
                            let ch = (b'0' + d) as char;
                            let mut b = [0u8; 4];
                            let ns = ch.encode_utf8(&mut b);
                            let is_hl = d == highlight_digit;
                            c.draw_text(
                                nx,
                                ny,
                                ns,
                                l.note_fsz,
                                if is_hl {
                                    FontWeight::Bold
                                } else {
                                    FontWeight::SemiBold
                                },
                                TextAlign::Center,
                                if is_hl { t.fg } else { t.fg2 },
                            );
                        }
                    }
                }
            }
        }
    }

    // 2. Crisp Grid Dividers (`1.5px` cell lines, `3.5px` 3x3 box lines, `4px` outer frame)
    for i in 1..9usize {
        if i % 3 == 0 {
            continue;
        }
        let x = l.grid_x + (i as f32) * l.cell_px;
        let y = l.grid_y + (i as f32) * l.cell_px;
        c.draw_line(x, l.grid_y, x, l.grid_y + l.grid_px, 1.5, t.fg1);
        c.draw_line(l.grid_x, y, l.grid_x + l.grid_px, y, 1.5, t.fg1);
    }
    for i in [3usize, 6] {
        let x = l.grid_x + (i as f32) * l.cell_px;
        let y = l.grid_y + (i as f32) * l.cell_px;
        c.draw_line(x, l.grid_y, x, l.grid_y + l.grid_px, 3.5, t.fg);
        c.draw_line(l.grid_x, y, l.grid_x + l.grid_px, y, 3.5, t.fg);
    }
    c.stroke_rect(l.grid_x, l.grid_y, l.grid_px, l.grid_px, 2.0, 4.0, t.fg);

    // 3. Active Cell Cursor Double-Ring
    {
        let cx = l.grid_x + (app.cursor_col as f32) * l.cell_px;
        let cy = l.grid_y + (app.cursor_row as f32) * l.cell_px;
        c.stroke_rect(
            cx + 1.5,
            cy + 1.5,
            l.cell_px - 3.0,
            l.cell_px - 3.0,
            4.0,
            4.0,
            t.fg,
        );
        c.stroke_rect(
            cx + 5.0,
            cy + 5.0,
            l.cell_px - 10.0,
            l.cell_px - 10.0,
            2.0,
            2.0,
            t.bg,
        );
    }

    // ---- 4. Right Side Panel (`x = 654..996`) ----
    let sx = l.side_x;
    let sw = l.side_w;
    let sy0 = l.grid_y;

    // Mode Badge Card (`INK` vs `PENCIL NOTES` vs `SOLVED`)
    let inv_card = app.notes_mode || app.solved;
    c.fill_rect(
        sx,
        sy0,
        sw,
        l.mode_card_h,
        8.0,
        if inv_card { t.fg } else { t.bg },
    );
    c.stroke_rect(sx, sy0, sw, l.mode_card_h, 8.0, 2.5, t.fg);
    let m_title = if app.solved {
        if uk {
            "СУДОКУ РОЗВ'ЯЗАНО!"
        } else {
            "PUZZLE SOLVED!"
        }
    } else if app.notes_mode {
        if uk {
            "РЕЖИМ: НОТАТКИ ✎"
        } else {
            "MODE: PENCIL MARKS ✎"
        }
    } else if uk {
        "РЕЖИМ: ФІНАЛЬНИЙ ВВІД"
    } else {
        "MODE: INK DIGIT"
    };
    let m_sub = if app.solved {
        if uk {
            "A: Нова гра  •  START / B: Меню"
        } else {
            "A: Next Puzzle  •  START / B: Menu"
        }
    } else if uk {
        "X: Перемкнути Ввід / Нотатки"
    } else {
        "Press X to toggle Ink / Marks"
    };
    c.draw_text(
        sx + sw * 0.5,
        sy0 + 26.0,
        m_title,
        20.0,
        FontWeight::Bold,
        TextAlign::Center,
        if inv_card { t.bg } else { t.fg },
    );
    c.draw_text(
        sx + sw * 0.5,
        sy0 + 54.0,
        m_sub,
        16.0,
        FontWeight::Medium,
        TextAlign::Center,
        if inv_card { t.fg1 } else { t.fg2 },
    );

    // `1..9` Brush & Remaining-Count 3x3 Selector Card
    let py = sy0 + l.mode_card_h + 14.0;
    c.fill_rect(sx, py, sw, l.palette_card_h, 8.0, t.bg);
    c.stroke_rect(sx, py, sw, l.palette_card_h, 8.0, 2.0, t.fg1);
    c.draw_text(
        sx + sw * 0.5,
        py + 22.0,
        if uk {
            "ПЕНЗЕЛЬ L1/R1 • ЗАЛИШОК ЦИФР"
        } else {
            "BRUSH L1/R1 • REMAINING DIGITS"
        },
        15.0,
        FontWeight::Bold,
        TextAlign::Center,
        t.fg2,
    );

    let counts = app.digit_remaining_counts();
    let grid3_w = 3.0 * l.digit_btn_w + 2.0 * l.digit_btn_gap;
    let bx0 = sx + (sw - grid3_w) * 0.5;
    let by0 = py + 44.0;

    for d in 1..=9u8 {
        let idx = (d - 1) as usize;
        let gr = idx / 3;
        let gc = idx % 3;
        let bx = bx0 + (gc as f32) * (l.digit_btn_w + l.digit_btn_gap);
        let by = by0 + (gr as f32) * (l.digit_btn_h + l.digit_btn_gap);
        let active = app.brush_digit == d;
        let rem = counts[idx];
        let done = rem == 0;

        c.fill_rect(
            bx,
            by,
            l.digit_btn_w,
            l.digit_btn_h,
            7.0,
            if active {
                t.fg
            } else if done {
                t.fg1
            } else {
                t.bg
            },
        );
        c.stroke_rect(
            bx,
            by,
            l.digit_btn_w,
            l.digit_btn_h,
            7.0,
            if active { 3.0 } else { 1.5 },
            if active { t.fg } else { t.fg2 },
        );

        let d_txt = d.to_string();
        c.draw_text(
            bx + l.digit_btn_w * 0.5,
            by + 28.0,
            &d_txt,
            26.0,
            FontWeight::Bold,
            TextAlign::Center,
            if active {
                t.bg
            } else if done {
                t.fg2
            } else {
                t.fg
            },
        );

        let sub = if done {
            "✓".to_string()
        } else if uk {
            format!("ще {rem}")
        } else {
            format!("{rem} left")
        };
        c.draw_text(
            bx + l.digit_btn_w * 0.5,
            by + 58.0,
            &sub,
            15.0,
            FontWeight::SemiBold,
            TextAlign::Center,
            if active { t.fg1 } else { t.fg2 },
        );
    }

    // Bottom Stats & Quick-Dial Guide Card
    let iy = py + l.palette_card_h + 14.0;
    let ih = (l.grid_y + l.grid_px) - iy;
    c.fill_rect(sx, iy, sw, ih, 8.0, t.bg);
    c.stroke_rect(sx, iy, sw, ih, 8.0, 2.0, t.fg1);

    let conflict_cnt = app.conflicts.iter().filter(|&&b| b).count();
    let best_t = app.best_times_sec[app.difficulty as usize];
    let best_lbl = if best_t > 0 {
        fmt_clock_sec(best_t)
    } else {
        "--:--".to_string()
    };

    let line1 = if uk {
        format!("Конфлікти: {conflict_cnt}   •   Підказки: {}", app.hints_used)
    } else {
        format!("Conflicts: {conflict_cnt}   •   Hints: {}", app.hints_used)
    };
    let line2 = if uk {
        format!("Рекорд ({}) : {best_lbl}", app.difficulty.title(true))
    } else {
        format!("Best ({}) : {best_lbl}", app.difficulty.title(false))
    };
    let line3 = if uk {
        "Затисни A + Хрестовина = 3x3 набір (1..9)"
    } else {
        "Hold A + D-Pad = 3x3 Quick-Dial (1..9)"
    };
    let line4 = if uk {
        "SELECT: Розумна підказка  •  Y: Стерти/Undo"
    } else {
        "SELECT: Smart Hint  •  Y: Clear / Undo"
    };

    c.draw_text(sx + 16.0, iy + 28.0, &line1, 17.0, FontWeight::Bold, TextAlign::Left, t.fg);
    c.draw_text(sx + 16.0, iy + 58.0, &line2, 17.0, FontWeight::SemiBold, TextAlign::Left, t.fg2);
    c.fill_rect(sx + 14.0, iy + 78.0, sw - 28.0, 1.0, 0.0, t.fg1);
    c.draw_text(sx + 16.0, iy + 102.0, line3, 16.0, FontWeight::Medium, TextAlign::Left, t.fg2);
    c.draw_text(sx + 16.0, iy + 132.0, line4, 16.0, FontWeight::Medium, TextAlign::Left, t.fg2);

    // ---- 5. `Hold A` `3x3` Quick-Dial Radial/Grid Popup ----
    if let Some((dx, dy)) = app.active_quick_dial() {
        let dial_span = 3.0 * l.dial_cell_px + 2.0 * l.dial_gap + 2.0 * l.dial_pad;
        let anchor_cx = l.grid_x + (app.cursor_col as f32 + 0.5) * l.cell_px;
        let anchor_cy = l.grid_y + (app.cursor_row as f32 + 0.5) * l.cell_px;
        let px = (anchor_cx - dial_span * 0.5).clamp(18.0, l.side_x - dial_span - 12.0);
        let py_d = (anchor_cy - dial_span * 0.5)
            .clamp(HUD_LAYOUT.playfield_top + 8.0, HUD_LAYOUT.playfield_bottom - dial_span - 8.0);

        c.fill_rect(px + 6.0, py_d + 6.0, dial_span, dial_span, 10.0, t.fg2);
        c.fill_rect(px, py_d, dial_span, dial_span, 10.0, t.bg);
        c.stroke_rect(px, py_d, dial_span, dial_span, 10.0, 3.0, t.fg);

        let aimed_digit = crate::dial_digit_from_dir(dx, dy);
        for dr in 0..3i32 {
            for dc in 0..3i32 {
                let d = (dr * 3 + dc + 1) as u8;
                let bx = px + l.dial_pad + (dc as f32) * (l.dial_cell_px + l.dial_gap);
                let by = py_d + l.dial_pad + (dr as f32) * (l.dial_cell_px + l.dial_gap);
                let sel = d == aimed_digit;
                c.fill_rect(
                    bx,
                    by,
                    l.dial_cell_px,
                    l.dial_cell_px,
                    6.0,
                    if sel { t.fg } else { t.bg },
                );
                c.stroke_rect(
                    bx,
                    by,
                    l.dial_cell_px,
                    l.dial_cell_px,
                    6.0,
                    if sel { 2.5 } else { 1.5 },
                    if sel { t.fg } else { t.fg1 },
                );
                let ds = d.to_string();
                c.draw_text(
                    bx + l.dial_cell_px * 0.5,
                    by + l.dial_cell_px * 0.5,
                    &ds,
                    24.0,
                    FontWeight::Bold,
                    TextAlign::Center,
                    if sel { t.bg } else { t.fg },
                );
            }
        }
    }

    // Footer Legend
    let legend = if app.active_quick_dial().is_some() {
        if uk {
            "Направ Хрестовину (1..9, Центр=5) і відпусти A  •  B: Скасувати"
        } else {
            "Aim D-Pad (1..9, Center=5) & Release A  •  B: Cancel"
        }
    } else if uk {
        "L1/R1: Цифра • A / Тримай A: Ввід • X: Нотатки • Y: Стерти/Undo • SELECT: Підказка • START: Меню"
    } else {
        "L1/R1: Brush • A / Hold A: Stamp/Dial • X: Notes • Y: Clear/Undo • SELECT: Hint • START: Menu"
    };
    draw_hud_footer(c, t, legend);
}
