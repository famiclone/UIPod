//! Master `fx_enabled` bypass gate + Fractional/Varispeed `Speed` processor (`1.0x .. 1/16x`)
//! + Pre-allocated Studio FX rack (`Chorus` -> `Flanger` -> `Delay` -> `Reverb`).
//!
//! Zero heap allocations after `StudioFxRack::new()` / `VarispeedProcessor::new()`. `wasm32`-clean.

use std::f32::consts::PI;

use uipod_core::config::DspConfig;

const CHORUS_RING_FRAMES: usize = 8192;
const CHORUS_RING_MASK: usize = CHORUS_RING_FRAMES - 1;
const FLANGER_RING_FRAMES: usize = 4096;
const FLANGER_RING_MASK: usize = FLANGER_RING_FRAMES - 1;
const DELAY_RING_FRAMES: usize = 262_144;
const DELAY_RING_MASK: usize = DELAY_RING_FRAMES - 1;
const PREDELAY_RING_FRAMES: usize = 32_768;
const PREDELAY_RING_MASK: usize = PREDELAY_RING_FRAMES - 1;

const REV_NUM_COMBS: usize = 8;
const REV_NUM_ALLPASS: usize = 4;
const REV_COMB_CAP: usize = 8192;
const REV_ALLPASS_CAP: usize = 4096;
const REV_COMB_BASE: [u16; REV_NUM_COMBS] = [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617];
const REV_ALLPASS_BASE: [u16; REV_NUM_ALLPASS] = [556, 441, 341, 225];
const REV_STEREO_SPREAD_44K: f32 = 23.0;

const VARISPEED_RING_FRAMES: usize = 4096;
const VARISPEED_RING_MASK: usize = VARISPEED_RING_FRAMES - 1;

/// Exact rational varispeed multiplier for `DspConfig::speed_permille` (`FX_SPEED_STEPS`).
/// Returns `1.0` whenever `!fx_enabled`.
#[inline]
pub fn effective_speed_ratio(fx_enabled: bool, speed_permille: u16) -> f64 {
    if !fx_enabled || speed_permille == 0 || speed_permille == 1000 {
        return 1.0;
    }
    match speed_permille {
        62 => 1.0 / 16.0,
        83 => 1.0 / 12.0,
        125 => 0.125,
        167 => 1.0 / 6.0,
        250 => 0.25,
        333 => 1.0 / 3.0,
        500 => 0.5,
        650 => 0.65,
        750 => 0.75,
        850 => 0.85,
        1150 => 1.15,
        1250 => 1.25,
        1500 => 1.5,
        other => (other.clamp(62, 2000) as f64) / 1000.0,
    }
}

#[inline]
pub(crate) fn fast_sin2pi(ph: f32) -> f32 {
    let mut u = ph - (ph as i32 as f32);
    if u < 0.0 {
        u += 1.0;
    }
    let mut sign = 1.0f32;
    if u >= 0.5 {
        u -= 0.5;
        sign = -1.0;
    }
    let t = u * 4.0 - 1.0;
    let p = (1.0 - t * t) * sign;
    p * (0.775 + 0.225 * p.abs())
}

#[inline]
pub(crate) fn gb_pade_tanh(x: f32) -> f32 {
    if x > 3.2 {
        return 1.0;
    }
    if x < -3.2 {
        return -1.0;
    }
    let x2 = x * x;
    x * (27.0 + x2) / (27.0 + 9.0 * x2)
}

#[inline]
fn sample_pow2_ring_linear(ring: &[f32], mask: usize, wp: usize, age: f32) -> f32 {
    let max_age = (mask.saturating_sub(3)) as f32;
    let clamped = age.clamp(0.0, max_age);
    let ia = clamped as usize;
    let frac = clamped - (ia as f32);
    let i0 = wp.wrapping_sub(1 + ia) & mask;
    let i1 = i0.wrapping_sub(1) & mask;
    ring[i0] + (ring[i1] - ring[i0]) * frac
}

#[inline]
fn clamp01f(pct: u8) -> f32 {
    (pct.min(100) as f32) * 0.01
}

/// 4-point Catmull-Rom Hermite fractional varispeed processor (`1.5x .. 1/16x`) with smooth
/// rate slewing and zero-latency bit-exact `1.0x` passthrough when settled at unity.
pub struct VarispeedProcessor {
    ring_l: Box<[f32; VARISPEED_RING_FRAMES]>,
    ring_r: Box<[f32; VARISPEED_RING_FRAMES]>,
    w_pos: u64,
    r_pos: u64,
    frac: f64,
    seeded: bool,
    cur_speed: f64,
    tgt_speed: f64,
    slew_alpha: f64,
}

