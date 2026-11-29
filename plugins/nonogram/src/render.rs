//! Declarative `NonogramLayoutSpec` and crisp centered 4-shade `1024x768` renderer for `Nonograms`:
//! bold `5x5` guide lines, active row/col crosshairs, auto-dimmed clue runs, 50% Bayer-dithered
//! tentative marks, corner mini pixel-art preview / live `[N]` drag span, and shared `sdk::ui`
//! system header, status strip, `NativeConfirmPopup`, and `PluginHelpModal`.

use uipod_plugin_sdk::puzzle_kit::{
    build_bayer_rgba, fmt_clock_sec, theme_hash, HudAudioState, PluginCanvas,
};
use uipod_plugin_sdk::ui::{draw_header, draw_status_strip, UI_SPEC};
use uipod_plugin_sdk::{FontWeight, PluginTheme, TextAlign};

use crate::solver::{compute_dimmed_clues, CellMark, GridSize, HintLine, MAX_DIM};
use crate::{NonogramApp, NONOGRAM_HELP};

pub struct NonogramLayoutSpec {
    pub left_gutter_w: f32,
    pub top_gutter_h: f32,
    pub cell_px_10: f32,
    pub cell_px_15: f32,
    pub cell_px_20: f32,
    pub clue_fsz_10: f32,
    pub clue_fsz_15: f32,
    pub clue_fsz_20: f32,
    pub preview_max_px: f32,
}

pub const LAYOUT: NonogramLayoutSpec = NonogramLayoutSpec {
    left_gutter_w: 196.0,
    top_gutter_h: 140.0,
    cell_px_10: 44.0, // 10 * 44 = 440 -> total_w = 636, x = 194 (centered 0px delta)
    cell_px_15: 30.0, // 15 * 30 = 450 -> total_w = 646, x = 189 (centered 0px delta)
    cell_px_20: 22.0, // 20 * 22 = 440 -> total_w = 636, x = 194 (centered 0px delta)
    clue_fsz_10: 22.0,
    clue_fsz_15: 19.0,
    clue_fsz_20: 16.0,
    preview_max_px: 108.0,
};

impl NonogramLayoutSpec {
    #[inline]
    pub const fn cell_px_for(&self, size: GridSize) -> f32 {
        match size {
            GridSize::Size10 => self.cell_px_10,
            GridSize::Size15 => self.cell_px_15,
            GridSize::Size20 => self.cell_px_20,
        }
    }

    #[inline]
    pub const fn clue_fsz_for(&self, size: GridSize) -> f32 {
        match size {
            GridSize::Size10 => self.clue_fsz_10,
            GridSize::Size15 => self.clue_fsz_15,
            GridSize::Size20 => self.clue_fsz_20,
        }
    }

    /// Computes `(area_x, area_y, total_w, total_h)` centered horizontally & vertically in the playfield.
    #[inline]
    pub fn board_bounds(&self, size: GridSize) -> (f32, f32, f32, f32) {
        let grid_px = (size.dim() as f32) * self.cell_px_for(size);
        let total_w = self.left_gutter_w + grid_px;
        let total_h = self.top_gutter_h + grid_px;
        let area_x = ((UI_SPEC.screen_w - total_w) * 0.5).round();
        let avail_h = UI_SPEC.screen_h - UI_SPEC.playfield_top_y - 8.0;
        let area_y = (UI_SPEC.playfield_top_y + ((avail_h - total_h) * 0.5).max(0.0)).round();
        (area_x, area_y, total_w, total_h)
    }
}

pub struct NonogramRenderCache {
    theme_key: u64,
    crosshair_rgba: Vec<u8>,
    tentative_rgba: Vec<u8>,
    hint_rgba: Vec<u8>,
}

impl Default for NonogramRenderCache {
    fn default() -> Self {
        Self {
            theme_key: 0,
            crosshair_rgba: Vec::new(),
            tentative_rgba: Vec::new(),
            hint_rgba: Vec::new(),
        }
    }
}

impl NonogramRenderCache {
    fn ensure_theme(&mut self, t: PluginTheme) {
        let th = theme_hash(t);
        if self.theme_key == th && !self.tentative_rgba.is_empty() {
            return;
        }
        self.theme_key = th;
        build_bayer_rgba(&mut self.crosshair_rgba, 16, 16, t.bg, t.fg1, 4, 255);
        build_bayer_rgba(&mut self.tentative_rgba, 16, 16, t.bg, t.fg, 8, 255);
        build_bayer_rgba(&mut self.hint_rgba, 16, 16, t.bg, t.fg2, 6, 255);
    }
}

