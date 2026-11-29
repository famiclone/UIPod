//! Shared 4-shade `1024x768` canvas abstraction, HUD ticker + 4-bar audio meter,
//! 2x2 Bayer ordered dither helpers, DAS/ARR D-pad repeater, and modal menu renderer
//! for UIPod puzzle & board game plugins (`Solitaire`, `Chess`, `Sudoku`).

use crate::{btn, FontWeight, HostContext, PluginTheme, TextAlign};

/// Declarative layout specification for shared puzzle HUD, footer, and modal overlays.
pub struct PuzzleHudLayoutSpec {
    pub screen_w: f32,
    pub screen_h: f32,
    pub header_h: f32,
    pub divider_w: f32,
    pub playfield_top: f32,
    pub playfield_bottom: f32,
    pub footer_y: f32,
    pub footer_h: f32,
    pub pad_x: f32,
    pub title_fsz: f32,
    pub badge_fsz: f32,
    pub badge_h: f32,
    pub badge_pad_x: f32,
    pub badge_radius: f32,
    pub ticker_x: f32,
    pub ticker_w: f32,
    pub ticker_fsz: f32,
    pub meter_bar_w: f32,
    pub meter_bar_gap: f32,
    pub meter_max_h: f32,
    pub stats_fsz: f32,
    pub footer_fsz: f32,
    pub modal_w: f32,
    pub modal_row_h: f32,
    pub modal_hdr_h: f32,
    pub modal_ftr_h: f32,
    pub modal_pad_x: f32,
    pub modal_radius: f32,
    pub modal_shadow_off: f32,
    pub modal_title_fsz: f32,
    pub modal_item_fsz: f32,
    pub modal_hint_fsz: f32,
}

pub const HUD_LAYOUT: PuzzleHudLayoutSpec = PuzzleHudLayoutSpec {
    screen_w: 1024.0,
    screen_h: 768.0,
    header_h: 62.0,
    divider_w: 2.0,
    playfield_top: 64.0,
    playfield_bottom: 726.0,
    footer_y: 726.0,
    footer_h: 42.0,
    pad_x: 24.0,
    title_fsz: 24.0,
    badge_fsz: 18.0,
    badge_h: 30.0,
    badge_pad_x: 12.0,
    badge_radius: 6.0,
    ticker_x: 344.0,
    ticker_w: 336.0,
    ticker_fsz: 18.0,
    meter_bar_w: 4.0,
    meter_bar_gap: 3.0,
    meter_max_h: 22.0,
    stats_fsz: 20.0,
    footer_fsz: 18.0,
    modal_w: 500.0,
    modal_row_h: 52.0,
    modal_hdr_h: 58.0,
    modal_ftr_h: 42.0,
    modal_pad_x: 22.0,
    modal_radius: 10.0,
    modal_shadow_off: 8.0,
    modal_title_fsz: 24.0,
    modal_item_fsz: 22.0,
    modal_hint_fsz: 17.0,
};

/// Cross-target 2D canvas interface implemented by `HostContext` (native `.uipod`)
/// and the WebAssembly `UiEngine` adapter (`uipod-wasm`).
pub trait PluginCanvas {
    fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, rgb: u32);
    #[allow(clippy::too_many_arguments)]
    fn stroke_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        stroke_w: f32,
        rgb: u32,
    );
    fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, rgb: u32);
    fn draw_line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, stroke_w: f32, rgb: u32);
    #[allow(clippy::too_many_arguments)]
    fn draw_text(
        &mut self,
        x: f32,
        y: f32,
        text: &str,
        font_size: f32,
        weight: FontWeight,
        align: TextAlign,
        rgb: u32,
    ) -> f32;
    fn measure_text(&mut self, text: &str, font_size: f32, weight: FontWeight) -> f32;
    #[allow(clippy::too_many_arguments)]
    fn draw_rgba_image(
        &mut self,
        tex_key: u64,
        src_w: u32,
        src_h: u32,
        rgba: &[u8],
        dst_x: f32,
        dst_y: f32,
        dst_w: f32,
        dst_h: f32,
        radius: f32,
    );
}

