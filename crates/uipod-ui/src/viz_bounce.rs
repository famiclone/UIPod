//! Built-in `Now Playing` Beat-Synced `uipod_logo.svg` `Bounce` Visualization (`DVD Bounce` / `Заставка`).
//!
//! Renders `assets/icons/uipod_logo.svg` rasterized at `4x` supersampling with border flood-fill
//! (`Exterior` vs `InteriorHole`), tightly cropped to its exact visible ink bounding box `(W_L, H_L)`
//! (`0 px` dead border margin so visible ink touches `x = 0`, `x = 1024`, `y = 0`, `y = 768`),
//! flying in strictly straight lines to land on exact musical beats (`TrackIntel` beatgrid or live
//! `40–150 Hz` onset tempo tracker) and rotating through 4 distinct 4-shade treatments on every bounce.

use std::collections::VecDeque;
use std::f32::consts::PI;
use std::sync::OnceLock;

use crate::renderer::UiEngine;
use crate::ThemeColors;

/// Canonical embedded UIPod vector logo (`assets/icons/uipod_logo.svg`).
pub const UIPOD_LOGO_SVG: &str = include_str!("../../../assets/icons/uipod_logo.svg");

const SUPERSAMPLE: usize = 4;
const TEX_NAMESPACE: u64 = 0xB004_CE71_2026_0000;

/// Declarative geometry, motion, and effect tokens for `Now Playing` `Bounce` (`1024x768`).
#[derive(Debug, Clone, Copy)]
pub struct BounceLayoutSpec {
    pub ref_screen_w: f32,
    pub ref_screen_h: f32,
    pub logo_w: u32,
    pub classic_speed_px_s: f32,
    pub min_speed_px_s: f32,
    pub max_speed_px_s: f32,
    pub nominal_speed_px_s: f32,
    pub clamp_min_speed_px_s: f32,
    pub clamp_max_speed_px_s: f32,
    pub min_diag_deg: f32,
    pub max_diag_deg: f32,
    pub default_diag_deg: f32,
    pub corner_snap_px: f32,
    pub corner_hit_eps_px: f32,
    pub corner_stub_avoid_px: f32,
    pub corner_prob_pct: u64,
    pub squash_duration_ms: f32,
    pub squash_max_frac: f32,
    pub squash_ortho_scale: f32,
    pub tick_duration_ms: f32,
    pub tick_base_len_px: f32,
    pub tick_bass_len_px: f32,
    pub tick_thickness_px: f32,
    pub shockwave_duration_ms: f32,
    pub shockwave_min_r: f32,
    pub shockwave_max_r: f32,
    pub shockwave_ring_gap: f32,
    pub shockwave_stroke_w: f32,
    pub shockwave_segments: usize,
    pub start_x_frac: f32,
    pub start_y_frac: f32,
}

pub const BOUNCE_SPEC: BounceLayoutSpec = BounceLayoutSpec {
    ref_screen_w: 1024.0,
    ref_screen_h: 768.0,
    logo_w: 196,
    classic_speed_px_s: 220.0,
    min_speed_px_s: 190.0,
    max_speed_px_s: 360.0,
    nominal_speed_px_s: 255.0,
    clamp_min_speed_px_s: 180.0,
    clamp_max_speed_px_s: 380.0,
    min_diag_deg: 26.0,
    max_diag_deg: 64.0,
    default_diag_deg: 38.0,
    corner_snap_px: 18.0,
    corner_hit_eps_px: 2.5,
    corner_stub_avoid_px: 112.0,
    corner_prob_pct: 10,
    squash_duration_ms: 90.0,
    squash_max_frac: 0.05,
    squash_ortho_scale: 0.65,
    tick_duration_ms: 140.0,
    tick_base_len_px: 28.0,
    tick_bass_len_px: 48.0,
    tick_thickness_px: 3.0,
    shockwave_duration_ms: 620.0,
    shockwave_min_r: 18.0,
    shockwave_max_r: 320.0,
    shockwave_ring_gap: 28.0,
    shockwave_stroke_w: 3.0,
    shockwave_segments: 20,
    start_x_frac: 0.24,
    start_y_frac: 0.28,
};

/* ========================================================================== */
/*  Self-Contained `4x` Supersampled SVG Parser & Tight-Cropped 4-Shade Bank  */
/* ========================================================================== */

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BouncePaletteRole {
    Transparent = 0,
    FillBg = 1,    // PAL_BG    (`ThemeColors::bg_rgb`)
    FillLight = 2, // PAL_LIGHT (`ThemeColors::fg1_rgb`)
    FillDark = 3,  // PAL_DARK  (`ThemeColors::fg2_rgb`)
    FillFg = 4,    // PAL_FG    (`ThemeColors::fg_rgb`)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SvgFillRule {
    NonZero,
    EvenOdd,
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SubRegion {
    Empty = 0,
    Filled = 1,
    Exterior = 2,
    InteriorHole = 3,
}

#[derive(Clone, Copy, Debug)]
pub struct SvgSeg {
    pub ax: f32,
    pub ay: f32,
    pub bx: f32,
    pub by: f32,
}

#[derive(Clone, Debug)]
pub struct ParsedLogoSvg {
    pub view_box: [f32; 4],
    pub fill_rule: SvgFillRule,
    pub subpath_count: usize,
    pub bbox: [f32; 4],
    pub segs: Vec<SvgSeg>,
}

/// Tightly cropped semantic 4-shade sprite with zero transparent outer border margins.
#[derive(Clone, Debug)]
pub struct TrimmedBounceSprite {
    pub width: u32,
    pub height: u32,
    pub roles: Vec<BouncePaletteRole>,
    pub interior_hole_subpixels: usize,
}

impl TrimmedBounceSprite {
    /// Verifies all 4 outer edges (`top`, `bottom`, `left`, `right`) contain visible ink
    /// (`0 px` dead border margin).
    pub fn has_tight_ink_edges(&self) -> bool {
        let w = self.width as usize;
        let h = self.height as usize;
        if w == 0 || h == 0 || self.roles.len() != w * h {
            return false;
        }
        let top = (0..w).any(|x| self.roles[x] != BouncePaletteRole::Transparent);
        let bottom = (0..w).any(|x| self.roles[(h - 1) * w + x] != BouncePaletteRole::Transparent);
        let left = (0..h).any(|y| self.roles[y * w] != BouncePaletteRole::Transparent);
        let right = (0..h).any(|y| self.roles[y * w + (w - 1)] != BouncePaletteRole::Transparent);
        top && bottom && left && right
    }
}

pub struct BounceLogoBank {
    pub parsed: ParsedLogoSvg,
    pub styles: [TrimmedBounceSprite; 4],
}

#[inline]
const fn rgb_to_rgba(rgb: u32, alpha: u8) -> [u8; 4] {
    [
        ((rgb >> 16) & 0xFF) as u8,
        ((rgb >> 8) & 0xFF) as u8,
        (rgb & 0xFF) as u8,
        alpha,
    ]
}

#[inline]
fn theme_hash(t: ThemeColors) -> u64 {
    let mut h = 0xCBF2_9CE4_8422_2325u64;
    for v in [t.bg_rgb, t.fg_rgb, t.fg1_rgb, t.fg2_rgb] {
        h = (h ^ (v as u64)).wrapping_mul(0x0100_0000_01B3);
    }
    h
}

pub fn resolve_bounce_roles_rgba(roles: &[BouncePaletteRole], theme: ThemeColors, out_rgba: &mut [u8]) {
    debug_assert_eq!(out_rgba.len(), roles.len() * 4);
    let lut: [[u8; 4]; 5] = [
        [0, 0, 0, 0],
        rgb_to_rgba(theme.bg_rgb, 255),
        rgb_to_rgba(theme.fg1_rgb, 255),
        rgb_to_rgba(theme.fg2_rgb, 255),
        rgb_to_rgba(theme.fg_rgb, 255),
    ];
    for (i, &role) in roles.iter().enumerate() {
        let off = i * 4;
        out_rgba[off..off + 4].copy_from_slice(&lut[role as usize]);
    }
}

fn extract_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let pat_dq = format!("{name}=\"");
    if let Some(pos) = tag.find(&pat_dq) {
        let rest = &tag[pos + pat_dq.len()..];
        let end = rest.find('"')?;
        return Some(&rest[..end]);
    }
    let pat_sq = format!("{name}='");
    if let Some(pos) = tag.find(&pat_sq) {
        let rest = &tag[pos + pat_sq.len()..];
        let end = rest.find('\'')?;
        return Some(&rest[..end]);
    }
    None
}

#[derive(Clone, Copy)]
struct Affine2D {
    a: f32,
    b: f32,
    c: f32,
    d: f32,
    e: f32,
    f: f32,
}

impl Affine2D {
    const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    #[inline]
    fn mul(self, rhs: Self) -> Self {
        Self {
            a: self.a * rhs.a + self.c * rhs.b,
            b: self.b * rhs.a + self.d * rhs.b,
            c: self.a * rhs.c + self.c * rhs.d,
            d: self.b * rhs.c + self.d * rhs.d,
            e: self.a * rhs.e + self.c * rhs.f + self.e,
            f: self.b * rhs.e + self.d * rhs.f + self.f,
        }
    }

    #[inline]
    fn apply(self, x: f32, y: f32) -> (f32, f32) {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }
}

fn parse_svg_transform(raw: &str) -> Affine2D {
    let mut cur = Affine2D::IDENTITY;
    let mut rest = raw.trim();
    while let Some(open) = rest.find('(') {
        let fn_name = rest[..open].trim();
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find(')') else {
            break;
        };
        let args_str = &after_open[..close];
        let mut args = [0.0f32; 6];
        let mut count = 0usize;
        for tok in args_str
            .split(|c: char| c.is_ascii_whitespace() || c == ',')
            .filter(|s| !s.is_empty())
        {
            if count < 6 {
                if let Ok(v) = tok.parse::<f32>() {
                    args[count] = v;
                    count += 1;
                }
            }
        }
        let next = if fn_name.ends_with("matrix") && count == 6 {
            Affine2D {
                a: args[0],
                b: args[1],
                c: args[2],
                d: args[3],
                e: args[4],
                f: args[5],
            }
        } else if fn_name.ends_with("scale") && count >= 1 {
            let sx = args[0];
            let sy = if count >= 2 { args[1] } else { sx };
            Affine2D {
                a: sx,
                b: 0.0,
                c: 0.0,
                d: sy,
                e: 0.0,
                f: 0.0,
            }
        } else if fn_name.ends_with("translate") && count >= 1 {
            let tx = args[0];
            let ty = if count >= 2 { args[1] } else { 0.0 };
            Affine2D {
                a: 1.0,
                b: 0.0,
                c: 0.0,
                d: 1.0,
                e: tx,
                f: ty,
            }
        } else {
            Affine2D::IDENTITY
        };
        cur = cur.mul(next);
        rest = after_open[close + 1..].trim();
    }
    cur
}

