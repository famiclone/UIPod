//! Shared pure-Rust W3C SVG silhouette parser (`M/L/H/V/Q/T/C/S/A/Z`), `4x` supersampled
//! flood-fill region classifier (`Exterior` vs enclosed `InteriorHole`), outward stroke/halo
//! distance rasterizer, and dynamic 4-shade `PaletteRole` -> `RGBA8` resolver.
//!
//! Shared across board & card plugins (`chess`, `solitaire`, and `uipod-wasm`) with zero
//! runtime file I/O and zero external crate dependencies.

use std::collections::VecDeque;

use crate::puzzle_kit::rgb_to_rgba;
use crate::PluginTheme;

const SUPERSAMPLE: usize = 4;

/// Semantic 4-shade theme palette role resolved dynamically against [`PluginTheme`].
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteRole {
    Transparent = 0,
    FillBg = 1,    // PAL_BG    (`PluginTheme::bg`)
    FillLight = 2, // PAL_LIGHT (`PluginTheme::fg1`)
    FillDark = 3,  // PAL_DARK  (`PluginTheme::fg2`)
    FillFg = 4,    // PAL_FG    (`PluginTheme::fg`)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FillRule {
    NonZero,
    EvenOdd,
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubRegion {
    Empty = 0,
    Filled = 1,
    Exterior = 2,
    InteriorHole = 3,
}

#[derive(Clone, Copy, Debug)]
pub struct Seg {
    pub ax: f32,
    pub ay: f32,
    pub bx: f32,
    pub by: f32,
}

#[derive(Clone, Debug)]
pub struct ParsedSvgSilhouette {
    pub view_box: [f32; 4],
    pub fill_rule: FillRule,
    pub subpath_count: usize,
    pub bbox: [f32; 4], // [min_x, min_y, max_x, max_y]
    pub segs: Vec<Seg>,
}

/// Coordinate placement rule mapping SVG space into `sprite_dim x sprite_dim` pixel space.
#[derive(Clone, Copy, Debug)]
pub enum SvgAnchor {
    /// Center horizontally on `bbox` midpoint; anchor `bbox[3]` (bottom) to `baseline_y`.
    Baseline { baseline_y: f32 },
    /// Center `(origin_x, origin_y)` (e.g. `viewBox` midpoint) onto `(sprite_dim/2, sprite_dim/2)`.
    Center { origin_x: f32, origin_y: f32 },
}

/// Geometry and outward contour/halo parameters for dual-polarity 4-shade rasterization.
#[derive(Clone, Copy, Debug)]
pub struct SvgPolaritySpec {
    pub sprite_dim: u32,
    pub scale: f32,
    pub anchor: SvgAnchor,
    /// Outer `PAL_BG` guard halo radius (in pixels) around the Solid ("Black") variant (`0.0` = none).
    pub solid_halo_px: f32,
    /// Outward stroke radii `[fg_end, dark_end, light_end]` (in pixels) around the Hollow ("White"/"Red") variant.
    pub hollow_outline_px: [f32; 3],
}

pub struct DualPolarityRaster {
    /// Background-filled (`PAL_BG`) interior + outward `PAL_FG` contour (e.g. White chess pieces, Red card suits).
    pub hollow: Vec<PaletteRole>,
    /// Foreground-filled (`PAL_FG`) interior + optional `PAL_BG` separation halo (e.g. Black chess pieces, Black card suits).
    pub solid: Vec<PaletteRole>,
    /// Count of enclosed `SubRegion::InteriorHole` `4x` subpixels inside the silhouette.
    pub interior_hole_subpixels: usize,
}

/// Resolves cached semantic [`PaletteRole`] codes into an `RGBA8` buffer for active `theme`.
pub fn resolve_roles_rgba(roles: &[PaletteRole], theme: PluginTheme, out_rgba: &mut [u8]) {
    debug_assert_eq!(out_rgba.len(), roles.len() * 4);
    let lut: [[u8; 4]; 5] = [
        [0, 0, 0, 0],
        rgb_to_rgba(theme.bg, 255),
        rgb_to_rgba(theme.fg1, 255),
        rgb_to_rgba(theme.fg2, 255),
        rgb_to_rgba(theme.fg, 255),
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

#[derive(Clone, Copy, Debug)]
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

pub fn parse_svg_silhouette(svg: &str) -> ParsedSvgSilhouette {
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
        .unwrap_or([0.0, 0.0, 24.0, 24.0]);

    let fill_rule = match extract_attr(svg, "fill-rule") {
        Some(v) if v.eq_ignore_ascii_case("evenodd") => FillRule::EvenOdd,
        _ => FillRule::NonZero,
    };

    // Optional group-level transform (`<g transform="...">`)
    let group_xform = svg
        .find("<g")
        .and_then(|gi| {
            let after_g = &svg[gi..];
            let end_g = after_g.find('>')?;
            extract_attr(&after_g[..=end_g], "transform").map(parse_svg_transform)
        })
        .unwrap_or(Affine2D::IDENTITY);

    let mut segs = Vec::with_capacity(192);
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

    ParsedSvgSilhouette {
        view_box,
        fill_rule,
        subpath_count,
        bbox: [min_x, min_y, max_x, max_y],
        segs,
    }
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

    /// Parses a single W3C SVG arc flag (`'0'` or `'1'`), supporting packed flag tokens.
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

    /// Parses one W3C SVG floating-point token (handling packed tokens like `q.35.35.363.825`
    /// and `m8.713-14.288`).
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
        let token = std::str::from_utf8(&self.bytes[start..self.pos]).ok()?;
        token.parse::<f32>().ok()
    }
}

fn push_line(out: &mut Vec<Seg>, a: (f32, f32), b: (f32, f32)) {
    if (a.0 - b.0).abs() > 1e-6 || (a.1 - b.1).abs() > 1e-6 {
        out.push(Seg {
            ax: a.0,
            ay: a.1,
            bx: b.0,
            by: b.1,
        });
    }
}

fn flatten_quad(out: &mut Vec<Seg>, p0: (f32, f32), c: (f32, f32), p1: (f32, f32)) {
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
    out: &mut Vec<Seg>,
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

/// W3C SVG 1.1 F.6.5 / F.6.6 endpoint-to-center elliptical arc flattener.
#[allow(clippy::too_many_arguments)]
fn flatten_arc(
    out: &mut Vec<Seg>,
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

fn parse_svg_path_d(d: &str, out: &mut Vec<Seg>) -> usize {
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
                cur = if is_rel {
                    (cur.0 + x, cur.1 + y)
                } else {
                    (x, y)
                };
                sub_start = cur;
                in_subpath = true;
                subpaths += 1;
                last_quad_ctrl = None;
                last_cubic_ctrl = None;
                while sc.peek_is_number() {
                    let Some(lx) = sc.next_f32() else { break };
                    let Some(ly) = sc.next_f32() else { break };
                    let next = if is_rel {
                        (cur.0 + lx, cur.1 + ly)
                    } else {
                        (lx, ly)
                    };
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
                    let next = if is_rel {
                        (cur.0 + x, cur.1 + y)
                    } else {
                        (x, y)
                    };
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
                    let c = if is_rel {
                        (cur.0 + x1, cur.1 + y1)
                    } else {
                        (x1, y1)
                    };
                    let next = if is_rel {
                        (cur.0 + x, cur.1 + y)
                    } else {
                        (x, y)
                    };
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
                    let next = if is_rel {
                        (cur.0 + x, cur.1 + y)
                    } else {
                        (x, y)
                    };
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
                    let c1 = if is_rel {
                        (cur.0 + x1, cur.1 + y1)
                    } else {
                        (x1, y1)
                    };
                    let c2 = if is_rel {
                        (cur.0 + x2, cur.1 + y2)
                    } else {
                        (x2, y2)
                    };
                    let next = if is_rel {
                        (cur.0 + x, cur.1 + y)
                    } else {
                        (x, y)
                    };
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
                    let c2 = if is_rel {
                        (cur.0 + x2, cur.1 + y2)
                    } else {
                        (x2, y2)
                    };
                    let next = if is_rel {
                        (cur.0 + x, cur.1 + y)
                    } else {
                        (x, y)
                    };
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
                    let Some(large_arc) = sc.next_flag() else {
                        break;
                    };
                    let Some(sweep) = sc.next_flag() else { break };
                    let Some(x) = sc.next_f32() else { break };
                    let Some(y) = sc.next_f32() else { break };
                    let next = if is_rel {
                        (cur.0 + x, cur.1 + y)
                    } else {
                        (x, y)
                    };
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

#[inline]
fn point_in_segs(px: f32, py: f32, segs: &[Seg], fill_rule: FillRule) -> bool {
    let mut winding = 0i32;
    for s in segs {
        if s.ay <= py && s.by > py {
            let x_int = s.ax + (py - s.ay) * (s.bx - s.ax) / (s.by - s.ay);
            if x_int > px {
                winding += 1;
            }
        } else if s.ay > py && s.by <= py {
            let x_int = s.ax + (py - s.ay) * (s.bx - s.ax) / (s.by - s.ay);
            if x_int > px {
                winding -= 1;
            }
        }
    }
    match fill_rule {
        FillRule::NonZero => winding != 0,
        FillRule::EvenOdd => (winding & 1) != 0,
    }
}

#[inline]
fn point_seg_dist_sq(px: f32, py: f32, s: &Seg) -> f32 {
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

/// Rasterizes an SVG silhouette at `4x` supersampling into paired `Hollow` (`PAL_BG` body +
/// outward `PAL_FG` contour) and `Solid` (`PAL_FG` body + optional `PAL_BG` separation halo)
/// [`PaletteRole`] grids of size `spec.sprite_dim * spec.sprite_dim`.
pub fn rasterize_svg_dual_polarity(
    svg: &ParsedSvgSilhouette,
    spec: &SvgPolaritySpec,
) -> DualPolarityRaster {
    let dim = spec.sprite_dim as usize;
    let hi_dim = dim * SUPERSAMPLE;
    let center_px = (spec.sprite_dim as f32) * 0.5;

    let xform_segs: Vec<Seg> = match spec.anchor {
        SvgAnchor::Baseline { baseline_y } => {
            let cx_svg = (svg.bbox[0] + svg.bbox[2]) * 0.5;
            let base_svg = svg.bbox[3];
            svg.segs
                .iter()
                .map(|s| Seg {
                    ax: center_px + (s.ax - cx_svg) * spec.scale,
                    ay: baseline_y - (base_svg - s.ay) * spec.scale,
                    bx: center_px + (s.bx - cx_svg) * spec.scale,
                    by: baseline_y - (base_svg - s.by) * spec.scale,
                })
                .collect()
        }
        SvgAnchor::Center { origin_x, origin_y } => svg
            .segs
            .iter()
            .map(|s| Seg {
                ax: center_px + (s.ax - origin_x) * spec.scale,
                ay: center_px + (s.ay - origin_y) * spec.scale,
                bx: center_px + (s.bx - origin_x) * spec.scale,
                by: center_px + (s.by - origin_y) * spec.scale,
            })
            .collect(),
    };

    // 1. 4x supersampled silhouette coverage
    let mut sub = vec![SubRegion::Empty; hi_dim * hi_dim];
    let inv_ss = 1.0 / (SUPERSAMPLE as f32);
    for iy in 0..hi_dim {
        let sy = (iy as f32 + 0.5) * inv_ss;
        for ix in 0..hi_dim {
            let sx = (ix as f32 + 0.5) * inv_ss;
            if point_in_segs(sx, sy, &xform_segs, svg.fill_rule) {
                sub[iy * hi_dim + ix] = SubRegion::Filled;
            }
        }
    }

    // 2. Flood-fill empty (`alpha == 0`) subpixels starting from `(0, 0)` and outer border
    //    to separate `Exterior` background from enclosed `InteriorHole` cutouts.
    let mut queue = VecDeque::with_capacity(hi_dim * 4);
    let seed_if_empty =
        |ix: usize, iy: usize, sub: &mut [SubRegion], q: &mut VecDeque<(usize, usize)>| {
            let idx = iy * hi_dim + ix;
            if sub[idx] == SubRegion::Empty {
                sub[idx] = SubRegion::Exterior;
                q.push_back((ix, iy));
            }
        };
    if hi_dim > 0 {
        seed_if_empty(0, 0, &mut sub, &mut queue);
        for i in 0..hi_dim {
            seed_if_empty(i, 0, &mut sub, &mut queue);
            seed_if_empty(i, hi_dim - 1, &mut sub, &mut queue);
            seed_if_empty(0, i, &mut sub, &mut queue);
            seed_if_empty(hi_dim - 1, i, &mut sub, &mut queue);
        }
    }

    while let Some((x, y)) = queue.pop_front() {
        if x > 0 {
            seed_if_empty(x - 1, y, &mut sub, &mut queue);
        }
        if x + 1 < hi_dim {
            seed_if_empty(x + 1, y, &mut sub, &mut queue);
        }
        if y > 0 {
            seed_if_empty(x, y - 1, &mut sub, &mut queue);
        }
        if y + 1 < hi_dim {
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

    // 3. Classify each output pixel into dynamic 4-shade `PaletteRole` codes
    let mut hollow = vec![PaletteRole::Transparent; dim * dim];
    let mut solid = vec![PaletteRole::Transparent; dim * dim];
    let [fg_end, dark_end, light_end] = spec.hollow_outline_px;

    for py in 0..dim {
        for px in 0..dim {
            let mut body_cnt = 0u8;
            let mut hole_cnt = 0u8;
            let mut ext_cnt = 0u8;
            for sy in 0..SUPERSAMPLE {
                let row = (py * SUPERSAMPLE + sy) * hi_dim + px * SUPERSAMPLE;
                for sx in 0..SUPERSAMPLE {
                    match sub[row + sx] {
                        SubRegion::Filled => body_cnt += 1,
                        SubRegion::InteriorHole => hole_cnt += 1,
                        _ => ext_cnt += 1,
                    }
                }
            }

            let idx = py * dim + px;
            if hole_cnt > 0 && hole_cnt >= ext_cnt {
                // Enclosed `InteriorHole` cutout:
                // - Solid -> opaque `PAL_BG`
                // - Hollow -> inverted `PAL_FG`
                solid[idx] = match hole_cnt {
                    9..=16 => PaletteRole::FillBg,
                    5..=8 => PaletteRole::FillLight,
                    2..=4 => PaletteRole::FillDark,
                    _ => PaletteRole::FillFg,
                };
                hollow[idx] = match hole_cnt {
                    9..=16 => PaletteRole::FillFg,
                    5..=8 => PaletteRole::FillDark,
                    2..=4 => PaletteRole::FillLight,
                    _ => PaletteRole::FillBg,
                };
            } else if body_cnt > 0 {
                // Silhouette body + 4-shade curved-edge transition:
                // - Solid -> `PAL_FG` body transitioning smoothly into `PAL_BG` halo (or transparent edge)
                // - Hollow -> full-thickness `PAL_BG` body (never eroding thin features or small pips!)
                //   transitioning smoothly into the outward `PAL_FG` outline
                solid[idx] = if spec.solid_halo_px > 0.0 {
                    match body_cnt {
                        13..=16 => PaletteRole::FillFg,
                        8..=12 => PaletteRole::FillDark,
                        4..=7 => PaletteRole::FillLight,
                        _ => PaletteRole::FillBg,
                    }
                } else {
                    match body_cnt {
                        12..=16 => PaletteRole::FillFg,
                        7..=11 => PaletteRole::FillDark,
                        3..=6 => PaletteRole::FillLight,
                        _ => PaletteRole::Transparent,
                    }
                };
                hollow[idx] = match body_cnt {
                    10..=16 => PaletteRole::FillBg,
                    7..=9 => PaletteRole::FillLight,
                    3..=6 => PaletteRole::FillDark,
                    _ => PaletteRole::FillFg,
                };
            } else {
                let cx = px as f32 + 0.5;
                let cy = py as f32 + 0.5;
                let mut min_d2 = f32::INFINITY;
                for s in &xform_segs {
                    let d2 = point_seg_dist_sq(cx, cy, s);
                    if d2 < min_d2 {
                        min_d2 = d2;
                    }
                }
                let d_ext = min_d2.sqrt();

                solid[idx] = if spec.solid_halo_px > 0.0 && d_ext <= spec.solid_halo_px {
                    PaletteRole::FillBg
                } else {
                    PaletteRole::Transparent
                };

                hollow[idx] = if d_ext <= fg_end {
                    PaletteRole::FillFg
                } else if d_ext <= dark_end {
                    PaletteRole::FillDark
                } else if d_ext <= light_end {
                    PaletteRole::FillLight
                } else {
                    PaletteRole::Transparent
                };
            }
        }
    }

    DualPolarityRaster {
        hollow,
        solid,
        interior_hole_subpixels,
    }
}

/// Tightly cropped semantic [`PaletteRole`] sprite with zero transparent outer border margins.
#[derive(Clone, Debug)]
pub struct TrimmedRoleSprite {
    pub width: u32,
    pub height: u32,
    pub roles: Vec<PaletteRole>,
    pub interior_hole_subpixels: usize,
}

impl TrimmedRoleSprite {
    /// Checks that all 4 outer edges (`top`, `bottom`, `left`, `right`) contain at least one
    /// non-`Transparent` pixel (guaranteeing zero invisible `viewBox` air-gap on wall contact).
    pub fn has_tight_ink_edges(&self) -> bool {
        let w = self.width as usize;
        let h = self.height as usize;
        if w == 0 || h == 0 || self.roles.len() != w * h {
            return false;
        }
        let top = (0..w).any(|x| self.roles[x] != PaletteRole::Transparent);
        let bottom = (0..w).any(|x| self.roles[(h - 1) * w + x] != PaletteRole::Transparent);
        let left = (0..h).any(|y| self.roles[y * w] != PaletteRole::Transparent);
        let right = (0..h).any(|y| self.roles[y * w + (w - 1)] != PaletteRole::Transparent);
        top && bottom && left && right
    }
}

/// Complete 4-style "DVD Bounce" sprite sheet + sparse 4-shade Bayer echo mask for one logo size.
#[derive(Clone, Debug)]
pub struct BounceLogoSprites {
    pub styles: [TrimmedRoleSprite; 4],
    pub echo_mask: TrimmedRoleSprite,
}

fn crop_roles_to_ink(
    src: &[PaletteRole],
    src_w: usize,
    src_h: usize,
    interior_hole_subpixels: usize,
) -> TrimmedRoleSprite {
    let mut min_x = src_w;
    let mut min_y = src_h;
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    let mut any = false;
    for y in 0..src_h {
        let row = y * src_w;
        for x in 0..src_w {
            if src[row + x] != PaletteRole::Transparent {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
                any = true;
            }
        }
    }
    if !any {
        return TrimmedRoleSprite {
            width: 1,
            height: 1,
            roles: vec![PaletteRole::FillFg],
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
    TrimmedRoleSprite {
        width: out_w as u32,
        height: out_h as u32,
        roles: out,
        interior_hole_subpixels,
    }
}

/// Rasterizes an SVG silhouette at `4x` supersampling into 4 distinct high-contrast 4-shade
/// bounce styles (`0 = Solid Foreground`, `1 = Hollow Outlined`, `2 = Dark Tone + Crisp Rim`,
/// `3 = Ordered Dither / Light Metallic`), preserving exact aspect ratio and cropping transparent
/// `viewBox` / scratch margins to the exact visible ink bounding box `(W_L, H_L)`.
pub fn rasterize_svg_bounce_styles(svg: &ParsedSvgSilhouette, target_w: u32) -> BounceLogoSprites {
    const BAYER_METALLIC_2X2: [[PaletteRole; 2]; 2] = [
        [PaletteRole::FillLight, PaletteRole::FillBg],
        [PaletteRole::FillDark, PaletteRole::FillLight],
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
    let mut built: Vec<TrimmedRoleSprite> = Vec::with_capacity(4);

    for (style_idx, &r_out) in out_radii.iter().enumerate() {
        let body_w = ((target_w as f32) - 2.0 * r_out).max(4.0);
        let body_h = ((target_h as f32) - 2.0 * r_out).max(4.0);
        let scale_x = body_w / svg_w;
        let scale_y = body_h / svg_h;
        let ox = (pad as f32) + r_out;
        let oy = (pad as f32) + r_out;

        let xform_segs: Vec<Seg> = svg
            .segs
            .iter()
            .map(|s| Seg {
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
                    FillRule::NonZero => total_w != 0,
                    FillRule::EvenOdd => (total_w & 1) != 0,
                };
                if inside {
                    sub[row + ix] = SubRegion::Filled;
                }
            }
        }

        // Border flood-fill from `(0, 0)` and outer perimeter to separate `Exterior` from `InteriorHole`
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

        let mut grid = vec![PaletteRole::Transparent; sw * sh];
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
                    // Style 0: Solid Foreground (`PAL_FG` body + `PAL_BG` interior cutouts + `PAL_DARK` AA edge)
                    0 => {
                        if hole_cnt > 0 && hole_cnt >= ext_cnt {
                            match hole_cnt {
                                9..=16 => PaletteRole::FillBg,
                                5..=8 => PaletteRole::FillLight,
                                _ => PaletteRole::FillDark,
                            }
                        } else if body_cnt > 0 {
                            match body_cnt {
                                11..=16 => PaletteRole::FillFg,
                                5..=10 => PaletteRole::FillDark,
                                2..=4 => PaletteRole::FillLight,
                                _ => {
                                    if hole_cnt > 0 {
                                        PaletteRole::FillDark
                                    } else {
                                        PaletteRole::Transparent
                                    }
                                }
                            }
                        } else {
                            PaletteRole::Transparent
                        }
                    }
                    // Style 1: Hollow Outlined (`PAL_BG` body + bold `2.5px` `PAL_FG` outer contour & `PAL_FG` cutout strokes)
                    1 => {
                        if hole_cnt > 0 && hole_cnt >= ext_cnt {
                            match hole_cnt {
                                9..=16 => PaletteRole::FillFg,
                                5..=8 => PaletteRole::FillDark,
                                2..=4 => PaletteRole::FillLight,
                                _ => PaletteRole::FillBg,
                            }
                        } else if body_cnt > 0 {
                            match body_cnt {
                                10..=16 => PaletteRole::FillBg,
                                6..=9 => PaletteRole::FillLight,
                                3..=5 => PaletteRole::FillDark,
                                _ => PaletteRole::FillFg,
                            }
                        } else if d_seg <= 2.1 {
                            PaletteRole::FillFg
                        } else if d_seg <= 2.5 {
                            PaletteRole::FillDark
                        } else {
                            PaletteRole::Transparent
                        }
                    }
                    // Style 2: Dark Tone + Crisp Rim (`PAL_DARK` body + `1.5px` `PAL_FG` rim + `PAL_BG` cutouts)
                    2 => {
                        if hole_cnt > 0 && hole_cnt >= ext_cnt {
                            match hole_cnt {
                                9..=16 => PaletteRole::FillBg,
                                5..=8 => PaletteRole::FillLight,
                                _ => PaletteRole::FillFg,
                            }
                        } else if body_cnt > 0 {
                            if d_seg <= 0.75 || body_cnt <= 5 {
                                PaletteRole::FillFg
                            } else {
                                PaletteRole::FillDark
                            }
                        } else if d_seg <= 1.25 {
                            PaletteRole::FillFg
                        } else if d_seg <= 1.5 {
                            PaletteRole::FillDark
                        } else {
                            PaletteRole::Transparent
                        }
                    }
                    // Style 3: Ordered Dither / Light Metallic (`2x2` Bayer body + `2px` `PAL_FG` contour + `PAL_BG` interior highlights)
                    _ => {
                        if hole_cnt > 0 && hole_cnt >= ext_cnt {
                            if hole_cnt >= 8 {
                                PaletteRole::FillBg
                            } else {
                                PaletteRole::FillFg
                            }
                        } else if body_cnt > 0 {
                            if d_seg <= 0.85 || body_cnt <= 4 {
                                PaletteRole::FillFg
                            } else {
                                BAYER_METALLIC_2X2[py & 1][px & 1]
                            }
                        } else if d_seg <= 1.65 {
                            PaletteRole::FillFg
                        } else if d_seg <= 2.0 {
                            PaletteRole::FillDark
                        } else {
                            PaletteRole::Transparent
                        }
                    }
                };
                grid[py * sw + px] = role;
            }
        }

        built.push(crop_roles_to_ink(&grid, sw, sh, interior_hole_subpixels));
    }

    // Build sparse 2x2 Bayer `PAL_LIGHT` echo mask matching `Style 0`'s exact trimmed bounds
    let s0 = &built[0];
    let ew = s0.width as usize;
    let eh = s0.height as usize;
    let mut echo_roles = vec![PaletteRole::Transparent; ew * eh];
    for y in 0..eh {
        for x in 0..ew {
            let idx = y * ew + x;
            let is_body = matches!(s0.roles[idx], PaletteRole::FillFg | PaletteRole::FillDark);
            if is_body && ((x & 1) == 0) && ((y & 1) == 0) {
                echo_roles[idx] = PaletteRole::FillLight;
            }
        }
    }
    let echo_mask = TrimmedRoleSprite {
        width: s0.width,
        height: s0.height,
        roles: echo_roles,
        interior_hole_subpixels: s0.interior_hole_subpixels,
    };

    let mut it = built.into_iter();
    BounceLogoSprites {
        styles: [
            it.next().unwrap(),
            it.next().unwrap(),
            it.next().unwrap(),
            it.next().unwrap(),
        ],
        echo_mask,
    }
}
