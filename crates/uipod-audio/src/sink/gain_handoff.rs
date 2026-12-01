//! Deterministic, platform-independent real-time output gain & mode-handoff controller
//! (`SinkGainController`) enforcing zero-spike `hw:0,0` (Direct DAC) <-> `"Playback"` (`dmix`)
//! transitions across 5 strict stages:
//!
//! 1. **Step 1 (`FadeOut` + `SilentDrain`)**: Smooth `~6 ms` (`288` frames @ `48 kHz`) raised-cosine
//!    fade-out from `current_sw_gain` down to exact `0.0`, followed by `1` full silent period of
//!    bit-exact `0`s written into the old PCM handle.
//! 2. **Step 2 (`CloseOldPcm`)**: Old PCM handle closes while amplitude is `0.0`.
//! 3. **Step 3 (`ReconfigureMixer`)**: Hardware mixer (`hw:audiocodec` `'digital volume'`) updates
//!    while zero audio is playing.
//! 4. **Step 4 (`OpenNewPcm`)**: New PCM handle opens with `current_sw_gain = (0.0, 0.0)` (NEVER `1.0`
//!    and NEVER stale foreground near-unity SW gain!).
//! 5. **Step 5 (`FadeIn`)**: Smooth `~20 ms` (`960` frames @ `48 kHz`) raised-cosine ramp from
//!    `0.0 -> target_sw_gain` (`user_vol * bg_trim` in `dmix` mode, or hybrid remainder in `hw:0,0`).

use std::f32::consts::PI;

use crate::sink::ddb_to_linear_gain;

/// Default Step 1 fade-out duration in milliseconds (`288` frames @ `48 kHz`).
pub const HANDOFF_FADE_OUT_MS: u32 = 6;
/// Default Step 5 fade-in duration in milliseconds (`960` frames @ `48 kHz`).
pub const HANDOFF_FADE_IN_MS: u32 = 20;
/// Steady-state live volume / `msettings.bin` slewing duration in milliseconds (`~256` frames @ `48 kHz`).
pub const STEADY_SLEW_MS: u32 = 6;

/// Compute linear stereo background software gains `(gain_l, gain_r)` in shared `dmix` mode:
/// `user_vol * bg_trim`, where `fg_vol_*_ddb` is user volume in tenth-dB (`<= -600` = mute)
/// and `bg_trim_ddb` is background trim in tenth-dB (`<= -480` = mute, `0` = unity trim).
#[inline]
pub fn compute_bg_sw_gains_ddb(
    fg_vol_l_ddb: i32,
    fg_vol_r_ddb: i32,
    bg_trim_ddb: i32,
) -> (f32, f32) {
    if bg_trim_ddb <= -480 {
        return (0.0, 0.0);
    }
    let trim = ddb_to_linear_gain(bg_trim_ddb.clamp(-480, 0));
    let ul = ddb_to_linear_gain(fg_vol_l_ddb.clamp(-600, 0));
    let ur = ddb_to_linear_gain(fg_vol_r_ddb.clamp(-600, 0));
    ((ul * trim).clamp(0.0, 1.0), (ur * trim).clamp(0.0, 1.0))
}

#[inline]
fn ms_to_frames(sample_rate: u32, ms: u32, min_frames: usize) -> usize {
    let sr = sample_rate.clamp(8_000, 192_000) as usize;
    ((sr * (ms as usize)) / 1000).max(min_frames)
}

