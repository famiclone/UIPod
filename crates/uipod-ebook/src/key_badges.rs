//! Universal `{KEY}` inline button badge tokenizer, `O(1)` layout width measurement,
//! and hardware-authentic UIPod keycap renderer shared across Native `Text Viewer`,
//! `UIPodPluginApi::open_text_viewer`, and WebAssembly (`uipod-wasm`).

use crate::font_metrics_data::GEOLOGICA_BOLD_DIRECT;

/// Declarative geometry & style ratios for inline `{KEY}` keycap badges (`AGENTS.md` `LayoutSpec`).
#[derive(Debug, Clone, Copy)]
pub struct KeyBadgeLayoutSpec {
    pub height_em: f32,
    pub min_height_px: f32,
    pub font_em: f32,
    pub min_font_px: f32,
    pub pad_x_em: f32,
    pub min_pad_x_px: f32,
    pub inline_margin_x: f32,
    pub radius_ratio: f32,
    pub min_radius_px: f32,
    pub max_radius_px: f32,
    pub border_px: f32,
    pub line_clearance_px: f32,
}

pub const KEY_BADGE_SPEC: KeyBadgeLayoutSpec = KeyBadgeLayoutSpec {
    height_em: 1.04,
    min_height_px: 26.0,
    font_em: 0.74,
    min_font_px: 17.0,
    pad_x_em: 0.34,
    min_pad_x_px: 9.0,
    inline_margin_x: 2.0,
    radius_ratio: 0.23,
    min_radius_px: 6.0,
    max_radius_px: 9.0,
    border_px: 2.0,
    line_clearance_px: 3.0,
};

/// Strict recognized hardware button whitelist for `{KEY}` inline badges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyBadgeKind {
    A,
    B,
    X,
    Y,
    L,
    R,
    L1,
    R1,
    L2,
    R2,
    Start,
    Select,
    Menu,
    Power,
    VolPlus,
    VolMinus,
    Dpad,
    Up,
    Down,
    Left,
    Right,
}

impl KeyBadgeKind {
    /// Parses the inner slice of `{...}` strictly against the recognized UIPod button whitelist
    /// (case-insensitive, zero whitespace inside braces).
    pub fn from_token(raw: &str) -> Option<Self> {
        if raw.is_empty() || raw.len() > 8 || !raw.is_ascii() {
            return None;
        }
        if raw.bytes().any(|b| b.is_ascii_whitespace()) {
            return None;
        }
        let mut upper = [0u8; 8];
        for (dst, src) in upper.iter_mut().zip(raw.bytes()) {
            *dst = src.to_ascii_uppercase();
        }
        match &upper[..raw.len()] {
            b"A" => Some(Self::A),
            b"B" => Some(Self::B),
            b"X" => Some(Self::X),
            b"Y" => Some(Self::Y),
            b"L" => Some(Self::L),
            b"R" => Some(Self::R),
            b"L1" => Some(Self::L1),
            b"R1" => Some(Self::R1),
            b"L2" => Some(Self::L2),
            b"R2" => Some(Self::R2),
            b"START" => Some(Self::Start),
            b"SELECT" => Some(Self::Select),
            b"MENU" => Some(Self::Menu),
            b"POWER" => Some(Self::Power),
            b"VOL+" => Some(Self::VolPlus),
            b"VOL-" => Some(Self::VolMinus),
            b"DPAD" | b"D-PAD" => Some(Self::Dpad),
            b"UP" => Some(Self::Up),
            b"DOWN" => Some(Self::Down),
            b"LEFT" => Some(Self::Left),
            b"RIGHT" => Some(Self::Right),
            _ => None,
        }
    }

    /// Canonical keycap label string (or directional arrow symbol for `UP`/`DOWN`/`LEFT`/`RIGHT`).
    pub const fn canonical_label(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::B => "B",
            Self::X => "X",
            Self::Y => "Y",
            Self::L => "L",
            Self::R => "R",
            Self::L1 => "L1",
            Self::R1 => "R1",
            Self::L2 => "L2",
            Self::R2 => "R2",
            Self::Start => "START",
            Self::Select => "SELECT",
            Self::Menu => "MENU",
            Self::Power => "POWER",
            Self::VolPlus => "VOL+",
            Self::VolMinus => "VOL-",
            Self::Dpad => "D-PAD",
            Self::Up => "↑",
            Self::Down => "↓",
            Self::Left => "←",
            Self::Right => "→",
        }
    }

    #[inline]
    pub const fn is_directional_arrow(self) -> bool {
        matches!(self, Self::Up | Self::Down | Self::Left | Self::Right)
    }
}