struct PathScanner<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> PathScanner<'a> {
    fn new(s: &'a str) -> Self {
        Self {
            bytes: s.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws_and_commas(&mut self) {
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b.is_ascii_whitespace() || b == b',' {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek_is_number(&mut self) -> bool {
        self.skip_ws_and_commas();
        if self.pos >= self.bytes.len() {
            return false;
        }
        let b = self.bytes[self.pos];
        b.is_ascii_digit() || b == b'+' || b == b'-' || b == b'.'
    }

    fn next_cmd(&mut self) -> Option<u8> {
        self.skip_ws_and_commas();
        if self.pos >= self.bytes.len() {
            return None;
        }
        let b = self.bytes[self.pos];
        if b.is_ascii_alphabetic() {
            self.pos += 1;
            Some(b)
        } else {
            None
        }
    }

    fn next_flag(&mut self) -> Option<bool> {
        self.skip_ws_and_commas();
        match self.bytes.get(self.pos).copied() {
            Some(b'0') => {
                self.pos += 1;
                Some(false)
            }
            Some(b'1') => {
                self.pos += 1;
                Some(true)
            }
            _ => None,
        }
    }

    fn next_f32(&mut self) -> Option<f32> {
        self.skip_ws_and_commas();
        let start = self.pos;
        if start >= self.bytes.len() {
            return None;
        }
        if self.bytes[self.pos] == b'+' || self.bytes[self.pos] == b'-' {
            self.pos += 1;
        }
        let mut has_digits = false;
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
            self.pos += 1;
            has_digits = true;
        }
        if self.pos < self.bytes.len() && self.bytes[self.pos] == b'.' {
            self.pos += 1;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                self.pos += 1;
                has_digits = true;
            }
        }
        if !has_digits {
            self.pos = start;
            return None;
        }
        if self.pos < self.bytes.len()
            && (self.bytes[self.pos] == b'e' || self.bytes[self.pos] == b'E')
        {
            let exp_pos = self.pos;
            self.pos += 1;
            if self.pos < self.bytes.len()
                && (self.bytes[self.pos] == b'+' || self.bytes[self.pos] == b'-')
            {
                self.pos += 1;
            }
            let mut exp_digits = false;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                self.pos += 1;
                exp_digits = true;
            }
            if !exp_digits {
                self.pos = exp_pos;
            }
        }
        std::str::from_utf8(&self.bytes[start..self.pos])
            .ok()?
            .parse::<f32>()
            .ok()
    }
}

fn push_line(out: &mut Vec<SvgSeg>, a: (f32, f32), b: (f32, f32)) {
    if (a.0 - b.0).abs() > 1e-6 || (a.1 - b.1).abs() > 1e-6 {
        out.push(SvgSeg {
            ax: a.0,
            ay: a.1,
            bx: b.0,
            by: b.1,
        });
    }
}

fn flatten_quad(out: &mut Vec<SvgSeg>, p0: (f32, f32), c: (f32, f32), p1: (f32, f32)) {
    const STEPS: usize = 16;
    let mut prev = p0;
    for i in 1..=STEPS {
        let t = (i as f32) / (STEPS as f32);
        let mt = 1.0 - t;
        let x = mt * mt * p0.0 + 2.0 * mt * t * c.0 + t * t * p1.0;
        let y = mt * mt * p0.1 + 2.0 * mt * t * c.1 + t * t * p1.1;
        push_line(out, prev, (x, y));
        prev = (x, y);
    }
}

fn flatten_cubic(
    out: &mut Vec<SvgSeg>,
    p0: (f32, f32),
    c1: (f32, f32),
    c2: (f32, f32),
    p1: (f32, f32),
) {
    const STEPS: usize = 16;
    let mut prev = p0;
    for i in 1..=STEPS {
        let t = (i as f32) / (STEPS as f32);
        let mt = 1.0 - t;
        let x = mt * mt * mt * p0.0
            + 3.0 * mt * mt * t * c1.0
            + 3.0 * mt * t * t * c2.0
            + t * t * t * p1.0;
        let y = mt * mt * mt * p0.1
            + 3.0 * mt * mt * t * c1.1
            + 3.0 * mt * t * t * c2.1
            + t * t * t * p1.1;
        push_line(out, prev, (x, y));
        prev = (x, y);
    }
}

#[inline]
fn vec_angle(ux: f32, uy: f32, vx: f32, vy: f32) -> f32 {
    (ux * vy - uy * vx).atan2(ux * vx + uy * vy)
}

#[allow(clippy::too_many_arguments)]
fn flatten_arc(
    out: &mut Vec<SvgSeg>,
    p0: (f32, f32),
    mut rx: f32,
    mut ry: f32,
    x_axis_rot_deg: f32,
    large_arc: bool,
    sweep: bool,
    p1: (f32, f32),
) {
    if (p0.0 - p1.0).abs() <= 1e-6 && (p0.1 - p1.1).abs() <= 1e-6 {
        return;
    }
    rx = rx.abs();
    ry = ry.abs();
    if rx <= 1e-6 || ry <= 1e-6 {
        push_line(out, p0, p1);
        return;
    }
    let phi = x_axis_rot_deg.to_radians();
    let (sin_phi, cos_phi) = phi.sin_cos();
    let dx2 = (p0.0 - p1.0) * 0.5;
    let dy2 = (p0.1 - p1.1) * 0.5;
    let x1p = cos_phi * dx2 + sin_phi * dy2;
    let y1p = -sin_phi * dx2 + cos_phi * dy2;

    let lambda = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry);
    if lambda > 1.0 {
        let s = lambda.sqrt();
        rx *= s;
        ry *= s;
    }

    let rx2 = rx * rx;
    let ry2 = ry * ry;
    let x1p2 = x1p * x1p;
    let y1p2 = y1p * y1p;
    let num = (rx2 * ry2 - rx2 * y1p2 - ry2 * x1p2).max(0.0);
    let den = rx2 * y1p2 + ry2 * x1p2;
    let rad = if den > 1e-12 { (num / den).sqrt() } else { 0.0 };
    let sign = if large_arc == sweep { -1.0 } else { 1.0 };
    let cxp = sign * rad * (rx * y1p / ry);
    let cyp = sign * rad * (-ry * x1p / rx);

    let cx = cos_phi * cxp - sin_phi * cyp + (p0.0 + p1.0) * 0.5;
    let cy = sin_phi * cxp + cos_phi * cyp + (p0.1 + p1.1) * 0.5;

    let ux = (x1p - cxp) / rx;
    let uy = (y1p - cyp) / ry;
    let vx = (-x1p - cxp) / rx;
    let vy = (-y1p - cyp) / ry;

    let theta1 = vec_angle(1.0, 0.0, ux, uy);
    let mut dtheta = vec_angle(ux, uy, vx, vy);
    if !sweep && dtheta > 0.0 {
        dtheta -= core::f32::consts::TAU;
    } else if sweep && dtheta < 0.0 {
        dtheta += core::f32::consts::TAU;
    }

    let steps = (((dtheta.abs() / core::f32::consts::FRAC_PI_2) * 12.0).ceil() as usize).max(12);
    let mut prev = p0;
    for i in 1..steps {
        let theta = theta1 + dtheta * ((i as f32) / (steps as f32));
        let (st, ct) = theta.sin_cos();
        let px = cx + cos_phi * rx * ct - sin_phi * ry * st;
        let py = cy + sin_phi * rx * ct + cos_phi * ry * st;
        push_line(out, prev, (px, py));
        prev = (px, py);
    }
    push_line(out, prev, p1);
}