impl Default for VarispeedProcessor {
    fn default() -> Self {
        Self::new(48_000)
    }
}

impl VarispeedProcessor {
    pub fn new(sample_rate: u32) -> Self {
        let mut v = Self {
            ring_l: Box::new([0.0; VARISPEED_RING_FRAMES]),
            ring_r: Box::new([0.0; VARISPEED_RING_FRAMES]),
            w_pos: 0,
            r_pos: 0,
            frac: 0.0,
            seeded: false,
            cur_speed: 1.0,
            tgt_speed: 1.0,
            slew_alpha: 0.05,
        };
        v.set_sample_rate(sample_rate);
        v
    }

    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        let fs = sample_rate.max(8_000) as f64;
        // ~1.0 ms pitch slew: zero click on step change while settling within ~200 samples (< 5 ms)!
        self.slew_alpha = 1.0 - (-1.0 / (0.001 * fs)).exp();
    }

    #[inline]
    pub fn set_target_speed(&mut self, speed: f64, snap: bool) {
        let s = speed.clamp(1.0 / 32.0, 4.0);
        self.tgt_speed = s;
        if snap {
            self.cur_speed = s;
        }
    }

    #[inline]
    pub fn target_speed(&self) -> f64 {
        self.tgt_speed
    }

    #[inline]
    pub fn reset(&mut self) {
        self.w_pos = 0;
        self.r_pos = 0;
        self.frac = 0.0;
        self.seeded = false;
        self.cur_speed = self.tgt_speed;
    }

    #[inline]
    pub fn is_unity_passthrough(&self) -> bool {
        !self.seeded
            && (self.tgt_speed - 1.0).abs() < 1e-9
            && (self.cur_speed - 1.0).abs() < 1e-9
    }

    #[inline]
    pub fn buffered_input_frames(&self) -> usize {
        if !self.seeded {
            0
        } else {
            self.w_pos.saturating_sub(self.r_pos + 3) as usize
        }
    }

    #[inline]
    pub fn needed_input_frames(&self, out_frames: usize) -> usize {
        if self.is_unity_passthrough() {
            return out_frames;
        }
        let max_s = self.cur_speed.max(self.tgt_speed);
        let req = ((out_frames as f64) * max_s).ceil() as usize + 6;
        req.saturating_sub(self.buffered_input_frames())
    }

    #[inline]
    pub fn push_input(&mut self, src_interleaved: &[f32]) -> usize {
        let frames = src_interleaved.len() / 2;
        if frames == 0 {
            return 0;
        }
        if !self.seeded {
            let l0 = src_interleaved[0];
            let r0 = src_interleaved[1];
            self.ring_l[0] = l0;
            self.ring_r[0] = r0;
            self.w_pos = 1;
            self.r_pos = 0;
            self.frac = 0.0;
            self.seeded = true;
        }
        let used = (self.w_pos - self.r_pos) as usize;
        let space = VARISPEED_RING_FRAMES.saturating_sub(used + 4);
        let n = frames.min(space);
        for i in 0..n {
            let idx = (self.w_pos as usize) & VARISPEED_RING_MASK;
            self.ring_l[idx] = src_interleaved[i * 2];
            self.ring_r[idx] = src_interleaved[i * 2 + 1];
            self.w_pos += 1;
        }
        n
    }

    /// Render up to `dst_interleaved.len() / 2` output frames, returning `(output_frames_written, exact_input_frames_advanced)`.
    pub fn render_output(&mut self, dst_interleaved: &mut [f32], input_eof: bool) -> (usize, f64) {
        let out_cap = dst_interleaved.len() / 2;
        if out_cap == 0 || !self.seeded {
            return (0, 0.0);
        }
        let mut produced = 0usize;
        let mut in_advanced = 0.0f64;

        while produced < out_cap {
            let avail = self.w_pos.saturating_sub(self.r_pos);
            if avail < 4 {
                if input_eof && avail > 1 {
                    let last = ((self.w_pos - 1) as usize) & VARISPEED_RING_MASK;
                    let ll = self.ring_l[last];
                    let lr = self.ring_r[last];
                    while (self.w_pos - self.r_pos) < 4 {
                        let idx = (self.w_pos as usize) & VARISPEED_RING_MASK;
                        self.ring_l[idx] = ll;
                        self.ring_r[idx] = lr;
                        self.w_pos += 1;
                    }
                } else {
                    break;
                }
            }

            if (self.cur_speed - self.tgt_speed).abs() < 1e-7 {
                self.cur_speed = self.tgt_speed;
            } else {
                self.cur_speed += self.slew_alpha * (self.tgt_speed - self.cur_speed);
            }

            let b = self.r_pos as usize;
            let i0 = b & VARISPEED_RING_MASK;
            let i1 = (b + 1) & VARISPEED_RING_MASK;
            let i2 = (b + 2) & VARISPEED_RING_MASK;
            let i3 = (b + 3) & VARISPEED_RING_MASK;
            let t = self.frac as f32;

            let hermite = |y0: f32, y1: f32, y2: f32, y3: f32| -> f32 {
                let c0 = y1;
                let c1 = 0.5 * (y2 - y0);
                let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
                let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
                ((c3 * t + c2) * t + c1) * t + c0
            };

            dst_interleaved[produced * 2] = hermite(
                self.ring_l[i0],
                self.ring_l[i1],
                self.ring_l[i2],
                self.ring_l[i3],
            );
            dst_interleaved[produced * 2 + 1] = hermite(
                self.ring_r[i0],
                self.ring_r[i1],
                self.ring_r[i2],
                self.ring_r[i3],
            );
            produced += 1;

            let step = self.cur_speed;
            in_advanced += step;
            self.frac += step;
            let adv = self.frac.floor() as u64;
            self.r_pos += adv;
            self.frac -= adv as f64;
        }

        (produced, in_advanced)
    }
}