/// Parsed inline run segment from a line of text or Help markup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineSpan<'a> {
    Text(&'a str),
    KeyBadge(KeyBadgeKind),
}

///Resolved pixel dimensions for a `KeyBadgeKind` at a given `line_font_size`.
#[derive(Debug, Clone, Copy)]
pub struct KeyBadgeBoxMetrics {
    /// Total unbreakable inline advance width (`box_w + 2 * inline_margin_x`).
    pub total_w: f32,
    /// Keycap outer rectangle width.
    pub box_w: f32,
    /// Keycap outer rectangle height (unclamped to line clearance).
    pub box_h: f32,
    /// Horizontal offset from segment `x` to keycap left border (`inline_margin_x`).
    pub margin_x: f32,
    /// Corner radius for keycap fill/stroke.
    pub radius: f32,
    /// Border stroke width (`2.0 px`).
    pub border_w: f32,
    /// Label font size inside the keycap (`Geologica Bold`).
    pub label_font_size: f32,
    /// Extra D-Pad icon slot width when `kind == KeyBadgeKind::Dpad`.
    pub dpad_icon_px: f32,
}

#[inline]
fn measure_ascii_geologica_bold(label: &str, font_size: f32) -> f32 {
    const INV_2000: f32 = 1.0 / 2000.0;
    let mut units: u32 = 0;
    for b in label.bytes() {
        let idx = b as usize;
        if idx < GEOLOGICA_BOLD_DIRECT.len() {
            units += GEOLOGICA_BOLD_DIRECT[idx] as u32;
        } else {
            units += 1250;
        }
    }
    (units as f32) * INV_2000 * font_size
}

/// Computes exact keycap box & inline advance metrics for `kind` at `line_font_size`.
pub fn key_badge_box_metrics(kind: KeyBadgeKind, line_font_size: f32) -> KeyBadgeBoxMetrics {
    let s = &KEY_BADGE_SPEC;
    let box_h = (line_font_size * s.height_em).round().max(s.min_height_px);
    let label_font_size = (line_font_size * s.font_em).round().max(s.min_font_px);
    let pad_x = (line_font_size * s.pad_x_em).round().max(s.min_pad_x_px);
    let radius = (box_h * s.radius_ratio)
        .round()
        .clamp(s.min_radius_px, s.max_radius_px);

    let (box_w, dpad_icon_px) = if kind.is_directional_arrow() {
        // Square hardware keycap for directional arrows (`↑`, `↓`, `←`, `→`)
        (box_h, 0.0)
    } else if kind == KeyBadgeKind::Dpad {
        let icon_px = (box_h * 0.46).round().max(12.0);
        let lbl_w = measure_ascii_geologica_bold(kind.canonical_label(), label_font_size);
        let w = (lbl_w + icon_px + 6.0 + pad_x * 2.0).ceil().max(box_h);
        (w, icon_px)
    } else {
        let lbl_w = measure_ascii_geologica_bold(kind.canonical_label(), label_font_size);
        let w = (lbl_w + pad_x * 2.0).ceil().max(box_h);
        (w, 0.0)
    };

    KeyBadgeBoxMetrics {
        total_w: box_w + s.inline_margin_x * 2.0,
        box_w,
        box_h,
        margin_x: s.inline_margin_x,
        radius,
        border_w: s.border_px,
        label_font_size,
        dpad_icon_px,
    }
}

/// Exact pixel advance width (`total_w`) of a `{KEY}` inline atom during word-wrapping.
#[inline]
pub fn badge_px_width(kind: KeyBadgeKind, font_size: f32) -> f32 {
    key_badge_box_metrics(kind, font_size).total_w
}