fn parse_svg_path_d(d: &str, out: &mut Vec<SvgSeg>) -> usize {
    let mut sc = PathScanner::new(d);
    let mut cur = (0.0f32, 0.0f32);
    let mut sub_start = (0.0f32, 0.0f32);
    let mut in_subpath = false;
    let mut subpaths = 0usize;
    let mut last_quad_ctrl: Option<(f32, f32)> = None;
    let mut last_cubic_ctrl: Option<(f32, f32)> = None;

    while let Some(cmd) = sc.next_cmd() {
        let is_rel = cmd.is_ascii_lowercase();
        match cmd.to_ascii_uppercase() {
            b'M' => {
                if in_subpath {
                    push_line(out, cur, sub_start);
                }
                let Some(x) = sc.next_f32() else { break };
                let Some(y) = sc.next_f32() else { break };
                cur = if is_rel { (cur.0 + x, cur.1 + y) } else { (x, y) };
                sub_start = cur;
                in_subpath = true;
                subpaths += 1;
                last_quad_ctrl = None;
                last_cubic_ctrl = None;
                while sc.peek_is_number() {
                    let Some(lx) = sc.next_f32() else { break };
                    let Some(ly) = sc.next_f32() else { break };
                    let next = if is_rel { (cur.0 + lx, cur.1 + ly) } else { (lx, ly) };
                    push_line(out, cur, next);
                    cur = next;
                }
            }
            b'L' => {
                last_quad_ctrl = None;
                last_cubic_ctrl = None;
                while sc.peek_is_number() {
                    let Some(x) = sc.next_f32() else { break };
                    let Some(y) = sc.next_f32() else { break };
                    let next = if is_rel { (cur.0 + x, cur.1 + y) } else { (x, y) };
                    push_line(out, cur, next);
                    cur = next;
                }
            }
            b'H' => {
                last_quad_ctrl = None;
                last_cubic_ctrl = None;
                while sc.peek_is_number() {
                    let Some(x) = sc.next_f32() else { break };
                    let next = (if is_rel { cur.0 + x } else { x }, cur.1);
                    push_line(out, cur, next);
                    cur = next;
                }
            }
            b'V' => {
                last_quad_ctrl = None;
                last_cubic_ctrl = None;
                while sc.peek_is_number() {
                    let Some(y) = sc.next_f32() else { break };
                    let next = (cur.0, if is_rel { cur.1 + y } else { y });
                    push_line(out, cur, next);
                    cur = next;
                }
            }
            b'Q' => {
                last_cubic_ctrl = None;
                while sc.peek_is_number() {
                    let Some(x1) = sc.next_f32() else { break };
                    let Some(y1) = sc.next_f32() else { break };
                    let Some(x) = sc.next_f32() else { break };
                    let Some(y) = sc.next_f32() else { break };
                    let c = if is_rel { (cur.0 + x1, cur.1 + y1) } else { (x1, y1) };
                    let next = if is_rel { (cur.0 + x, cur.1 + y) } else { (x, y) };
                    flatten_quad(out, cur, c, next);
                    last_quad_ctrl = Some(c);
                    cur = next;
                }
            }
            b'T' => {
                last_cubic_ctrl = None;
                while sc.peek_is_number() {
                    let Some(x) = sc.next_f32() else { break };
                    let Some(y) = sc.next_f32() else { break };
                    let c = match last_quad_ctrl {
                        Some(prev) => (2.0 * cur.0 - prev.0, 2.0 * cur.1 - prev.1),
                        None => cur,
                    };
                    let next = if is_rel { (cur.0 + x, cur.1 + y) } else { (x, y) };
                    flatten_quad(out, cur, c, next);
                    last_quad_ctrl = Some(c);
                    cur = next;
                }
            }
            b'C' => {
                last_quad_ctrl = None;
                while sc.peek_is_number() {
                    let Some(x1) = sc.next_f32() else { break };
                    let Some(y1) = sc.next_f32() else { break };
                    let Some(x2) = sc.next_f32() else { break };
                    let Some(y2) = sc.next_f32() else { break };
                    let Some(x) = sc.next_f32() else { break };
                    let Some(y) = sc.next_f32() else { break };
                    let c1 = if is_rel { (cur.0 + x1, cur.1 + y1) } else { (x1, y1) };
                    let c2 = if is_rel { (cur.0 + x2, cur.1 + y2) } else { (x2, y2) };
                    let next = if is_rel { (cur.0 + x, cur.1 + y) } else { (x, y) };
                    flatten_cubic(out, cur, c1, c2, next);
                    last_cubic_ctrl = Some(c2);
                    cur = next;
                }
            }
            b'S' => {
                last_quad_ctrl = None;
                while sc.peek_is_number() {
                    let Some(x2) = sc.next_f32() else { break };
                    let Some(y2) = sc.next_f32() else { break };
                    let Some(x) = sc.next_f32() else { break };
                    let Some(y) = sc.next_f32() else { break };
                    let c1 = match last_cubic_ctrl {
                        Some(prev) => (2.0 * cur.0 - prev.0, 2.0 * cur.1 - prev.1),
                        None => cur,
                    };
                    let c2 = if is_rel { (cur.0 + x2, cur.1 + y2) } else { (x2, y2) };
                    let next = if is_rel { (cur.0 + x, cur.1 + y) } else { (x, y) };
                    flatten_cubic(out, cur, c1, c2, next);
                    last_cubic_ctrl = Some(c2);
                    cur = next;
                }
            }
            b'A' => {
                last_quad_ctrl = None;
                last_cubic_ctrl = None;
                while sc.peek_is_number() {
                    let Some(rx) = sc.next_f32() else { break };
                    let Some(ry) = sc.next_f32() else { break };
                    let Some(rot) = sc.next_f32() else { break };
                    let Some(large_arc) = sc.next_flag() else { break };
                    let Some(sweep) = sc.next_flag() else { break };
                    let Some(x) = sc.next_f32() else { break };
                    let Some(y) = sc.next_f32() else { break };
                    let next = if is_rel { (cur.0 + x, cur.1 + y) } else { (x, y) };
                    flatten_arc(out, cur, rx, ry, rot, large_arc, sweep, next);
                    cur = next;
                }
            }
            b'Z' => {
                if in_subpath {
                    push_line(out, cur, sub_start);
                    cur = sub_start;
                    in_subpath = false;
                }
                last_quad_ctrl = None;
                last_cubic_ctrl = None;
            }
            _ => {}
        }
    }
    if in_subpath {
        push_line(out, cur, sub_start);
    }
    subpaths
}

pub fn parse_logo_svg(svg: &str) -> ParsedLogoSvg {
    let view_box = extract_attr(svg, "viewBox")
        .and_then(|vb| {
            let mut nums = [0.0f32; 4];
            let mut it = vb
                .split(|c: char| c.is_ascii_whitespace() || c == ',')
                .filter(|s| !s.is_empty());
            for slot in &mut nums {
                *slot = it.next()?.parse::<f32>().ok()?;
            }
            Some(nums)
        })
        .unwrap_or([0.0, 0.0, 90.0, 56.786]);

    let fill_rule = match extract_attr(svg, "fill-rule") {
        Some(v) if v.eq_ignore_ascii_case("evenodd") => SvgFillRule::EvenOdd,
        _ => SvgFillRule::NonZero,
    };

    let group_xform = svg
        .find("<g")
        .and_then(|gi| {
            let after_g = &svg[gi..];
            let end_g = after_g.find('>')?;
            extract_attr(&after_g[..=end_g], "transform").map(parse_svg_transform)
        })
        .unwrap_or(Affine2D::IDENTITY);

    let mut segs = Vec::with_capacity(256);
    let mut subpath_count = 0usize;
    let mut scan = svg;
    while let Some(p_idx) = scan.find("<path") {
        let after = &scan[p_idx..];
        let Some(end_idx) = after.find('>') else {
            break;
        };
        let path_tag = &after[..=end_idx];
        let path_xform = extract_attr(path_tag, "transform")
            .map(|t| group_xform.mul(parse_svg_transform(t)))
            .unwrap_or(group_xform);
        if let Some(d_str) = extract_attr(path_tag, "d") {
            let start_len = segs.len();
            subpath_count += parse_svg_path_d(d_str, &mut segs);
            for s in &mut segs[start_len..] {
                let (ax, ay) = path_xform.apply(s.ax, s.ay);
                let (bx, by) = path_xform.apply(s.bx, s.by);
                s.ax = ax;
                s.ay = ay;
                s.bx = bx;
                s.by = by;
            }
        }
        scan = &after[end_idx + 1..];
    }

    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for s in &segs {
        min_x = min_x.min(s.ax).min(s.bx);
        min_y = min_y.min(s.ay).min(s.by);
        max_x = max_x.max(s.ax).max(s.bx);
        max_y = max_y.max(s.ay).max(s.by);
    }
    if !min_x.is_finite() {
        min_x = 0.0;
        min_y = 0.0;
        max_x = view_box[2];
        max_y = view_box[3];
    }

    ParsedLogoSvg {
        view_box,
        fill_rule,
        subpath_count,
        bbox: [min_x, min_y, max_x, max_y],
        segs,
    }
}