impl PluginCanvas for HostContext<'_> {
    #[inline]
    fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, rgb: u32) {
        HostContext::fill_rect(self, x, y, w, h, radius, rgb);
    }

    #[inline]
    fn stroke_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        stroke_w: f32,
        rgb: u32,
    ) {
        HostContext::stroke_rect(self, x, y, w, h, radius, stroke_w, rgb);
    }

    #[inline]
    fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, rgb: u32) {
        HostContext::fill_circle(self, cx, cy, r, rgb);
    }

    #[inline]
    fn draw_line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, stroke_w: f32, rgb: u32) {
        HostContext::draw_line(self, x0, y0, x1, y1, stroke_w, rgb);
    }

    #[inline]
    fn draw_text(
        &mut self,
        x: f32,
        y: f32,
        text: &str,
        font_size: f32,
        weight: FontWeight,
        align: TextAlign,
        rgb: u32,
    ) -> f32 {
        HostContext::draw_text(self, x, y, text, font_size, weight, align, rgb)
    }

    #[inline]
    fn measure_text(&mut self, text: &str, font_size: f32, weight: FontWeight) -> f32 {
        HostContext::measure_text(self, text, font_size, weight)
    }

    #[inline]
    fn draw_rgba_image(
        &mut self,
        tex_key: u64,
        src_w: u32,
        src_h: u32,
        rgba: &[u8],
        dst_x: f32,
        dst_y: f32,
        dst_w: f32,
        dst_h: f32,
        radius: f32,
    ) {
        HostContext::draw_rgba_image(
            self, tex_key, src_w, src_h, rgba, dst_x, dst_y, dst_w, dst_h, radius,
        );
    }
}

/// 4x4 ordered Bayer threshold table (`0..15`).
pub const BAYER_4X4: [[u8; 4]; 4] = [
    [0, 8, 2, 10],
    [12, 4, 14, 6],
    [3, 11, 1, 9],
    [15, 7, 13, 5],
];

#[inline]
pub const fn rgb_to_rgba(rgb: u32, alpha: u8) -> [u8; 4] {
    [
        ((rgb >> 16) & 0xFF) as u8,
        ((rgb >> 8) & 0xFF) as u8,
        (rgb & 0xFF) as u8,
        alpha,
    ]
}

#[inline]
pub const fn theme_hash(t: PluginTheme) -> u64 {
    let mut h = 0xCBF2_9CE4_8422_2325u64;
    h = (h ^ (t.bg as u64)).wrapping_mul(0x0100_0000_01B3);
    h = (h ^ (t.fg as u64)).wrapping_mul(0x0100_0000_01B3);
    h = (h ^ (t.fg1 as u64)).wrapping_mul(0x0100_0000_01B3);
    h = (h ^ (t.fg2 as u64)).wrapping_mul(0x0100_0000_01B3);
    h
}

/// Fills `out` with an `RGBA8` Bayer-dithered rectangle of size `w x h` blending `rgb_a`
/// and `rgb_b` (`density` in `0..=16`, where `0` = pure `rgb_a` and `16` = pure `rgb_b`).
pub fn build_bayer_rgba(
    out: &mut Vec<u8>,
    w: u32,
    h: u32,
    rgb_a: u32,
    rgb_b: u32,
    density: u8,
    alpha: u8,
) {
    let len = (w as usize) * (h as usize) * 4;
    out.clear();
    out.resize(len, 0);
    let ca = rgb_to_rgba(rgb_a, alpha);
    let cb = rgb_to_rgba(rgb_b, alpha);
    let thr_lim = density.min(16);
    for y in 0..h {
        let row = BAYER_4X4[(y & 3) as usize];
        for x in 0..w {
            let use_b = row[(x & 3) as usize] < thr_lim;
            let px = if use_b { cb } else { ca };
            let off = ((y * w + x) as usize) * 4;
            out[off..off + 4].copy_from_slice(&px);
        }
    }
}

/// Smooth 60 FPS DAS/ARR repeater for `PluginKind::MenuDriven` directional & shoulder inputs.
#[derive(Clone, Copy, Debug, Default)]
pub struct KeyRepeat {
    active_btn: u32,
    next_fire_ms: u64,
}

impl KeyRepeat {
    pub const REPEAT_MASK: u32 =
        btn::UP | btn::DOWN | btn::LEFT | btn::RIGHT | btn::L | btn::R;

    pub fn filter(&mut self, pressed: u32, held: u32, now_ms: u64, suppress: bool) -> u32 {
        if suppress {
            self.active_btn = 0;
            return pressed;
        }
        let edge = pressed & Self::REPEAT_MASK;
        if edge != 0 {
            self.active_btn = edge.isolate_lowest_bit();
            self.next_fire_ms = now_ms + 210;
            return pressed;
        }
        if self.active_btn != 0 {
            if (held & self.active_btn) == 0 {
                self.active_btn = 0;
            } else if now_ms >= self.next_fire_ms {
                self.next_fire_ms = now_ms + 72;
                return pressed | self.active_btn;
            }
        }
        pressed
    }

    pub fn reset(&mut self) {
        self.active_btn = 0;
    }
}

trait LowestBitExt {
    fn isolate_lowest_bit(self) -> Self;
}

impl LowestBitExt for u32 {
    #[inline]
    fn isolate_lowest_bit(self) -> Self {
        self & self.wrapping_neg()
    }
}