/// Iterates parsed `InlineSpan`s alongside their source `char` count so `Text Viewer`
/// preserves exact character offsets for bookmarks and anchors.
pub fn for_each_inline_key_span<'a, F>(line: &'a str, mut emit: F)
where
    F: FnMut(InlineSpan<'a>, usize),
{
    if line.is_empty() {
        return;
    }
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut text_start = 0usize;
    let mut i = 0usize;

    while i < len {
        if bytes[i] != b'{' {
            i += 1;
            continue;
        }

        // Double/multi-brace sequences (`{{B}}`, `{{artist}}`, C/JSON `{{0}}`) stay 100% literal text!
        if i + 1 < len && bytes[i + 1] == b'{' {
            while i < len && bytes[i] == b'{' {
                i += 1;
            }
            while i < len && bytes[i] != b'{' && bytes[i] != b'}' {
                i += 1;
            }
            while i < len && bytes[i] == b'}' {
                i += 1;
            }
            continue;
        }

        // Scan candidate `{TOKEN}` (max 8 inner ASCII chars, zero whitespace, closed by single `}`)
        let mut j = i + 1;
        let max_j = (i + 10).min(len);
        let mut matched: Option<(KeyBadgeKind, usize)> = None;
        while j < max_j {
            let b = bytes[j];
            if b == b'}' {
                // Ensure not followed by `}` if preceded by something suspicious? No, `{B}` at end or `{B},` is valid!
                let inner = &line[i + 1..j];
                if let Some(kind) = KeyBadgeKind::from_token(inner) {
                    matched = Some((kind, j + 1));
                }
                break;
            }
            if b == b'{' || b.is_ascii_whitespace() || b >= 0x80 {
                break;
            }
            j += 1;
        }

        if let Some((kind, after_close)) = matched {
            if i > text_start {
                let txt = &line[text_start..i];
                emit(InlineSpan::Text(txt), txt.chars().count());
            }
            // Source token `{...}` is pure ASCII so byte length == char length
            emit(InlineSpan::KeyBadge(kind), after_close - i);
            i = after_close;
            text_start = after_close;
        } else {
            // Leave unknown `{foo}`, `{123}`, `{ B }`, or unclosed `{B` untouched in the text run;
            // if we hit another `{` at `j`, step right up to `j` so `{foo {B}` still parses `{B}`!
            if j < len && bytes[j] == b'{' {
                i = j;
            } else {
                i = (j + 1).min(len);
            }
        }
    }

    if text_start < len {
        let tail = &line[text_start..len];
        emit(InlineSpan::Text(tail), tail.chars().count());
    }
}

/// Tokenizes `line` into `InlineSpan::Text(&str)` and `InlineSpan::KeyBadge(KeyBadgeKind)`.
///
/// Any `{...}` sequence not matching the strict button whitelist remains untouched inside
/// contiguous `InlineSpan::Text` slices.
pub fn parse_inline_key_spans(line: &str) -> Vec<InlineSpan<'_>> {
    let mut out = Vec::new();
    for_each_inline_key_span(line, |span, _| out.push(span));
    out
}

/// Minimal backend-agnostic painter trait so Native `PluginCanvas`, WebGL2 `UiEngine`,
/// and software unit-test framebuffers render 100% identical `{KEY}` keycaps.
pub trait KeyBadgeSurface {
    fn badge_fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, rgb: u32);
    fn badge_stroke_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        stroke_w: f32,
        rgb: u32,
    );
    fn badge_draw_line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, thickness: f32, rgb: u32);
    fn badge_draw_centered_bold_label(&mut self, cx: f32, cy: f32, label: &str, font_size: f32, rgb: u32);
}