/// Pre-allocated Studio FX rack (`Chorus`, `Flanger`, `Delay`, `Reverb`) matching `tape_deck_fx.c` 1:1.
pub struct StudioFxRack {
    sample_rate: u32,
    master_enabled: bool,
    chorus_on: bool,
    flanger_on: bool,
    delay_on: bool,
    delay_pingpong: bool,
    reverb_on: bool,

    dc_pole: f32,

    // Chorus
    chorus_l: Vec<f32>,
    chorus_r: Vec<f32>,
    chorus_wp: usize,
    chorus_ph1: f32,
    chorus_ph2: f32,
    chorus_inc1: f32,
    chorus_inc2: f32,
    chorus_center_samp: f32,
    chorus_depth_samp: f32,
    chorus_lp_alpha: f32,
    chorus_lp_l: f32,
    chorus_lp_r: f32,
    chorus_dry_g: f32,
    chorus_wet_g: f32,

    // Flanger
    flanger_l: Vec<f32>,
    flanger_r: Vec<f32>,
    flanger_wp: usize,
    flanger_ph: f32,
    flanger_inc: f32,
    flanger_min_samp: f32,
    flanger_span_samp: f32,
    flanger_fb: f32,
    flanger_dc_in_l: f32,
    flanger_dc_out_l: f32,
    flanger_dc_in_r: f32,
    flanger_dc_out_r: f32,
    flanger_dry_g: f32,
    flanger_wet_g: f32,

    // Delay
    delay_l: Vec<f32>,
    delay_r: Vec<f32>,
    delay_wp: usize,
    delay_cur_samp: f32,
    delay_tgt_samp: f32,
    delay_slew_alpha: f32,
    delay_fb: f32,
    delay_hp_alpha: f32,
    delay_lp_alpha: f32,
    delay_hp_l: f32,
    delay_hp_r: f32,
    delay_lp_l: f32,
    delay_lp_r: f32,
    delay_wet_g: f32,

    // Reverb
    predly_m: Vec<f32>,
    rev_comb_l: Vec<f32>, // REV_NUM_COMBS * REV_COMB_CAP
    rev_comb_r: Vec<f32>,
    rev_ap_l: Vec<f32>,   // REV_NUM_ALLPASS * REV_ALLPASS_CAP
    rev_ap_r: Vec<f32>,
    rev_predly_wp: usize,
    rev_predly_samp: usize,
    rev_in_hp_alpha: f32,
    rev_in_hp_state: f32,
    rev_feedback: f32,
    rev_damp_alpha: f32,
    rev_wet1: f32,
    rev_wet2: f32,
    rev_dry_g: f32,
    rev_comb_len_l: [usize; REV_NUM_COMBS],
    rev_comb_len_r: [usize; REV_NUM_COMBS],
    rev_comb_idx_l: [usize; REV_NUM_COMBS],
    rev_comb_idx_r: [usize; REV_NUM_COMBS],
    rev_comb_lp_l: [f32; REV_NUM_COMBS],
    rev_comb_lp_r: [f32; REV_NUM_COMBS],
    rev_ap_len_l: [usize; REV_NUM_ALLPASS],
    rev_ap_len_r: [usize; REV_NUM_ALLPASS],
    rev_ap_idx_l: [usize; REV_NUM_ALLPASS],
    rev_ap_idx_r: [usize; REV_NUM_ALLPASS],

    cached_cfg: DspConfig,
}

impl Default for StudioFxRack {
    fn default() -> Self {
        Self::new(48_000)
    }
}