#[inline]
fn point_seg_dist_sq(px: f32, py: f32, s: &SvgSeg) -> f32 {
    let vx = s.bx - s.ax;
    let vy = s.by - s.ay;
    let wx = px - s.ax;
    let wy = py - s.ay;
    let len_sq = vx * vx + vy * vy;
    let t = if len_sq > 1e-8 {
        ((wx * vx + wy * vy) / len_sq).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let dx = wx - t * vx;
    let dy = wy - t * vy;
    dx * dx + dy * dy
}

fn crop_roles_to_ink(
    src: &[BouncePaletteRole],
    src_w: usize,
    src_h: usize,
    interior_hole_subpixels: usize,
) -> TrimmedBounceSprite {
    let mut min_x = src_w;
    let mut min_y = src_h;
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    let mut any = false;
    for y in 0..src_h {
        let row = y * src_w;
        for x in 0..src_w {
            if src[row + x] != BouncePaletteRole::Transparent {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
                any = true;
            }
        }
    }
    if !any {
        return TrimmedBounceSprite {
            width: 1,
            height: 1,
            roles: vec![BouncePaletteRole::FillFg],
            interior_hole_subpixels: 0,
        };
    }
    let out_w = max_x - min_x + 1;
    let out_h = max_y - min_y + 1;
    let mut out = Vec::with_capacity(out_w * out_h);
    for y in min_y..=max_y {
        let row = y * src_w;
        out.extend_from_slice(&src[row + min_x..=row + max_x]);
    }
    TrimmedBounceSprite {
        width: out_w as u32,
        height: out_h as u32,
        roles: out,
        interior_hole_subpixels,
    }
}

pub fn rasterize_logo_bounce_styles(svg: &ParsedLogoSvg, target_w: u32) -> [TrimmedBounceSprite; 4] {
    const BAYER_METALLIC_2X2: [[BouncePaletteRole; 2]; 2] = [
        [BouncePaletteRole::FillLight, BouncePaletteRole::FillBg],
        [BouncePaletteRole::FillDark, BouncePaletteRole::FillLight],
    ];
    let svg_w = (svg.bbox[2] - svg.bbox[0]).max(1e-3);
    let svg_h = (svg.bbox[3] - svg.bbox[1]).max(1e-3);
    let target_w = target_w.max(16);
    let target_h = ((target_w as f32 * (svg_h / svg_w)).round() as u32).max(16);

    let pad = 8usize;
    let sw = target_w as usize + pad * 2;
    let sh = target_h as usize + pad * 2;
    let hi_w = sw * SUPERSAMPLE;
    let hi_h = sh * SUPERSAMPLE;
    let inv_ss = 1.0 / (SUPERSAMPLE as f32);

    let out_radii: [f32; 4] = [0.0, 2.5, 1.5, 2.0];
    let mut built: Vec<TrimmedBounceSprite> = Vec::with_capacity(4);

    for (style_idx, &r_out) in out_radii.iter().enumerate() {
        let body_w = ((target_w as f32) - 2.0 * r_out).max(4.0);
        let body_h = ((target_h as f32) - 2.0 * r_out).max(4.0);
        let scale_x = body_w / svg_w;
        let scale_y = body_h / svg_h;
        let ox = (pad as f32) + r_out;
        let oy = (pad as f32) + r_out;

        let xform_segs: Vec<SvgSeg> = svg
            .segs
            .iter()
            .map(|s| SvgSeg {
                ax: ox + (s.ax - svg.bbox[0]) * scale_x,
                ay: oy + (s.ay - svg.bbox[1]) * scale_y,
                bx: ox + (s.bx - svg.bbox[0]) * scale_x,
                by: oy + (s.by - svg.bbox[1]) * scale_y,
            })
            .collect();

        let mut sub = vec![SubRegion::Empty; hi_w * hi_h];
        let mut crossings: Vec<(f32, i32)> = Vec::with_capacity(16);
        for iy in 0..hi_h {
            let sy = (iy as f32 + 0.5) * inv_ss;
            crossings.clear();
            for s in &xform_segs {
                if s.ay <= sy && s.by > sy {
                    let x_int = s.ax + (sy - s.ay) * (s.bx - s.ax) / (s.by - s.ay);
                    crossings.push((x_int, 1));
                } else if s.ay > sy && s.by <= sy {
                    let x_int = s.ax + (sy - s.ay) * (s.bx - s.ax) / (s.by - s.ay);
                    crossings.push((x_int, -1));
                }
            }
            if crossings.is_empty() {
                continue;
            }
            crossings.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
            let mut total_w: i32 = crossings.iter().map(|c| c.1).sum();
            let mut cur_idx = 0usize;
            let row = iy * hi_w;
            for ix in 0..hi_w {
                let sx = (ix as f32 + 0.5) * inv_ss;
                while cur_idx < crossings.len() && crossings[cur_idx].0 <= sx {
                    total_w -= crossings[cur_idx].1;
                    cur_idx += 1;
                }
                let inside = match svg.fill_rule {
                    SvgFillRule::NonZero => total_w != 0,
                    SvgFillRule::EvenOdd => (total_w & 1) != 0,
                };
                if inside {
                    sub[row + ix] = SubRegion::Filled;
                }
            }
        }

        // Border flood-fill separating `Exterior` from enclosed `InteriorHole` cutouts
        let mut queue = VecDeque::with_capacity((hi_w + hi_h) * 2);
        let seed_if_empty =
            |ix: usize, iy: usize, sub: &mut [SubRegion], q: &mut VecDeque<(usize, usize)>| {
                let idx = iy * hi_w + ix;
                if sub[idx] == SubRegion::Empty {
                    sub[idx] = SubRegion::Exterior;
                    q.push_back((ix, iy));
                }
            };
        for ix in 0..hi_w {
            seed_if_empty(ix, 0, &mut sub, &mut queue);
            seed_if_empty(ix, hi_h - 1, &mut sub, &mut queue);
        }
        for iy in 0..hi_h {
            seed_if_empty(0, iy, &mut sub, &mut queue);
            seed_if_empty(hi_w - 1, iy, &mut sub, &mut queue);
        }
        while let Some((x, y)) = queue.pop_front() {
            if x > 0 {
                seed_if_empty(x - 1, y, &mut sub, &mut queue);
            }
            if x + 1 < hi_w {
                seed_if_empty(x + 1, y, &mut sub, &mut queue);
            }
            if y > 0 {
                seed_if_empty(x, y - 1, &mut sub, &mut queue);
            }
            if y + 1 < hi_h {
                seed_if_empty(x, y + 1, &mut sub, &mut queue);
            }
        }

        let mut interior_hole_subpixels = 0usize;
        for cell in &mut sub {
            if *cell == SubRegion::Empty {
                *cell = SubRegion::InteriorHole;
                interior_hole_subpixels += 1;
            }
        }

        let mut grid = vec![BouncePaletteRole::Transparent; sw * sh];
        for py in 0..sh {
            for px in 0..sw {
                let mut body_cnt = 0u8;
                let mut hole_cnt = 0u8;
                let mut ext_cnt = 0u8;
                for sy in 0..SUPERSAMPLE {
                    let row = (py * SUPERSAMPLE + sy) * hi_w + px * SUPERSAMPLE;
                    for sx in 0..SUPERSAMPLE {
                        match sub[row + sx] {
                            SubRegion::Filled => body_cnt += 1,
                            SubRegion::InteriorHole => hole_cnt += 1,
                            _ => ext_cnt += 1,
                        }
                    }
                }

                let need_dist = style_idx != 0 && (body_cnt == 0 || body_cnt < 16 || hole_cnt > 0);
                let d_seg = if need_dist || (style_idx >= 2 && body_cnt > 0) {
                    let cx = px as f32 + 0.5;
                    let cy = py as f32 + 0.5;
                    let max_r = 2.6f32;
                    let mut min_d2 = max_r * max_r + 1.0;
                    for s in &xform_segs {
                        let s_min_y = s.ay.min(s.by) - max_r;
                        let s_max_y = s.ay.max(s.by) + max_r;
                        if cy < s_min_y || cy > s_max_y {
                            continue;
                        }
                        let s_min_x = s.ax.min(s.bx) - max_r;
                        let s_max_x = s.ax.max(s.bx) + max_r;
                        if cx < s_min_x || cx > s_max_x {
                            continue;
                        }
                        let d2 = point_seg_dist_sq(cx, cy, s);
                        if d2 < min_d2 {
                            min_d2 = d2;
                        }
                    }
                    min_d2.sqrt()
                } else {
                    f32::INFINITY
                };

                let role = match style_idx {
                    // Style 0: Solid `PAL_FG` body + `PAL_BG` interior cutouts
                    0 => {
                        if hole_cnt > 0 && hole_cnt >= ext_cnt {
                            match hole_cnt {
                                9..=16 => BouncePaletteRole::FillBg,
                                5..=8 => BouncePaletteRole::FillLight,
                                _ => BouncePaletteRole::FillDark,
                            }
                        } else if body_cnt > 0 {
                            match body_cnt {
                                11..=16 => BouncePaletteRole::FillFg,
                                5..=10 => BouncePaletteRole::FillDark,
                                2..=4 => BouncePaletteRole::FillLight,
                                _ => {
                                    if hole_cnt > 0 {
                                        BouncePaletteRole::FillDark
                                    } else {
                                        BouncePaletteRole::Transparent
                                    }
                                }
                            }
                        } else {
                            BouncePaletteRole::Transparent
                        }
                    }
                    // Style 1: `PAL_BG` body + crisp `2.5px` `PAL_FG` outer & interior contour
                    1 => {
                        if hole_cnt > 0 && hole_cnt >= ext_cnt {
                            match hole_cnt {
                                9..=16 => BouncePaletteRole::FillFg,
                                5..=8 => BouncePaletteRole::FillDark,
                                2..=4 => BouncePaletteRole::FillLight,
                                _ => BouncePaletteRole::FillBg,
                            }
                        } else if body_cnt > 0 {
                            match body_cnt {
                                10..=16 => BouncePaletteRole::FillBg,
                                6..=9 => BouncePaletteRole::FillLight,
                                3..=5 => BouncePaletteRole::FillDark,
                                _ => BouncePaletteRole::FillFg,
                            }
                        } else if d_seg <= 2.1 {
                            BouncePaletteRole::FillFg
                        } else if d_seg <= 2.5 {
                            BouncePaletteRole::FillDark
                        } else {
                            BouncePaletteRole::Transparent
                        }
                    }
                    // Style 2: `PAL_DARK` body + `1.5px` `PAL_FG` rim + `PAL_BG` cutouts
                    2 => {
                        if hole_cnt > 0 && hole_cnt >= ext_cnt {
                            match hole_cnt {
                                9..=16 => BouncePaletteRole::FillBg,
                                5..=8 => BouncePaletteRole::FillLight,
                                _ => BouncePaletteRole::FillFg,
                            }
                        } else if body_cnt > 0 {
                            if d_seg <= 0.75 || body_cnt <= 5 {
                                BouncePaletteRole::FillFg
                            } else {
                                BouncePaletteRole::FillDark
                            }
                        } else if d_seg <= 1.25 {
                            BouncePaletteRole::FillFg
                        } else if d_seg <= 1.5 {
                            BouncePaletteRole::FillDark
                        } else {
                            BouncePaletteRole::Transparent
                        }
                    }
                    // Style 3: `PAL_LIGHT` / `2x2` Bayer-dithered body + `2px` `PAL_FG` contour
                    _ => {
                        if hole_cnt > 0 && hole_cnt >= ext_cnt {
                            if hole_cnt >= 8 {
                                BouncePaletteRole::FillBg
                            } else {
                                BouncePaletteRole::FillFg
                            }
                        } else if body_cnt > 0 {
                            if d_seg <= 0.85 || body_cnt <= 4 {
                                BouncePaletteRole::FillFg
                            } else {
                                BAYER_METALLIC_2X2[py & 1][px & 1]
                            }
                        } else if d_seg <= 1.65 {
                            BouncePaletteRole::FillFg
                        } else if d_seg <= 2.0 {
                            BouncePaletteRole::FillDark
                        } else {
                            BouncePaletteRole::Transparent
                        }
                    }
                };
                grid[py * sw + px] = role;
            }
        }

        built.push(crop_roles_to_ink(&grid, sw, sh, interior_hole_subpixels));
    }

    let mut it = built.into_iter();
    [
        it.next().unwrap(),
        it.next().unwrap(),
        it.next().unwrap(),
        it.next().unwrap(),
    ]
}

pub fn bounce_logo_bank() -> &'static BounceLogoBank {
    static BANK: OnceLock<BounceLogoBank> = OnceLock::new();
    BANK.get_or_init(|| {
        let parsed = parse_logo_svg(UIPOD_LOGO_SVG);
        let styles = rasterize_logo_bounce_styles(&parsed, BOUNCE_SPEC.logo_w);
        BounceLogoBank { parsed, styles }
    })
}