pub fn render_nonogram_app(
    c: &mut dyn PluginCanvas,
    t: PluginTheme,
    app: &NonogramApp,
    audio: &HudAudioState,
    cache: &mut NonogramRenderCache,
    _now_ms: u64,
    uk: bool,
) {
    if app.help_modal.open {
        app.help_modal.draw(c, t, &NONOGRAM_HELP, uk, audio.status);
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

    let title = if uk { "Нонограми" } else { "Nonograms" };
    draw_header(c, t, title, audio.status);

    let (done, target) = app.fill_progress();
    let left_status = if let Some(span) = app.active_drag_span() {
        if uk {
            format!("{}  •  Серія [{span}]  •  {done}/{target}", app.size.label())
        } else {
            format!("{}  •  Span [{span}]  •  {done}/{target}", app.size.label())
        }
    } else if app.solved {
        format!("{}  •  {}", app.size.label(), app.current_puzzle_title(uk))
    } else {
        format!("{}  •  {done}/{target}", app.size.label())
    };
    let right_status = fmt_clock_sec(app.elapsed_sec);
    draw_status_strip(c, t, &left_status, &right_status);

    let dim = app.size.dim();
    let cell_px = l.cell_px_for(app.size);
    let grid_px = (dim as f32) * cell_px;
    let (area_x, area_y, _total_w, _total_h) = l.board_bounds(app.size);
    let gx0 = area_x + l.left_gutter_w;
    let gy0 = area_y + l.top_gutter_h;

    let cross_key = 0x4E4F_4E43_0000_0000 ^ cache.theme_key;
    let tent_key = 0x4E4F_4E54_0000_0000 ^ cache.theme_key;
    let hint_key = 0x4E4F_4E48_0000_0000 ^ cache.theme_key;

    let clue_fsz = l.clue_fsz_for(app.size);

    // 1. Left & Top Clue Gutters + Active Crosshair Bars
    c.fill_rect(area_x, gy0, l.left_gutter_w, grid_px, 0.0, t.bg);
    c.fill_rect(gx0, area_y, grid_px, l.top_gutter_h, 0.0, t.bg);

    if !app.solved {
        let cur_ry = gy0 + (app.cursor_row as f32) * cell_px;
        let cur_cx = gx0 + (app.cursor_col as f32) * cell_px;
        c.draw_rgba_image(
            cross_key,
            16,
            16,
            &cache.crosshair_rgba,
            area_x,
            cur_ry,
            l.left_gutter_w,
            cell_px,
            0.0,
        );
        c.draw_rgba_image(
            cross_key,
            16,
            16,
            &cache.crosshair_rgba,
            cur_cx,
            area_y,
            cell_px,
            l.top_gutter_h,
            0.0,
        );
    }

    // Highlight hinted row/col gutter if active
    if !app.solved {
        match app.hint_line {
            Some(HintLine::Row(hr)) if hr < dim => {
                let hy = gy0 + (hr as f32) * cell_px;
                c.draw_rgba_image(
                    hint_key,
                    16,
                    16,
                    &cache.hint_rgba,
                    area_x,
                    hy,
                    l.left_gutter_w + grid_px,
                    cell_px,
                    0.0,
                );
            }
            Some(HintLine::Col(hc)) if hc < dim => {
                let hx = gx0 + (hc as f32) * cell_px;
                c.draw_rgba_image(
                    hint_key,
                    16,
                    16,
                    &cache.hint_rgba,
                    hx,
                    area_y,
                    cell_px,
                    l.top_gutter_h + grid_px,
                    0.0,
                );
            }
            _ => {}
        }
    }

    // Row Clues (right-aligned toward `gx0 - 10`)
    let mut line_buf = [CellMark::Empty; MAX_DIM];
    let h_step = match app.size {
        GridSize::Size10 => 27.0,
        GridSize::Size15 => 22.0,
        GridSize::Size20 => 18.5,
    };
    for r in 0..dim {
        for col in 0..dim {
            line_buf[col] = app.cells[r * dim + col];
        }
        let cl = &app.clues.rows[r];
        let dimmed = compute_dimmed_clues(&line_buf[..dim], cl);
        let runs = cl.as_slice();
        let cy = gy0 + (r as f32 + 0.5) * cell_px;
        let is_cur = !app.solved && r == app.cursor_row;
        for (rev_idx, &val) in runs.iter().rev().enumerate() {
            let j = runs.len() - 1 - rev_idx;
            let is_dim = (dimmed & (1u16 << j)) != 0 || app.solved;
            let tx = gx0 - 12.0 - (rev_idx as f32) * h_step;
            if tx < area_x + 8.0 {
                break;
            }
            let s = val.to_string();
            c.draw_text(
                tx,
                cy,
                &s,
                clue_fsz,
                if is_cur && !is_dim {
                    FontWeight::Bold
                } else {
                    FontWeight::SemiBold
                },
                TextAlign::Center,
                if is_dim { t.fg1 } else { t.fg },
            );
        }
    }

    // Column Clues (bottom-aligned toward `gy0 - 11`)
    let v_step = match app.size {
        GridSize::Size10 => 23.0,
        GridSize::Size15 => 19.0,
        GridSize::Size20 => 15.8,
    };
    for col in 0..dim {
        for r in 0..dim {
            line_buf[r] = app.cells[r * dim + col];
        }
        let cl = &app.clues.cols[col];
        let dimmed = compute_dimmed_clues(&line_buf[..dim], cl);
        let runs = cl.as_slice();
        let cx = gx0 + (col as f32 + 0.5) * cell_px;
        let is_cur = !app.solved && col == app.cursor_col;
        for (rev_idx, &val) in runs.iter().rev().enumerate() {
            let j = runs.len() - 1 - rev_idx;
            let is_dim = (dimmed & (1u16 << j)) != 0 || app.solved;
            let ty = gy0 - 12.0 - (rev_idx as f32) * v_step;
            if ty < area_y + 8.0 {
                break;
            }
            let s = val.to_string();
            c.draw_text(
                cx,
                ty,
                &s,
                clue_fsz,
                if is_cur && !is_dim {
                    FontWeight::Bold
                } else {
                    FontWeight::SemiBold
                },
                TextAlign::Center,
                if is_dim { t.fg1 } else { t.fg },
            );
        }
    }

    // Top-left corner widget: live `[N]` drag span badge OR crisp miniature 1:1 pixel preview
    c.stroke_rect(area_x, area_y, l.left_gutter_w, l.top_gutter_h, 4.0, 2.0, t.fg1);
    if let Some(span) = app.active_drag_span() {
        let pill_w = 128.0;
        let pill_h = 58.0;
        let px = area_x + (l.left_gutter_w - pill_w) * 0.5;
        let py = area_y + (l.top_gutter_h - pill_h) * 0.5;
        c.fill_rect(px, py, pill_w, pill_h, 10.0, t.fg);
        let lbl = format!("[{span}]");
        c.draw_text(
            px + pill_w * 0.5,
            py + pill_h * 0.5,
            &lbl,
            30.0,
            FontWeight::Bold,
            TextAlign::Center,
            t.bg,
        );
    } else {
        let p_px = (l.preview_max_px / (dim as f32)).floor().max(4.0);
        let p_total = p_px * (dim as f32);
        let px0 = area_x + (l.left_gutter_w - p_total) * 0.5;
        let py0 = area_y + (l.top_gutter_h - p_total) * 0.5;
        c.stroke_rect(px0 - 3.0, py0 - 3.0, p_total + 6.0, p_total + 6.0, 3.0, 1.5, t.fg2);
        for r in 0..dim {
            for col in 0..dim {
                let on = if app.solved {
                    app.solution[r * dim + col]
                } else {
                    app.cells[r * dim + col] == CellMark::Filled
                };
                if on {
                    c.fill_rect(
                        px0 + (col as f32) * p_px,
                        py0 + (r as f32) * p_px,
                        p_px,
                        p_px,
                        0.0,
                        t.fg,
                    );
                }
            }
        }
    }

    // 2. Grid Cells (`Filled`, `Crossed`, `Tentative` 50% Bayer Dither)
    for r in 0..dim {
        for col in 0..dim {
            let cx = gx0 + (col as f32) * cell_px;
            let cy = gy0 + (r as f32) * cell_px;
            let mark = app.cells[r * dim + col];

            if app.solved {
                if app.solution[r * dim + col] {
                    c.fill_rect(cx, cy, cell_px + 0.5, cell_px + 0.5, 0.0, t.fg);
                } else {
                    c.fill_rect(cx, cy, cell_px, cell_px, 0.0, t.bg);
                }
                continue;
            }

            let in_crosshair = r == app.cursor_row || col == app.cursor_col;
            if in_crosshair {
                c.draw_rgba_image(
                    cross_key,
                    16,
                    16,
                    &cache.crosshair_rgba,
                    cx,
                    cy,
                    cell_px,
                    cell_px,
                    0.0,
                );
            }

            let inset = if dim >= 20 { 2.0 } else { 2.5 };
            match mark {
                CellMark::Empty => {}
                CellMark::Filled => {
                    c.fill_rect(
                        cx + inset,
                        cy + inset,
                        cell_px - inset * 2.0,
                        cell_px - inset * 2.0,
                        2.0,
                        t.fg,
                    );
                }
                CellMark::Crossed => {
                    let pad = (cell_px * 0.24).max(4.5);
                    let sw = if dim >= 20 { 2.0 } else { 2.4 };
                    c.draw_line(
                        cx + pad,
                        cy + pad,
                        cx + cell_px - pad,
                        cy + cell_px - pad,
                        sw,
                        t.fg2,
                    );
                    c.draw_line(
                        cx + cell_px - pad,
                        cy + pad,
                        cx + pad,
                        cy + cell_px - pad,
                        sw,
                        t.fg2,
                    );
                }
                CellMark::Tentative => {
                    c.draw_rgba_image(
                        tent_key,
                        16,
                        16,
                        &cache.tentative_rgba,
                        cx + inset,
                        cy + inset,
                        cell_px - inset * 2.0,
                        cell_px - inset * 2.0,
                        2.0,
                    );
                    c.stroke_rect(
                        cx + inset,
                        cy + inset,
                        cell_px - inset * 2.0,
                        cell_px - inset * 2.0,
                        2.0,
                        1.2,
                        t.fg2,
                    );
                }
            }
        }
    }

    // 3. Grid Lines & Bold `5x5` Guides
    if !app.solved {
        for i in 1..dim {
            if i % 5 == 0 {
                continue;
            }
            let x = gx0 + (i as f32) * cell_px;
            let y = gy0 + (i as f32) * cell_px;
            c.draw_line(x, gy0, x, gy0 + grid_px, 1.0, t.fg1);
            c.draw_line(gx0, y, gx0 + grid_px, y, 1.0, t.fg1);
        }
        let mut g = 5usize;
        while g < dim {
            let x = gx0 + (g as f32) * cell_px;
            let y = gy0 + (g as f32) * cell_px;
            c.draw_line(x, area_y, x, gy0 + grid_px, 2.8, t.fg);
            c.draw_line(area_x, y, gx0 + grid_px, y, 2.8, t.fg);
            g += 5;
        }
    }
    c.stroke_rect(gx0, gy0, grid_px, grid_px, 2.0, 3.5, t.fg);
    c.draw_line(area_x, gy0, gx0, gy0, 2.5, t.fg);
    c.draw_line(gx0, area_y, gx0, gy0, 2.5, t.fg);

    // Outline Smart Hint row or column
    if !app.solved {
        match app.hint_line {
            Some(HintLine::Row(hr)) if hr < dim => {
                let hy = gy0 + (hr as f32) * cell_px;
                c.stroke_rect(area_x, hy, l.left_gutter_w + grid_px, cell_px, 3.0, 3.0, t.fg);
            }
            Some(HintLine::Col(hc)) if hc < dim => {
                let hx = gx0 + (hc as f32) * cell_px;
                c.stroke_rect(hx, area_y, cell_px, l.top_gutter_h + grid_px, 3.0, 3.0, t.fg);
            }
            _ => {}
        }
    }

    // Active Cell Cursor Double-Ring
    if !app.solved {
        let cx = gx0 + (app.cursor_col as f32) * cell_px;
        let cy = gy0 + (app.cursor_row as f32) * cell_px;
        c.stroke_rect(
            cx + 1.0,
            cy + 1.0,
            cell_px - 2.0,
            cell_px - 2.0,
            3.0,
            3.5,
            t.fg,
        );
        c.stroke_rect(
            cx + 4.0,
            cy + 4.0,
            cell_px - 8.0,
            cell_px - 8.0,
            1.5,
            2.0,
            t.bg,
        );
    }

    // Native `Puzzle Solved!` Confirm Popup
    app.result_popup.draw(c, t);
}