/// Renders an `InlineSpan::KeyBadge` at horizontal origin `seg_x` and vertical line midline `line_cy`,
/// clamped cleanly within `line_h` using UIPod's 4-shade palette (`keycap_fill_rgb = fg1`, `ink_rgb = fg`).
pub fn draw_inline_key_badge<S: KeyBadgeSurface>(
    surface: &mut S,
    kind: KeyBadgeKind,
    seg_x: f32,
    line_cy: f32,
    line_font_size: f32,
    line_h: f32,
    keycap_fill_rgb: u32,
    ink_rgb: u32,
) {
    let m = key_badge_box_metrics(kind, line_font_size);
    let max_h = (line_h - KEY_BADGE_SPEC.line_clearance_px).max(20.0);
    let box_h = m.box_h.min(max_h);
    let bx = (seg_x + m.margin_x).round();
    let by = (line_cy - box_h * 0.5).round();
    let bw = m.box_w;
    let r = m.radius.min(box_h * 0.42);

    surface.badge_fill_rect(bx, by, bw, box_h, r, keycap_fill_rgb);
    surface.badge_stroke_rect(bx, by, bw, box_h, r, m.border_w, ink_rgb);

    let cx = bx + bw * 0.5;
    let cy = by + box_h * 0.5;

    if kind.is_directional_arrow() {
        let arm = (box_h * 0.25).round().max(5.0);
        let head = (arm * 0.68).round().max(3.5);
        let sw = (box_h * 0.085).clamp(2.2, 3.0);
        match kind {
            KeyBadgeKind::Up => {
                surface.badge_draw_line(cx, cy + arm, cx, cy - arm, sw, ink_rgb);
                surface.badge_draw_line(cx - head, cy - arm + head, cx, cy - arm, sw, ink_rgb);
                surface.badge_draw_line(cx + head, cy - arm + head, cx, cy - arm, sw, ink_rgb);
            }
            KeyBadgeKind::Down => {
                surface.badge_draw_line(cx, cy - arm, cx, cy + arm, sw, ink_rgb);
                surface.badge_draw_line(cx - head, cy + arm - head, cx, cy + arm, sw, ink_rgb);
                surface.badge_draw_line(cx + head, cy + arm - head, cx, cy + arm, sw, ink_rgb);
            }
            KeyBadgeKind::Left => {
                surface.badge_draw_line(cx + arm, cy, cx - arm, cy, sw, ink_rgb);
                surface.badge_draw_line(cx - arm + head, cy - head, cx - arm, cy, sw, ink_rgb);
                surface.badge_draw_line(cx - arm + head, cy + head, cx - arm, cy, sw, ink_rgb);
            }
            KeyBadgeKind::Right => {
                surface.badge_draw_line(cx - arm, cy, cx + arm, cy, sw, ink_rgb);
                surface.badge_draw_line(cx + arm - head, cy - head, cx + arm, cy, sw, ink_rgb);
                surface.badge_draw_line(cx + arm - head, cy + head, cx + arm, cy, sw, ink_rgb);
            }
            _ => {}
        }
    } else if kind == KeyBadgeKind::Dpad {
        // Canonical mini D-Pad `+` cross on the left + Bold `D-PAD` label
        let pad_left = (bx + (m.box_w - (m.dpad_icon_px + 6.0 + measure_ascii_geologica_bold(kind.canonical_label(), m.label_font_size))) * 0.5).max(bx + 7.0);
        let icx = (pad_left + m.dpad_icon_px * 0.5).round();
        let arm = (m.dpad_icon_px * 0.5).round().max(5.0);
        let bar = (arm * 0.68).round().max(3.0);
        surface.badge_fill_rect(icx - bar * 0.5, cy - arm, bar, arm * 2.0, 1.0, ink_rgb);
        surface.badge_fill_rect(icx - arm, cy - bar * 0.5, arm * 2.0, bar, 1.0, ink_rgb);
        let text_left = pad_left + m.dpad_icon_px + 6.0;
        let text_right = bx + bw - (pad_left - bx);
        let text_cx = (text_left + text_right) * 0.5;
        surface.badge_draw_centered_bold_label(
            text_cx,
            cy,
            kind.canonical_label(),
            m.label_font_size,
            ink_rgb,
        );
    } else {
        surface.badge_draw_centered_bold_label(
            cx,
            cy,
            kind.canonical_label(),
            m.label_font_size,
            ink_rgb,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::font_metrics::FontMetricsTable;
    use crate::layout::{ReaderFont, ReaderPrefs, ReaderViewState, VisualItemKind, READER_FONT_SIZES};
    use crate::parse_document;

    #[test]
    fn tokenizer_recognizes_whitelisted_keys_and_preserves_plain_text_fallbacks() {
        let input =
            "Press {B} to go back, {MENU} + {START} to minimize, and ignore {unknown_var} or {123}.";
        let spans = parse_inline_key_spans(input);
        assert_eq!(
            spans,
            vec![
                InlineSpan::Text("Press "),
                InlineSpan::KeyBadge(KeyBadgeKind::B),
                InlineSpan::Text(" to go back, "),
                InlineSpan::KeyBadge(KeyBadgeKind::Menu),
                InlineSpan::Text(" + "),
                InlineSpan::KeyBadge(KeyBadgeKind::Start),
                InlineSpan::Text(" to minimize, and ignore {unknown_var} or {123}."),
            ]
        );

        // Case-insensitive & all directional/system/shoulder tokens
        let all_keys = "{a}{x}{y}{l}{r}{l1}{r1}{l2}{r2}{select}{power}{vol+}{vol-}{dpad}{d-pad}{up}{down}{left}{right}";
        let parsed_all = parse_inline_key_spans(all_keys);
        assert_eq!(
            parsed_all,
            vec![
                InlineSpan::KeyBadge(KeyBadgeKind::A),
                InlineSpan::KeyBadge(KeyBadgeKind::X),
                InlineSpan::KeyBadge(KeyBadgeKind::Y),
                InlineSpan::KeyBadge(KeyBadgeKind::L),
                InlineSpan::KeyBadge(KeyBadgeKind::R),
                InlineSpan::KeyBadge(KeyBadgeKind::L1),
                InlineSpan::KeyBadge(KeyBadgeKind::R1),
                InlineSpan::KeyBadge(KeyBadgeKind::L2),
                InlineSpan::KeyBadge(KeyBadgeKind::R2),
                InlineSpan::KeyBadge(KeyBadgeKind::Select),
                InlineSpan::KeyBadge(KeyBadgeKind::Power),
                InlineSpan::KeyBadge(KeyBadgeKind::VolPlus),
                InlineSpan::KeyBadge(KeyBadgeKind::VolMinus),
                InlineSpan::KeyBadge(KeyBadgeKind::Dpad),
                InlineSpan::KeyBadge(KeyBadgeKind::Dpad),
                InlineSpan::KeyBadge(KeyBadgeKind::Up),
                InlineSpan::KeyBadge(KeyBadgeKind::Down),
                InlineSpan::KeyBadge(KeyBadgeKind::Left),
                InlineSpan::KeyBadge(KeyBadgeKind::Right),
            ]
        );

        // Safe plain-text fallbacks: unclosed `{B`, whitespace `{ B }`, `{{B}}`, `{0}`, `{artist}`
        assert_eq!(
            parse_inline_key_spans("unclosed {B"),
            vec![InlineSpan::Text("unclosed {B")]
        );
        assert_eq!(
            parse_inline_key_spans("spaced { B } token"),
            vec![InlineSpan::Text("spaced { B } token")]
        );
        assert_eq!(
            parse_inline_key_spans("escaped {{B}} and {artist}/{0}"),
            vec![InlineSpan::Text("escaped {{B}} and {artist}/{0}")]
        );
        assert_eq!(
            parse_inline_key_spans("recover {unclosed {A}!"),
            vec![
                InlineSpan::Text("recover {unclosed "),
                InlineSpan::KeyBadge(KeyBadgeKind::A),
                InlineSpan::Text("!"),
            ]
        );
    }

    struct SoftwareTestFramebuffer {
        w: usize,
        h: usize,
        pixels: Vec<u32>,
    }

    impl SoftwareTestFramebuffer {
        fn new(w: usize, h: usize, bg: u32) -> Self {
            Self {
                w,
                h,
                pixels: vec![bg; w * h],
            }
        }

        fn set_px(&mut self, x: i32, y: i32, rgb: u32) {
            if x >= 0 && y >= 0 && (x as usize) < self.w && (y as usize) < self.h {
                self.pixels[(y as usize) * self.w + (x as usize)] = rgb;
            }
        }

        fn get_px(&self, x: usize, y: usize) -> u32 {
            self.pixels[y * self.w + x]
        }
    }

    impl KeyBadgeSurface for SoftwareTestFramebuffer {
        fn badge_fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, _radius: f32, rgb: u32) {
            let x0 = x.round() as i32;
            let y0 = y.round() as i32;
            let x1 = (x + w).round() as i32;
            let y1 = (y + h).round() as i32;
            for py in y0..y1 {
                for px in x0..x1 {
                    self.set_px(px, py, rgb);
                }
            }
        }

        fn badge_stroke_rect(
            &mut self,
            x: f32,
            y: f32,
            w: f32,
            h: f32,
            _radius: f32,
            stroke_w: f32,
            rgb: u32,
        ) {
            let x0 = x.round() as i32;
            let y0 = y.round() as i32;
            let x1 = (x + w).round() as i32;
            let y1 = (y + h).round() as i32;
            let sw = stroke_w.round().max(1.0) as i32;
            for py in y0..y1 {
                for px in x0..x1 {
                    if px < x0 + sw || px >= x1 - sw || py < y0 + sw || py >= y1 - sw {
                        self.set_px(px, py, rgb);
                    }
                }
            }
        }

        fn badge_draw_line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, thickness: f32, rgb: u32) {
            let steps = ((x1 - x0).abs().max((y1 - y0).abs()).ceil() as i32).max(1);
            let half = (thickness * 0.5).floor() as i32;
            for s in 0..=steps {
                let t = (s as f32) / (steps as f32);
                let cx = (x0 + (x1 - x0) * t).round() as i32;
                let cy = (y0 + (y1 - y0) * t).round() as i32;
                for dy in -half..=half {
                    for dx in -half..=half {
                        self.set_px(cx + dx, cy + dy, rgb);
                    }
                }
            }
        }

        fn badge_draw_centered_bold_label(
            &mut self,
            cx: f32,
            cy: f32,
            label: &str,
            font_size: f32,
            rgb: u32,
        ) {
            // Crisp 5x7 glyph stamp scaled to badge font size for deterministic pixel assertions
            let scale = ((font_size / 10.0).round() as i32).max(2);
            let gw = 5 * scale;
            let gh = 7 * scale;
            let total_w = (label.len() as i32) * (gw + scale) - scale;
            let mut gx0 = (cx.round() as i32) - total_w / 2;
            let gy0 = (cy.round() as i32) - gh / 2;
            for ch in label.bytes() {
                let rows: [u8; 7] = match ch {
                    b'B' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
                    b'A' => [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
                    _ => [0b11111, 0b10001, 0b00100, 0b01110, 0b00100, 0b10001, 0b11111],
                };
                for (ry, bits) in rows.iter().enumerate() {
                    for rx in 0..5i32 {
                        if (bits >> (4 - rx)) & 1 != 0 {
                            for sy in 0..scale {
                                for sx in 0..scale {
                                    self.set_px(
                                        gx0 + rx * scale + sx,
                                        gy0 + (ry as i32) * scale + sy,
                                        rgb,
                                    );
                                }
                            }
                        }
                    }
                }
                gx0 += gw + scale;
            }
        }
    }

    #[test]
    fn framebuffer_render_and_column_boundary_wrap_without_clipping() {
        const BG: u32 = 0xD6D8D5;
        const FG1: u32 = 0xAEAFAD;
        const FG: u32 = 0x3C3637;

        let prefs = ReaderPrefs::default();
        let fsz = READER_FONT_SIZES[prefs.size_idx];
        let mut metrics = FontMetricsTable::new(ReaderFont::Sans, fsz);

        // 1. Lay out & render a line containing `{B}` into a software framebuffer
        let doc = parse_document("help.txt", b"Press {B} to go back").expect("parse");
        let mut view = ReaderViewState::new(0);
        view.ensure_layout(&doc, &prefs, 1024.0, 768.0, |s, sz, w| {
            metrics.measure_text(s, sz, w)
        });

        let line_item = view
            .items
            .iter()
            .find(|it| matches!(it.kind, VisualItemKind::TextLine { .. }))
            .expect("text line");
        let VisualItemKind::TextLine { ref segments, .. } = line_item.kind else {
            unreachable!();
        };
        let b_seg = segments
            .iter()
            .find(|s| s.key_badge == Some(KeyBadgeKind::B))
            .expect("{B} badge segment");
        assert!(b_seg.width >= 26.0, "expected non-zero {{B}} badge width");

        let mut fb = SoftwareTestFramebuffer::new(1024, 120, BG);
        let line_cy = 20.0 + line_item.height * 0.5;
        draw_inline_key_badge(
            &mut fb,
            KeyBadgeKind::B,
            view.col_x + b_seg.x_rel,
            line_cy,
            b_seg.font_size,
            line_item.height,
            FG1,
            FG,
        );

        let bm = key_badge_box_metrics(KeyBadgeKind::B, b_seg.font_size);
        let bx0 = (view.col_x + b_seg.x_rel + bm.margin_x).round() as usize;
        let bx1 = (bx0 as f32 + bm.box_w).round() as usize;
        let by0 = (line_cy - bm.box_h.min(line_item.height - 3.0) * 0.5).round() as usize;
        let by1 = (by0 as f32 + bm.box_h.min(line_item.height - 3.0)).round() as usize;

        // Assert keycap border pixels (`FG`) are drawn along top & left border at non-zero span
        let mut border_fg_cols = 0usize;
        for x in bx0..bx1 {
            if fb.get_px(x, by0) == FG && fb.get_px(x, by1 - 1) == FG {
                border_fg_cols += 1;
            }
        }
        assert!(
            border_fg_cols >= 20,
            "expected crisp keycap border across >= 20 px width, got {border_fg_cols}"
        );

        // Assert interior contains both shaded keycap fill (`FG1`) AND centered label ink (`FG`)
        let mut inner_fill_px = 0usize;
        let mut inner_label_px = 0usize;
        for y in (by0 + 4)..(by1 - 4) {
            for x in (bx0 + 4)..(bx1 - 4) {
                match fb.get_px(x, y) {
                    FG1 => inner_fill_px += 1,
                    FG => inner_label_px += 1,
                    _ => {}
                }
            }
        }
        assert!(inner_fill_px > 0, "expected keycap shaded fill pixels");
        assert!(
            inner_label_px >= 20,
            "expected 'B' label ink pixels inside keycap, got {inner_label_px}"
        );

        // 2. Verify word-wrapping near right column boundary moves the ENTIRE `{START}` badge
        //    onto the next line without clipping or splitting!
        let start_w = badge_px_width(KeyBadgeKind::Start, fsz);
        let prefix = "Hold button combo now ";
        let prefix_w = metrics.measure_text(prefix, fsz, 0);
        // Set screen_w so `col_w` fits `prefix` + half of `{START}` (forcing `{START}` to wrap!)
        let target_col_w = prefix_w + start_w * 0.55;
        let custom_screen_w = target_col_w + crate::READER_SPEC.screen_margin_x * 2.0;

        let wrap_doc =
            parse_document("wrap.txt", b"Hold button combo now {START} to minimize").expect("parse");
        let mut wrap_view = ReaderViewState::new(0);
        wrap_view.ensure_layout(&wrap_doc, &prefs, custom_screen_w, 768.0, |s, sz, w| {
            metrics.measure_text(s, sz, w)
        });

        let text_lines: Vec<&Vec<crate::PositionedSegment>> = wrap_view
            .items
            .iter()
            .filter_map(|it| match &it.kind {
                VisualItemKind::TextLine { segments, .. } => Some(segments),
                _ => None,
            })
            .collect();
        assert!(
            text_lines.len() >= 2,
            "expected line wrap onto >= 2 lines, got {}",
            text_lines.len()
        );
        assert!(
            text_lines[0].iter().all(|s| s.key_badge.is_none()),
            "first line must not contain a clipped `{{START}}` badge"
        );
        let wrapped_start = text_lines[1]
            .iter()
            .find(|s| s.key_badge == Some(KeyBadgeKind::Start))
            .expect("`{START}` must land intact at start of second line");
        assert!(
            wrapped_start.x_rel <= 0.5,
            "expected wrapped `{{START}}` at x_rel = 0, got {}",
            wrapped_start.x_rel
        );
        assert!(
            wrapped_start.x_rel + wrapped_start.width <= wrap_view.col_w + 0.5,
            "wrapped `{{START}}` must never clip right column margin (`{}` > `{}`)",
            wrapped_start.x_rel + wrapped_start.width,
            wrap_view.col_w
        );
    }
}