/// Live Now-Playing ticker and 4-bar audio level meter state for the top HUD bar.
#[derive(Clone, Debug)]
pub struct HudAudioState {
    pub status: u32, // 0 = Stopped, 1 = Playing, 2 = Paused
    pub track_label: String,
    pub bars_4: [f32; 4],
    last_meta_poll_ms: u64,
    last_status: u32,
}

impl Default for HudAudioState {
    fn default() -> Self {
        Self {
            status: 0,
            track_label: String::new(),
            bars_4: [0.0; 4],
            last_meta_poll_ms: 0,
            last_status: u32::MAX,
        }
    }
}

impl HudAudioState {
    pub fn sync_from_host(&mut self, ctx: &HostContext<'_>, now_ms: u64) {
        let st = ctx.audio_status();
        if st != self.last_status || now_ms.saturating_sub(self.last_meta_poll_ms) >= 250 {
            self.last_status = st;
            self.last_meta_poll_ms = now_ms;
            self.status = st;
            if let Some(info) = ctx.audio_track_info() {
                let artist = info.artist.trim();
                let title = info.title.trim();
                self.track_label = if !artist.is_empty() && !title.is_empty() {
                    format!("{artist} — {title}")
                } else if !title.is_empty() {
                    title.to_string()
                } else {
                    info.path
                        .rsplit(['/', '\\'])
                        .next()
                        .unwrap_or("")
                        .to_string()
                };
            } else {
                self.track_label.clear();
            }
        }

        if st == 1 {
            if let Some(live) = ctx.audio_live_telemetry() {
                let targets = [
                    (live.bands_5[0] * 0.6 + live.bands_5[1] * 0.7 + live.kick_impulse * 0.4)
                        .clamp(0.12, 1.0),
                    (live.bands_5[2] * 1.1 + live.vu_l * 0.4).clamp(0.12, 1.0),
                    (live.bands_5[3] * 1.15 + live.snare_impulse * 0.35).clamp(0.12, 1.0),
                    (live.bands_5[4] * 1.25 + live.vu_r * 0.4).clamp(0.12, 1.0),
                ];
                for (cur, tgt) in self.bars_4.iter_mut().zip(targets) {
                    *cur = if tgt > *cur {
                        *cur + (tgt - *cur) * 0.55
                    } else {
                        (*cur * 0.86).max(0.12)
                    };
                }
                return;
            }
        }
        for b in &mut self.bars_4 {
            *b *= 0.80;
        }
    }

    pub fn sync_from_wasm(
        &mut self,
        playing: bool,
        track_title: &str,
        pcm: &[i16],
        now_ms: u64,
    ) {
        self.status = if playing {
            1
        } else if !track_title.is_empty() {
            2
        } else {
            0
        };
        if self.track_label != track_title {
            self.track_label.clear();
            self.track_label.push_str(track_title);
        }
        if playing && pcm.len() >= 16 {
            let chunk = (pcm.len() / 4).max(2);
            for i in 0..4 {
                let slice = &pcm[(i * chunk).min(pcm.len())..((i + 1) * chunk).min(pcm.len())];
                let mut sum = 0.0f32;
                for &s in slice.iter().step_by(2) {
                    sum += (s as f32 / 32768.0).abs();
                }
                let avg = (sum / ((slice.len() / 2).max(1) as f32) * 3.4).clamp(0.14, 1.0);
                let phase = ((now_ms / 90 + (i as u64) * 3) % 5) as f32 * 0.04;
                let tgt = (avg + phase).clamp(0.14, 1.0);
                self.bars_4[i] = if tgt > self.bars_4[i] {
                    self.bars_4[i] + (tgt - self.bars_4[i]) * 0.5
                } else {
                    (self.bars_4[i] * 0.85).max(0.12)
                };
            }
        } else {
            for b in &mut self.bars_4 {
                *b *= 0.80;
            }
        }
    }
}

/// Formats elapsed seconds as `MM:SS` (or `H:MM:SS` over 1 hour).
pub fn fmt_clock_sec(total_sec: u32) -> String {
    let h = total_sec / 3600;
    let m = (total_sec % 3600) / 60;
    let s = total_sec % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// Truncates or smoothly scrolls a string by character window so it fits within `max_chars`.
fn ticker_window(text: &str, max_chars: usize, now_ms: u64) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars {
        return text.to_string();
    }
    let sep: Vec<char> = "   •   ".chars().collect();
    let cycle_len = chars.len() + sep.len();
    let step = ((now_ms / 190) as usize) % cycle_len;
    let mut out = String::with_capacity(max_chars * 2);
    for i in 0..max_chars {
        let idx = (step + i) % cycle_len;
        let ch = if idx < chars.len() {
            chars[idx]
        } else {
            sep[idx - chars.len()]
        };
        out.push(ch);
    }
    out
}

