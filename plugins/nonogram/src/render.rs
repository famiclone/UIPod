//! Declarative `NonogramLayoutSpec` and crisp 4-shade `1024x768` renderer for `Nonograms`:
//! bold `5x5` guide lines, active row/col crosshairs, auto-dimmed clue runs, 50% Bayer-dithered
//! tentative marks, live drag span badge (`[N]`), miniature pixel-art preview, and standard
//! `uipod_plugin_sdk::puzzle_kit::draw_modal_menu` overlay.

use uipod_plugin_sdk::puzzle_kit::{
    build_bayer_rgba, draw_hud_footer, draw_hud_header, fmt_clock_sec, theme_hash, HudAudioState,
    PluginCanvas, HUD_LAYOUT,
};
use uipod_plugin_sdk::{FontWeight, PluginTheme, TextAlign};

use crate::pack::PACK_PER_SIZE;
use crate::solver::{compute_dimmed_clues, CellMark, GridSize, HintLine, MAX_DIM};
use crate::{NonogramApp, PuzzleSource};

pub struct NonogramLayoutSpec {
    pub area_x: f32,
    pub area_y: f32,
    pub left_gutter_w: f32,
    pub top_gutter_h: f32,
    pub cell_px_10: f32,
    pub cell_px_15: f32,
    pub cell_px_20: f32,
    pub side_x: f32,
    pub side_w: f32,
    pub info_card_h: f32,
    pub preview_card_h: f32,
    pub preview_box_px: f32,
    pub card_gap: f32,
    pub card_radius: f32,
}

pub const LAYOUT: NonogramLayoutSpec = NonogramLayoutSpec {
    area_x: 24.0,
    area_y: HUD_LAYOUT.playfield_top + 12.0,
    left_gutter_w: 192.0,
    top_gutter_h: 162.0,
    cell_px_10: 46.0, // 10 * 46 = 460
    cell_px_15: 31.0, // 15 * 31 = 465
    cell_px_20: 23.0, // 20 * 23 = 460
    side_x: 706.0,
    side_w: 294.0,
    info_card_h: 158.0,
    preview_card_h: 224.0,
    preview_box_px: 136.0,
    card_gap: 14.0,
    card_radius: 8.0,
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
}

pub struct NonogramRenderCache {
    theme_key: u64,
    crosshair_rgba: Vec<u8>,
    tentative_rgba: Vec<u8>,
    hint_rgba: Vec<u8>,
    pub modal_shadow: (u64, u32, u32, Vec<u8>),
}

impl Default for NonogramRenderCache {
    fn default() -> Self {
        Self {
            theme_key: 0,
            crosshair_rgba: Vec::new(),
            tentative_rgba: Vec::new(),
            hint_rgba: Vec::new(),
            modal_shadow: (0, 0, 0, Vec::new()),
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
    now_ms: u64,
    uk: bool,
) {
    cache.ensure_theme(t);
    let l = &LAYOUT;

    c.fill_rect(0.0, 0.0, HUD_LAYOUT.screen_w, HUD_LAYOUT.screen_h, 0.0, t.bg);

    let title = if uk { "НОНОГРАМИ" } else { "NONOGRAMS" };
    let badge = app.size.label();
    let clock = fmt_clock_sec(app.elapsed_sec);
    let stats = if let Some(span) = app.active_drag_span() {
        format!("[{span}]  •  {clock}")
    } else {
        let (done, target) = app.fill_progress();
        format!("{done}/{target}  •  {clock}")
    };
    draw_hud_header(c, t, title, badge, audio, &stats, now_ms, uk);

    let dim = app.size.dim();
    let cell_px = l.cell_px_for(app.size);
    let grid_px = (dim as f32) * cell_px;
    let gx0 = l.area_x + l.left_gutter_w;
    let gy0 = l.area_y + l.top_gutter_h;

    let cross_key = 0x4E4F_4E43_0000_0000 ^ cache.theme_key;
    let tent_key = 0x4E4F_4E54_0000_0000 ^ cache.theme_key;
    let hint_key = 0x4E4F_4E48_0000_0000 ^ cache.theme_key;

    let clue_fsz = match app.size {
        GridSize::Size10 => 19.0,
        GridSize::Size15 => 16.0,
        GridSize::Size20 => 13.5,
    };

    // ---- 1. Left & Top Clue Gutters + Active Crosshair Bars ----
    c.fill_rect(l.area_x, gy0, l.left_gutter_w, grid_px, 0.0, t.bg);
    c.fill_rect(gx0, l.area_y, grid_px, l.top_gutter_h, 0.0, t.bg);

    if !app.solved {
        let cur_ry = gy0 + (app.cursor_row as f32) * cell_px;
        let cur_cx = gx0 + (app.cursor_col as f32) * cell_px;
        c.draw_rgba_image(
            cross_key,
            16,
            16,
            &cache.crosshair_rgba,
            l.area_x,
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
            l.area_y,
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
                    l.area_x,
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
                    l.area_y,
                    cell_px,
                    l.top_gutter_h + grid_px,
                    0.0,
                );
            }
            _ => {}
        }
    }

