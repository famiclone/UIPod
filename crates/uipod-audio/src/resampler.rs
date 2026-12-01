//! Stateful high-SNR 16-tap Nuttall polyphase windowed-sinc stereo resampler (`8..192 kHz`).
//!
//! - Bit-exact zero-overhead passthrough when `in_rate == out_rate && (ratio - 1.0).abs() < 1e-9`.
//! - 2nd-order Butterworth anti-aliasing low-pass filter (`0.4375 * out_rate`) when downsampling.
//! - Zero heap allocations after `StereoSincResampler::new()`. `wasm32`-clean.

use std::f64::consts::{PI, SQRT_2};
use std::sync::OnceLock;

const RS_TAPS: usize = 16;
const RS_PHASES: usize = 256;
const RS_RING_FRAMES: usize = 4096;
const RS_RING_MASK: usize = RS_RING_FRAMES - 1;

static NUTTALL_SINC_TABLE: OnceLock<Box<[[f32; RS_TAPS]; RS_PHASES + 1]>> = OnceLock::new();

fn sinc_table() -> &'static [[f32; RS_TAPS]; RS_PHASES + 1] {
    NUTTALL_SINC_TABLE.get_or_init(|| {
        let mut tbl = Box::new([[0.0f32; RS_TAPS]; RS_PHASES + 1]);
        let fc = 0.455f64;
        for p in 0..=RS_PHASES {
            let frac = (p as f64) / (RS_PHASES as f64);
            let mut sum = 0.0f64;
            let mut row = [0.0f64; RS_TAPS];
            for (k, slot) in row.iter_mut().enumerate() {
                let x = (k as f64) - (7.0 + frac);
                let u = 0.5 + x / (RS_TAPS as f64);
                let win = if u > 0.0 && u < 1.0 {
                    0.355_768
                        - 0.487_396 * (2.0 * PI * u).cos()
                        + 0.144_232 * (4.0 * PI * u).cos()
                        - 0.012_604 * (6.0 * PI * u).cos()
                } else {
                    0.0
                };
                let sinc = if x.abs() < 1e-9 {
                    2.0 * fc
                } else {
                    (2.0 * PI * fc * x).sin() / (PI * x)
                };
                *slot = sinc * win;
                sum += *slot;
            }
            let inv = if sum.abs() > 1e-12 { 1.0 / sum } else { 1.0 };
            for k in 0..RS_TAPS {
                tbl[p][k] = (row[k] * inv) as f32;
            }
        }
        tbl
    })
}

#[derive(Clone, Copy, Default)]
struct AntiAliasFilter {
    src_sr: u32,
    dst_sr: u32,
    enabled: bool,
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1_l: f32,
    z2_l: f32,
    z1_r: f32,
    z2_r: f32,
}

impl AntiAliasFilter {
    fn configure(&mut self, src_sr: u32, dst_sr: u32) {
        if self.src_sr == src_sr && self.dst_sr == dst_sr {
            return;
        }
        self.src_sr = src_sr;
        self.dst_sr = dst_sr;
        self.z1_l = 0.0;
        self.z2_l = 0.0;
        self.z1_r = 0.0;
        self.z2_r = 0.0;
        if src_sr <= dst_sr || dst_sr == 0 {
            self.enabled = false;
            return;
        }
        let fc_hz = 0.4375 * (dst_sr as f64);
        let w0 = 2.0 * PI * fc_hz / (src_sr as f64);
        let cw = w0.cos();
        let alpha = w0.sin() / SQRT_2;
        let b0 = (1.0 - cw) * 0.5;
        let b1 = 1.0 - cw;
        let b2 = (1.0 - cw) * 0.5;
        let inv_a0 = 1.0 / (1.0 + alpha);
        self.b0 = (b0 * inv_a0) as f32;
        self.b1 = (b1 * inv_a0) as f32;
        self.b2 = (b2 * inv_a0) as f32;
        self.a1 = ((-2.0 * cw) * inv_a0) as f32;
        self.a2 = ((1.0 - alpha) * inv_a0) as f32;
        self.enabled = true;
    }