impl StudioFxRack {
    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate.clamp(8_000, 192_000);
        let mut rack = Self {
            sample_rate: sr,
            master_enabled: true,
            chorus_on: false,
            flanger_on: false,
            delay_on: false,
            delay_pingpong: false,
            reverb_on: false,
            dc_pole: 0.995,
            chorus_l: vec![0.0; CHORUS_RING_FRAMES],
            chorus_r: vec![0.0; CHORUS_RING_FRAMES],
            chorus_wp: 0,
            chorus_ph1: 0.0,
            chorus_ph2: 0.0,
            chorus_inc1: 0.0,
            chorus_inc2: 0.0,
            chorus_center_samp: 0.0,
            chorus_depth_samp: 0.0,
            chorus_lp_alpha: 0.0,
            chorus_lp_l: 0.0,
            chorus_lp_r: 0.0,
            chorus_dry_g: 1.0,
            chorus_wet_g: 0.0,
            flanger_l: vec![0.0; FLANGER_RING_FRAMES],
            flanger_r: vec![0.0; FLANGER_RING_FRAMES],
            flanger_wp: 0,
            flanger_ph: 0.0,
            flanger_inc: 0.0,
            flanger_min_samp: 0.0,
            flanger_span_samp: 0.0,
            flanger_fb: 0.0,
            flanger_dc_in_l: 0.0,
            flanger_dc_out_l: 0.0,
            flanger_dc_in_r: 0.0,
            flanger_dc_out_r: 0.0,
            flanger_dry_g: 1.0,
            flanger_wet_g: 0.0,
            delay_l: vec![0.0; DELAY_RING_FRAMES],
            delay_r: vec![0.0; DELAY_RING_FRAMES],
            delay_wp: 0,
            delay_cur_samp: 0.0,
            delay_tgt_samp: 0.0,
            delay_slew_alpha: 0.01,
            delay_fb: 0.0,
            delay_hp_alpha: 0.0,
            delay_lp_alpha: 0.0,
            delay_hp_l: 0.0,
            delay_hp_r: 0.0,
            delay_lp_l: 0.0,
            delay_lp_r: 0.0,
            delay_wet_g: 0.0,
            predly_m: vec![0.0; PREDELAY_RING_FRAMES],
            rev_comb_l: vec![0.0; REV_NUM_COMBS * REV_COMB_CAP],
            rev_comb_r: vec![0.0; REV_NUM_COMBS * REV_COMB_CAP],
            rev_ap_l: vec![0.0; REV_NUM_ALLPASS * REV_ALLPASS_CAP],
            rev_ap_r: vec![0.0; REV_NUM_ALLPASS * REV_ALLPASS_CAP],
            rev_predly_wp: 0,
            rev_predly_samp: 0,
            rev_in_hp_alpha: 0.0,
            rev_in_hp_state: 0.0,
            rev_feedback: 0.7,
            rev_damp_alpha: 0.2,
            rev_wet1: 0.0,
            rev_wet2: 0.0,
            rev_dry_g: 1.0,
            rev_comb_len_l: [1116; REV_NUM_COMBS],
            rev_comb_len_r: [1139; REV_NUM_COMBS],
            rev_comb_idx_l: [0; REV_NUM_COMBS],
            rev_comb_idx_r: [0; REV_NUM_COMBS],
            rev_comb_lp_l: [0.0; REV_NUM_COMBS],
            rev_comb_lp_r: [0.0; REV_NUM_COMBS],
            rev_ap_len_l: [556; REV_NUM_ALLPASS],
            rev_ap_len_r: [579; REV_NUM_ALLPASS],
            rev_ap_idx_l: [0; REV_NUM_ALLPASS],
            rev_ap_idx_r: [0; REV_NUM_ALLPASS],
            cached_cfg: DspConfig::default(),
        };
        let cfg = DspConfig::default();
        rack.apply_config(&cfg);
        rack.delay_cur_samp = rack.delay_tgt_samp;
        rack
    }

    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        let sr = sample_rate.clamp(8_000, 192_000);
        if self.sample_rate == sr {
            return;
        }
        self.sample_rate = sr;
        let cfg = self.cached_cfg;
        self.apply_config(&cfg);
    }

    #[inline]
    pub fn is_active(&self) -> bool {
        self.master_enabled
            && (self.chorus_on || self.flanger_on || self.delay_on || self.reverb_on)
    }

    pub fn clear_all(&mut self) {
        self.clear_chorus();
        self.clear_flanger();
        self.clear_delay();
        self.clear_reverb();
    }

    fn clear_chorus(&mut self) {
        self.chorus_l.fill(0.0);
        self.chorus_r.fill(0.0);
        self.chorus_wp = 0;
        self.chorus_lp_l = 0.0;
        self.chorus_lp_r = 0.0;
    }

    fn clear_flanger(&mut self) {
        self.flanger_l.fill(0.0);
        self.flanger_r.fill(0.0);
        self.flanger_wp = 0;
        self.flanger_dc_in_l = 0.0;
        self.flanger_dc_out_l = 0.0;
        self.flanger_dc_in_r = 0.0;
        self.flanger_dc_out_r = 0.0;
    }

    fn clear_delay(&mut self) {
        self.delay_l.fill(0.0);
        self.delay_r.fill(0.0);
        self.delay_wp = 0;
        self.delay_hp_l = 0.0;
        self.delay_hp_r = 0.0;
        self.delay_lp_l = 0.0;
        self.delay_lp_r = 0.0;
        self.delay_cur_samp = self.delay_tgt_samp;
    }

    fn clear_reverb(&mut self) {
        self.predly_m.fill(0.0);
        self.rev_comb_l.fill(0.0);
        self.rev_comb_r.fill(0.0);
        self.rev_ap_l.fill(0.0);
        self.rev_ap_r.fill(0.0);
        self.rev_comb_idx_l.fill(0);
        self.rev_comb_idx_r.fill(0);
        self.rev_comb_lp_l.fill(0.0);
        self.rev_comb_lp_r.fill(0.0);
        self.rev_ap_idx_l.fill(0);
        self.rev_ap_idx_r.fill(0);
        self.rev_predly_wp = 0;
        self.rev_in_hp_state = 0.0;
    }

    pub fn apply_config(&mut self, cfg: &DspConfig) {
        let prev_chorus = self.master_enabled && self.chorus_on;
        let prev_flanger = self.master_enabled && self.flanger_on;
        let prev_delay = self.master_enabled && self.delay_on;
        let prev_reverb = self.master_enabled && self.reverb_on;

        self.cached_cfg = *cfg;
        self.master_enabled = cfg.fx_enabled;
        self.chorus_on = cfg.chorus_enabled;
        self.flanger_on = cfg.flanger_enabled;
        self.delay_on = cfg.delay_enabled;
        self.delay_pingpong = cfg.delay_pingpong;
        self.reverb_on = cfg.reverb_enabled;

        let fs = self.sample_rate.max(8_000) as f32;
        let inv_fs = 1.0 / fs;
        let sr_scale = fs / 44_100.0;
        self.dc_pole = 0.995f32.powf(44_100.0 / fs);

        // 1. Stereo Chorus
        let ch_rate = clamp01f(cfg.chorus_rate);
        let ch_depth = clamp01f(cfg.chorus_depth);
        let ch_mix = clamp01f(cfg.chorus_mix);
        let ch_hz = 0.15 + 3.05 * ch_rate * ch_rate;
        self.chorus_inc1 = ch_hz * inv_fs;
        self.chorus_inc2 = (ch_hz * 0.37) * inv_fs;
        self.chorus_center_samp = 0.0145 * fs;
        self.chorus_depth_samp = (0.25 * ch_depth + 0.75 * ch_depth * ch_depth) * 0.0065 * fs;
        let fc_ch = 9500.0f32.min(fs * 0.44);
        self.chorus_lp_alpha = 1.0 - (-2.0 * PI * fc_ch / fs).exp();
        self.chorus_dry_g = 1.0 - 0.38 * ch_mix;
        self.chorus_wet_g = ch_mix * 0.86;

        // 2. Stereo Flanger
        let fl_rate = clamp01f(cfg.flanger_rate);
        let fl_depth = clamp01f(cfg.flanger_depth);
        let fl_mix = clamp01f(cfg.flanger_mix);
        let fb_raw = cfg.flanger_feedback.clamp(-90, 90) as f32;
        let fl_hz = 0.07 + 2.45 * fl_rate * fl_rate;
        self.flanger_inc = fl_hz * inv_fs;
        self.flanger_min_samp = 0.00055 * fs;
        self.flanger_span_samp = (0.20 * fl_depth + 0.80 * fl_depth * fl_depth) * 0.0058 * fs;
        self.flanger_fb = (fb_raw * 0.01) * 0.96;
        self.flanger_dry_g = 1.0 - 0.35 * fl_mix;
        self.flanger_wet_g = fl_mix * 0.85;

        // 3. Stereo / Ping-Pong Delay
        let dly_ms = cfg.delay_time_ms.clamp(20, 1200) as f32;
        let tgt_samp = ((dly_ms * 0.001) * fs).min((DELAY_RING_FRAMES - 8) as f32);
        self.delay_tgt_samp = tgt_samp;
        if self.delay_cur_samp <= 1.0 {
            self.delay_cur_samp = tgt_samp;
        }
        self.delay_slew_alpha = 1.0 - (-1.0 / (0.045 * fs)).exp();
        self.delay_fb = (cfg.delay_feedback.min(92) as f32) * 0.01;
        let dtone = clamp01f(cfg.delay_tone);
        let fc_dly = (1100.0 * 12.5f32.powf(dtone)).min(fs * 0.44);
        self.delay_lp_alpha = 1.0 - (-2.0 * PI * fc_dly / fs).exp();
        self.delay_hp_alpha = 1.0 - (-2.0 * PI * 85.0 / fs).exp();
        self.delay_wet_g = clamp01f(cfg.delay_mix) * 0.92;

        // 4. True-Stereo Reverb
        let rv_size = clamp01f(cfg.reverb_size);
        let rv_damp = clamp01f(cfg.reverb_damp);
        let rv_width = clamp01f(cfg.reverb_width);
        let rv_mix = clamp01f(cfg.reverb_mix);
        let pre_ms = cfg.reverb_predelay_ms.min(150) as f32;
        self.rev_predly_samp = (((pre_ms * 0.001) * fs) as usize).min(PREDELAY_RING_FRAMES - 4);
        self.rev_in_hp_alpha = 1.0 - (-2.0 * PI * 115.0 / fs).exp();
        self.rev_feedback = 0.70 + 0.268 * rv_size;
        let fc_damp = (14_000.0 * 0.115f32.powf(rv_damp)).min(fs * 0.44);
        self.rev_damp_alpha = 1.0 - (-2.0 * PI * fc_damp / fs).exp();
        let wet_tot = rv_mix * 0.42;
        self.rev_wet1 = wet_tot * (rv_width * 0.5 + 0.5);
        self.rev_wet2 = wet_tot * ((1.0 - rv_width) * 0.5);
        self.rev_dry_g = 1.0 - 0.22 * rv_mix;

        let spread = ((REV_STEREO_SPREAD_44K * sr_scale + 0.5) as usize).max(1);
        for c in 0..REV_NUM_COMBS {
            let ll = (((REV_COMB_BASE[c] as f32) * sr_scale + 0.5) as usize)
                .clamp(16, REV_COMB_CAP - 2);
            let lr = (ll + spread).min(REV_COMB_CAP - 2);
            self.rev_comb_len_l[c] = ll;
            self.rev_comb_len_r[c] = lr;
            if self.rev_comb_idx_l[c] >= ll {
                self.rev_comb_idx_l[c] = 0;
            }
            if self.rev_comb_idx_r[c] >= lr {
                self.rev_comb_idx_r[c] = 0;
            }
        }
        for a in 0..REV_NUM_ALLPASS {
            let al = (((REV_ALLPASS_BASE[a] as f32) * sr_scale + 0.5) as usize)
                .clamp(8, REV_ALLPASS_CAP - 2);
            let ar = (al + spread).min(REV_ALLPASS_CAP - 2);
            self.rev_ap_len_l[a] = al;
            self.rev_ap_len_r[a] = ar;
            if self.rev_ap_idx_l[a] >= al {
                self.rev_ap_idx_l[a] = 0;
            }
            if self.rev_ap_idx_r[a] >= ar {
                self.rev_ap_idx_r[a] = 0;
            }
        }

        if !prev_chorus && (self.master_enabled && self.chorus_on) {
            self.clear_chorus();
        }
        if !prev_flanger && (self.master_enabled && self.flanger_on) {
            self.clear_flanger();
        }
        if !prev_delay && (self.master_enabled && self.delay_on) {
            self.clear_delay();
        }
        if !prev_reverb && (self.master_enabled && self.reverb_on) {
            self.clear_reverb();
        }
    }

    #[inline]
    pub fn process_sample(&mut self, mut s_l: f32, mut s_r: f32) -> (f32, f32) {
        if !self.is_active() {
            return (s_l, s_r);
        }

        if self.chorus_on {
            let wp = self.chorus_wp;
            self.chorus_l[wp] = s_l;
            self.chorus_r[wp] = s_r;
            let next_wp = (wp + 1) & CHORUS_RING_MASK;
            self.chorus_wp = next_wp;

            self.chorus_ph1 += self.chorus_inc1;
            if self.chorus_ph1 >= 1.0 {
                self.chorus_ph1 -= 1.0;
            }
            self.chorus_ph2 += self.chorus_inc2;
            if self.chorus_ph2 >= 1.0 {
                self.chorus_ph2 -= 1.0;
            }

            let mod_slow = 0.25 * fast_sin2pi(self.chorus_ph2);
            let l1 = self.chorus_center_samp
                + self.chorus_depth_samp * (0.75 * fast_sin2pi(self.chorus_ph1) + mod_slow);
            let l2 = self.chorus_center_samp * 1.28
                + self.chorus_depth_samp
                    * (0.75 * fast_sin2pi(self.chorus_ph1 + 0.33) - mod_slow);
            let r1 = self.chorus_center_samp * 1.04
                + self.chorus_depth_samp
                    * (0.75 * fast_sin2pi(self.chorus_ph1 + 0.50) - mod_slow);
            let r2 = self.chorus_center_samp * 1.32
                + self.chorus_depth_samp
                    * (0.75 * fast_sin2pi(self.chorus_ph1 + 0.83) + mod_slow);

            let wet_l = 0.55
                * sample_pow2_ring_linear(&self.chorus_l, CHORUS_RING_MASK, next_wp, l1)
                + 0.45 * sample_pow2_ring_linear(&self.chorus_r, CHORUS_RING_MASK, next_wp, l2);
            let wet_r = 0.55
                * sample_pow2_ring_linear(&self.chorus_r, CHORUS_RING_MASK, next_wp, r1)
                + 0.45 * sample_pow2_ring_linear(&self.chorus_l, CHORUS_RING_MASK, next_wp, r2);

            self.chorus_lp_l += self.chorus_lp_alpha * (wet_l - self.chorus_lp_l);
            self.chorus_lp_r += self.chorus_lp_alpha * (wet_r - self.chorus_lp_r);

            s_l = s_l * self.chorus_dry_g + self.chorus_lp_l * self.chorus_wet_g;
            s_r = s_r * self.chorus_dry_g + self.chorus_lp_r * self.chorus_wet_g;
        }

        if self.flanger_on {
            self.flanger_ph += self.flanger_inc;
            if self.flanger_ph >= 1.0 {
                self.flanger_ph -= 1.0;
            }
            let u_l = 0.5 + 0.5 * fast_sin2pi(self.flanger_ph);
            let u_r = 0.5 + 0.5 * fast_sin2pi(self.flanger_ph + 0.25);
            let dly_l = self.flanger_min_samp + u_l * self.flanger_span_samp;
            let dly_r = self.flanger_min_samp + u_r * self.flanger_span_samp;

            let wp = self.flanger_wp;
            let tap_l = sample_pow2_ring_linear(&self.flanger_l, FLANGER_RING_MASK, wp, dly_l);
            let tap_r = sample_pow2_ring_linear(&self.flanger_r, FLANGER_RING_MASK, wp, dly_r);

            let fb_l = gb_pade_tanh(s_l + tap_l * self.flanger_fb);
            let fb_r = gb_pade_tanh(s_r + tap_r * self.flanger_fb);

            let dc_l = fb_l - self.flanger_dc_in_l + self.dc_pole * self.flanger_dc_out_l;
            self.flanger_dc_in_l = fb_l;
            self.flanger_dc_out_l = dc_l;

            let dc_r = fb_r - self.flanger_dc_in_r + self.dc_pole * self.flanger_dc_out_r;
            self.flanger_dc_in_r = fb_r;
            self.flanger_dc_out_r = dc_r;

            self.flanger_l[wp] = dc_l;
            self.flanger_r[wp] = dc_r;
            self.flanger_wp = (wp + 1) & FLANGER_RING_MASK;

            s_l = s_l * self.flanger_dry_g + tap_l * self.flanger_wet_g;
            s_r = s_r * self.flanger_dry_g + tap_r * self.flanger_wet_g;
        }

        if self.delay_on {
            self.delay_cur_samp +=
                self.delay_slew_alpha * (self.delay_tgt_samp - self.delay_cur_samp);
            let wp = self.delay_wp;
            let tap_l =
                sample_pow2_ring_linear(&self.delay_l, DELAY_RING_MASK, wp, self.delay_cur_samp);
            let tap_r =
                sample_pow2_ring_linear(&self.delay_r, DELAY_RING_MASK, wp, self.delay_cur_samp);

            self.delay_hp_l += self.delay_hp_alpha * (tap_l - self.delay_hp_l);
            self.delay_hp_r += self.delay_hp_alpha * (tap_r - self.delay_hp_r);
            let hp_l = tap_l - self.delay_hp_l;
            let hp_r = tap_r - self.delay_hp_r;

            self.delay_lp_l += self.delay_lp_alpha * (hp_l - self.delay_lp_l);
            self.delay_lp_r += self.delay_lp_alpha * (hp_r - self.delay_lp_r);
            let filt_l = self.delay_lp_l;
            let filt_r = self.delay_lp_r;

            let (wr_l, wr_r) = if self.delay_pingpong {
                let mono_in = 0.5 * (s_l + s_r);
                (
                    gb_pade_tanh(mono_in + filt_r * self.delay_fb),
                    gb_pade_tanh(filt_l * self.delay_fb),
                )
            } else {
                (
                    gb_pade_tanh(s_l + filt_l * self.delay_fb),
                    gb_pade_tanh(s_r + filt_r * self.delay_fb),
                )
            };

            self.delay_l[wp] = wr_l;
            self.delay_r[wp] = wr_r;
            self.delay_wp = (wp + 1) & DELAY_RING_MASK;

            s_l += filt_l * self.delay_wet_g;
            s_r += filt_r * self.delay_wet_g;
        }

        if self.reverb_on {
            let mono_raw = 0.5 * (s_l + s_r);
            self.rev_in_hp_state += self.rev_in_hp_alpha * (mono_raw - self.rev_in_hp_state);
            let rev_in_clean = (mono_raw - self.rev_in_hp_state) * 0.032;

            let pwp = self.rev_predly_wp;
            self.predly_m[pwp] = rev_in_clean;
            let prp = pwp.wrapping_sub(self.rev_predly_samp) & PREDELAY_RING_MASK;
            let pre_out = if self.rev_predly_samp == 0 {
                rev_in_clean
            } else {
                self.predly_m[prp]
            };
            self.rev_predly_wp = (pwp + 1) & PREDELAY_RING_MASK;

            let mut out_l = 0.0f32;
            let mut out_r = 0.0f32;
            let fb = self.rev_feedback;
            let damp = self.rev_damp_alpha;

            for c in 0..REV_NUM_COMBS {
                let base_c = c * REV_COMB_CAP;
                let mut il = self.rev_comb_idx_l[c];
                let yn_l = self.rev_comb_l[base_c + il];
                let lp_l = self.rev_comb_lp_l[c] + damp * (yn_l - self.rev_comb_lp_l[c]);
                self.rev_comb_lp_l[c] = lp_l;
                self.rev_comb_l[base_c + il] = pre_out + lp_l * fb;
                il += 1;
                if il >= self.rev_comb_len_l[c] {
                    il = 0;
                }
                self.rev_comb_idx_l[c] = il;
                out_l += yn_l;

                let mut ir = self.rev_comb_idx_r[c];
                let yn_r = self.rev_comb_r[base_c + ir];
                let lp_r = self.rev_comb_lp_r[c] + damp * (yn_r - self.rev_comb_lp_r[c]);
                self.rev_comb_lp_r[c] = lp_r;
                self.rev_comb_r[base_c + ir] = pre_out + lp_r * fb;
                ir += 1;
                if ir >= self.rev_comb_len_r[c] {
                    ir = 0;
                }
                self.rev_comb_idx_r[c] = ir;
                out_r += yn_r;
            }

            for a in 0..REV_NUM_ALLPASS {
                let base_a = a * REV_ALLPASS_CAP;
                let mut il = self.rev_ap_idx_l[a];
                let buf_l = self.rev_ap_l[base_a + il];
                let x_l = out_l;
                out_l = -x_l + buf_l;
                self.rev_ap_l[base_a + il] = x_l + buf_l * 0.5;
                il += 1;
                if il >= self.rev_ap_len_l[a] {
                    il = 0;
                }
                self.rev_ap_idx_l[a] = il;

                let mut ir = self.rev_ap_idx_r[a];
                let buf_r = self.rev_ap_r[base_a + ir];
                let x_r = out_r;
                out_r = -x_r + buf_r;
                self.rev_ap_r[base_a + ir] = x_r + buf_r * 0.5;
                ir += 1;
                if ir >= self.rev_ap_len_r[a] {
                    ir = 0;
                }
                self.rev_ap_idx_r[a] = ir;
            }

            s_l = s_l * self.rev_dry_g + out_l * self.rev_wet1 + out_r * self.rev_wet2;
            s_r = s_r * self.rev_dry_g + out_r * self.rev_wet1 + out_l * self.rev_wet2;
        }

        if s_l.abs() > 0.96 {
            s_l = gb_pade_tanh(s_l);
        }
        if s_r.abs() > 0.96 {
            s_r = gb_pade_tanh(s_r);
        }
        (s_l, s_r)
    }

    pub fn process_in_place(&mut self, interleaved: &mut [f32]) {
        if !self.is_active() {
            return;
        }
        let frames = interleaved.len() / 2;
        for i in 0..frames {
            let (l, r) = self.process_sample(interleaved[i * 2], interleaved[i * 2 + 1]);
            interleaved[i * 2] = l;
            interleaved[i * 2 + 1] = r;
        }
    }
}
