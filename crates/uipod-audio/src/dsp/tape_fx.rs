//! 1:1 pure-Rust port of `firmware/target/hosted/sdl/tape_deck_fx.c` + smooth `5 ms` raised-cosine
//! scrub-mute ramp when `Tape Mode` / `FF-RW Sound` is off and `0.40x` electro-mechanical motor
//! whir when `Tape Mode + FF/RW Sound` is active.
//!
//! Zero heap allocations after `TapeDeckFx::new()`. `wasm32`-clean.

use std::f32::consts::PI;

use uipod_core::config::DspConfig;

use crate::dsp::effects::{fast_sin2pi, gb_pade_tanh};

const TAPE_RING_FRAMES: usize = 4096;
const TAPE_RING_MASK: usize = TAPE_RING_FRAMES - 1;
const TAPE_SEED_FRAMES: u32 = 2;
const LFO_SUBBLOCK: u32 = 32;
pub const FF_MOTOR_GAIN: f32 = 0.40;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TapeMotorMode {
    Run = 0,
    SpinDown = 1,
    Stopped = 2,
    SpinUp = 3,
}

#[inline]
fn xorshift32(s: &mut u32) -> u32 {
    let mut r = *s;
    if r == 0 {
        r = 0xA341_316C;
    }
    r ^= r << 13;
    r ^= r >> 17;
    r ^= r << 5;
    *s = r;
    r
}

#[inline]
fn sample_tape_ring(ring: &[f32; TAPE_RING_FRAMES], wp: usize, age: f32) -> f32 {
    let max_age = (TAPE_RING_FRAMES - 4) as f32;
    let clamped = age.clamp(0.0, max_age);
    let ia = clamped as usize;
    let frac = clamped - (ia as f32);
    let i0 = wp.wrapping_sub(1 + ia) & TAPE_RING_MASK;
    let i1 = i0.wrapping_sub(1) & TAPE_RING_MASK;
    ring[i0] + (ring[i1] - ring[i0]) * frac
}

pub struct TapeDeckFx {
    sample_rate: u32,
    inv_fs: f32,
    sr_scale: f32,

    // User config
    master_enabled: bool,
    enabled: bool,
    wow_pct: u8,
    hiss_pct: u8,
    crinkle_pct: u8,
    sat_pct: u8,
    tone_pct: u8,
    pause_fx: bool,
    ff_sound: bool,

    // Causal lookback ring
    ring_l: Box<[f32; TAPE_RING_FRAMES]>,
    ring_r: Box<[f32; TAPE_RING_FRAMES]>,
    write_pos: usize,
    seeded_frames: u32,
    base_age: f64,
    in_accum: f64,

    // Capstan motor envelope
    motor_mode: TapeMotorMode,
    pause_req_pending: bool,
    motor_speed: f32,
    ramp_start_speed: f32,
    ramp_prog: f32,
    spinup_rate: f32,

    // Mechanical button click oscillators
    click_hi_env: f32,
    click_lo_env: f32,
    click_hi_ph: f32,
    click_lo_ph: f32,
    click_hi_dec: f32,
    click_lo_dec: f32,

    // Sub-block interpolated Wow & Flutter LFOs
    lfo_rem: u32,
    wow1_ph: f32,
    wow2_ph: f32,
    flut1_ph: f32,
    flut2_ph: f32,
    wow_drift: f32,
    wow_drift_tgt: f32,
    flut_drift: f32,
    dly_mod_l: f32,
    dly_mod_r: f32,
    dly_step_l: f32,
    dly_step_r: f32,
    cur_delay_us: u32,

    // Mylar crinkle / crease & dropout
    crinkle_env: f32,
    crinkle_dec: f32,
    crinkle_snag_amp: f32,
    crinkle_drop_l: f32,
    crinkle_drop_r: f32,
    crinkle_muffle_l: [f32; 2],
    crinkle_muffle_r: [f32; 2],
    crinkle_rustle_lp: f32,
    frames_until_first_crease: u32,

    // Magnetic head, saturation, tone & hiss filters
    dc_in: [f32; 2],
    dc_out: [f32; 2],
    head_lp: [f32; 2],
    tone_lp: [f32; 2],
    hiss_lp: [f32; 2],
    hiss_hp_lp: [f32; 2],

    dc_pole: f32,
    head_alpha: f32,
    tone_alpha: f32,
    crinkle_lp_alpha: f32,
    hiss_lp_alpha: f32,
    hiss_hp_alpha: f32,
    sat_amt: f32,
    drive: f32,
    bias: f32,
    bias_norm: f32,
    makeup: f32,
    hiss_base_gain: f32,

    ctrl_cnt: u32,
    ctrl_period: u32,
    rng: u32,

    // FF / Rewind electro-mechanical motor + 5 ms raised-cosine scrub mute ramp
    ff_dir: i8,
    was_manual_ff: bool,
    ff_last_dir: i8,
    ff_vel: f32,
    ff_clack_hi_env: f32,
    ff_clack_lo_env: f32,
    ff_clack_nz_env: f32,
    ff_clack_hi_ph: f32,
    ff_clack_lo_ph: f32,
    ff_motor_ph: f32,
    ff_gear_ph: f32,
    ff_hub_ph: f32,
    ff_body_bp: f32,
    ff_body_lp: f32,
    ff_tape_bp: f32,
    ff_tape_lp: f32,
    ff_rng: u32,
    /// Normalized `[0.0 ..= 1.0]` scrub phase (`1.0` = full music audible, `0.0` = muted; `5 ms` cosine ramp).
    scrub_phase: f32,
    last_out_l: f32,
    last_out_r: f32,
}

impl Default for TapeDeckFx {
    fn default() -> Self {
        Self::new(48_000)
    }
}