/// Smooth `[0.0 ..= 1.0]` raised-cosine interpolation curve with zero derivative at both endpoints.
#[inline]
fn raised_cosine_unit(progress_0_to_1: f32) -> f32 {
    let t = progress_0_to_1.clamp(0.0, 1.0);
    0.5 * (1.0 - (PI * t).cos())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandoffPhase {
    /// Normal playback; smoothly slews `current_gain -> target_gain` if `slew_pos < slew_total`.
    Steady,
    /// Step 1a: Raised-cosine fade-out from `fade_start` down to exact `(0.0, 0.0)`.
    FadeOut {
        target_bg_mode: bool,
        req_seq: u64,
        pos_frames: usize,
        total_frames: usize,
    },
    /// Step 1b: Emitting `1` full silent period of exact `0`s into the currently open PCM handle.
    SilentDrain {
        target_bg_mode: bool,
        req_seq: u64,
        rem_frames: usize,
    },
    /// Barrier after Step 1 completes: ready for Step 2 (close old PCM) -> Step 3 (HW mixer) -> Step 4 (open new PCM).
    ReadyToSwitchDevice {
        target_bg_mode: bool,
        req_seq: u64,
    },
    /// Step 5: Smooth raised-cosine fade-in from `(0.0, 0.0) -> target_gain` on the newly opened PCM handle.
    FadeIn {
        pos_frames: usize,
        total_frames: usize,
    },
}

/// Allocation-free sample-accurate software gain & 5-step ALSA mode handoff state machine.
#[derive(Clone, Debug)]
pub struct SinkGainController {
    sample_rate: u32,
    bg_mode: bool,
    phase: HandoffPhase,

    current_gain_l: f32,
    current_gain_r: f32,
    target_gain_l: f32,
    target_gain_r: f32,

    fade_start_l: f32,
    fade_start_r: f32,
    pending_silent_frames: usize,

    slew_start_l: f32,
    slew_start_r: f32,
    slew_pos_frames: usize,
    slew_total_frames: usize,

    fade_out_frames: usize,
    fade_in_frames: usize,

    pending_external_reload: bool,
}

impl SinkGainController {
    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate.clamp(8_000, 192_000);
        let slew_frames = ms_to_frames(sr, STEADY_SLEW_MS, 32);
        Self {
            sample_rate: sr,
            bg_mode: false,
            phase: HandoffPhase::Steady,
            // Explicitly start at 0.0 (NEVER 1.0!) so neither cold boot nor reopen can flash unity gain.
            current_gain_l: 0.0,
            current_gain_r: 0.0,
            target_gain_l: 0.0,
            target_gain_r: 0.0,
            fade_start_l: 0.0,
            fade_start_r: 0.0,
            pending_silent_frames: 512,
            slew_start_l: 0.0,
            slew_start_r: 0.0,
            slew_pos_frames: slew_frames,
            slew_total_frames: slew_frames,
            fade_out_frames: ms_to_frames(sr, HANDOFF_FADE_OUT_MS, 64),
            fade_in_frames: ms_to_frames(sr, HANDOFF_FADE_IN_MS, 128),
            pending_external_reload: false,
        }
    }

    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        let sr = sample_rate.clamp(8_000, 192_000);
        if self.sample_rate == sr {
            return;
        }
        self.sample_rate = sr;
        self.fade_out_frames = ms_to_frames(sr, HANDOFF_FADE_OUT_MS, 64);
        self.fade_in_frames = ms_to_frames(sr, HANDOFF_FADE_IN_MS, 128);
        self.slew_total_frames = ms_to_frames(sr, STEADY_SLEW_MS, 32);
        if self.slew_pos_frames > self.slew_total_frames {
            self.slew_pos_frames = self.slew_total_frames;
        }
    }

    #[inline]
    pub fn bg_mode(&self) -> bool {
        self.bg_mode
    }

    #[inline]
    pub fn phase(&self) -> HandoffPhase {
        self.phase
    }

    #[inline]
    pub fn current_gains(&self) -> (f32, f32) {
        (self.current_gain_l, self.current_gain_r)
    }

    #[inline]
    pub fn target_gains(&self) -> (f32, f32) {
        (self.target_gain_l, self.target_gain_r)
    }

    /// Returns `true` while Steps 1–4 of a mode handoff are in flight (`FadeOut`, `SilentDrain`,
    /// or `ReadyToSwitchDevice`). External `msettings.bin` mixer reloads must be deferred while `true`.
    #[inline]
    pub fn is_handoff_in_progress(&self) -> bool {
        matches!(
            self.phase,
            HandoffPhase::FadeOut { .. }
                | HandoffPhase::SilentDrain { .. }
                | HandoffPhase::ReadyToSwitchDevice { .. }
        )
    }

    /// Returns `true` when PCM output is already at `0.0` and only silent zero frames need to be
    /// drained (`SilentDrain` or `ReadyToSwitchDevice`), allowing the sink to emit bit-exact `0`s
    /// without advancing/discarding decoded track audio.
    #[inline]
    pub fn is_draining_silence(&self) -> bool {
        matches!(
            self.phase,
            HandoffPhase::SilentDrain { .. } | HandoffPhase::ReadyToSwitchDevice { .. }
        )
    }

    #[inline]
    pub fn is_ready_to_switch_device(&self) -> bool {
        matches!(self.phase, HandoffPhase::ReadyToSwitchDevice { .. })
    }

    #[inline]
    pub fn ready_switch_request(&self) -> Option<(bool, u64)> {
        match self.phase {
            HandoffPhase::ReadyToSwitchDevice {
                target_bg_mode,
                req_seq,
            } => Some((target_bg_mode, req_seq)),
            _ => None,
        }
    }

    /// Coalesce an external `inotify` `msettings.bin` reload while a mode handoff is in flight.
    #[inline]
    pub fn defer_external_reload(&mut self) {
        self.pending_external_reload = true;
    }

    #[inline]
    pub fn take_deferred_external_reload(&mut self) -> bool {
        let was = self.pending_external_reload;
        self.pending_external_reload = false;
        was
    }

    /// Reset `current_gain = (0.0, 0.0)` when the sink is suspended/closed so the next resume
    /// fades in cleanly from `0.0`.
    pub fn reset_to_zero_for_suspend(&mut self) {
        self.current_gain_l = 0.0;
        self.current_gain_r = 0.0;
        self.slew_start_l = 0.0;
        self.slew_start_r = 0.0;
        self.slew_pos_frames = self.slew_total_frames;
        self.phase = HandoffPhase::Steady;
    }

    /// Arm a click-free raised-cosine micro-ramp (`0.0 -> target_gain` over `ramp_ms`, e.g. `4 ms`)
    /// when waking an internal ALSA PCM stream from idle park without closing its handle.
    pub fn begin_wake_micro_ramp_ms(&mut self, ramp_ms: u32) {
        if self.is_handoff_in_progress() {
            return;
        }
        let frames = ms_to_frames(self.sample_rate, ramp_ms.max(1), 32);
        self.current_gain_l = 0.0;
        self.current_gain_r = 0.0;
        self.slew_start_l = 0.0;
        self.slew_start_r = 0.0;
        self.slew_pos_frames = self.slew_total_frames;
        self.phase = HandoffPhase::FadeIn {
            pos_frames: 0,
            total_frames: frames,
        };
    }

    /// Smoothly slew `current_gain` from its instantaneous value toward `(target_l, target_r)`
    /// without ever snapping to `1.0` or resetting `current_gain` above `max(current_gain, target)`.
    pub fn update_target_gain_smooth(&mut self, target_l: f32, target_r: f32) {
        let tl = target_l.clamp(0.0, 1.0);
        let tr = target_r.clamp(0.0, 1.0);

        if self.is_handoff_in_progress() {
            return;
        }

        if (tl - self.target_gain_l).abs() < 1e-7 && (tr - self.target_gain_r).abs() < 1e-7 {
            return;
        }

        // Start slewing strictly from the current instantaneous gain (e.g. mid-FadeIn or Steady).
        self.slew_start_l = self.current_gain_l;
        self.slew_start_r = self.current_gain_r;
        self.target_gain_l = tl;
        self.target_gain_r = tr;
        self.slew_pos_frames = 0;
        self.phase = HandoffPhase::Steady;
    }

    /// Update `bg_mode` and smoothly slew to `(target_l, target_r)` on routes (such as Bluetooth A2DP
    /// or USB DAC) that stay open continuously across minimize/restore without reopening a PCM handle.
    pub fn set_bg_mode_and_slew(&mut self, new_bg_mode: bool, target_l: f32, target_r: f32) {
        self.bg_mode = new_bg_mode;
        self.pending_external_reload = false;
        let tl = target_l.clamp(0.0, 1.0);
        let tr = target_r.clamp(0.0, 1.0);
        self.slew_start_l = self.current_gain_l;
        self.slew_start_r = self.current_gain_r;
        self.target_gain_l = tl;
        self.target_gain_r = tr;
        self.slew_pos_frames = 0;
        self.phase = HandoffPhase::Steady;
    }

    /// Snap both `current_gain` and `target_gain` immediately (used only for deterministic test setup
    /// when initializing a pre-existing steady state).
    pub fn set_steady_gain_immediate(&mut self, bg_mode: bool, gain_l: f32, gain_r: f32) {
        let gl = gain_l.clamp(0.0, 1.0);
        let gr = gain_r.clamp(0.0, 1.0);
        self.bg_mode = bg_mode;
        self.current_gain_l = gl;
        self.current_gain_r = gr;
        self.target_gain_l = gl;
        self.target_gain_r = gr;
        self.slew_start_l = gl;
        self.slew_start_r = gr;
        self.slew_pos_frames = self.slew_total_frames;
        self.phase = HandoffPhase::Steady;
    }

    /// Initiate a `Foreground <-> Background` (or device route) handoff.
    ///
    /// - When `audio_active_and_handle_open == true` and current gain is non-zero, enters Step 1
    ///   (`FadeOut` over `~6 ms` + `SilentDrain` of `1` full `silent_period_frames` period of `0`s).
    /// - When `audio_active_and_handle_open == false` (paused/stopped or handle closed), skips the
    ///   PCM fade delay and enters `ReadyToSwitchDevice` immediately (`< 2 ms` switch).
    pub fn begin_handoff(
        &mut self,
        target_bg_mode: bool,
        req_seq: u64,
        audio_active_and_handle_open: bool,
        silent_period_frames: usize,
    ) {
        let silent_frames = silent_period_frames.max(256);
        self.pending_silent_frames = silent_frames;

        if !audio_active_and_handle_open {
            self.current_gain_l = 0.0;
            self.current_gain_r = 0.0;
            self.phase = HandoffPhase::ReadyToSwitchDevice {
                target_bg_mode,
                req_seq,
            };
            return;
        }

        // If already silent in SilentDrain / ReadyToSwitchDevice, update target & finish remaining drain.
        match self.phase {
            HandoffPhase::ReadyToSwitchDevice { .. } => {
                self.current_gain_l = 0.0;
                self.current_gain_r = 0.0;
                self.phase = HandoffPhase::ReadyToSwitchDevice {
                    target_bg_mode,
                    req_seq,
                };
                return;
            }
            HandoffPhase::SilentDrain { rem_frames, .. } => {
                self.current_gain_l = 0.0;
                self.current_gain_r = 0.0;
                self.phase = HandoffPhase::SilentDrain {
                    target_bg_mode,
                    req_seq,
                    rem_frames,
                };
                return;
            }
            _ => {}
        }

        if self.current_gain_l <= 1e-7 && self.current_gain_r <= 1e-7 {
            self.current_gain_l = 0.0;
            self.current_gain_r = 0.0;
            self.phase = HandoffPhase::SilentDrain {
                target_bg_mode,
                req_seq,
                rem_frames: silent_frames,
            };
            return;
        }

        self.fade_start_l = self.current_gain_l;
        self.fade_start_r = self.current_gain_r;
        self.phase = HandoffPhase::FadeOut {
            target_bg_mode,
            req_seq,
            pos_frames: 0,
            total_frames: self.fade_out_frames,
        };
    }

    /// Complete Step 4 (after Step 2 closed the old PCM handle and Step 3 reconfigured the HW mixer
    /// while silent): explicitly pins `current_gain = (0.0, 0.0)` and enters Step 5 (`FadeIn`
    /// `0.0 -> (target_l, target_r)` over `~20 ms`).
    pub fn complete_device_switch_and_begin_fade_in(
        &mut self,
        new_bg_mode: bool,
        target_l: f32,
        target_r: f32,
    ) {
        let tl = target_l.clamp(0.0, 1.0);
        let tr = target_r.clamp(0.0, 1.0);
        self.bg_mode = new_bg_mode;
        // CRITICAL INVARIANT: NEVER initialize to 1.0 or retain stale foreground SW gain!
        self.current_gain_l = 0.0;
        self.current_gain_r = 0.0;
        self.target_gain_l = tl;
        self.target_gain_r = tr;
        self.slew_start_l = 0.0;
        self.slew_start_r = 0.0;
        self.slew_pos_frames = self.slew_total_frames;
        self.pending_external_reload = false;
        self.phase = HandoffPhase::FadeIn {
            pos_frames: 0,
            total_frames: self.fade_in_frames,
        };
    }

    /// Advance the gain envelope by 1 stereo frame and return `(gain_l, gain_r)` for this frame.
    #[inline]
    pub fn step_frame_gains(&mut self) -> (f32, f32) {
        match self.phase {
            HandoffPhase::Steady => {
                if self.slew_pos_frames < self.slew_total_frames {
                    self.slew_pos_frames += 1;
                    let w = raised_cosine_unit(
                        (self.slew_pos_frames as f32) / (self.slew_total_frames as f32),
                    );
                    self.current_gain_l =
                        self.slew_start_l + (self.target_gain_l - self.slew_start_l) * w;
                    self.current_gain_r =
                        self.slew_start_r + (self.target_gain_r - self.slew_start_r) * w;
                    if self.slew_pos_frames >= self.slew_total_frames {
                        self.current_gain_l = self.target_gain_l;
                        self.current_gain_r = self.target_gain_r;
                    }
                } else {
                    self.current_gain_l = self.target_gain_l;
                    self.current_gain_r = self.target_gain_r;
                }
                (self.current_gain_l, self.current_gain_r)
            }
            HandoffPhase::FadeOut {
                target_bg_mode,
                req_seq,
                pos_frames,
                total_frames,
            } => {
                let next_pos = pos_frames + 1;
                if next_pos >= total_frames {
                    self.current_gain_l = 0.0;
                    self.current_gain_r = 0.0;
                    self.phase = HandoffPhase::SilentDrain {
                        target_bg_mode,
                        req_seq,
                        rem_frames: self.pending_silent_frames,
                    };
                } else {
                    let keep = 1.0 - raised_cosine_unit((next_pos as f32) / (total_frames as f32));
                    self.current_gain_l = self.fade_start_l * keep;
                    self.current_gain_r = self.fade_start_r * keep;
                    self.phase = HandoffPhase::FadeOut {
                        target_bg_mode,
                        req_seq,
                        pos_frames: next_pos,
                        total_frames,
                    };
                }
                (self.current_gain_l, self.current_gain_r)
            }
            HandoffPhase::SilentDrain {
                target_bg_mode,
                req_seq,
                rem_frames,
            } => {
                self.current_gain_l = 0.0;
                self.current_gain_r = 0.0;
                if rem_frames <= 1 {
                    self.phase = HandoffPhase::ReadyToSwitchDevice {
                        target_bg_mode,
                        req_seq,
                    };
                } else {
                    self.phase = HandoffPhase::SilentDrain {
                        target_bg_mode,
                        req_seq,
                        rem_frames: rem_frames - 1,
                    };
                }
                (0.0, 0.0)
            }
            HandoffPhase::ReadyToSwitchDevice { .. } => {
                self.current_gain_l = 0.0;
                self.current_gain_r = 0.0;
                (0.0, 0.0)
            }
            HandoffPhase::FadeIn {
                pos_frames,
                total_frames,
            } => {
                // Frame 0 of FadeIn starts at exact 0.0 (`pos_frames == 0` -> `w == 0.0` on first sample
                // if evaluated pre-increment, reaching exact `target_gain` at `total_frames`).
                let w = raised_cosine_unit((pos_frames as f32) / (total_frames as f32));
                self.current_gain_l = self.target_gain_l * w;
                self.current_gain_r = self.target_gain_r * w;
                let next_pos = pos_frames + 1;
                if next_pos >= total_frames {
                    self.phase = HandoffPhase::Steady;
                    self.slew_pos_frames = self.slew_total_frames;
                } else {
                    self.phase = HandoffPhase::FadeIn {
                        pos_frames: next_pos,
                        total_frames,
                    };
                }
                (self.current_gain_l, self.current_gain_r)
            }
        }
    }

    /// Apply per-sample gain envelope in-place to interleaved stereo `f32` PCM (`len == frames * 2`).
    pub fn apply_f32_in_place(&mut self, interleaved_f32: &mut [f32]) {
        let frames = interleaved_f32.len() / 2;
        for i in 0..frames {
            let (gl, gr) = self.step_frame_gains();
            if gl == 0.0 && gr == 0.0 {
                interleaved_f32[i * 2] = 0.0;
                interleaved_f32[i * 2 + 1] = 0.0;
            } else {
                interleaved_f32[i * 2] *= gl;
                interleaved_f32[i * 2 + 1] *= gr;
            }
        }
    }

    /// Fill `dst_interleaved` (`len == frames * 2`) with bit-exact `0i16` silence while advancing
    /// `SilentDrain` -> `ReadyToSwitchDevice` without pulling/wasting decoded track frames.
    pub fn fill_silent_drain_s16(&mut self, dst_interleaved: &mut [i16]) {
        let frames = dst_interleaved.len() / 2;
        dst_interleaved[..frames * 2].fill(0);
        for _ in 0..frames {
            let _ = self.step_frame_gains();
        }
    }

    /// Quantize interleaved stereo `f32` (`[-1.0, 1.0]`) to `S16_LE` with sample-by-sample gain
    /// ramping and TPDF dither (emitting bit-exact `0i16` whenever instantaneous gain is `0.0`).
    pub fn quantize_f32_to_s16_with_envelope(
        &mut self,
        src_interleaved: &[f32],
        dst_interleaved: &mut [i16],
        rng_state: &mut u32,
    ) {
        let frames = (src_interleaved.len() / 2).min(dst_interleaved.len() / 2);
        let mut rng = if *rng_state == 0 {
            0x9E37_79B9
        } else {
            *rng_state
        };
        for i in 0..frames {
            let (gl, gr) = self.step_frame_gains();
            let in_l = src_interleaved[i * 2];
            let in_r = src_interleaved[i * 2 + 1];
            if (gl == 0.0 && gr == 0.0) || (in_l == 0.0 && in_r == 0.0) {
                dst_interleaved[i * 2] = 0;
                dst_interleaved[i * 2 + 1] = 0;
                continue;
            }
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            let r1 = ((rng & 0xFFFF) as f32) * (1.0 / 65_535.0);
            let r2 = ((rng >> 16) as f32) * (1.0 / 65_535.0);
            let tpdf = (r1 - r2) * 0.5;

            let sl = if gl == 0.0 || in_l == 0.0 {
                0
            } else {
                (in_l * gl * 32_767.0 + tpdf)
                    .round()
                    .clamp(-32_768.0, 32_767.0) as i16
            };
            let sr = if gr == 0.0 || in_r == 0.0 {
                0
            } else {
                (in_r * gr * 32_767.0 - tpdf)
                    .round()
                    .clamp(-32_768.0, 32_767.0) as i16
            };
            dst_interleaved[i * 2] = sl;
            dst_interleaved[i * 2 + 1] = sr;
        }
        *rng_state = rng;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 48_000;
    const HW0_PERIOD: usize = 512;
    const DMIX_PERIOD: usize = 1024;

    fn render_440hz_period(buf: &mut [f32], start_frame: usize, frames: usize) {
        for i in 0..frames {
            let phase = 2.0 * PI * 440.0 * ((start_frame + i) as f32) / (SR as f32);
            let s = phase.sin(); // Full-scale 0 dBFS (1.0 peak)
            buf[i * 2] = s;
            buf[i * 2 + 1] = s;
        }
    }

    #[test]
    fn foreground_to_background_handoff_has_zero_gain_spike_across_every_sample() {
        // 1. Foreground Direct DAC (`hw:0,0`) hybrid volume:
        //    HW attenuation = -30 dB (`0.031622777`), foreground `sw_gain` = `0.95`
        //    -> physical speaker peak = `0.95 * 10^(-30/20) = 0.030041638`
        let fg_hw_gain: f32 = 10.0f32.powf(-30.0 / 20.0);
        let fg_sw_gain: f32 = 0.95;
        let bg_hw_gain: f32 = 1.0; // 0 dB (`dmix` / NextUI codec `digital volume = 0`)
        let bg_sw_gain: f32 = 0.025; // ~ -32 dB (`user_vol * bg_trim`)

        let mut ctl = SinkGainController::new(SR);
        ctl.set_steady_gain_immediate(false, fg_sw_gain, fg_sw_gain);

        let mut active_hw_gain = fg_hw_gain;
        let mut active_period = HW0_PERIOD;
        let mut dither_rng = 0xA5A5_5A5Au32;
        let mut f32_buf = vec![0.0f32; DMIX_PERIOD * 2];
        let mut s16_buf = vec![0i16; DMIX_PERIOD * 2];
        let mut tone_frame = 0usize;

        // Measure baseline steady-state foreground physical speaker peak over 4 periods (`2,048` frames)
        let mut initial_foreground_speaker_peak = 0.0f32;
        for _ in 0..4 {
            render_440hz_period(&mut f32_buf, tone_frame, active_period);
            tone_frame += active_period;
            ctl.quantize_f32_to_s16_with_envelope(
                &f32_buf[..active_period * 2],
                &mut s16_buf[..active_period * 2],
                &mut dither_rng,
            );
            for &s in &s16_buf[..active_period * 2] {
                let pcm_norm = (s as f32).abs() / 32_767.0;
                let spk = pcm_norm * active_hw_gain;
                initial_foreground_speaker_peak = initial_foreground_speaker_peak.max(spk);
            }
        }
        assert!(
            (initial_foreground_speaker_peak - fg_hw_gain * fg_sw_gain).abs() < 5e-4,
            "unexpected initial_foreground_speaker_peak={initial_foreground_speaker_peak}"
        );

        // 2. Trigger `set_background_mode(true)` (`hw:0,0 -> dmix`)
        ctl.begin_handoff(true, 1, true, active_period);
        assert!(ctl.is_handoff_in_progress());

        let mut max_speaker_peak = 0.0f32;
        let mut contiguous_silent_samples_before_switch = 0usize;
        let mut switched_device = false;
        let mut first_sample_after_switch_gain = None;

        // Step through the entire handoff + steady-state background (`12` periods)
        for _ in 0..12 {
            let pf = active_period;
            if ctl.is_draining_silence() {
                ctl.fill_silent_drain_s16(&mut s16_buf[..pf * 2]);
            } else {
                render_440hz_period(&mut f32_buf, tone_frame, pf);
                tone_frame += pf;
                ctl.quantize_f32_to_s16_with_envelope(
                    &f32_buf[..pf * 2],
                    &mut s16_buf[..pf * 2],
                    &mut dither_rng,
                );
            }

            for frame_idx in 0..pf {
                let sl = s16_buf[frame_idx * 2];
                let sr = s16_buf[frame_idx * 2 + 1];
                if !switched_device {
                    if sl == 0 && sr == 0 {
                        contiguous_silent_samples_before_switch += 1;
                    } else {
                        contiguous_silent_samples_before_switch = 0;
                    }
                } else if first_sample_after_switch_gain.is_none() {
                    first_sample_after_switch_gain = Some(sl.abs().max(sr.abs()));
                }

                let pcm_peak = (sl.abs().max(sr.abs()) as f32) / 32_767.0;
                let spk_amp = pcm_peak * active_hw_gain;
                max_speaker_peak = max_speaker_peak.max(spk_amp);
                assert!(
                    spk_amp <= initial_foreground_speaker_peak + 1e-4,
                    "GAIN SPIKE DETECTED during fg->bg handoff: spk_amp={spk_amp} > baseline={initial_foreground_speaker_peak}"
                );
            }

            // Steps 2 -> 3 -> 4 execute ONLY once Step 1 fade-out + 1 full silent period finished!
            if let Some((target_bg, _seq)) = ctl.ready_switch_request() {
                assert!(target_bg);
                assert!(
                    contiguous_silent_samples_before_switch >= HW0_PERIOD,
                    "must write >= 1 full silent period ({HW0_PERIOD} frames) before closing hw:0,0, got {contiguous_silent_samples_before_switch}"
                );
                // Step 2: Close `hw:0,0` while silent
                // Step 3: Raise `hw:audiocodec` gain `-30 dB -> 0 dB` (`1.0`) while zero audio plays
                active_hw_gain = bg_hw_gain;
                // Step 4: Open `"Playback"` (`dmix`) with `current_sw_gain = 0.0` -> `target = 0.025`
                active_period = DMIX_PERIOD;
                ctl.complete_device_switch_and_begin_fade_in(true, bg_sw_gain, bg_sw_gain);
                assert_eq!(ctl.current_gains(), (0.0, 0.0));
                switched_device = true;
            }
        }

        assert!(switched_device, "handoff must have completed device switch");
        assert_eq!(
            first_sample_after_switch_gain,
            Some(0),
            "very first sample on newly opened dmix handle must start at exact 0 amplitude"
        );
        assert_eq!(ctl.phase(), HandoffPhase::Steady);
        assert!((ctl.current_gains().0 - bg_sw_gain).abs() < 1e-6);

        // Verify post-handoff steady-state speaker peak matches `bg_sw_gain * bg_hw_gain` (`0.025`)
        let mut post_bg_peak = 0.0f32;
        render_440hz_period(&mut f32_buf, tone_frame, active_period);
        ctl.quantize_f32_to_s16_with_envelope(
            &f32_buf[..active_period * 2],
            &mut s16_buf[..active_period * 2],
            &mut dither_rng,
        );
        for &s in &s16_buf[..active_period * 2] {
            post_bg_peak = post_bg_peak.max(((s as f32).abs() / 32_767.0) * active_hw_gain);
        }
        assert!(
            (post_bg_peak - bg_sw_gain).abs() < 5e-4,
            "expected steady bg speaker peak ~{bg_sw_gain}, got {post_bg_peak}"
        );
        assert!(max_speaker_peak <= initial_foreground_speaker_peak + 1e-4);
    }

    #[test]
    fn background_to_foreground_reverse_handoff_has_zero_gain_spike_across_every_sample() {
        let bg_hw_gain: f32 = 1.0; // `dmix` 0 dB HW gain
        let bg_sw_gain: f32 = 0.025; // ~ -32 dB SW attenuation
        let fg_hw_gain: f32 = 10.0f32.powf(-30.0 / 20.0); // `hw:0,0` -30 dB HW attenuation
        let fg_sw_gain: f32 = 0.95; // foreground near-unity SW remainder
        let target_foreground_speaker_peak = fg_hw_gain * fg_sw_gain;

        let mut ctl = SinkGainController::new(SR);
        ctl.set_steady_gain_immediate(true, bg_sw_gain, bg_sw_gain);

        let mut active_hw_gain = bg_hw_gain;
        let mut active_period = DMIX_PERIOD;
        let mut dither_rng = 0x1234_5678u32;
        let mut f32_buf = vec![0.0f32; DMIX_PERIOD * 2];
        let mut s16_buf = vec![0i16; DMIX_PERIOD * 2];
        let mut tone_frame = 0usize;

        // Trigger reverse handoff `set_background_mode(false)` (`dmix -> hw:0,0`)
        ctl.begin_handoff(false, 2, true, active_period);

        let mut switched_device = false;
        let mut contiguous_silent_samples_before_switch = 0usize;

        for _ in 0..14 {
            let pf = active_period;
            if ctl.is_draining_silence() {
                ctl.fill_silent_drain_s16(&mut s16_buf[..pf * 2]);
            } else {
                render_440hz_period(&mut f32_buf, tone_frame, pf);
                tone_frame += pf;
                ctl.quantize_f32_to_s16_with_envelope(
                    &f32_buf[..pf * 2],
                    &mut s16_buf[..pf * 2],
                    &mut dither_rng,
                );
            }

            for frame_idx in 0..pf {
                let sl = s16_buf[frame_idx * 2];
                let sr = s16_buf[frame_idx * 2 + 1];
                if !switched_device {
                    if sl == 0 && sr == 0 {
                        contiguous_silent_samples_before_switch += 1;
                    } else {
                        contiguous_silent_samples_before_switch = 0;
                    }
                }
                let pcm_peak = (sl.abs().max(sr.abs()) as f32) / 32_767.0;
                let spk_amp = pcm_peak * active_hw_gain;
                assert!(
                    spk_amp <= target_foreground_speaker_peak + 1e-4,
                    "GAIN SPIKE DETECTED during bg->fg restore: spk_amp={spk_amp} > target_fg={target_foreground_speaker_peak}"
                );
            }

            if let Some((target_bg, _seq)) = ctl.ready_switch_request() {
                assert!(!target_bg);
                assert!(
                    contiguous_silent_samples_before_switch >= DMIX_PERIOD,
                    "must write >= 1 full silent dmix period ({DMIX_PERIOD} frames) before closing dmix, got {contiguous_silent_samples_before_switch}"
                );
                // Step 2: Close `dmix` while silent
                // Step 3: Set `hw:audiocodec` `'digital volume'` to -30 dB BEFORE opening `hw:0,0`
                active_hw_gain = fg_hw_gain;
                // Step 4: Open `hw:0,0` with `current_sw_gain = 0.0` -> `target = 0.95`
                active_period = HW0_PERIOD;
                ctl.complete_device_switch_and_begin_fade_in(false, fg_sw_gain, fg_sw_gain);
                assert_eq!(ctl.current_gains(), (0.0, 0.0));
                switched_device = true;
            }
        }

        assert!(switched_device);
        assert_eq!(ctl.phase(), HandoffPhase::Steady);
        assert!((ctl.current_gains().0 - fg_sw_gain).abs() < 1e-6);
    }

    #[test]
    fn mid_handoff_external_mixer_reload_defers_and_post_handoff_slews_without_resetting() {
        let mut ctl = SinkGainController::new(SR);
        ctl.set_steady_gain_immediate(false, 0.95, 0.95);
        ctl.begin_handoff(true, 1, true, HW0_PERIOD);

        // External `inotify` `msettings.bin` event fires mid-handoff: must coalesce, NOT snap gain!
        assert!(ctl.is_handoff_in_progress());
        ctl.defer_external_reload();
        ctl.update_target_gain_smooth(1.0, 1.0); // ignored while handoff in progress!

        let mut buf = vec![1.0f32; HW0_PERIOD * 2];
        while !ctl.is_ready_to_switch_device() {
            buf.fill(1.0);
            ctl.apply_f32_in_place(&mut buf);
            for &s in &buf {
                assert!(s <= 0.95 + 1e-6);
            }
        }
        assert!(ctl.take_deferred_external_reload());

        // Complete Step 4 into background mode (`target_sw_gain = 0.025`)
        ctl.complete_device_switch_and_begin_fade_in(true, 0.025, 0.025);
        for _ in 0..3 {
            buf.fill(1.0);
            ctl.apply_f32_in_place(&mut buf);
            for &s in &buf {
                assert!(s <= 0.025 + 1e-6);
            }
        }

        // Subsequent `msettings.bin` reload in background mode (`target = 0.020`):
        // must slew smoothly from `0.025 -> 0.020` and NEVER reset above `0.025` or to `1.0`!
        ctl.update_target_gain_smooth(0.020, 0.020);
        buf.fill(1.0);
        ctl.apply_f32_in_place(&mut buf);
        for &s in &buf {
            assert!(
                (0.020 - 1e-6..=0.025 + 1e-6).contains(&s),
                "slewed sample {s} escaped [0.020, 0.025]!"
            );
        }

        // Verify `compute_bg_sw_gains_ddb` computes `user_vol * bg_trim` (never `1.0` when attenuated!)
        let (gl, gr) = compute_bg_sw_gains_ddb(-300, -300, -20); // -30 dB user * -2 dB trim = -32 dB
        assert!((gl - 10.0f32.powf(-32.0 / 20.0)).abs() < 1e-5);
        assert_eq!(gl, gr);
        assert_eq!(compute_bg_sw_gains_ddb(-300, -300, -480), (0.0, 0.0));
        assert_eq!(compute_bg_sw_gains_ddb(-600, -600, 0), (0.0, 0.0));
    }

    #[test]
    fn paused_or_stopped_engine_background_handoff_switches_under_2ms() {
        let (engine, _null_sink) = crate::AudioEngine::new_with_null_sink(SR, 2048);
        let t0 = std::time::Instant::now();
        engine.begin_background_handoff(true);
        let dt_to_bg = t0.elapsed();
        assert!(
            dt_to_bg.as_millis() < 2,
            "stopped/paused fg->bg handoff took {dt_to_bg:?} (>= 2ms)"
        );

        let t1 = std::time::Instant::now();
        engine.begin_background_handoff(false);
        let dt_to_fg = t1.elapsed();
        assert!(
            dt_to_fg.as_millis() < 2,
            "stopped/paused bg->fg handoff took {dt_to_fg:?} (>= 2ms)"
        );

        // Also verify SinkGainController skips fade delay immediately when paused/stopped
        let mut ctl = SinkGainController::new(SR);
        ctl.set_steady_gain_immediate(false, 0.95, 0.95);
        ctl.begin_handoff(true, 7, false, HW0_PERIOD);
        assert!(ctl.is_ready_to_switch_device());
        assert_eq!(ctl.current_gains(), (0.0, 0.0));
    }
}
