//! Full-screen 4-shade UIPod Virtual Keyboard (`EN` QWERTY + `UA` ЙЦУКЕН + `URL` + `SYM` + `HEX`).

use uipod_ui::{KeyboardKey, KeyboardState, ThemeColors, UiEngine};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KbdLang {
    #[default]
    En,
    Uk,
}

impl KbdLang {
    #[inline]
    pub const fn toggle(self) -> Self {
        match self {
            Self::En => Self::Uk,
            Self::Uk => Self::En,
        }
    }

    #[inline]
    pub const fn pill_label(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Uk => "укр",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KbdTarget {
    HexBackground,
    HexForeground,
    HexShade1,
    HexShade2,
    FileRename { path: String },
    NewPlaylistName,
    SaveQueueAsPlaylist,
    RenamePlaylist { playlist_id: String },
    AutoEqSearchQuery,
    ServerUrl(bool),
    ServerUser(bool),
    ServerPassword(bool),
    LastFmUsername,
    LastFmPassword { username: String },
    LastFmApiKey,
    LastFmApiSecret,
    ListenBrainzToken,
    ListenBrainzUrl,
}

impl KbdTarget {
    #[inline]
    pub const fn is_hex(&self) -> bool {
        matches!(
            self,
            Self::HexBackground | Self::HexForeground | Self::HexShade1 | Self::HexShade2
        )
    }

    #[inline]
    pub const fn is_secret(&self) -> bool {
        matches!(
            self,
            Self::ServerPassword(_) | Self::LastFmPassword { .. } | Self::LastFmApiSecret
        )
    }
}

const HEX_PLAIN_ROWS: [&[char]; 4] = [
    &['1', '2', '3', '4', '5', '6', '7', '8', '9', '0'],
    &['q', 'w', 'e', 'r', 't', 'y', 'u', 'i', 'o', 'p'],
    &['a', 's', 'd', 'f', 'g', 'h', 'j', 'k', 'l'],
    &['z', 'x', 'c', 'v', 'b', 'n', 'm', '-'],
];

const EN_URL_ROWS: [&[char]; 4] = [
    &['1', '2', '3', '4', '5', '6', '7', '8', '9', '0'],
    &['q', 'w', 'e', 'r', 't', 'y', 'u', 'i', 'o', 'p'],
    &['a', 's', 'd', 'f', 'g', 'h', 'j', 'k', 'l', '-'],
    &['z', 'x', 'c', 'v', 'b', 'n', 'm', '.', ':', '/'],
];

/// Complete Ukrainian Cyrillic `ЙЦУКЕН` grid (`3x12/12/11` including `і, ї, є, ґ` + apostrophe `'`).
const UK_ROWS: [&[char]; 4] = [
    &['1', '2', '3', '4', '5', '6', '7', '8', '9', '0'],
    &['й', 'ц', 'у', 'к', 'е', 'н', 'г', 'ш', 'щ', 'з', 'х', 'ї'],
    &['ф', 'і', 'в', 'а', 'п', 'р', 'о', 'л', 'д', 'ж', 'є', 'ґ'],
    &['я', 'ч', 'с', 'м', 'и', 'т', 'ь', 'б', 'ю', '\'', '-'],
];

const SYM_ROWS: [&[char]; 4] = [
    &['1', '2', '3', '4', '5', '6', '7', '8', '9', '0'],
    &[':', '/', '.', '-', '_', '@', '?', '=', '&', '+'],
    &['#', '!', '$', '%', '*', '~', ',', ';', '|', '\\'],
    &['(', ')', '[', ']', '{', '}', '<', '>', '\'', '"'],
];

#[inline]
pub fn kbd_alpha_chars(
    allow_symbols: bool,
    sym_mode: bool,
    kbd_lang: KbdLang,
    row: usize,
) -> &'static [char] {
    let r = row.min(3);
    if !allow_symbols {
        HEX_PLAIN_ROWS[r]
    } else if sym_mode {
        SYM_ROWS[r]
    } else {
        match kbd_lang {
            KbdLang::En => EN_URL_ROWS[r],
            KbdLang::Uk => UK_ROWS[r],
        }
    }
}

#[inline]
pub fn kbd_max_alpha_cols(allow_symbols: bool, sym_mode: bool, kbd_lang: KbdLang) -> usize {
    if allow_symbols && !sym_mode && kbd_lang == KbdLang::Uk {
        12
    } else {
        10
    }
}

#[inline]
pub fn kbd_row_len(
    allow_symbols: bool,
    sym_mode: bool,
    kbd_lang: KbdLang,
    row: usize,
) -> usize {
    if row == 4 {
        if allow_symbols { 6 } else { 4 }
    } else {
        kbd_alpha_chars(allow_symbols, sym_mode, kbd_lang, row).len()
    }
}

pub fn kbd_key_label(
    allow_symbols: bool,
    caps: bool,
    sym_mode: bool,
    kbd_lang: KbdLang,
    row: usize,
    col: usize,
) -> String {
    if row == 4 {
        let lbl = if allow_symbols {
            match col {
                0 => if caps { "CAPS" } else { "caps" },
                1 => kbd_lang.pill_label(),
                2 => if sym_mode { "abc" } else { "sym" },
                3 => "space",
                4 => "del",
                _ => "enter",
            }
        } else {
            match col {
                0 => if caps { "CAPS" } else { "caps" },
                1 => "space",
                2 => "del",
                _ => "enter",
            }
        };
        return lbl.to_string();
    }
    let chars = kbd_alpha_chars(allow_symbols, sym_mode, kbd_lang, row);
    let ch = chars.get(col).copied().unwrap_or('a');
    if !sym_mode && caps {
        ch.to_uppercase().collect()
    } else {
        ch.to_string()
    }
}

pub fn kbd_key_center_x(
    allow_symbols: bool,
    sym_mode: bool,
    kbd_lang: KbdLang,
    row: usize,
    col: usize,
) -> i32 {
    let w10 = 1024 * 10;
    let inner10 = 960 * 10;
    let gap10 = 12 * 10;
    let n = kbd_row_len(allow_symbols, sym_mode, kbd_lang, row) as i32;
    if n <= 0 {
        return w10 / 2;
    }
    let max_cols = kbd_max_alpha_cols(allow_symbols, sym_mode, kbd_lang) as i32;
    let kw10 = if row == 4 {
        (inner10 - (n - 1) * gap10) / n
    } else {
        (inner10 - (max_cols - 1) * gap10) / max_cols
    };
    let row_w10 = n * kw10 + (n - 1) * gap10;
    let start_x10 = (w10 - row_w10) / 2;
    start_x10 + (col as i32) * (kw10 + gap10) + kw10 / 2
}

pub fn kbd_remap_col(
    allow_symbols: bool,
    sym_mode: bool,
    kbd_lang: KbdLang,
    from_row: usize,
    col: usize,
    to_row: usize,
) -> usize {
    let to_n = kbd_row_len(allow_symbols, sym_mode, kbd_lang, to_row);
    if to_n <= 1 {
        return 0;
    }
    let target_cx = kbd_key_center_x(allow_symbols, sym_mode, kbd_lang, from_row, col);
    let mut best_c = 0usize;
    let mut best_d = i32::MAX;
    for c in 0..to_n {
        let d = (kbd_key_center_x(allow_symbols, sym_mode, kbd_lang, to_row, c) - target_cx).abs();
        if d < best_d {
            best_d = d;
            best_c = c;
        }
    }
    best_c
}

pub fn build_keyboard_row_labels(
    allow_symbols: bool,
    caps: bool,
    sym_mode: bool,
    kbd_lang: KbdLang,
) -> [Vec<String>; 5] {
    let mut key_labels: [Vec<String>; 5] = Default::default();
    for (r_idx, slot) in key_labels.iter_mut().enumerate() {
        let n = kbd_row_len(allow_symbols, sym_mode, kbd_lang, r_idx);
        *slot = (0..n)
            .map(|c_idx| kbd_key_label(allow_symbols, caps, sym_mode, kbd_lang, r_idx, c_idx))
            .collect();
    }
    key_labels
}

#[allow(clippy::too_many_arguments)]
pub fn render_keyboard(
    ui: &mut UiEngine,
    theme: ThemeColors,
    target: &KbdTarget,
    text: &str,
    row: usize,
    col: usize,
    caps: bool,
    sym_mode: bool,
    allow_symbols: bool,
    kbd_lang: KbdLang,
) {
    let key_labels = build_keyboard_row_labels(allow_symbols, caps, sym_mode, kbd_lang);
    let display = if target.is_hex() {
        format!("#{text}")
    } else if target.is_secret() {
        "•".repeat(text.chars().count())
    } else {
        text.to_string()
    };

    let max_cols = kbd_max_alpha_cols(allow_symbols, sym_mode, kbd_lang);
    if max_cols <= 10 {
        let mut rows: [Vec<KeyboardKey<'_>>; 5] = Default::default();
        for r_idx in 0..5 {
            rows[r_idx] = key_labels[r_idx]
                .iter()
                .enumerate()
                .map(|(c_idx, lbl)| KeyboardKey {
                    label: lbl.as_str(),
                    selected: r_idx == row && c_idx == col,
                    is_modifier: r_idx == 4,
                    is_active_toggle: r_idx == 4
                        && ((c_idx == 0 && caps)
                            || (allow_symbols && c_idx == 1 && kbd_lang == KbdLang::Uk)
                            || (allow_symbols && c_idx == 2 && sym_mode)),
                })
                .collect();
        }
        let state = KeyboardState {
            theme,
            text: &display,
            rows,
        };
        ui.render_keyboard_to_fbo(&state);
        return;
    }

    // Wide 12-column Ukrainian `ЙЦУКЕН` layout (`#4212` geometry scaled cleanly to 12 columns inside `x=32..992`)
    ui.plugin_begin(theme, theme.bg_rgb, None);
    let margin = 32.0_f32;
    let inner_w = 960.0_f32;

    // 1. Input box: r=8, 4px inside border in fg1, text in fg, caret in fg2
    let fx = margin;
    let fy = 32.0_f32;
    let fw = inner_w;
    let fh = 96.0_f32;
    ui.plugin_stroke_rect(fx, fy, fw, fh, 8.0, 4.0, theme.fg1_rgb);

    let text_pad = 20.0_f32;
    let max_text_w = fw - text_pad * 2.0 - 16.0;
    let chars: Vec<char> = display.chars().collect();
    let mut start_idx = chars.len();
    let mut vis = String::new();
    while start_idx > 0 {
        let cand: String = chars[start_idx - 1..].iter().collect();
        if ui.plugin_measure_text(&cand, 46.0, 2) <= max_text_w {
            start_idx -= 1;
            vis = cand;
        } else {
            break;
        }
    }
    let tw = if vis.is_empty() {
        0.0
    } else {
        ui.plugin_draw_text(fx + text_pad, fy + fh * 0.5, &vis, 46.0, 2, 0, theme.fg_rgb)
    };
    let caret_x = (fx + text_pad + tw + 4.0).min(fx + fw - text_pad - 6.0);
    ui.plugin_fill_rect(caret_x, fy + 20.0, 6.0, fh - 40.0, 3.0, theme.fg2_rgb);

    // 2. 5-row ЙЦУКЕН key grid
    let gap = 12.0_f32;
    let grid_top = 156.0_f32;
    let avail_grid_h = 768.0 - grid_top - 32.0;
    let key_h = ((avail_grid_h - 4.0 * gap) / 5.0).clamp(80.0, 140.0);
    let row_step = key_h + gap;
    let char_key_w = (inner_w - ((max_cols - 1) as f32) * gap) / (max_cols as f32);

    for (r_idx, r_labels) in key_labels.iter().enumerate() {
        let n = r_labels.len();
        if n == 0 {
            continue;
        }
        let kw = if r_idx == 4 {
            (inner_w - ((n - 1) as f32) * gap) / (n as f32)
        } else {
            char_key_w
        };
        let row_w = (n as f32) * kw + ((n - 1) as f32) * gap;
        let start_x = (1024.0 - row_w) * 0.5;
        let y = grid_top + (r_idx as f32) * row_step;

        for (c_idx, lbl) in r_labels.iter().enumerate() {
            let x = start_x + (c_idx as f32) * (kw + gap);
            let selected = r_idx == row && c_idx == col;
            let is_modifier = r_idx == 4;
            let is_active_toggle = is_modifier
                && ((c_idx == 0 && caps)
                    || (allow_symbols && c_idx == 1 && kbd_lang == KbdLang::Uk)
                    || (allow_symbols && c_idx == 2 && sym_mode));

            let text_rgb = if selected {
                ui.plugin_fill_rect(x, y, kw, key_h, 8.0, theme.fg_rgb);
                theme.bg_rgb
            } else if is_active_toggle {
                ui.plugin_fill_rect(x, y, kw, key_h, 8.0, theme.fg2_rgb);
                theme.bg_rgb
            } else {
                ui.plugin_stroke_rect(x, y, kw, key_h, 8.0, 4.0, theme.fg1_rgb);
                if is_modifier {
                    theme.fg2_rgb
                } else {
                    theme.fg_rgb
                }
            };

            if !lbl.is_empty() {
                let fsz = if is_modifier { 32.0 } else { 38.0 };
                ui.plugin_draw_text(x + kw * 0.5, y + key_h * 0.5, lbl, fsz, 2, 1, text_rgb);
            }
        }
    }
}