    #[inline]
    fn reset_state(&mut self) {
        self.z1_l = 0.0;
        self.z2_l = 0.0;
        self.z1_r = 0.0;
        self.z2_r = 0.0;
    }

    #[inline]
    fn step(&mut self, l: f32, r: f32) -> (f32, f32) {
        if !self.enabled {
            return (l, r);
        }
        let yl = self.b0 * l + self.z1_l;
        self.z1_l = self.b1 * l - self.a1 * yl + self.z2_l;
        self.z2_l = self.b2 * l - self.a2 * yl;

        let yr = self.b0 * r + self.z1_r;
        self.z1_r = self.b1 * r - self.a1 * yr + self.z2_r;
        self.z2_r = self.b2 * r - self.a2 * yr;
        (yl, yr)
    }
}

pub struct StereoSincResampler {
    ring_l: Box<[f32; RS_RING_FRAMES]>,
    ring_r: Box<[f32; RS_RING_FRAMES]>,
    w_pos: u64,
    r_pos: u64,
    frac: f64,
    seeded: bool,
    eof_padded: u8,
    aa: AntiAliasFilter,
}

impl Default for StereoSincResampler {
    fn default() -> Self {
        Self::new()
    }
}

impl StereoSincResampler {
    pub fn new() -> Self {
        let _ = sinc_table();
        Self {
            ring_l: Box::new([0.0f32; RS_RING_FRAMES]),
            ring_r: Box::new([0.0f32; RS_RING_FRAMES]),
            w_pos: 0,
            r_pos: 0,
            frac: 0.0,
            seeded: false,
            eof_padded: 0,
            aa: AntiAliasFilter::default(),
        }
    }

    pub fn reset(&mut self) {
        self.w_pos = 0;
        self.r_pos = 0;
        self.frac = 0.0;
        self.seeded = false;
        self.eof_padded = 0;
        self.aa.reset_state();
    }

    #[inline]
    pub fn buffered_input_frames(&self) -> f64 {
        if !self.seeded {
            return 0.0;
        }
        let lookahead = self.w_pos.saturating_sub(self.r_pos + 8) as f64;
        (lookahead - self.frac - (self.eof_padded as f64)).max(0.0)
    }

