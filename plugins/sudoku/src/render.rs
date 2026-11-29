//! Declarative `SudokuLayoutSpec` and crisp centered 4-shade `9x9` grid, `3x3` Pencil Marks,
//! `Hold A` `3x3` Quick-Dial native popup, and `NativeConfirmPopup` / `PluginHelpModal` renderer
//! (`1024x768`) for `Sudoku`.

use uipod_plugin_sdk::puzzle_kit::{
    build_bayer_rgba, fmt_clock_sec, theme_hash, HudAudioState, PluginCanvas,
};
use uipod_plugin_sdk::ui::{
    draw_header, draw_popup_card_frame, draw_status_strip, UI_SPEC,
};
use uipod_plugin_sdk::{FontWeight, PluginTheme, TextAlign};

use crate::solver::box_index;
use crate::{SudokuApp, SUDOKU_HELP};

pub struct SudokuLayoutSpec {
    pub grid_x: f32,
    pub grid_y: f32,
    pub cell_px: f32,
    pub grid_px: f32,
    pub given_fsz: f32,
    pub player_fsz: f32,
    pub note_fsz: f32,
    pub dial_cell_px: f32,
    pub dial_gap: f32,
    pub dial_pad: f32,
    pub dial_fsz: f32,
}

pub const LAYOUT: SudokuLayoutSpec = SudokuLayoutSpec {
    grid_x: (UI_SPEC.screen_w - 576.0) * 0.5, // 224.0 (left=224, right=224 -> centered 0px delta)
    grid_y: 176.0,
    cell_px: 64.0,
    grid_px: 576.0, // 9 * 64
    given_fsz: 38.0,
    player_fsz: 36.0,
    note_fsz: 18.0,
    dial_cell_px: 64.0,
    dial_gap: 8.0,
    dial_pad: 16.0,
    dial_fsz: 28.0,
};

pub struct SudokuRenderCache {
    theme_key: u64,
    peer_rgba: Vec<u8>,
    match_rgba: Vec<u8>,
}

impl Default for SudokuRenderCache {
    fn default() -> Self {
        Self {
            theme_key: 0,
            peer_rgba: Vec::new(),
            match_rgba: Vec::new(),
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
        // 32x32 -> 64x64 2x2 pixel-locked Bayer dither for peer row/col/box & matching-digit cells
        build_bayer_rgba(&mut self.peer_rgba, 32, 32, t.bg, t.fg1, 4, 255);
        build_bayer_rgba(&mut self.match_rgba, 32, 32, t.fg1, t.fg2, 6, 255);
    }
}

pub fn render_sudoku_app(
    c: &mut dyn PluginCanvas,
    t: PluginTheme,
    app: &SudokuApp,
    audio: &HudAudioState,
    cache: &mut SudokuRenderCache,
    _now_ms: u64,
    uk: bool,
) {
    if app.help_modal.open {
        app.help_modal.draw(c, t, &SUDOKU_HELP, uk, audio.status);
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

    let title = if uk { "Судоку" } else { "Sudoku" };
    draw_header(c, t, title, audio.status);

    let diff_lbl = app.difficulty.title(uk);
    let mode_lbl = if app.notes_mode {
        if uk { "Нотатки" } else { "Notes" }
    } else if uk {
        "Ввід"
    } else {
        "Ink"
    };
    let conflict_cnt = app.conflicts.iter().filter(|&&b| b).count();
    let left_status = if conflict_cnt > 0 {
        if uk {
            format!(
                "{diff_lbl}  •  {mode_lbl} [{}]  •  Конфлікти: {conflict_cnt}",
                app.brush_digit
            )
        } else {
            format!(
                "{diff_lbl}  •  {mode_lbl} [{}]  •  Conflicts: {conflict_cnt}",
                app.brush_digit
            )
        }
    } else {
        format!("{diff_lbl}  •  {mode_lbl}  •  [{}]", app.brush_digit)
    };

    let clock = fmt_clock_sec(app.elapsed_sec);
    let filled = app.grid.iter().filter(|&&v| v != 0).count();
    let right_status = format!("{clock}  •  {filled}/81");
    draw_status_strip(c, t, &left_status, &right_status);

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
            let is_peer =
                r == app.cursor_row || col == app.cursor_col || box_index(r, col) == cur_box;
            let is_same_digit = val != 0 && val == highlight_digit;

            if is_conflict {
                c.fill_rect(
                    cx + 2.0,
                    cy + 2.0,
                    l.cell_px - 4.0,
                    l.cell_px - 4.0,
                    6.0,
                    t.fg,
                );
            } else if is_same_digit {
                c.draw_rgba_image(
                    match_key,
                    32,
                    32,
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
                    32,
                    32,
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
                if is_given && !is_conflict {
                    c.fill_rect(
                        cx + 5.0,
                        cy + l.cell_px - 7.0,
                        l.cell_px - 10.0,
                        3.0,
                        1.0,
                        t.fg2,
                    );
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
                        FontWeight::SemiBold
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

    // 4. `Hold A` `3x3` Quick-Dial Native Popup Pad
    if let Some((dx, dy)) = app.active_quick_dial() {
        let dial_span = 3.0 * l.dial_cell_px + 2.0 * l.dial_gap + 2.0 * l.dial_pad;
        let anchor_cx = l.grid_x + (app.cursor_col as f32 + 0.5) * l.cell_px;
        let anchor_cy = l.grid_y + (app.cursor_row as f32 + 0.5) * l.cell_px;
        let px = (anchor_cx - dial_span * 0.5).clamp(32.0, UI_SPEC.screen_w - dial_span - 32.0);
        let py_d = (anchor_cy - dial_span * 0.5).clamp(
            UI_SPEC.playfield_top_y + 4.0,
            UI_SPEC.playfield_bottom_y - dial_span - 4.0,
        );

        draw_popup_card_frame(c, t, px, py_d, dial_span, dial_span);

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
                    10.0,
                    if sel { t.fg } else { t.bg },
                );
                c.stroke_rect(
                    bx,
                    by,
                    l.dial_cell_px,
                    l.dial_cell_px,
                    10.0,
                    if sel { 3.0 } else { 2.0 },
                    if sel { t.fg } else { t.fg2 },
                );
                let ds = d.to_string();
                c.draw_text(
                    bx + l.dial_cell_px * 0.5,
                    by + l.dial_cell_px * 0.5,
                    &ds,
                    l.dial_fsz,
                    FontWeight::Bold,
                    TextAlign::Center,
                    if sel { t.bg } else { t.fg },
                );
            }
        }
    }

    // 5. Native `Puzzle Solved!` Interactive Confirm Popup
    app.result_popup.draw(c, t);
}