/* ========================================================================== */
/*  Beat-Targeted Straight-Line Kinematics & `UiEngine` Edge-to-Edge Render   */
/* ========================================================================== */

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BounceBeatGrid {
    pub track_key_hash: u64,
    pub bpm: f32,
    pub bpm_confidence: f32,
    pub first_beat_offset_ms: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct BounceAudioFrame {
    pub playing: bool,
    pub playhead_ms: u32,
    pub bass_energy: f32,
    pub kick_impulse: f32,
    pub live_bpm: f32,
    pub beat_flags: u8,
    pub beatgrid: Option<BounceBeatGrid>,
}

impl Default for BounceAudioFrame {
    fn default() -> Self {
        Self {
            playing: false,
            playhead_ms: 0,
            bass_energy: 0.0,
            kick_impulse: 0.0,
            live_bpm: 120.0,
            beat_flags: 0,
            beatgrid: None,
        }
    }
}

impl BounceAudioFrame {
    /// Captures live `TrackIntel` beatgrid & `40–150 Hz` bass/onset telemetry, falling back
    /// cleanly to a lightweight one-pole `150 Hz` low-pass over `pcm_interleaved` if needed.
    pub fn from_live_engine(
        playing: bool,
        fallback_pos_ms: u32,
        pcm_interleaved: &[i16],
        sample_rate: u32,
        lp_state: &mut f32,
    ) -> Self {
        let mut out = Self {
            playing,
            playhead_ms: fallback_pos_ms,
            ..Self::default()
        };

        let lf = uipod_track_intel::read_live_frame();
        if lf.status != 0 {
            if playing && lf.playhead_ms > 0 {
                out.playhead_ms = lf.playhead_ms;
            }
            let band_bass = lf.bands_5[0] * 0.45 + lf.bands_5[1] * 0.55;
            let mut spec_sum = 0u32;
            for &b in &lf.spectrum_64[2..10] {
                spec_sum += b as u32;
            }
            let spec_bass = (spec_sum as f32) / (8.0 * 255.0);
            out.bass_energy = band_bass.max(spec_bass).clamp(0.0, 1.0);
            out.kick_impulse = lf.kick_impulse.clamp(0.0, 1.0);
            if lf.bpm.is_finite() && (45.0..=240.0).contains(&lf.bpm) {
                out.live_bpm = lf.bpm;
            }
            out.beat_flags = lf.beat_flags;
        } else if playing && pcm_interleaved.len() >= 2 {
            // Lightweight `40–150 Hz` bass envelope fallback directly from `VisualizerTapRing` PCM
            let sr = sample_rate.max(8_000) as f32;
            let alpha = (2.0 * PI * 145.0 / sr).clamp(0.005, 0.25);
            let mut sum_sq = 0.0f32;
            let mut count = 0u32;
            for ch in pcm_interleaved.chunks_exact(2) {
                let mono = ((ch[0] as f32) + (ch[1] as f32)) * (0.5 / 32768.0);
                *lp_state += alpha * (mono - *lp_state);
                sum_sq += (*lp_state) * (*lp_state);
                count += 1;
            }
            if count > 0 {
                let rms = (sum_sq / (count as f32)).sqrt();
                out.bass_energy = (rms * 3.8).clamp(0.0, 1.0);
            }
        }

        if let Some(rec) = uipod_track_intel::read_active_analysis() {
            if rec.bpm.is_finite() && (45.0..=240.0).contains(&rec.bpm) {
                out.beatgrid = Some(BounceBeatGrid {
                    track_key_hash: rec.key_hash,
                    bpm: rec.bpm,
                    bpm_confidence: rec.bpm_confidence,
                    first_beat_offset_ms: rec.first_beat_offset_ms,
                });
            }
        }
        out
    }
}

#[derive(Clone, Debug)]
struct OnsetTempoTracker {
    prev_bass: f32,
    flux_avg: f32,
    last_onset_ms: f64,
    anchor_ms: f64,
    bpm: f32,
    silent_ms: f32,
}

impl Default for OnsetTempoTracker {
    fn default() -> Self {
        Self {
            prev_bass: 0.0,
            flux_avg: 0.06,
            last_onset_ms: -1_000.0,
            anchor_ms: 0.0,
            bpm: 120.0,
            silent_ms: 0.0,
        }
    }
}

impl OnsetTempoTracker {
    fn reset(&mut self, audio_ms: f64, seed_bpm: f32) {
        self.prev_bass = 0.0;
        self.flux_avg = 0.06;
        self.last_onset_ms = audio_ms - 500.0;
        self.anchor_ms = audio_ms;
        self.bpm = if seed_bpm.is_finite() && (55.0..=205.0).contains(&seed_bpm) {
            seed_bpm
        } else {
            120.0
        };
        self.silent_ms = 0.0;
    }

    fn observe(&mut self, dt_ms: f32, audio_ms: f64, audio: &BounceAudioFrame) {
        if (55.0..=205.0).contains(&audio.live_bpm) {
            self.bpm = self.bpm * 0.85 + audio.live_bpm * 0.15;
        }
        let energy = audio.bass_energy.max(audio.kick_impulse);
        if energy < 0.015 {
            self.silent_ms = (self.silent_ms + dt_ms).min(10_000.0);
        } else {
            self.silent_ms = 0.0;
        }

        let flux = (audio.bass_energy - self.prev_bass).max(0.0) + audio.kick_impulse * 0.55;
        self.prev_bass = audio.bass_energy;
        self.flux_avg = self.flux_avg * 0.92 + flux * 0.08;

        let threshold = (self.flux_avg * 1.45).max(0.14);
        let since_last = audio_ms - self.last_onset_ms;
        if (flux >= threshold || (audio.beat_flags & 1) != 0) && since_last >= 210.0 {
            if (260.0..=1_600.0).contains(&since_last) {
                let mut cand_bpm = (60_000.0 / since_last) as f32;
                while cand_bpm < 68.0 {
                    cand_bpm *= 2.0;
                }
                while cand_bpm > 185.0 {
                    cand_bpm *= 0.5;
                }
                self.bpm = (self.bpm * 0.72 + cand_bpm * 0.28).clamp(60.0, 195.0);
            }
            self.last_onset_ms = audio_ms;
            self.anchor_ms = audio_ms;
        }
    }
}

/// Strictly straight-line flight leg $\vec{p}(s) = \vec{p}_0 + \hat{d} \cdot s$.
#[derive(Clone, Copy, Debug)]
pub struct BeatFlightSegment {
    pub start: (f32, f32),
    pub target: (f32, f32),
    pub unit_dir: (f32, f32),
    pub total_dist: f32,
    pub traveled: f32,
    pub start_audio_ms: f64,
    pub hit_audio_ms: f64,
    pub hit_x_wall: bool,
    pub hit_y_wall: bool,
    pub from_beatgrid: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct ImpactEffect {
    squash_rem_ms: f32,
    tick_rem_ms: f32,
    nx: f32,
    ny: f32,
    wall_x: f32,
    wall_y: f32,
    bass_strength: f32,
}

#[derive(Clone, Copy, Debug, Default)]
struct CornerShockwave {
    active: bool,
    elapsed_ms: f32,
    corner_x: f32,
    corner_y: f32,
}

pub struct BounceVisualizer {
    pub style_idx: usize,
    pub bounces: u64,
    pub corner_hits: u64,
    pub pos: (f32, f32),
    pub dir_signs: (f32, f32),
    pub diag_angle_rad: f32,
    segment: Option<BeatFlightSegment>,
    tracker: OnsetTempoTracker,
    last_audio_ms: f64,
    has_audio_clock: bool,
    active_track_hash: u64,
    impact: ImpactEffect,
    shockwave: CornerShockwave,
    rng_state: u64,
    last_bounced_this_step: bool,
    lp_bass_state: f32,
    cached_theme_hash: u64,
    styles_rgba: [Vec<u8>; 4],
}

impl Default for BounceVisualizer {
    fn default() -> Self {
        Self::new(0x2026_1201_B004_CE77)
    }
}

impl BounceVisualizer {
    pub fn new(seed: u64) -> Self {
        let (w_l, h_l) = Self::logo_dimensions();
        let x0 = ((BOUNCE_SPEC.ref_screen_w - w_l) * BOUNCE_SPEC.start_x_frac).round();
        let y0 = ((BOUNCE_SPEC.ref_screen_h - h_l) * BOUNCE_SPEC.start_y_frac).round();
        Self {
            style_idx: 0,
            bounces: 0,
            corner_hits: 0,
            pos: (x0, y0),
            dir_signs: (1.0, 1.0),
            diag_angle_rad: BOUNCE_SPEC.default_diag_deg.to_radians(),
            segment: None,
            tracker: OnsetTempoTracker::default(),
            last_audio_ms: 0.0,
            has_audio_clock: false,
            active_track_hash: 0,
            impact: ImpactEffect::default(),
            shockwave: CornerShockwave::default(),
            rng_state: (seed ^ 0xD7D0_B004_CE55_2026) | 1,
            last_bounced_this_step: false,
            lp_bass_state: 0.0,
            cached_theme_hash: 0,
            styles_rgba: [Vec::new(), Vec::new(), Vec::new(), Vec::new()],
        }
    }

    #[inline]
    pub fn logo_dimensions() -> (f32, f32) {
        let sp = &bounce_logo_bank().styles[0];
        (sp.width as f32, sp.height as f32)
    }

    #[inline]
    pub fn sprite(&self) -> &'static TrimmedBounceSprite {
        &bounce_logo_bank().styles[self.style_idx & 3]
    }

    #[inline]
    pub const fn bounced_on_last_step(&self) -> bool {
        self.last_bounced_this_step
    }

    #[inline]
    pub const fn is_shockwave_active(&self) -> bool {
        self.shockwave.active
    }

    pub fn playfield_bounds(&self, screen_w: f32, screen_h: f32) -> (f32, f32, f32, f32) {
        let sp = self.sprite();
        let min_x = 0.0;
        let max_x = (screen_w - sp.width as f32).max(0.0);
        let min_y = 0.0;
        let max_y = (screen_h - sp.height as f32).max(0.0);
        (min_x, max_x, min_y, max_y)
    }

    pub fn ensure_theme(&mut self, theme: ThemeColors) {
        let h = theme_hash(theme);
        if self.cached_theme_hash == h && !self.styles_rgba[0].is_empty() {
            return;
        }
        let bank = bounce_logo_bank();
        for i in 0..4 {
            let sp = &bank.styles[i];
            let dst = &mut self.styles_rgba[i];
            dst.resize(sp.roles.len() * 4, 0);
            resolve_bounce_roles_rgba(&sp.roles, theme, dst);
        }
        self.cached_theme_hash = h;
    }

    #[inline]
    pub fn style_rgba(&self, style_idx: usize) -> &[u8] {
        &self.styles_rgba[style_idx & 3]
    }

    #[inline]
    fn next_u64(&mut self) -> u64 {
        let mut x = self.rng_state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng_state = x;
        x
    }

    #[inline]
    fn next_style(&self) -> usize {
        // Strict rotation guaranteeing `next_style != prev_style` across all 4 styles
        (self.style_idx + 1) & 3
    }

    /// Explicitly locks the active straight-line flight onto the forward screen corner at `hit_audio_ms`.
    pub fn arm_exact_corner_flight(
        &mut self,
        start_audio_ms: f64,
        hit_audio_ms: f64,
        screen_w: f32,
        screen_h: f32,
    ) {
        let (min_x, max_x, min_y, max_y) = self.playfield_bounds(screen_w, screen_h);
        let target_x = if self.dir_signs.0 >= 0.0 { max_x } else { min_x };
        let target_y = if self.dir_signs.1 >= 0.0 { max_y } else { min_y };
        let dx = target_x - self.pos.0;
        let dy = target_y - self.pos.1;
        let dist = dx.hypot(dy).max(1e-3);
        self.segment = Some(BeatFlightSegment {
            start: self.pos,
            target: (target_x, target_y),
            unit_dir: (dx / dist, dy / dist),
            total_dist: dist,
            traveled: 0.0,
            start_audio_ms,
            hit_audio_ms: hit_audio_ms.max(start_audio_ms + 32.0),
            hit_x_wall: true,
            hit_y_wall: true,
            from_beatgrid: true,
        });
    }

    fn register_wall_bounce(
        &mut self,
        hit_x: bool,
        hit_y: bool,
        bass_energy: f32,
        screen_w: f32,
        screen_h: f32,
    ) {
        let prev_sx = self.dir_signs.0;
        let prev_sy = self.dir_signs.1;
        if hit_x {
            self.dir_signs.0 = -self.dir_signs.0;
        }
        if hit_y {
            self.dir_signs.1 = -self.dir_signs.1;
        }
        self.style_idx = self.next_style();
        self.bounces = self.bounces.saturating_add(1);
        self.last_bounced_this_step = true;

        // Clamp onto exact new sprite bounds so style border thickness differences never protrude 1px
        let (min_x, max_x, min_y, max_y) = self.playfield_bounds(screen_w, screen_h);
        self.pos.0 = self.pos.0.clamp(min_x, max_x);
        self.pos.1 = self.pos.1.clamp(min_y, max_y);

        let sp = self.sprite();
        let w_l = sp.width as f32;
        let h_l = sp.height as f32;
        let wall_x = if hit_x {
            if prev_sx > 0.0 { screen_w } else { 0.0 }
        } else {
            self.pos.0 + w_l * 0.5
        };
        let wall_y = if hit_y {
            if prev_sy > 0.0 { screen_h } else { 0.0 }
        } else {
            self.pos.1 + h_l * 0.5
        };

        self.impact = ImpactEffect {
            squash_rem_ms: BOUNCE_SPEC.squash_duration_ms,
            tick_rem_ms: BOUNCE_SPEC.tick_duration_ms,
            nx: if hit_x { -prev_sx } else { 0.0 },
            ny: if hit_y { -prev_sy } else { 0.0 },
            wall_x,
            wall_y,
            bass_strength: (0.35 + 0.65 * bass_energy).clamp(0.35, 1.0),
        };

        if hit_x && hit_y {
            self.corner_hits = self.corner_hits.saturating_add(1);
            self.shockwave = CornerShockwave {
                active: true,
                elapsed_ms: 0.0,
                corner_x: wall_x,
                corner_y: wall_y,
            };
        }
    }

    fn plan_next_beat_segment(
        &mut self,
        audio_ms: f64,
        audio: &BounceAudioFrame,
        screen_w: f32,
        screen_h: f32,
    ) {
        let (min_x, max_x, min_y, max_y) = self.playfield_bounds(screen_w, screen_h);
        if max_x - min_x < 4.0 || max_y - min_y < 4.0 {
            self.segment = None;
            return;
        }

        if self.pos.0 <= min_x + 0.5 && self.dir_signs.0 < 0.0 {
            self.dir_signs.0 = 1.0;
        } else if self.pos.0 >= max_x - 0.5 && self.dir_signs.0 > 0.0 {
            self.dir_signs.0 = -1.0;
        }
        if self.pos.1 <= min_y + 0.5 && self.dir_signs.1 < 0.0 {
            self.dir_signs.1 = 1.0;
        } else if self.pos.1 >= max_y - 0.5 && self.dir_signs.1 > 0.0 {
            self.dir_signs.1 = -1.0;
        }

        let sx = self.dir_signs.0;
        let sy = self.dir_signs.1;
        let x_wall = if sx > 0.0 { max_x } else { min_x };
        let y_wall = if sy > 0.0 { max_y } else { min_y };
        let dx_wall = (x_wall - self.pos.0).abs().max(1.0);
        let dy_wall = (y_wall - self.pos.1).abs().max(1.0);

        let (offset_ms, period_ms, from_beatgrid) = match audio.beatgrid {
            Some(bg) if bg.bpm.is_finite() && (45.0..=240.0).contains(&bg.bpm) => (
                bg.first_beat_offset_ms as f64,
                60_000.0 / (bg.bpm as f64),
                true,
            ),
            _ => (
                self.tracker.anchor_ms,
                60_000.0 / (self.tracker.bpm.clamp(60.0, 195.0) as f64),
                false,
            ),
        };

        let min_lead_ms = (period_ms * 0.35).clamp(110.0, 320.0);
        let n_first = ((audio_ms + min_lead_ms - offset_ms) / period_ms).ceil() as i64;
        let min_rad = BOUNCE_SPEC.min_diag_deg.to_radians();
        let max_rad = BOUNCE_SPEC.max_diag_deg.to_radians();

        let nat_theta = self.diag_angle_rad.clamp(min_rad, max_rad);
        let lx_nat = dx_wall / nat_theta.cos();
        let ly_nat = dy_wall / nat_theta.sin();
        let l_nat = lx_nat.min(ly_nat);
        let p_nat = (
            self.pos.0 + sx * nat_theta.cos() * l_nat,
            self.pos.1 + sy * nat_theta.sin() * l_nat,
        );
        let nat_corner_dist = (p_nat.0 - x_wall).hypot(p_nat.1 - y_wall);
        let theta_corner = dy_wall.atan2(dx_wall);
        let l_corner = dx_wall.hypot(dy_wall);
        let roll = self.next_u64() % 100;

        // 1. ~10% strong-beat exact corner lock (or natural corner proximity `<= 18 px`)
        if (min_rad..=max_rad).contains(&theta_corner) {
            for &k_off in &[0i64, 1, 3, 7] {
                let beat_num = n_first + k_off;
                let is_strong = beat_num.rem_euclid(2) == 0;
                if nat_corner_dist > BOUNCE_SPEC.corner_snap_px
                    && !(is_strong && roll < BOUNCE_SPEC.corner_prob_pct)
                {
                    continue;
                }
                let t_hit = offset_ms + (beat_num as f64) * period_ms;
                let dt_s = ((t_hit - audio_ms) * 0.001) as f32;
                if dt_s <= 0.05 {
                    continue;
                }
                let v = l_corner / dt_s;
                if (BOUNCE_SPEC.min_speed_px_s..=BOUNCE_SPEC.max_speed_px_s).contains(&v) {
                    let ux = (x_wall - self.pos.0) / l_corner;
                    let uy = (y_wall - self.pos.1) / l_corner;
                    self.segment = Some(BeatFlightSegment {
                        start: self.pos,
                        target: (x_wall, y_wall),
                        unit_dir: (ux, uy),
                        total_dist: l_corner,
                        traveled: 0.0,
                        start_audio_ms: audio_ms,
                        hit_audio_ms: t_hit,
                        hit_x_wall: true,
                        hit_y_wall: true,
                        from_beatgrid,
                    });
                    return;
                }
            }
        }

        // 2. Search `(k ∈ {1, 2, 4}, θ ∈ [26°..64°])` keeping speed in `190..360 px/s`
        let jitter_deg = ((self.next_u64() % 19) as f32) - 9.0;
        let preferred_rad = (nat_theta.to_degrees() + jitter_deg)
            .clamp(31.0, 56.0)
            .to_radians();

        let mut best: Option<(f32, BeatFlightSegment)> = None;
        for pass in 0..2 {
            let k_candidates: &[i64] = if pass == 0 { &[0, 1, 3] } else { &[0, 1, 3, 7] };
            for &k_off in k_candidates {
                let beat_num = n_first + k_off;
                let t_hit = offset_ms + (beat_num as f64) * period_ms;
                let dt_s = ((t_hit - audio_ms) * 0.001) as f32;
                if dt_s <= 0.05 {
                    continue;
                }

                for step_i in 0..=14 {
                    let frac = (step_i as f32) / 14.0;
                    let theta = min_rad + (max_rad - min_rad) * frac;
                    let (sin_t, cos_t) = theta.sin_cos();
                    let lx = dx_wall / cos_t;
                    let ly = dy_wall / sin_t;
                    let dist = lx.min(ly);
                    let hit_x = lx <= ly + BOUNCE_SPEC.corner_hit_eps_px;
                    let hit_y = ly <= lx + BOUNCE_SPEC.corner_hit_eps_px;

                    let mut tx = (self.pos.0 + sx * cos_t * dist).clamp(min_x, max_x);
                    let mut ty = (self.pos.1 + sy * sin_t * dist).clamp(min_y, max_y);
                    if hit_x {
                        tx = x_wall;
                    }
                    if hit_y {
                        ty = y_wall;
                    }

                    let actual_dx = tx - self.pos.0;
                    let actual_dy = ty - self.pos.1;
                    let actual_dist = actual_dx.hypot(actual_dy).max(1.0);
                    let v = actual_dist / dt_s;

                    if pass == 0 && !(BOUNCE_SPEC.min_speed_px_s..=BOUNCE_SPEC.max_speed_px_s).contains(&v) {
                        continue;
                    }
                    if pass == 1
                        && !(BOUNCE_SPEC.clamp_min_speed_px_s..=BOUNCE_SPEC.clamp_max_speed_px_s).contains(&v)
                        && best.is_some()
                    {
                        continue;
                    }

                    let corner_stub = (tx - x_wall).hypot(ty - y_wall);
                    let stub_penalty = if !(hit_x && hit_y) && corner_stub < BOUNCE_SPEC.corner_stub_avoid_px {
                        (BOUNCE_SPEC.corner_stub_avoid_px - corner_stub) * 2.5
                    } else {
                        0.0
                    };
                    let speed_penalty = if v < BOUNCE_SPEC.min_speed_px_s {
                        (BOUNCE_SPEC.min_speed_px_s - v) * 4.0
                    } else if v > BOUNCE_SPEC.max_speed_px_s {
                        (v - BOUNCE_SPEC.max_speed_px_s) * 4.0
                    } else {
                        (v - BOUNCE_SPEC.nominal_speed_px_s).abs() * 0.45
                    };
                    let angle_penalty = (theta - preferred_rad).abs() * 35.0;
                    let cost = speed_penalty + stub_penalty + angle_penalty;

                    if best.as_ref().map_or(true, |(best_cost, _)| cost < *best_cost) {
                        best = Some((
                            cost,
                            BeatFlightSegment {
                                start: self.pos,
                                target: (tx, ty),
                                unit_dir: (actual_dx / actual_dist, actual_dy / actual_dist),
                                total_dist: actual_dist,
                                traveled: 0.0,
                                start_audio_ms: audio_ms,
                                hit_audio_ms: t_hit,
                                hit_x_wall: hit_x,
                                hit_y_wall: hit_y,
                                from_beatgrid,
                            },
                        ));
                    }
                }
            }
            if best.is_some() {
                break;
            }
        }
        self.segment = best.map(|(_, seg)| seg);
    }

    fn step_classic_physics(
        &mut self,
        dt_sec: f32,
        bass_energy: f32,
        screen_w: f32,
        screen_h: f32,
    ) {
        self.segment = None;
        let (min_x, max_x, min_y, max_y) = self.playfield_bounds(screen_w, screen_h);
        if max_x <= min_x || max_y <= min_y {
            self.pos = (min_x, min_y);
            return;
        }
        self.pos.0 = self.pos.0.clamp(min_x, max_x);
        self.pos.1 = self.pos.1.clamp(min_y, max_y);

        let mut rem = dt_sec;
        for _ in 0..3 {
            if rem <= 1e-6 {
                break;
            }
            let (sin_a, cos_a) = self.diag_angle_rad.sin_cos();
            let vx = self.dir_signs.0 * BOUNCE_SPEC.classic_speed_px_s * cos_a;
            let vy = self.dir_signs.1 * BOUNCE_SPEC.classic_speed_px_s * sin_a;

            let tx = if vx > 0.0 {
                (max_x - self.pos.0) / vx
            } else if vx < 0.0 {
                (min_x - self.pos.0) / vx
            } else {
                f32::INFINITY
            };
            let ty = if vy > 0.0 {
                (max_y - self.pos.1) / vy
            } else if vy < 0.0 {
                (min_y - self.pos.1) / vy
            } else {
                f32::INFINITY
            };

            let t_hit = tx.min(ty).max(0.0);
            if t_hit > rem {
                self.pos.0 = (self.pos.0 + vx * rem).clamp(min_x, max_x);
                self.pos.1 = (self.pos.1 + vy * rem).clamp(min_y, max_y);
                break;
            }

            self.pos.0 = (self.pos.0 + vx * t_hit).clamp(min_x, max_x);
            self.pos.1 = (self.pos.1 + vy * t_hit).clamp(min_y, max_y);
            let dist_x_wall = if vx > 0.0 {
                (max_x - self.pos.0).abs()
            } else {
                (self.pos.0 - min_x).abs()
            };
            let dist_y_wall = if vy > 0.0 {
                (max_y - self.pos.1).abs()
            } else {
                (self.pos.1 - min_y).abs()
            };
            let hit_x = dist_x_wall <= BOUNCE_SPEC.corner_hit_eps_px;
            let hit_y = dist_y_wall <= BOUNCE_SPEC.corner_hit_eps_px;
            if hit_x {
                self.pos.0 = if vx > 0.0 { max_x } else { min_x };
            }
            if hit_y {
                self.pos.1 = if vy > 0.0 { max_y } else { min_y };
            }
            self.register_wall_bounce(hit_x, hit_y, bass_energy, screen_w, screen_h);
            rem -= t_hit;
        }
    }

    fn step_beat_locked_physics(
        &mut self,
        dt_ms: f32,
        audio: &BounceAudioFrame,
        screen_w: f32,
        screen_h: f32,
    ) {
        let dt_f = dt_ms as f64;
        let dt_sec = dt_ms * 0.001;
        let (min_x, max_x, min_y, max_y) = self.playfield_bounds(screen_w, screen_h);
        if self.pos.0 < min_x || self.pos.0 > max_x || self.pos.1 < min_y || self.pos.1 > max_y {
            self.pos.0 = self.pos.0.clamp(min_x, max_x);
            self.pos.1 = self.pos.1.clamp(min_y, max_y);
            self.segment = None;
        }

        let raw_playhead = audio.playhead_ms as f64;
        let track_hash = audio.beatgrid.map(|b| b.track_key_hash).unwrap_or(0);
        let track_changed =
            track_hash != 0 && self.active_track_hash != 0 && track_hash != self.active_track_hash;
        if track_hash != 0 {
            self.active_track_hash = track_hash;
        }

        let audio_ms = if !self.has_audio_clock || track_changed {
            self.has_audio_clock = true;
            self.tracker.reset(raw_playhead, audio.live_bpm);
            self.segment = None;
            raw_playhead
        } else {
            let expected = self.last_audio_ms + dt_f;
            if (raw_playhead - expected).abs() > 120.0 {
                self.tracker.reset(raw_playhead, audio.live_bpm);
                self.segment = None;
                raw_playhead
            } else if raw_playhead > self.last_audio_ms {
                let diff = raw_playhead - expected;
                if diff.abs() <= 24.0 {
                    expected + diff * 0.35
                } else {
                    raw_playhead
                }
            } else {
                expected
            }
        };
        let prev_audio_ms = if self.segment.is_some() {
            self.last_audio_ms
        } else {
            audio_ms - dt_f
        };
        self.last_audio_ms = audio_ms;

        self.tracker.observe(dt_ms, audio_ms, audio);

        if audio.beatgrid.is_none() && self.tracker.silent_ms >= 2_500.0 {
            self.step_classic_physics(dt_sec, audio.bass_energy, screen_w, screen_h);
            return;
        }

        if let (Some(mut seg), Some(bg)) = (self.segment, audio.beatgrid) {
            if !seg.from_beatgrid && bg.bpm.is_finite() && (45.0..=240.0).contains(&bg.bpm) {
                let period = 60_000.0 / (bg.bpm as f64);
                let offset = bg.first_beat_offset_ms as f64;
                let nearest_n = ((seg.hit_audio_ms - offset) / period).round();
                let snapped_hit = offset + nearest_n * period;
                let rem_s = ((snapped_hit - audio_ms) * 0.001) as f32;
                let rem_d = (seg.total_dist - seg.traveled).max(0.0);
                if rem_s > 0.04 {
                    let v_new = rem_d / rem_s;
                    if (BOUNCE_SPEC.clamp_min_speed_px_s..=BOUNCE_SPEC.clamp_max_speed_px_s)
                        .contains(&v_new)
                    {
                        seg.hit_audio_ms = snapped_hit;
                    }
                }
                seg.from_beatgrid = true;
                self.segment = Some(seg);
            }
        }

        if self.segment.is_none() {
            self.plan_next_beat_segment(audio_ms, audio, screen_w, screen_h);
        }

        let Some(mut seg) = self.segment else {
            self.step_classic_physics(dt_sec, audio.bass_energy, screen_w, screen_h);
            return;
        };

        let rem_dist = (seg.total_dist - seg.traveled).max(0.0);
        let rem_ms_from_prev = (seg.hit_audio_ms - prev_audio_ms).max(16.0);
        let speed = (rem_dist / ((rem_ms_from_prev * 0.001) as f32))
            .clamp(BOUNCE_SPEC.clamp_min_speed_px_s, BOUNCE_SPEC.clamp_max_speed_px_s);
        let step_dist = speed * dt_sec;
        let next_traveled = seg.traveled + step_dist;
        let reached_beat_frame = (seg.hit_audio_ms - audio_ms) <= dt_f * 0.5;

        if next_traveled >= seg.total_dist
            || (reached_beat_frame && rem_dist <= BOUNCE_SPEC.clamp_max_speed_px_s * dt_sec * 1.85)
        {
            self.pos = seg.target;
            self.diag_angle_rad = seg
                .unit_dir
                .1
                .abs()
                .atan2(seg.unit_dir.0.abs())
                .clamp(
                    BOUNCE_SPEC.min_diag_deg.to_radians(),
                    BOUNCE_SPEC.max_diag_deg.to_radians(),
                );
            self.register_wall_bounce(
                seg.hit_x_wall,
                seg.hit_y_wall,
                audio.bass_energy.max(audio.kick_impulse),
                screen_w,
                screen_h,
            );
            self.plan_next_beat_segment(audio_ms, audio, screen_w, screen_h);
        } else {
            seg.traveled = next_traveled.min(seg.total_dist);
            self.pos = (
                seg.start.0 + seg.unit_dir.0 * seg.traveled,
                seg.start.1 + seg.unit_dir.1 * seg.traveled,
            );
            self.segment = Some(seg);
        }
    }

    pub fn step(&mut self, dt_sec: f32, audio: BounceAudioFrame, screen_w: f32, screen_h: f32) {
        self.last_bounced_this_step = false;
        let clamped_dt = dt_sec.clamp(0.001, 0.1);
        let dt_ms = clamped_dt * 1000.0;

        if audio.playing {
            self.step_beat_locked_physics(dt_ms, &audio, screen_w, screen_h);
        } else {
            self.has_audio_clock = false;
            self.step_classic_physics(clamped_dt, audio.bass_energy, screen_w, screen_h);
        }

        if self.impact.squash_rem_ms > 0.0 {
            self.impact.squash_rem_ms = (self.impact.squash_rem_ms - dt_ms).max(0.0);
        }
        if self.impact.tick_rem_ms > 0.0 {
            self.impact.tick_rem_ms = (self.impact.tick_rem_ms - dt_ms).max(0.0);
        }
        if self.shockwave.active {
            self.shockwave.elapsed_ms += dt_ms;
            if self.shockwave.elapsed_ms >= BOUNCE_SPEC.shockwave_duration_ms {
                self.shockwave.active = false;
            }
        }
    }

    /// Advances beat-targeted / classic kinematics and renders edge-to-edge onto `ui` (`1024x768` / responsive,
    /// zero header, zero button hints).
    #[allow(clippy::too_many_arguments)]
    pub fn step_and_render_ui(
        &mut self,
        ui: &mut UiEngine,
        theme: ThemeColors,
        dt_sec: f32,
        playing: bool,
        playhead_ms: u32,
        pcm_interleaved: &[i16],
        sample_rate: u32,
        win_w: u32,
        win_h: u32,
        fade: f32,
        fade_bg_rgb: u32,
    ) {
        let mut lp = self.lp_bass_state;
        let audio = BounceAudioFrame::from_live_engine(
            playing,
            playhead_ms,
            pcm_interleaved,
            sample_rate,
            &mut lp,
        );
        self.lp_bass_state = lp;

        let (sw, sh) = ui.plugin_begin_ex(theme, theme.bg_rgb, None, win_w, win_h, true);
        self.step(dt_sec, audio, sw, sh);
        self.ensure_theme(theme);

        ui.plugin_fill_rect(0.0, 0.0, sw, sh, 0.0, theme.bg_rgb);

        // 1. Expanding 4-shade corner shockwave ripple on exact corner hits
        if self.shockwave.active {
            let p = (self.shockwave.elapsed_ms / BOUNCE_SPEC.shockwave_duration_ms).clamp(0.0, 1.0);
            let ease = 1.0 - (1.0 - p) * (1.0 - p);
            let lead_r = BOUNCE_SPEC.shockwave_min_r
                + (BOUNCE_SPEC.shockwave_max_r - BOUNCE_SPEC.shockwave_min_r) * ease;
            let cx = self.shockwave.corner_x;
            let cy = self.shockwave.corner_y;
            let right_side = cx > sw * 0.5;
            let bottom_side = cy > sh * 0.5;
            let (a0, a1) = match (right_side, bottom_side) {
                (false, false) => (0.0, core::f32::consts::FRAC_PI_2),
                (true, false) => (core::f32::consts::FRAC_PI_2, PI),
                (true, true) => (PI, PI + core::f32::consts::FRAC_PI_2),
                (false, true) => (PI + core::f32::consts::FRAC_PI_2, core::f32::consts::TAU),
            };
            let shades = [theme.fg_rgb, theme.fg2_rgb, theme.fg1_rgb];
            for (ring_i, &rgb) in shades.iter().enumerate() {
                let r = lead_r - (ring_i as f32) * BOUNCE_SPEC.shockwave_ring_gap;
                if r < BOUNCE_SPEC.shockwave_min_r * 0.6 || (p > 0.82 && ring_i == 0) {
                    continue;
                }
                let segs = BOUNCE_SPEC.shockwave_segments;
                let mut prev: Option<(f32, f32)> = None;
                for i in 0..=segs {
                    let t = (i as f32) / (segs as f32);
                    let ang = a0 + (a1 - a0) * t;
                    let px = (cx + ang.cos() * r).clamp(0.0, sw);
                    let py = (cy + ang.sin() * r).clamp(0.0, sh);
                    if let Some((qx, qy)) = prev {
                        ui.plugin_draw_line(qx, qy, px, py, BOUNCE_SPEC.shockwave_stroke_w, rgb);
                    }
                    prev = Some((px, py));
                }
            }
        }

        // 2. Subtle bass-modulated border impact tick
        if self.impact.tick_rem_ms > 0.0 {
            let fade_t = (self.impact.tick_rem_ms / BOUNCE_SPEC.tick_duration_ms).clamp(0.0, 1.0);
            let half_len = (BOUNCE_SPEC.tick_base_len_px
                + BOUNCE_SPEC.tick_bass_len_px * self.impact.bass_strength)
                * fade_t;
            let thick = BOUNCE_SPEC.tick_thickness_px;
            let color = if fade_t > 0.45 { theme.fg_rgb } else { theme.fg2_rgb };

            if self.impact.nx.abs() > 0.1 {
                let x = if self.impact.nx > 0.0 { 0.0 } else { (sw - thick).max(0.0) };
                let y0 = (self.impact.wall_y - half_len).max(0.0);
                let y1 = (self.impact.wall_y + half_len).min(sh);
                if y1 > y0 {
                    ui.plugin_fill_rect(x, y0, thick, y1 - y0, 1.5, color);
                }
            }
            if self.impact.ny.abs() > 0.1 {
                let y = if self.impact.ny > 0.0 { 0.0 } else { (sh - thick).max(0.0) };
                let x0 = (self.impact.wall_x - half_len).max(0.0);
                let x1 = (self.impact.wall_x + half_len).min(sw);
                if x1 > x0 {
                    ui.plugin_fill_rect(x0, y, x1 - x0, thick, 1.5, color);
                }
            }
        }

        // 3. Draw `uipod_logo.svg` in active 4-shade style with `90 ms` subtle impact squash
        let sp = self.sprite();
        let w_l = sp.width as f32;
        let h_l = sp.height as f32;
        let (draw_x, draw_y, draw_w, draw_h) = if self.impact.squash_rem_ms > 0.0 {
            let u = (self.impact.squash_rem_ms / BOUNCE_SPEC.squash_duration_ms).clamp(0.0, 1.0);
            let sq = (u * PI).sin() * BOUNCE_SPEC.squash_max_frac * self.impact.bass_strength;
            let hit_x = self.impact.nx.abs() > 0.1;
            let hit_y = self.impact.ny.abs() > 0.1;
            let (dw, dh) = match (hit_x, hit_y) {
                (true, false) => (w_l * (1.0 - sq), h_l * (1.0 + sq * BOUNCE_SPEC.squash_ortho_scale)),
                (false, true) => (w_l * (1.0 + sq * BOUNCE_SPEC.squash_ortho_scale), h_l * (1.0 - sq)),
                _ => (w_l * (1.0 - sq * 0.8), h_l * (1.0 - sq * 0.8)),
            };
            let dx = if hit_x {
                if self.impact.nx > 0.0 { 0.0 } else { sw - dw }
            } else {
                self.pos.0 + (w_l - dw) * 0.5
            };
            let dy = if hit_y {
                if self.impact.ny > 0.0 { 0.0 } else { sh - dh }
            } else {
                self.pos.1 + (h_l - dh) * 0.5
            };
            (dx.round(), dy.round(), dw.round().max(1.0), dh.round().max(1.0))
        } else {
            (self.pos.0.round(), self.pos.1.round(), w_l, h_l)
        };

        let key = TEX_NAMESPACE ^ self.cached_theme_hash.rotate_left(11) ^ ((self.style_idx & 3) as u64);
        ui.plugin_draw_rgba_image(
            key,
            sp.width,
            sp.height,
            &self.styles_rgba[self.style_idx & 3],
            draw_x,
            draw_y,
            draw_w,
            draw_h,
            0.0,
        );

        ui.present_fbo_fade_rgb(win_w, win_h, fade, fade_bg_rgb);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uipod_logo_svg_tight_ink_trim_interior_cutouts_and_4_shade_style_contrast() {
        let bank = bounce_logo_bank();
        assert_eq!(bank.parsed.view_box[0], 0.0);
        assert_eq!(bank.parsed.view_box[1], 0.0);
        assert!((bank.parsed.view_box[2] - 90.0).abs() < 1e-3);
        assert!((bank.parsed.view_box[3] - 56.786).abs() < 1e-3);
        assert_eq!(bank.parsed.subpath_count, 9);

        for (style_i, sp) in bank.styles.iter().enumerate() {
            assert_eq!(sp.width, BOUNCE_SPEC.logo_w, "style {style_i} width");
            assert!(sp.height >= 120, "style {style_i} height={}", sp.height);
            assert!(
                sp.interior_hole_subpixels > 0,
                "uipod_logo.svg wordmark bowls must classify as InteriorHole"
            );
            assert!(
                sp.has_tight_ink_edges(),
                "style {style_i} ({}x{}) has non-zero dead border air-gap!",
                sp.width,
                sp.height
            );
        }

        let theme = ThemeColors::default();
        let mut viz = BounceVisualizer::new(42);
        viz.ensure_theme(theme);

        let valid = [
            rgb_to_rgba(theme.bg_rgb, 255),
            rgb_to_rgba(theme.fg1_rgb, 255),
            rgb_to_rgba(theme.fg2_rgb, 255),
            rgb_to_rgba(theme.fg_rgb, 255),
        ];
        for s in 0..4 {
            let buf = viz.style_rgba(s);
            assert!(!buf.is_empty());
            for px in buf.chunks_exact(4) {
                if px[3] == 0 {
                    assert_eq!(px, &[0, 0, 0, 0]);
                } else {
                    assert!(valid.contains(&[px[0], px[1], px[2], px[3]]));
                }
            }
            for other in (s + 1)..4 {
                assert_ne!(buf, viz.style_rgba(other), "styles {s} and {other} must be distinct");
            }
        }
    }

    #[test]
    fn beat_locked_straight_line_collinearity_beat_accuracy_style_rotation_and_paused_fallback() {
        let mut viz = BounceVisualizer::new(2026_12_01);
        let beatgrid = BounceBeatGrid {
            track_key_hash: 0x1200_BEEF_CAFE_0001,
            bpm: 120.0, // 500.0 ms per beat
            bpm_confidence: 0.96,
            first_beat_offset_ms: 0,
        };

        let dt_ms = 16u32;
        let dt_sec = 0.016f32;
        let total_steps = 10_000 / dt_ms;
        let mut playhead_ms = 0u32;
        let mut current_leg_pts: Vec<(f32, f32)> = vec![viz.pos];
        let mut bounce_count = 0usize;

        for _ in 0..total_steps {
            playhead_ms += dt_ms;
            let prev_style = viz.style_idx;
            let audio = BounceAudioFrame {
                playing: true,
                playhead_ms,
                bass_energy: 0.65,
                kick_impulse: if playhead_ms % 500 < 32 { 0.9 } else { 0.0 },
                live_bpm: 120.0,
                beat_flags: if playhead_ms % 500 < 16 { 1 } else { 0 },
                beatgrid: Some(beatgrid),
            };
            viz.step(dt_sec, audio, 1024.0, 768.0);
            current_leg_pts.push(viz.pos);

            if viz.bounced_on_last_step() {
                bounce_count += 1;
                // 1. Style strictly rotates (`next_style != prev_style`)
                assert_ne!(viz.style_idx, prev_style, "style must rotate on bounce #{bounce_count}");

                // 2. Arrival within ±16 ms of a 500 ms beatgrid timestamp
                let rem = (playhead_ms as f64) % 500.0;
                let beat_err_ms = rem.min(500.0 - rem);
                assert!(
                    beat_err_ms <= 16.0,
                    "bounce #{bounce_count} at {playhead_ms}ms missed beatgrid by {beat_err_ms:.2}ms"
                );

                // 3. Visible logo ink touches `x = 0`, `x = 1024 - W_L`, `y = 0`, or `y = 768 - H_L`
                let (min_x, max_x, min_y, max_y) = viz.playfield_bounds(1024.0, 768.0);
                let on_wall = (viz.pos.0 - min_x).abs() <= 1.0
                    || (viz.pos.0 - max_x).abs() <= 1.0
                    || (viz.pos.1 - min_y).abs() <= 1.0
                    || (viz.pos.1 - max_y).abs() <= 1.0;
                assert!(on_wall, "bounce pos {:?} not touching border", viz.pos);

                // 4. Straight-line flight (`collinearity < 1e-4`)
                let p0 = current_leg_pts[0];
                let p1 = *current_leg_pts.last().unwrap();
                let seg_dx = p1.0 - p0.0;
                let seg_dy = p1.1 - p0.1;
                let seg_len = seg_dx.hypot(seg_dy);
                assert!(seg_len > 20.0);
                for &pt in &current_leg_pts[1..current_leg_pts.len() - 1] {
                    let cross = (pt.0 - p0.0) * seg_dy - (pt.1 - p0.1) * seg_dx;
                    let norm_collinearity = cross.abs() / (seg_len * seg_len);
                    assert!(
                        norm_collinearity < 1e-4,
                        "mid-flight curving detected: collinearity={norm_collinearity:.6e}"
                    );
                }

                current_leg_pts.clear();
                current_leg_pts.push(viz.pos);
            }
        }
        assert!(bounce_count >= 4, "expected >= 4 bounces over 10s, got {bounce_count}");

        // 5. Exact corner impact triggers 4-shade corner ripple & flips both direction signs
        let (_, max_x, _, max_y) = viz.playfield_bounds(1024.0, 768.0);
        viz.pos = (max_x - 150.0, max_y - 110.0);
        viz.dir_signs = (1.0, 1.0);
        viz.last_audio_ms = playhead_ms as f64;
        viz.arm_exact_corner_flight(playhead_ms as f64, (playhead_ms + 1000) as f64, 1024.0, 768.0);
        while viz.corner_hits == 0 {
            playhead_ms += 16;
            viz.step(
                dt_sec,
                BounceAudioFrame {
                    playing: true,
                    playhead_ms,
                    bass_energy: 0.8,
                    kick_impulse: 0.8,
                    live_bpm: 120.0,
                    beat_flags: 0,
                    beatgrid: Some(beatgrid),
                },
                1024.0,
                768.0,
            );
        }
        assert!(viz.is_shockwave_active());
        assert_eq!(viz.dir_signs, (-1.0, -1.0));

        // 6. Paused / stopped fallback advances smoothly at classic 220 px/s
        let p_before = viz.pos;
        viz.step(0.1, BounceAudioFrame::default(), 1024.0, 768.0);
        let moved = (viz.pos.0 - p_before.0).hypot(viz.pos.1 - p_before.1);
        assert!((moved - 22.0).abs() <= 1.5, "expected ~22px in 0.1s at 220 px/s, got {moved}");
    }
}