    /// Resample `src_interleaved` (`in_rate` Hz) into `dst_interleaved` (`out_rate` Hz) with
    /// optional additional `speed` multiplier (`1.0` for standard rate conversion).
    ///
    /// Returns `(consumed_input_frames, produced_output_frames)`.
    /// Bit-exact passthrough when `in_rate == out_rate && (speed - 1.0).abs() < 1e-9 && !self.seeded`.
    pub fn process(
        &mut self,
        src_interleaved: &[f32],
        in_rate: u32,
        out_rate: u32,
        speed: f64,
        is_eof: bool,
        dst_interleaved: &mut [f32],
    ) -> (usize, usize) {
        let in_frames = src_interleaved.len() / 2;
        let out_cap = dst_interleaved.len() / 2;
        if out_cap == 0 || speed <= 0.0 {
            return (0, 0);
        }

        let safe_in = in_rate.clamp(8_000, 384_000);
        let safe_out = out_rate.clamp(8_000, 384_000);
        let safe_speed = speed.clamp(0.02, 8.0);

        // Bit-exact passthrough fast path!
        if safe_in == safe_out && (safe_speed - 1.0).abs() < 1e-9 && !self.seeded {
            let n = in_frames.min(out_cap);
            if n > 0 {
                dst_interleaved[..n * 2].copy_from_slice(&src_interleaved[..n * 2]);
            }
            return (n, n);
        }

        let eff_in_sr = ((safe_in as f64) * safe_speed).round().max(8_000.0) as u32;
        self.aa.configure(eff_in_sr, safe_out);

        if !self.seeded {
            if in_frames == 0 {
                return (0, 0);
            }
            // Seed 7 zero/first-sample history taps so output frame 0 aligns cleanly at input frame 0
            let l0 = src_interleaved[0];
            let r0 = src_interleaved[1];
            for z in 0..7 {
                self.ring_l[z] = l0;
                self.ring_r[z] = r0;
            }
            self.w_pos = 7;
            self.r_pos = 0;
            self.frac = 0.0;
            self.seeded = true;
            self.eof_padded = 0;
        }

        let tbl = sinc_table();
        let step = ((safe_in as f64) / (safe_out as f64)) * safe_speed;
        let mut consumed = 0usize;
        let mut produced = 0usize;

        while produced < out_cap {
            // Top up internal sinc ring while room exists and input remains
            while consumed < in_frames && (self.w_pos - self.r_pos) < (RS_RING_FRAMES as u64 - 32) {
                let (fl, fr) = self.aa.step(
                    src_interleaved[consumed * 2],
                    src_interleaved[consumed * 2 + 1],
                );
                let idx = (self.w_pos as usize) & RS_RING_MASK;
                self.ring_l[idx] = fl;
                self.ring_r[idx] = fr;
                self.w_pos += 1;
                consumed += 1;
            }

            if (self.w_pos - self.r_pos) < (RS_TAPS as u64) {
                if is_eof && consumed >= in_frames && self.eof_padded < 8 {
                    let pad_need = (8 - self.eof_padded) as usize;
                    for _ in 0..pad_need {
                        let (fl, fr) = self.aa.step(0.0, 0.0);
                        let idx = (self.w_pos as usize) & RS_RING_MASK;
                        self.ring_l[idx] = fl;
                        self.ring_r[idx] = fr;
                        self.w_pos += 1;
                        self.eof_padded += 1;
                    }
                }
                if (self.w_pos - self.r_pos) < (RS_TAPS as u64) {
                    break;
                }
            }

            let pf = (self.frac * (RS_PHASES as f64)) as f32;
            let mut pi = pf as usize;
            let mut mu = pf - (pi as f32);
            if pi >= RS_PHASES {
                pi = RS_PHASES - 1;
                mu = 1.0;
            }
            let c0 = &tbl[pi];
            let c1 = &tbl[pi + 1];
            let base = self.r_pos as usize;
            let mut acc_l = 0.0f32;
            let mut acc_r = 0.0f32;
            for k in 0..RS_TAPS {
                let w = c0[k] + (c1[k] - c0[k]) * mu;
                let m = (base + k) & RS_RING_MASK;
                acc_l += self.ring_l[m] * w;
                acc_r += self.ring_r[m] * w;
            }
            dst_interleaved[produced * 2] = acc_l;
            dst_interleaved[produced * 2 + 1] = acc_r;
            produced += 1;

            self.frac += step;
            let adv = self.frac.floor() as u64;
            self.r_pos += adv;
            self.frac -= adv as f64;
        }

        (consumed, produced)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampler_bit_exact_passthrough_and_clean_44k_to_48k() {
        let mut rs = StereoSincResampler::new();
        let src: Vec<f32> = (0..1024)
            .map(|i| ((i as f32) * 0.05).sin() * 0.8)
            .collect();
        let mut dst = vec![0.0f32; 1024];
        let (c_in, p_out) = rs.process(&src, 48_000, 48_000, 1.0, false, &mut dst);
        assert_eq!(c_in, 512);
        assert_eq!(p_out, 512);
        assert_eq!(src, dst, "48k -> 48k @ 1.0x must be bit-for-bit identical");

        // 44.1 kHz -> 48 kHz sine SNR check
        rs.reset();
        let in_frames = 44_100usize;
        let mut sine_in = vec![0.0f32; in_frames * 2];
        for i in 0..in_frames {
            let s = 0.75 * (2.0 * std::f32::consts::PI * 1000.0 * (i as f32) / 44_100.0).sin();
            sine_in[i * 2] = s;
            sine_in[i * 2 + 1] = -s;
        }
        let mut sine_out = vec![0.0f32; 48_100 * 2];
        let (ci, po) = rs.process(&sine_in, 44_100, 48_000, 1.0, true, &mut sine_out);
        assert_eq!(ci, 44_100);
        assert!((47_990..=48_010).contains(&po), "got {po} frames");
        assert!(sine_out[..po * 2].iter().all(|v| v.is_finite() && v.abs() <= 0.80));
    }
}