/// Renders the shared crisp 4-shade top HUD bar (`y = 0..64`):
/// `Game Title + Mode Badge` | `4-bar Audio Meter + Live Now-Playing Ticker` | `Stats`.
#[allow(clippy::too_many_arguments)]
pub fn draw_hud_header(
    c: &mut dyn PluginCanvas,
    t: PluginTheme,
    game_title: &str,
    mode_label: &str,
    audio: &HudAudioState,
    stats_right: &str,
    now_ms: u64,
    uk: bool,
) {
    let l = &HUD_LAYOUT;
    let cy = l.header_h * 0.5;

    c.fill_rect(0.0, 0.0, l.screen_w, l.header_h, 0.0, t.bg);
    c.fill_rect(0.0, l.header_h, l.screen_w, l.divider_w, 0.0, t.fg);

    // 1. Left: Game Title + Mode Pill
    let title_w = c.draw_text(
        l.pad_x,
        cy,
        game_title,
        l.title_fsz,
        FontWeight::Bold,
        TextAlign::Left,
        t.fg,
    );
    if !mode_label.is_empty() {
        let mw = c.measure_text(mode_label, l.badge_fsz, FontWeight::SemiBold);
        let bx = l.pad_x + title_w + 12.0;
        let bw = mw + l.badge_pad_x * 2.0;
        let by = cy - l.badge_h * 0.5;
        c.fill_rect(bx, by, bw, l.badge_h, l.badge_radius, t.fg2);
        c.draw_text(
            bx + bw * 0.5,
            cy,
            mode_label,
            l.badge_fsz,
            FontWeight::SemiBold,
            TextAlign::Center,
            t.bg,
        );
    }

    // 2. Center: 4-Bar Audio Level Meter + Live Now Playing Ticker
    let meter_total_w = 4.0 * l.meter_bar_w + 3.0 * l.meter_bar_gap;
    let mx0 = l.ticker_x;
    let my_bottom = cy + l.meter_max_h * 0.5;
    for i in 0..4 {
        let lvl = if audio.status == 1 {
            audio.bars_4[i].clamp(0.12, 1.0)
        } else {
            0.16
        };
        let bh = (lvl * l.meter_max_h).round().max(3.0);
        let bx = mx0 + (i as f32) * (l.meter_bar_w + l.meter_bar_gap);
        let col = if audio.status == 1 && i % 2 == 0 {
            t.fg
        } else if audio.status == 1 {
            t.fg2
        } else {
            t.fg1
        };
        c.fill_rect(bx, my_bottom - bh, l.meter_bar_w, bh, 1.0, col);
    }

    let tx = mx0 + meter_total_w + 10.0;
    let raw_lbl = if !audio.track_label.is_empty() {
        audio.track_label.as_str()
    } else if uk {
        "Музика: пауза"
    } else {
        "No music playing"
    };
    let shown = ticker_window(raw_lbl, 26, now_ms);
    let txt_col = if audio.status == 1 { t.fg2 } else { t.fg1 };
    c.draw_text(
        tx,
        cy,
        &shown,
        l.ticker_fsz,
        FontWeight::Medium,
        TextAlign::Left,
        txt_col,
    );

    // 3. Right: Timer / Score / Moves
    c.draw_text(
        l.screen_w - l.pad_x,
        cy,
        stats_right,
        l.stats_fsz,
        FontWeight::Bold,
        TextAlign::Right,
        t.fg,
    );
}

/// Renders the localized footer button legend bar (`y = 726..768`).
pub fn draw_hud_footer(c: &mut dyn PluginCanvas, t: PluginTheme, legend: &str) {
    let l = &HUD_LAYOUT;
    c.fill_rect(0.0, l.footer_y, l.screen_w, l.footer_h, 0.0, t.bg);
    c.fill_rect(0.0, l.footer_y, l.screen_w, l.divider_w, 0.0, t.fg1);
    c.draw_text(
        l.screen_w * 0.5,
        l.footer_y + l.footer_h * 0.5 + 1.0,
        legend,
        l.footer_fsz,
        FontWeight::Medium,
        TextAlign::Center,
        t.fg2,
    );
}

/// Row descriptor for the shared native full-screen plugin list menu (`Tetris` / `Snake` style).
#[derive(Clone, Debug)]
pub struct NativeMenuRow {
    pub label: String,
    pub value: Option<String>,
    pub has_chevron: bool,
}

impl NativeMenuRow {
    #[inline]
    pub fn action(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: None,
            has_chevron: false,
        }
    }

    #[inline]
    pub fn submenu(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: None,
            has_chevron: true,
        }
    }

    #[inline]
    pub fn option(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: Some(value.into()),
            has_chevron: false,
        }
    }
}

/// State snapshot of an active full-screen native plugin menu (`HostContext::show_menu_dir` & `uipod-wasm`).
#[derive(Clone, Debug)]
pub struct NativeMenuDesc {
    pub title: String,
    pub rows: Vec<NativeMenuRow>,
    pub sel: usize,
}