    // Row Clues (right-aligned toward `gx0 - 8`)
    let mut line_buf = [CellMark::Empty; MAX_DIM];
    let h_step = match app.size {
        GridSize::Size10 => 24.0,
        GridSize::Size15 => 20.0,
        GridSize::Size20 => 17.5,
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
            let tx = gx0 - 10.0 - (rev_idx as f32) * h_step;
            if tx < l.area_x + 6.0 {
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

    // Column Clues (bottom-aligned toward `gy0 - 10`)
    let v_step = match app.size {
        GridSize::Size10 => 21.0,
        GridSize::Size15 => 18.0,
        GridSize::Size20 => 15.2,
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
            let ty = gy0 - 11.0 - (rev_idx as f32) * v_step;
            if ty < l.area_y + 8.0 {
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

    // Top-left corner mini widget (live drag span `[N]` or grid size label)
    c.stroke_rect(l.area_x, l.area_y, l.left_gutter_w, l.top_gutter_h, 4.0, 1.5, t.fg1);
    if let Some(span) = app.active_drag_span() {
        let pill_w = 118.0;
        let pill_h = 54.0;
        let px = l.area_x + (l.left_gutter_w - pill_w) * 0.5;
        let py = l.area_y + (l.top_gutter_h - pill_h) * 0.5;
        c.fill_rect(px, py, pill_w, pill_h, 8.0, t.fg);
        let lbl = format!("[{span}]");
        c.draw_text(
            px + pill_w * 0.5,
            py + pill_h * 0.5,
            &lbl,
            26.0,
            FontWeight::Bold,
            TextAlign::Center,
            t.bg,
        );
    } else {
        let src_txt = match app.source {
            PuzzleSource::PixelArt => {
                if uk {
                    format!("АРТ #{}", app.pack_index + 1)
                } else {
                    format!("ART #{}", app.pack_index + 1)
                }
            }
            PuzzleSource::Random => {
                if uk {
                    "ВИПАДКОВА".to_string()
                } else {
                    "RANDOM".to_string()
                }
            }
        };
        c.draw_text(
            l.area_x + l.left_gutter_w * 0.5,
            l.area_y + l.top_gutter_h * 0.5 - 12.0,
            app.size.label(),
            22.0,
            FontWeight::Bold,
            TextAlign::Center,
            t.fg,
        );
        c.draw_text(
            l.area_x + l.left_gutter_w * 0.5,
            l.area_y + l.top_gutter_h * 0.5 + 16.0,
            &src_txt,
            16.0,
            FontWeight::SemiBold,
            TextAlign::Center,
            t.fg2,
        );
    }

    // ---- 2. Grid Cells (`Filled`, `Crossed`, `Tentative` 50% Bayer Dither) ----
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
                    c.draw_line(cx + pad, cy + pad, cx + cell_px - pad, cy + cell_px - pad, sw, t.fg2);
                    c.draw_line(cx + cell_px - pad, cy + pad, cx + pad, cy + cell_px - pad, sw, t.fg2);
                }
                CellMark::Tentative => {
                    let src_dim = ((cell_px - inset * 2.0) * 0.5).round().max(4.0) as u32;
                    let _ = src_dim;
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

    // ---- 3. Grid Lines & Bold `5x5` Guides ----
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
            c.draw_line(x, l.area_y, x, gy0 + grid_px, 2.8, t.fg);
            c.draw_line(l.area_x, y, gx0 + grid_px, y, 2.8, t.fg);
            g += 5;
        }
    }
    c.stroke_rect(gx0, gy0, grid_px, grid_px, 2.0, 3.5, t.fg);
    c.draw_line(l.area_x, gy0, gx0, gy0, 2.5, t.fg);
    c.draw_line(gx0, l.area_y, gx0, gy0, 2.5, t.fg);

    // Outline Smart Hint row or column
    if !app.solved {
        match app.hint_line {
            Some(HintLine::Row(hr)) if hr < dim => {
                let hy = gy0 + (hr as f32) * cell_px;
                c.stroke_rect(l.area_x, hy, l.left_gutter_w + grid_px, cell_px, 3.0, 3.0, t.fg);
            }
            Some(HintLine::Col(hc)) if hc < dim => {
                let hx = gx0 + (hc as f32) * cell_px;
                c.stroke_rect(hx, l.area_y, cell_px, l.top_gutter_h + grid_px, 3.0, 3.0, t.fg);
            }
            _ => {}
        }
    }

    // Active Cell Cursor Double-Ring
    if !app.solved {
        let cx = gx0 + (app.cursor_col as f32) * cell_px;
        let cy = gy0 + (app.cursor_row as f32) * cell_px;
        c.stroke_rect(cx + 1.0, cy + 1.0, cell_px - 2.0, cell_px - 2.0, 3.0, 3.5, t.fg);
        c.stroke_rect(cx + 4.0, cy + 4.0, cell_px - 8.0, cell_px - 8.0, 1.5, 2.0, t.bg);
    }

    // ---- 4. Right Side Panel (`Status`, `1:1 Pixel-Art Preview`, `Controls`) ----
    let sx = l.side_x;
    let sw = l.side_w;
    let sy0 = l.area_y;

    // Card 1: Puzzle Status / Solved Reveal Banner
    c.fill_rect(
        sx,
        sy0,
        sw,
        l.info_card_h,
        l.card_radius,
        if app.solved { t.fg } else { t.bg },
    );
    c.stroke_rect(sx, sy0, sw, l.info_card_h, l.card_radius, 2.5, t.fg);
    if app.solved {
        let hdr_lbl = if uk {
            "ПАЗЛ РОЗВ'ЯЗАНО!"
        } else {
            "PUZZLE SOLVED!"
        };
        let reveal_name = app.current_puzzle_title(uk);
        let time_lbl = if uk {
            format!("Час: {}", fmt_clock_sec(app.elapsed_sec))
        } else {
            format!("Time: {}", fmt_clock_sec(app.elapsed_sec))
        };
        c.draw_text(
            sx + sw * 0.5,
            sy0 + 34.0,
            hdr_lbl,
            21.0,
            FontWeight::Bold,
            TextAlign::Center,
            t.bg,
        );
        c.draw_text(
            sx + sw * 0.5,
            sy0 + 78.0,
            &reveal_name,
            24.0,
            FontWeight::Bold,
            TextAlign::Center,
            t.bg,
        );
        c.draw_text(
            sx + sw * 0.5,
            sy0 + 122.0,
            &time_lbl,
            18.0,
            FontWeight::SemiBold,
            TextAlign::Center,
            t.fg1,
        );
    } else {
        let mode_hdr = match app.source {
            PuzzleSource::PixelArt => {
                let done_cnt = app.completed_count_for_size(app.size);
                if uk {
                    format!("ПІКСЕЛЬ-АРТ ({done_cnt}/{PACK_PER_SIZE})")
                } else {
                    format!("PIXEL ART ({done_cnt}/{PACK_PER_SIZE})")
                }
            }
            PuzzleSource::Random => {
                if uk {
                    "ВИПАДКОВИЙ ПАЗЛ".to_string()
                } else {
                    "PROCEDURAL PUZZLE".to_string()
                }
            }
        };
        let (done, target) = app.fill_progress();
        let prog_lbl = if uk {
            format!("Заповнено: {done} / {target}")
        } else {
            format!("Filled: {done} / {target}")
        };
        let coord_lbl = if let Some(span) = app.active_drag_span() {
            if uk {
                format!("Лінійка серії: [{span}]")
            } else {
                format!("Drag Span: [{span}]")
            }
        } else if app.hint_line.is_some() {
            if uk {
                "Підказка: виділено лінію".to_string()
            } else {
                "Hint: logical line shown".to_string()
            }
        } else {
            format!("R{} • C{}", app.cursor_row + 1, app.cursor_col + 1)
        };

        c.draw_text(sx + sw * 0.5, sy0 + 34.0, &mode_hdr, 19.0, FontWeight::Bold, TextAlign::Center, t.fg);
        c.draw_text(sx + sw * 0.5, sy0 + 78.0, &prog_lbl, 20.0, FontWeight::SemiBold, TextAlign::Center, t.fg2);
        c.draw_text(sx + sw * 0.5, sy0 + 120.0, &coord_lbl, 18.0, FontWeight::Bold, TextAlign::Center, t.fg);
    }

    // Card 2: Crisp Miniature Pixel Preview
    let py = sy0 + l.info_card_h + l.card_gap;
    c.fill_rect(sx, py, sw, l.preview_card_h, l.card_radius, t.bg);
    c.stroke_rect(sx, py, sw, l.preview_card_h, l.card_radius, 2.0, t.fg1);
    c.draw_text(
        sx + sw * 0.5,
        py + 24.0,
        if uk { "МІНІАТЮРА" } else { "MINI PREVIEW" },
        16.0,
        FontWeight::Bold,
        TextAlign::Center,
        t.fg2,
    );
    let p_px = (l.preview_box_px / (dim as f32)).floor().max(4.0);
    let p_total = p_px * (dim as f32);
    let px0 = sx + (sw - p_total) * 0.5;
    let py0 = py + 48.0 + (l.preview_card_h - 62.0 - p_total) * 0.5;
    c.stroke_rect(px0 - 4.0, py0 - 4.0, p_total + 8.0, p_total + 8.0, 4.0, 2.0, t.fg);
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

    // Card 3: Controls Quick-Guide
    let ky = py + l.preview_card_h + l.card_gap;
    let kh = (gy0 + grid_px - ky).max(160.0);
    c.fill_rect(sx, ky, sw, kh, l.card_radius, t.bg);
    c.stroke_rect(sx, ky, sw, kh, l.card_radius, 2.0, t.fg1);
    let guides: [&str; 5] = if uk {
        [
            "A + Хрестовина : Зафарбувати",
            "X + Хрестовина : Позначка X",
            "R1 : Чернетка (50% штрих)",
            "Y / L1 : Скасувати хід",
            "SELECT : Розумна підказка",
        ]
    } else {
        [
            "A + D-Pad : Fill / Unfill",
            "X + D-Pad : Mark / Clear X",
            "R1 : Tentative Pencil Shade",
            "Y / L1 : Undo (128 steps)",
            "SELECT : Smart Line Hint",
        ]
    };
    let step_y = (kh - 24.0) / (guides.len() as f32);
    for (i, g_line) in guides.iter().enumerate() {
        c.draw_text(
            sx + 16.0,
            ky + 22.0 + (i as f32) * step_y,
            g_line,
            15.5,
            FontWeight::Medium,
            TextAlign::Left,
            t.fg2,
        );
    }

    // Footer Bar
    let footer = if app.solved {
        let p_title = app.current_puzzle_title(uk);
        if uk {
            format!("«{p_title}» розв'язано!  •  A: Нова гра  •  START / B: Меню")
        } else {
            format!("\"{p_title}\" Complete!  •  A: New Puzzle  •  START / B: Menu")
        }
    } else if uk {
        "A: Зафарб. • X: Хрестик • R1: Чернетка • Y/L1: Скасувати • SELECT: Підказка • START/B: Меню".to_string()
    } else {
        "A: Fill • X: Cross • R1: Pencil • Y/L1: Undo • SELECT: Hint • START/B: Menu".to_string()
    };
    draw_hud_footer(c, t, &footer);
}