impl TapeDeckFx {
    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate.clamp(8_000, 192_000);
        let mut fx = Self {
            sample_rate: sr,
            inv_fs: 1.0 / (sr as f32),
            sr_scale: (sr as f32) / 44_100.0,
            master_enabled: true,
            enabled: false,
            wow_pct: 35,
            hiss_pct: 22,
            crinkle_pct: 15,
            sat_pct: 30,
            tone_pct: 40,
            pause_fx: true,
            ff_sound: true,
            ring_l: Box::new([0.0; TAPE_RING_FRAMES]),
            ring_r: Box::new([0.0; TAPE_RING_FRAMES]),
            write_pos: 0,
            seeded_frames: 0,
            base_age: TAPE_SEED_FRAMES as f64,
            in_accum: 0.0,
            motor_mode: TapeMotorMode::Run,
            pause_req_pending: false,
            motor_speed: 1.0,
            ramp_start_speed: 1.0,
            ramp_prog: 0.0,
            spinup_rate: 0.0001,
            click_hi_env: 0.0,
            click_lo_env: 0.0,
            click_hi_ph: 0.0,
            click_lo_ph: 0.0,
            click_hi_dec: 0.98,
            click_lo_dec: 0.99,
            lfo_rem: 0,
            wow1_ph: 0.0,
            wow2_ph: 0.0,
            flut1_ph: 0.0,
            flut2_ph: 0.0,
            wow_drift: 0.0,
            wow_drift_tgt: 0.0,
            flut_drift: 0.0,
            dly_mod_l: 0.0,
            dly_mod_r: 0.0,
            dly_step_l: 0.0,
            dly_step_r: 0.0,
            cur_delay_us: 0,
            crinkle_env: 0.0,
            crinkle_dec: 0.0,
            crinkle_snag_amp: 0.0,
            crinkle_drop_l: 0.0,
            crinkle_drop_r: 0.0,
            crinkle_muffle_l: [0.0; 2],
            crinkle_muffle_r: [0.0; 2],
            crinkle_rustle_lp: 0.0,
            frames_until_first_crease: sr * 3,
            dc_in: [0.0; 2],
            dc_out: [0.0; 2],
            head_lp: [0.0; 2],
            tone_lp: [0.0; 2],
            hiss_lp: [0.0; 2],
            hiss_hp_lp: [0.0; 2],
            dc_pole: 0.995,
            head_alpha: 0.01,
            tone_alpha: 0.5,
            crinkle_lp_alpha: 0.05,
            hiss_lp_alpha: 0.3,
            hiss_hp_alpha: 0.03,
            sat_amt: 0.0,
            drive: 1.0,
            bias: 0.0,
            bias_norm: 0.0,
            makeup: 1.0,
            hiss_base_gain: 0.0,
            ctrl_cnt: 0,
            ctrl_period: 1024,
            rng: 0xA341_316C,
            ff_dir: 0,
            was_manual_ff: false,
            ff_last_dir: 1,
            ff_vel: 0.0,
            ff_clack_hi_env: 0.0,
            ff_clack_lo_env: 0.0,
            ff_clack_nz_env: 0.0,
            ff_clack_hi_ph: 0.0,
            ff_clack_lo_ph: 0.0,
            ff_motor_ph: 0.0,
            ff_gear_ph: 0.0,
            ff_hub_ph: 0.0,
            ff_body_bp: 0.0,
            ff_body_lp: 0.0,
            ff_tape_bp: 0.0,
            ff_tape_lp: 0.0,
            ff_rng: 0x6D2B_79F5,
            scrub_phase: 1.0,
            last_out_l: 0.0,
            last_out_r: 0.0,
        };
        fx.update_coeffs(sr);
        fx
    }

    #[inline]
    pub fn is_tape_active(&self) -> bool {
        self.master_enabled && self.enabled
    }

    #[inline]
    pub fn is_pause_fx_active(&self) -> bool {
        self.is_tape_active() && self.pause_fx
    }

    #[inline]
    pub fn is_steady_run(&self) -> bool {
        if !self.is_tape_active() {
            return true;
        }
        self.motor_mode == TapeMotorMode::Run && !self.pause_req_pending
    }

    #[inline]
    pub fn is_pause_pending(&self) -> bool {
        self.pause_req_pending
    }

    #[inline]
    pub fn is_stopped_idle(&self) -> bool {
        if !self.is_tape_active() {
            return false;
        }
        self.motor_mode == TapeMotorMode::Stopped
            && self.click_lo_env <= 0.0005
            && !self.pause_req_pending
    }

    #[inline]
    pub fn motor_rate(&self) -> f32 {
        if self.motor_mode == TapeMotorMode::Stopped {
            0.0
        } else if !self.is_tape_active() {
            1.0
        } else {
            self.motor_speed
        }
    }

    #[inline]
    pub fn last_output_sample(&self) -> (f32, f32) {
        (self.last_out_l, self.last_out_r)
    }

    #[inline]
    pub fn park_stopped(&mut self) {
        self.pause_req_pending = false;
        self.motor_mode = TapeMotorMode::Stopped;
        self.motor_speed = 0.0;
        self.ramp_prog = 0.0;
        self.click_hi_env = 0.0;
        self.click_lo_env = 0.0;
        self.last_out_l = 0.0;
        self.last_out_r = 0.0;
    }

    #[inline]
    pub fn set_running_unity(&mut self) {
        self.pause_req_pending = false;
        self.motor_mode = TapeMotorMode::Run;
        self.motor_speed = 1.0;
        self.ramp_prog = 0.0;
    }

    fn clear_internal_tape_state(&mut self) {
        self.seeded_frames = 0;
        self.in_accum = 0.0;
        self.base_age = TAPE_SEED_FRAMES as f64;
        self.lfo_rem = 0;
        self.dly_mod_l = 0.0;
        self.dly_mod_r = 0.0;
        self.dly_step_l = 0.0;
        self.dly_step_r = 0.0;
        self.cur_delay_us = 0;
        self.crinkle_env = 0.0;
        self.click_hi_env = 0.0;
        self.click_lo_env = 0.0;
        self.dc_in = [0.0; 2];
        self.dc_out = [0.0; 2];
        self.head_lp = [0.0; 2];
        self.tone_lp = [0.0; 2];
        self.hiss_lp = [0.0; 2];
        self.hiss_hp_lp = [0.0; 2];
        self.last_out_l = 0.0;
        self.last_out_r = 0.0;
    }

    #[inline]
    pub fn delay_us(&self) -> u32 {
        if self.is_tape_active() {
            self.cur_delay_us
        } else {
            0
        }
    }

    #[inline]
    pub fn ff_sound_active(&self) -> bool {
        if !self.is_tape_active() || !self.ff_sound {
            return false;
        }
        self.ff_dir != 0 || self.ff_vel > 0.01 || self.ff_clack_lo_env > 0.001
    }

    #[inline]
    pub fn scrub_active(&self) -> bool {
        self.ff_dir != 0
    }

    #[inline]
    pub fn motor_mode(&self) -> TapeMotorMode {
        self.motor_mode
    }

    #[inline]
    pub fn visual_speed(&self) -> f32 {
        if !self.is_tape_active() || !self.pause_fx {
            1.0
        } else {
            self.motor_speed
        }
    }

    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        let sr = sample_rate.clamp(8_000, 192_000);
        if self.sample_rate != sr {
            self.update_coeffs(sr);
        }
    }

    pub fn apply_config(&mut self, cfg: &DspConfig) {
        let transport_playing =
            self.motor_mode != TapeMotorMode::Stopped && !self.pause_req_pending;
        let spindown_braking = self.motor_mode == TapeMotorMode::SpinDown && self.pause_req_pending;
        self.apply_config_with_transport(cfg, transport_playing, spindown_braking);
    }

    pub fn apply_config_with_transport(
        &mut self,
        cfg: &DspConfig,
        transport_playing: bool,
        spindown_braking: bool,
    ) {
        let prev_tape = self.is_tape_active();
        self.master_enabled = cfg.fx_enabled;
        self.enabled = cfg.tape_enabled;
        self.wow_pct = cfg.tape_wow.min(100);
        self.hiss_pct = cfg.tape_hiss.min(100);
        self.crinkle_pct = cfg.tape_crinkle.min(100);
        self.sat_pct = cfg.tape_sat.min(100);
        self.tone_pct = cfg.tape_hf_rolloff.min(100);
        self.pause_fx = cfg.tape_stop_start;
        self.ff_sound = cfg.tape_ff_sound;
        self.update_coeffs(self.sample_rate);

        let now_tape = self.is_tape_active();
        let now_pause_fx = self.is_pause_fx_active();

        if !transport_playing {
            if !prev_tape && now_tape {
                self.clear_internal_tape_state();
                self.frames_until_first_crease = (2.8 * (self.sample_rate as f32)) as u32;
                self.update_coeffs(self.sample_rate);
            } else if prev_tape && !now_tape {
                self.clear_internal_tape_state();
            }

            if spindown_braking && now_pause_fx && self.motor_mode == TapeMotorMode::SpinDown {
                // Keep active pause-initiated SpinDown brake running undisturbed.
            } else {
                // Invariant 3.1.1: TransportState != Playing (and not actively finishing a Pause
                // SpinDown) MUST keep motor_mode = Stopped and motor_speed = 0.0!
                self.park_stopped();
            }
            return;
        }

        if !prev_tape && now_tape {
            self.clear_internal_tape_state();
            self.frames_until_first_crease = (2.8 * (self.sample_rate as f32)) as u32;
            self.update_coeffs(self.sample_rate);
            self.set_running_unity();
        } else if prev_tape && !now_tape {
            self.clear_internal_tape_state();
            self.set_running_unity();
        } else if !now_pause_fx && self.motor_mode != TapeMotorMode::Run {
            self.set_running_unity();
        } else if self.motor_mode == TapeMotorMode::Stopped {
            self.set_running_unity();
        }
    }

    fn update_coeffs(&mut self, sr: u32) {
        let sr = sr.clamp(8_000, 192_000);
        self.sample_rate = sr;
        let fs = sr as f32;
        self.inv_fs = 1.0 / fs;
        self.sr_scale = fs / 44_100.0;
        self.ctrl_period = ((1024.0 * self.sr_scale) as u32).max(64);
        self.click_hi_dec = (-950.0 / fs).exp();
        self.click_lo_dec = (-420.0 / fs).exp();

        let tone = (self.tone_pct as f32 * 0.01).clamp(0.0, 1.0);
        let fc_tone = (16_500.0 * 0.094f32.powf(tone)).min(fs * 0.44);
        self.tone_alpha = 1.0 - (-2.0 * PI * fc_tone / fs).exp();
        self.crinkle_lp_alpha = 1.0 - (-2.0 * PI * 520.0 / fs).exp();
        self.head_alpha = 1.0 - (-2.0 * PI * 95.0 / fs).exp();
        self.dc_pole = 0.995f32.powf(44_100.0 / fs);
        self.hiss_lp_alpha = 1.0 - (-2.0 * PI * 2900.0 / fs).exp();
        self.hiss_hp_alpha = 1.0 - (-2.0 * PI * 220.0 / fs).exp();

        let sat = (self.sat_pct as f32 * 0.01).clamp(0.0, 1.0);
        self.sat_amt = sat * 0.92;
        self.drive = 1.0 + self.sat_amt * 3.35;
        self.bias = self.sat_amt * 0.105;
        self.bias_norm = gb_pade_tanh(self.drive * self.bias);
        let denom = gb_pade_tanh(self.drive).abs().max(0.001);
        self.makeup = (1.0 / denom) * (1.0 / (1.0 + 0.26 * self.sat_amt));

        let h = (self.hiss_pct as f32 * 0.01).clamp(0.0, 1.0);
        self.hiss_base_gain = (0.20 * h + 0.80 * h * h) * 0.068;

        let w = (self.wow_pct as f32 * 0.01).clamp(0.0, 1.0);
        let mean_dly_frames = 2.0 + (0.35 * w + 0.65 * w * w) * 260.0 * self.sr_scale;
        self.cur_delay_us = if self.is_tape_active() {
            (mean_dly_frames * 1_000_000.0 / fs) as u32
        } else {
            0
        };
    }

    fn fire_mech_click(&mut self, amp: f32) {
        self.click_hi_env = amp;
        self.click_lo_env = amp;
        self.click_hi_ph = 0.0;
        self.click_lo_ph = 0.0;
    }

    pub fn begin_pause(&mut self) -> bool {
        if !self.is_tape_active() || !self.pause_fx {
            return false;
        }
        if self.motor_mode == TapeMotorMode::Stopped || self.seeded_frames == 0 {
            self.park_stopped();
            return true;
        }
        self.ramp_start_speed = if self.motor_speed > 0.08 {
            self.motor_speed
        } else {
            1.0
        };
        self.ramp_prog = 0.0;
        self.pause_req_pending = true;
        self.motor_mode = TapeMotorMode::SpinDown;
        self.fire_mech_click(0.12);
        true
    }

    pub fn take_pause_completed(&mut self) -> bool {
        if self.pause_req_pending
            && self.motor_mode == TapeMotorMode::Stopped
            && self.click_lo_env <= 0.0005
        {
            self.pause_req_pending = false;
            true
        } else {
            false
        }
    }

    pub fn begin_cold_start(&mut self) {
        self.pause_req_pending = false;
        if !self.is_tape_active() || !self.pause_fx {
            self.motor_mode = TapeMotorMode::Run;
            self.motor_speed = 1.0;
            return;
        }
        let start_v = 0.14;
        self.ramp_start_speed = start_v;
        self.motor_speed = start_v;
        self.ramp_prog = 0.0;
        self.spinup_rate = 1.0 / (0.28 * (self.sample_rate as f32));
        self.motor_mode = TapeMotorMode::SpinUp;
        self.fire_mech_click(0.11);
    }

    pub fn begin_resume(&mut self) {
        self.pause_req_pending = false;
        if !self.is_tape_active() || !self.pause_fx {
            self.motor_mode = TapeMotorMode::Run;
            self.motor_speed = 1.0;
            return;
        }
        if self.motor_mode == TapeMotorMode::Run && self.motor_speed >= 0.999 {
            return;
        }
        let reversing_active = matches!(
            self.motor_mode,
            TapeMotorMode::SpinDown | TapeMotorMode::SpinUp
        ) && self.motor_speed > 0.0;
        // Preserve `seeded_frames`, `base_age`, and `in_accum` whenever the ring is already
        // seeded in the current epoch so resume accelerates from the exact parked sample!
        let start_v = if reversing_active {
            self.motor_speed.max(0.04)
        } else {
            0.14
        };
        self.ramp_start_speed = start_v;
        self.motor_speed = start_v;
        self.ramp_prog = 0.0;
        self.spinup_rate = 1.0 / (0.28 * (self.sample_rate as f32));
        self.motor_mode = TapeMotorMode::SpinUp;
        self.fire_mech_click(if reversing_active { 0.06 } else { 0.11 });
    }

    pub fn on_seek_or_stop(&mut self) {
        self.pause_req_pending = false;
        self.seeded_frames = 0;
        self.in_accum = 0.0;
        self.base_age = TAPE_SEED_FRAMES as f64;
        self.crinkle_env = 0.0;
        if self.was_manual_ff && self.is_tape_active() && self.pause_fx {
            self.was_manual_ff = false;
            self.ramp_start_speed = 0.36;
            self.motor_speed = 0.36;
            self.ramp_prog = 0.0;
            self.spinup_rate = 1.0 / (0.11 * (self.sample_rate as f32));
            self.motor_mode = TapeMotorMode::SpinUp;
        } else {
            self.was_manual_ff = false;
            self.motor_mode = TapeMotorMode::Run;
            self.motor_speed = 1.0;
        }
    }

    /// Set FF / Rewind scrub direction (`-1` = Rewind, `0` = Normal, `+1` = Fast-Forward).
    pub fn set_scrubbing_dir(&mut self, dir: i8) {
        let dir = dir.clamp(-1, 1);
        let prev = self.ff_dir;
        if dir == prev {
            return;
        }
        self.ff_dir = dir;
        if dir != 0 {
            self.was_manual_ff = true;
        }
        if !self.is_tape_active() || !self.ff_sound {
            return;
        }
        if dir != 0 {
            self.ff_last_dir = dir;
            if prev == 0 {
                self.ff_clack_hi_env = 0.10;
                self.ff_clack_lo_env = 0.08;
                self.ff_clack_nz_env = 0.06;
                self.ff_clack_hi_ph = 0.0;
                self.ff_clack_lo_ph = 0.0;
            }
        } else if prev != 0 {
            self.ff_clack_hi_env = 0.09;
            self.ff_clack_lo_env = 0.075;
            self.ff_clack_nz_env = 0.05;
            self.ff_clack_hi_ph = 0.0;
            self.ff_clack_lo_ph = 0.0;
        }
    }

    fn trigger_crinkle(&mut self, c: f32) {
        let r = xorshift32(&mut self.rng);
        let u1 = (r & 0xFFFF) as f32 * (1.0 / 65_535.0);
        let u2 = ((r >> 16) & 0xFFFF) as f32 * (1.0 / 65_535.0);
        let dur_s = 0.17 + u1 * 0.19;
        self.crinkle_env = 1.0;
        self.crinkle_dec = 1.0 / (dur_s * (self.sample_rate as f32));
        self.crinkle_snag_amp = (85.0 + (100.0 + 70.0 * u2) * c) * self.sr_scale;
        let depth = 0.42 + 0.48 * c;
        if (r & 1) == 0 {
            self.crinkle_drop_l = depth;
            self.crinkle_drop_r = depth * (0.45 + 0.35 * u2);
        } else {
            self.crinkle_drop_l = depth * (0.45 + 0.35 * u2);
            self.crinkle_drop_r = depth;
        }
    }

    fn step_control_block(&mut self) {
        let r = xorshift32(&mut self.rng);
        let bi1 = ((r & 0xFFFF) as i32 - 32_768) as f32 * (1.0 / 32_768.0);
        let bi2 = (((r >> 16) & 0xFFFF) as i32 - 32_768) as f32 * (1.0 / 32_768.0);
        self.wow_drift_tgt = (self.wow_drift_tgt * 0.78 + bi1 * 0.55).clamp(-1.0, 1.0);
        self.flut_drift = self.flut_drift * 0.72 + bi2 * 0.28;

        let c = (self.crinkle_pct as f32) * 0.01;
        if c > 0.02 && self.crinkle_env <= 0.001 && self.motor_speed > 0.5 {
            if self.frames_until_first_crease > 0 {
                if self.frames_until_first_crease <= self.ctrl_period {
                    self.frames_until_first_crease = 0;
                    if c >= 0.15 {
                        self.trigger_crinkle(c);
                        return;
                    }
                } else {
                    self.frames_until_first_crease -= self.ctrl_period;
                }
            }
            let prob = (0.0022 + 0.0165 * c * c) * c;
            let r2 = xorshift32(&mut self.rng);
            let u = (r2 & 0xFFFF) as f32 * (1.0 / 65_535.0);
            if u < prob {
                self.trigger_crinkle(c);
            }
        }
    }

    #[inline]
    fn compute_wow_targets(&self) -> (f32, f32) {
        let w = (self.wow_pct as f32) * 0.01;
        if w <= 0.001 {
            return (0.0, 0.0);
        }
        let wow_shape = 0.35 * w + 0.65 * w * w;
        let wow_span = wow_shape * 520.0 * self.sr_scale;
        let flut_span = wow_shape * 52.0 * self.sr_scale;

        let wow_raw = 0.50 * fast_sin2pi(self.wow1_ph)
            + 0.25 * fast_sin2pi(self.wow2_ph + 0.17)
            + 0.25 * self.wow_drift;
        let wow_u = (0.5 + 0.5 * wow_raw).max(0.0);

        let fl_l = 0.5 + 0.35 * fast_sin2pi(self.flut1_ph) + 0.15 * fast_sin2pi(self.flut2_ph);
        let fl_r = 0.5 + 0.35 * fast_sin2pi(self.flut1_ph + 0.07)
            - 0.15 * fast_sin2pi(self.flut2_ph + 0.03);

        let tgt_l = wow_u * wow_span + fl_l * flut_span;
        let tgt_r = wow_u * (wow_span * 0.985) + fl_r * flut_span + w * 3.5 * self.sr_scale;
        (tgt_l, tgt_r)
    }

    fn update_wow_subblock(&mut self, capstan_v: f32) {
        let w = (self.wow_pct as f32) * 0.01;
        if w <= 0.001 {
            self.dly_step_l = -self.dly_mod_l * (1.0 / LFO_SUBBLOCK as f32);
            self.dly_step_r = -self.dly_mod_r * (1.0 / LFO_SUBBLOCK as f32);
            self.lfo_rem = LFO_SUBBLOCK;
            return;
        }
        if capstan_v <= 0.001 {
            // Freeze physical tape lookback offset while capstan is stopped so resume never snaps!
            self.dly_step_l = 0.0;
            self.dly_step_r = 0.0;
            self.lfo_rem = LFO_SUBBLOCK;
            return;
        }
        let dt_sub = (LFO_SUBBLOCK as f32) * self.inv_fs * capstan_v;
        self.wow_drift += 0.008 * (self.wow_drift_tgt - self.wow_drift);

        self.wow1_ph += 0.58 * dt_sub;
        if self.wow1_ph >= 1.0 {
            self.wow1_ph -= 1.0;
        }
        self.wow2_ph += 1.37 * dt_sub;
        if self.wow2_ph >= 1.0 {
            self.wow2_ph -= 1.0;
        }
        self.flut1_ph += 7.4 * dt_sub;
        if self.flut1_ph >= 1.0 {
            self.flut1_ph -= 1.0;
        }
        self.flut2_ph += 12.9 * dt_sub;
        if self.flut2_ph >= 1.0 {
            self.flut2_ph -= 1.0;
        }

        let (tgt_l, tgt_r) = self.compute_wow_targets();
        self.dly_step_l = (tgt_l - self.dly_mod_l) * (1.0 / LFO_SUBBLOCK as f32);
        self.dly_step_r = (tgt_r - self.dly_mod_r) * (1.0 / LFO_SUBBLOCK as f32);
        self.lfo_rem = LFO_SUBBLOCK;
    }

    fn process_core_sample(&mut self, base_age_f: f32, capstan_v: f32, stop_fade: f32) -> (f32, f32) {
        self.ctrl_cnt += 1;
        if self.ctrl_cnt >= self.ctrl_period {
            self.ctrl_cnt = 0;
            self.step_control_block();
        }

        if self.lfo_rem == 0 {
            self.update_wow_subblock(capstan_v);
        }
        self.lfo_rem -= 1;
        self.dly_mod_l += self.dly_step_l;
        self.dly_mod_r += self.dly_step_r;

        let mut crease_env = 0.0f32;
        let mut crease_snag = 0.0f32;
        let mut rustle = 0.0f32;

        if self.crinkle_env > 0.0 && capstan_v > 0.02 {
            let p = 1.0 - self.crinkle_env;
            let env_main = fast_sin2pi(p * 0.5);
            let ripple = 0.62 + 0.38 * fast_sin2pi(p * 2.5);
            crease_env = env_main * (ripple * ripple);
            let snag_wave = 0.5 - 0.5 * fast_sin2pi(p + 0.25);
            crease_snag = self.crinkle_snag_amp * snag_wave * env_main;

            let rn = xorshift32(&mut self.rng);
            let wn = ((rn & 0xFFFF) as i32 - 32_768) as f32 * (1.0 / 32_768.0);
            self.crinkle_rustle_lp += 0.08 * (wn - self.crinkle_rustle_lp);
            rustle =
                self.crinkle_rustle_lp * crease_env * ((self.crinkle_pct as f32) * 0.01) * 0.032;

            self.crinkle_env = (self.crinkle_env - self.crinkle_dec * capstan_v).max(0.0);
        }

        let mut s_l = 0.0f32;
        let mut s_r = 0.0f32;

        if stop_fade > 0.0 {
            let dly_l = base_age_f + self.dly_mod_l + crease_snag;
            let dly_r = base_age_f + self.dly_mod_r + crease_snag * 0.93;
            s_l = sample_tape_ring(&self.ring_l, self.write_pos, dly_l);
            s_r = sample_tape_ring(&self.ring_r, self.write_pos, dly_r);

            if self.sat_amt > 0.001 {
                let sat_l =
                    (gb_pade_tanh((s_l + self.bias) * self.drive) - self.bias_norm) * self.makeup;
                let sat_r =
                    (gb_pade_tanh((s_r + self.bias) * self.drive) - self.bias_norm) * self.makeup;
                s_l = s_l * (1.0 - self.sat_amt) + sat_l * self.sat_amt;
                s_r = s_r * (1.0 - self.sat_amt) + sat_r * self.sat_amt;

                let dc_l = s_l - self.dc_in[0] + self.dc_pole * self.dc_out[0];
                self.dc_in[0] = s_l;
                self.dc_out[0] = dc_l;
                s_l = dc_l;

                let dc_r = s_r - self.dc_in[1] + self.dc_pole * self.dc_out[1];
                self.dc_in[1] = s_r;
                self.dc_out[1] = dc_r;
                s_r = dc_r;

                let hb_gain = 0.28 * self.sat_amt;
                self.head_lp[0] += self.head_alpha * (s_l - self.head_lp[0]);
                self.head_lp[1] += self.head_alpha * (s_r - self.head_lp[1]);
                s_l += self.head_lp[0] * hb_gain;
                s_r += self.head_lp[1] * hb_gain;
            }

            let eff_tone_alpha = self.tone_alpha * (0.25 + 0.75 * capstan_v.clamp(0.0, 1.0));
            self.tone_lp[0] += eff_tone_alpha * (s_l - self.tone_lp[0]);
            self.tone_lp[1] += eff_tone_alpha * (s_r - self.tone_lp[1]);
            s_l = self.tone_lp[0];
            s_r = self.tone_lp[1];

            if crease_env > 0.001 {
                self.crinkle_muffle_l[0] +=
                    self.crinkle_lp_alpha * (s_l - self.crinkle_muffle_l[0]);
                self.crinkle_muffle_l[1] +=
                    self.crinkle_lp_alpha * (self.crinkle_muffle_l[0] - self.crinkle_muffle_l[1]);
                self.crinkle_muffle_r[0] +=
                    self.crinkle_lp_alpha * (s_r - self.crinkle_muffle_r[0]);
                self.crinkle_muffle_r[1] +=
                    self.crinkle_lp_alpha * (self.crinkle_muffle_r[0] - self.crinkle_muffle_r[1]);

                let muf_mix = (crease_env * 0.90).min(1.0);
                s_l = s_l * (1.0 - muf_mix) + self.crinkle_muffle_l[1] * muf_mix;
                s_r = s_r * (1.0 - muf_mix) + self.crinkle_muffle_r[1] * muf_mix;

                let g_l = (1.0 - self.crinkle_drop_l * crease_env).max(0.08);
                let g_r = (1.0 - self.crinkle_drop_r * crease_env).max(0.08);
                s_l = s_l * g_l + rustle;
                s_r = s_r * g_r + rustle * 0.85;
            } else {
                self.crinkle_muffle_l = [s_l, s_l];
                self.crinkle_muffle_r = [s_r, s_r];
            }

            if self.hiss_base_gain > 0.00001 {
                let rh = xorshift32(&mut self.rng);
                let wn_l = ((rh & 0xFFFF) as i32 - 32_768) as f32 * (1.0 / 32_768.0);
                let wn_r = (((rh >> 16) & 0xFFFF) as i32 - 32_768) as f32 * (1.0 / 32_768.0);

                self.hiss_lp[0] += self.hiss_lp_alpha * (wn_l - self.hiss_lp[0]);
                self.hiss_lp[1] += self.hiss_lp_alpha * (wn_r - self.hiss_lp[1]);
                self.hiss_hp_lp[0] += self.hiss_hp_alpha * (wn_l - self.hiss_hp_lp[0]);
                self.hiss_hp_lp[1] += self.hiss_hp_alpha * (wn_r - self.hiss_hp_lp[1]);

                let air_l = (wn_l - self.hiss_hp_lp[0]) * 0.38 + self.hiss_lp[0] * 0.62;
                let air_r = (wn_r - self.hiss_hp_lp[1]) * 0.38 + self.hiss_lp[1] * 0.62;
                let v_gate = capstan_v.clamp(0.0, 1.0);
                let speed_gate = v_gate * v_gate;
                let hiss_gain = self.hiss_base_gain * speed_gate;
                s_l += air_l * hiss_gain;
                s_r += air_r * hiss_gain;
            }

            s_l *= stop_fade;
            s_r *= stop_fade;
        }

        if self.click_lo_env > 0.0005 {
            self.click_hi_ph += 1450.0 * self.inv_fs;
            self.click_lo_ph += 460.0 * self.inv_fs;
            let cl = fast_sin2pi(self.click_hi_ph) * self.click_hi_env * 0.55
                + fast_sin2pi(self.click_lo_ph) * self.click_lo_env * 0.45;
            s_l += cl;
            s_r += cl * 0.92;
            self.click_hi_env *= self.click_hi_dec;
            self.click_lo_env *= self.click_lo_dec;
        }

        if s_l.abs() > 0.96 {
            s_l = gb_pade_tanh(s_l);
        }
        if s_r.abs() > 0.96 {
            s_r = gb_pade_tanh(s_r);
        }
        self.last_out_l = s_l;
        self.last_out_r = s_r;
        (s_l, s_r)
    }

    fn seed_initial_frame(&mut self, l0: f32, r0: f32, consumed_seed_frame: bool) {
        let (tgt_l, tgt_r) = self.compute_wow_targets();
        self.dly_mod_l = tgt_l;
        self.dly_mod_r = tgt_r;
        self.dly_step_l = 0.0;
        self.dly_step_r = 0.0;
        self.lfo_rem = 0;
        self.tone_lp = [l0, r0];
        let lookback_slots =
            (tgt_l.max(tgt_r).ceil() as usize + (TAPE_SEED_FRAMES as usize) + 8)
                .min(TAPE_RING_FRAMES / 2);
        for _ in 0..lookback_slots {
            let wp = self.write_pos;
            self.ring_l[wp] = l0;
            self.ring_r[wp] = r0;
            self.write_pos = (wp + 1) & TAPE_RING_MASK;
        }
        self.seeded_frames = TAPE_SEED_FRAMES;
        if consumed_seed_frame {
            self.base_age = (TAPE_SEED_FRAMES as f64) + 1.0;
            self.in_accum = -1.0;
        } else {
            self.base_age = TAPE_SEED_FRAMES as f64;
            self.in_accum = 0.0;
        }
    }

    #[inline]
    pub fn needs_seed(&self) -> bool {
        self.is_tape_active() && self.seeded_frames < TAPE_SEED_FRAMES
    }

    #[inline]
    pub fn seed_from_pulled_frame(&mut self, l0: f32, r0: f32) {
        self.seed_initial_frame(l0, r0, true);
    }

    #[inline]
    pub fn in_demand(&self) -> f64 {
        self.in_accum
    }

    #[inline]
    pub fn push_varispeed_input(&mut self, l: f32, r: f32) {
        let wp = self.write_pos;
        self.ring_l[wp] = l;
        self.ring_r[wp] = r;
        self.write_pos = (wp + 1) & TAPE_RING_MASK;
        self.base_age += 1.0;
        self.in_accum -= 1.0;
    }

    #[inline]
    pub fn step_varispeed_envelope(&mut self) -> (f32, f32) {
        let capstan_v: f32;
        let mut stop_fade = 1.0f32;

        match self.motor_mode {
            TapeMotorMode::SpinDown => {
                self.ramp_prog += self.inv_fs * (1.0 / 0.34);
                if self.ramp_prog >= 1.0 {
                    self.ramp_prog = 1.0;
                    self.motor_speed = 0.0;
                    self.motor_mode = TapeMotorMode::Stopped;
                    self.click_hi_env = 0.0;
                    self.click_lo_env = 0.0;
                    capstan_v = 0.0;
                    stop_fade = 0.0;
                } else {
                    let rem = 1.0 - self.ramp_prog;
                    capstan_v = self.ramp_start_speed * rem * (0.35 + 0.65 * rem);
                    self.motor_speed = capstan_v;
                    if rem < 0.18 {
                        let u = rem * (1.0 / 0.18);
                        stop_fade = u * u * (3.0 - 2.0 * u);
                    }
                }
            }
            TapeMotorMode::Stopped => {
                capstan_v = 0.0;
                stop_fade = 0.0;
                self.motor_speed = 0.0;
            }
            TapeMotorMode::SpinUp => {
                self.ramp_prog += self.spinup_rate;
                if self.ramp_prog >= 1.0 {
                    self.ramp_prog = 1.0;
                    self.motor_mode = TapeMotorMode::Run;
                    self.motor_speed = 1.0;
                    capstan_v = 1.0;
                } else {
                    let u = self.ramp_prog;
                    let s_curve = u * u * (3.0 - 2.0 * u);
                    let bounce = fast_sin2pi(u * 0.5) * u * 0.038;
                    capstan_v =
                        self.ramp_start_speed + (1.0 - self.ramp_start_speed) * s_curve + bounce;
                    self.motor_speed = capstan_v;
                }
            }
            TapeMotorMode::Run => {
                self.motor_speed = 1.0;
                capstan_v = 1.0;
            }
        }

        if stop_fade > 0.0 {
            self.base_age -= capstan_v as f64;
            self.in_accum += capstan_v as f64;
        }
        (capstan_v, stop_fade)
    }

    #[inline]
    pub fn revert_varispeed_demand(&mut self, capstan_v: f32, stop_fade: f32) {
        if stop_fade > 0.0 {
            self.base_age += capstan_v as f64;
            self.in_accum -= capstan_v as f64;
        }
    }

    #[inline]
    pub fn render_varispeed_sample(&mut self, capstan_v: f32, stop_fade: f32) -> (f32, f32) {
        let age_f = self.base_age as f32;
        self.process_core_sample(age_f, capstan_v, stop_fade)
    }

    /// Process a steady-state (`1.0x` motor) cassette block in-place (`wasm32`-clean).
    pub fn process_steady_in_place(&mut self, interleaved: &mut [f32]) {
        if !self.is_tape_active() {
            return;
        }
        let frames = interleaved.len() / 2;
        if self.seeded_frames < TAPE_SEED_FRAMES && frames > 0 {
            self.seed_initial_frame(interleaved[0], interleaved[1], false);
        }

        let age_f = self.base_age as f32;
        for i in 0..frames {
            let wp = self.write_pos;
            self.ring_l[wp] = interleaved[i * 2];
            self.ring_r[wp] = interleaved[i * 2 + 1];
            self.write_pos = (wp + 1) & TAPE_RING_MASK;

            let (yl, yr) = self.process_core_sample(age_f, 1.0, 1.0);
            interleaved[i * 2] = yl;
            interleaved[i * 2 + 1] = yr;
        }
    }

    /// Apply the click-free `5 ms` raised-cosine music scrub mute/unmute ramp AND overlay
    /// the `0.40x` electro-mechanical FF/Rewind motor whir when `Tape Mode + FF/RW Sound` is on!
    pub fn apply_scrub_and_ff_motor_in_place(&mut self, interleaved: &mut [f32]) {
        let frames = interleaved.len() / 2;
        if frames == 0 {
            return;
        }
        let fs = self.sample_rate.max(8_000) as f32;
        let inv_fs = 1.0 / fs;

        // 1. Click-free 5 ms raised-cosine scrub mute/unmute ramp (`240` frames @ `48 kHz`)
        let mute_music = self.ff_dir != 0;
        let step = 1.0 / (0.005 * fs).max(8.0);
        if mute_music {
            for i in 0..frames {
                if self.scrub_phase <= 0.0 {
                    self.scrub_phase = 0.0;
                    interleaved[i * 2..].fill(0.0);
                    break;
                }
                self.scrub_phase = (self.scrub_phase - step).max(0.0);
                // Raised cosine `0.5 * (1.0 - cos(pi * p))` -> C1 continuous zero-derivative endpoints!
                let g = 0.5 * (1.0 - (PI * self.scrub_phase).cos());
                interleaved[i * 2] *= g;
                interleaved[i * 2 + 1] *= g;
            }
        } else if self.scrub_phase < 1.0 {
            for i in 0..frames {
                if self.scrub_phase >= 1.0 {
                    self.scrub_phase = 1.0;
                    break;
                }
                self.scrub_phase = (self.scrub_phase + step).min(1.0);
                let g = 0.5 * (1.0 - (PI * self.scrub_phase).cos());
                interleaved[i * 2] *= g;
                interleaved[i * 2 + 1] *= g;
            }
        }

        // 2. Overlay 0.40x electro-mechanical FF / Rewind motor whir (`tape_deck_fx.c` 1:1)
        if !self.ff_sound_active() {
            return;
        }

        let accel = 1.0 - (-inv_fs / 0.085).exp();
        let brake = 1.0 - (-inv_fs / 0.018).exp();
        let dec_hi = (-780.0 * inv_fs).exp();
        let dec_lo = (-340.0 * inv_fs).exp();
        let dec_nz = (-1100.0 * inv_fs).exp();
        let f_body = 2.0 * (PI * 690.0 * inv_fs).sin();
        let q_body = 0.55f32;
        let f_tape = 2.0 * (PI * 2150.0 * inv_fs).sin();
        let q_tape = 0.85f32;

        for i in 0..frames {
            let dir = self.ff_dir;
            let tgt_vel = if dir != 0 { 1.0 } else { 0.0 };
            self.ff_vel += (tgt_vel - self.ff_vel) * if dir != 0 { accel } else { brake };
            if self.ff_vel < 0.0005 && dir == 0 {
                self.ff_vel = 0.0;
            }

            let vel = self.ff_vel;
            let mut sig_l = 0.0f32;
            let mut sig_r = 0.0f32;

            let r = xorshift32(&mut self.ff_rng);
            let wn = ((r & 0xFFFF) as i32 - 32_768) as f32 * (1.0 / 32_768.0);

            if vel > 0.001 {
                let dir_pitch = if self.ff_last_dir < 0 { 1.07 } else { 1.00 };
                let speed_pitch = (0.42 + 0.58 * vel) * dir_pitch;

                self.ff_hub_ph += (14.5 * speed_pitch) * inv_fs;
                if self.ff_hub_ph >= 1.0 {
                    self.ff_hub_ph -= 1.0;
                }
                let hub_wobble = fast_sin2pi(self.ff_hub_ph);
                let spline_wave = fast_sin2pi(self.ff_hub_ph * 6.0 + 0.25);
                let spline_tick = if spline_wave > 0.86 {
                    (spline_wave - 0.86) * 7.0
                } else {
                    0.0
                };

                let jitter = 1.0 + 0.018 * hub_wobble + 0.008 * wn;
                self.ff_motor_ph += (225.0 * speed_pitch * jitter) * inv_fs;
                if self.ff_motor_ph >= 1.0 {
                    self.ff_motor_ph -= 1.0;
                }
                self.ff_gear_ph += (585.0 * speed_pitch * jitter) * inv_fs;
                if self.ff_gear_ph >= 1.0 {
                    self.ff_gear_ph -= 1.0;
                }

                let comm = fast_sin2pi(self.ff_motor_ph)
                    + 0.42 * fast_sin2pi(self.ff_motor_ph * 2.0)
                    + 0.22 * fast_sin2pi(self.ff_gear_ph);
                let motor_raw = gb_pade_tanh(comm * 0.85 + wn * 0.28);
                let hp_b = motor_raw - self.ff_body_lp - q_body * self.ff_body_bp;
                self.ff_body_bp += f_body * hp_b;
                self.ff_body_lp += f_body * self.ff_body_bp;
                let motor_body = self.ff_body_bp * 0.72 + self.ff_body_lp * 0.35;

                let hp_t = wn - self.ff_tape_lp - q_tape * self.ff_tape_bp;
                self.ff_tape_bp += f_tape * hp_t;
                self.ff_tape_lp += f_tape * self.ff_tape_bp;
                let tape_whir =
                    self.ff_tape_bp * (0.68 + 0.32 * hub_wobble) + spline_tick * wn * 0.30;

                let mech = (motor_body * 0.055 + tape_whir * 0.048) * vel * FF_MOTOR_GAIN;
                let pan = if self.ff_last_dir < 0 { -0.14 } else { 0.14 };
                sig_l += mech * (1.0 - pan);
                sig_r += mech * (1.0 + pan);
            }

            if self.ff_clack_lo_env > 0.0005 {
                self.ff_clack_hi_ph += 1720.0 * inv_fs;
                self.ff_clack_lo_ph += 540.0 * inv_fs;
                let clack = (fast_sin2pi(self.ff_clack_hi_ph) * self.ff_clack_hi_env
                    + fast_sin2pi(self.ff_clack_lo_ph) * self.ff_clack_lo_env
                    + wn * self.ff_clack_nz_env)
                    * FF_MOTOR_GAIN;
                sig_l += clack;
                sig_r += clack;
                self.ff_clack_hi_env *= dec_hi;
                self.ff_clack_lo_env *= dec_lo;
                self.ff_clack_nz_env *= dec_nz;
            }

            interleaved[i * 2] = (interleaved[i * 2] + sig_l).clamp(-1.0, 1.0);
            interleaved[i * 2 + 1] = (interleaved[i * 2 + 1] + sig_r).clamp(-1.0, 1.0);
        }
    }
}
