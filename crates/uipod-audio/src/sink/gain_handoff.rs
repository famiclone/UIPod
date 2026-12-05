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

/// Hardware ALSA / UAC PCM sample formats negotiated for internal codecs & external USB-C DACs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PcmSampleFormat {
    /// `SND_PCM_FORMAT_S16_LE = 2`: signed 16-bit LE (`2` bytes/sample, `4` bytes/stereo frame).
    S16Le,
    /// `SND_PCM_FORMAT_S24_LE = 6`: signed 24-bit LE in low 3 bytes of 32-bit word (`4` bytes/sample, `8` bytes/stereo frame).
    S24Le,
    /// `SND_PCM_FORMAT_S24_3LE = 32`: packed 3-byte signed 24-bit LE (`3` bytes/sample, `6` bytes/stereo frame).
    S24_3Le,
    /// `SND_PCM_FORMAT_S32_LE = 10`: signed 32-bit LE (`4` bytes/sample, `8` bytes/stereo frame).
    S32Le,
}

impl PcmSampleFormat {
    /// Preferred negotiation order for external UAC1/UAC2 USB-C DACs (highest dynamic range first).
    pub const USB_DAC_CANDIDATES: [Self; 4] = [
        Self::S32Le,
        Self::S24_3Le,
        Self::S24Le,
        Self::S16Le,
    ];

    #[inline]
    pub const fn alsa_format_code(self) -> i32 {
        match self {
            Self::S16Le => 2,
            Self::S24Le => 6,
            Self::S24_3Le => 32,
            Self::S32Le => 10,
        }
    }

    #[inline]
    pub const fn bytes_per_sample(self) -> usize {
        match self {
            Self::S16Le => 2,
            Self::S24_3Le => 3,
            Self::S24Le | Self::S32Le => 4,
        }
    }

    #[inline]
    pub const fn bytes_per_stereo_frame(self) -> usize {
        self.bytes_per_sample() * 2
    }
}

#[inline]
fn write_one_sample_le(dst: &mut [u8], fmt: PcmSampleFormat, sample: f32, gain: f32, dither: f32) {
    if !sample.is_finite() || !gain.is_finite() || gain == 0.0 || sample == 0.0 {
        dst.fill(0);
        return;
    }
    match fmt {
        PcmSampleFormat::S16Le => {
            let d = if (gain - 1.0).abs() < 1e-7 { 0.0 } else { dither };
            let v = (sample * gain * 32_767.0 + d)
                .round()
                .clamp(-32_767.0, 32_767.0) as i16;
            dst.copy_from_slice(&v.to_le_bytes());
        }
        PcmSampleFormat::S24_3Le => {
            let d = if (gain - 1.0).abs() < 1e-7 {
                0.0
            } else {
                dither as f64
            };
            let v = ((sample as f64) * (gain as f64) * 8_388_607.0 + d)
                .round()
                .clamp(-8_388_607.0, 8_388_607.0) as i32;
            dst[0] = v as u8;
            dst[1] = (v >> 8) as u8;
            dst[2] = (v >> 16) as u8;
        }
        PcmSampleFormat::S24Le => {
            let d = if (gain - 1.0).abs() < 1e-7 {
                0.0
            } else {
                dither as f64
            };
            let v = ((sample as f64) * (gain as f64) * 8_388_607.0 + d)
                .round()
                .clamp(-8_388_607.0, 8_388_607.0) as i32;
            let u = (v as u32) & 0x00FF_FFFF;
            dst.copy_from_slice(&u.to_le_bytes());
        }
        PcmSampleFormat::S32Le => {
            let v = ((sample as f64) * (gain as f64) * 2_147_483_647.0)
                .round()
                .clamp(-2_147_483_647.0, 2_147_483_647.0) as i32;
            dst.copy_from_slice(&v.to_le_bytes());
        }
    }
}

/// Pack interleaved stereo `f32` (`[-1.0, 1.0]`) with `32-bit float` `(gain_l, gain_r)` scaling
/// (exact bit-perfect unity when `gain == 1.0`, exact bit-zero `0` when `gain == 0.0` or `sample == 0.0`)
/// into `dst_bytes` using `fmt`, returning `(frames_packed, all_zero)`.
pub fn pack_f32_stereo_to_pcm_bytes(
    src_interleaved: &[f32],
    dst_bytes: &mut [u8],
    fmt: PcmSampleFormat,
    gain_l: f32,
    gain_r: f32,
    rng_state: &mut u32,
) -> (usize, bool) {
    let bpf = fmt.bytes_per_stereo_frame();
    let bps = fmt.bytes_per_sample();
    let frames = (src_interleaved.len() / 2).min(dst_bytes.len() / bpf);
    if (gain_l == 0.0 && gain_r == 0.0) || frames == 0 {
        dst_bytes[..frames * bpf].fill(0);
        return (frames, true);
    }
    let mut rng = if *rng_state == 0 {
        0x9E37_79B9
    } else {
        *rng_state
    };
    let mut all_zero = true;
    for i in 0..frames {
        let in_l = src_interleaved[i * 2];
        let in_r = src_interleaved[i * 2 + 1];
        let base = i * bpf;
        if in_l == 0.0 && in_r == 0.0 {
            dst_bytes[base..base + bpf].fill(0);
            continue;
        }
        rng ^= rng << 13;
        rng ^= rng >> 17;
        rng ^= rng << 5;
        let r1 = ((rng & 0xFFFF) as f32) * (1.0 / 65_535.0);
        let r2 = ((rng >> 16) as f32) * (1.0 / 65_535.0);
        let tpdf = (r1 - r2) * 0.5;

        write_one_sample_le(&mut dst_bytes[base..base + bps], fmt, in_l, gain_l, tpdf);
        write_one_sample_le(
            &mut dst_bytes[base + bps..base + bpf],
            fmt,
            in_r,
            gain_r,
            -tpdf,
        );
        if all_zero && dst_bytes[base..base + bpf].iter().any(|&b| b != 0) {
            all_zero = false;
        }
    }
    *rng_state = rng;
    (frames, all_zero)
}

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

/// Compute route-aware linear software gains `(gain_l, gain_r)`:
/// - On external `UsbDac` (`is_usb_dac == true`), internal `dmix` `bg_trim_ddb` is **never**
///   applied — foreground and minimized background modes produce identical full-scale gain
///   (`1.0` exact `0 dBFS` unity at `0 ddb` / `100%` volume).
/// - On shared internal `dmix` (`!is_usb_dac && background_mode`), applies `user_vol * bg_trim`.
#[inline]
pub fn compute_route_sw_gains_ddb(
    is_usb_dac: bool,
    background_mode: bool,
    fg_vol_l_ddb: i32,
    fg_vol_r_ddb: i32,
    bg_trim_ddb: i32,
) -> (f32, f32) {
    let vl = fg_vol_l_ddb.clamp(-600, 0);
    let vr = fg_vol_r_ddb.clamp(-600, 0);
    if is_usb_dac || !background_mode {
        (ddb_to_linear_gain(vl), ddb_to_linear_gain(vr))
    } else {
        compute_bg_sw_gains_ddb(vl, vr, bg_trim_ddb)
    }
}

/// Returns `true` when an ALSA Simple Mixer (`snd_mixer_selem`) element on an external USB card
/// (`hw:<card>`, `card >= 1`) is a playback output control that should be unmuted and set to
/// `0 dB` digital unity — while strictly excluding microphone, capture, sidetone, or loopback paths.
pub fn should_init_usb_playback_selem(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lc = trimmed.to_ascii_lowercase();
    const BLOCKLIST: &[&str] = &[
        "mic",
        "capture",
        "sidetone",
        "side tone",
        "loopback",
        "monitor",
        "boost",
        "line in",
        "aux in",
        "iec958 in",
        "spdif in",
    ];
    !BLOCKLIST.iter().any(|bad| lc.contains(bad))
}

/// Target hardware volume setting for an external USB UAC ALSA playback mixer element.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsbUnityVolumeTarget {
    /// Set to `0 dB` (`0` in ALSA `0.01 dB` units), clamping out any `+dB` digital boost `> 0 dB`.
    DbZero,
    /// Set to `100%` of raw integer `min..max` (`max_dB <= 0` or no dB TLV table reported).
    RawMax(i64),
}

/// Resolve the safe `0 dB` unity target for an ALSA UAC playback mixer element:
/// - When dB range `(min_db, max_db)` is reported (`max_db > min_db`) and `max_db > 0`, clamps at
///   `0 dB` (`DbZero`) so positive digital boost above `0 dB` never clips.
/// - When `max_db == 0`, returns `DbZero` (which also equals `100%` of raw `min..max`).
/// - When `max_db < 0` or dB range is unavailable, falls back to `100%` of `raw_min..raw_max`.
#[inline]
pub fn resolve_usb_selem_unity_target(
    db_range_centidb: Option<(i64, i64)>,
    raw_range: Option<(i64, i64)>,
) -> Option<UsbUnityVolumeTarget> {
    if let Some((min_db, max_db)) = db_range_centidb {
        if max_db > min_db {
            if max_db >= 0 {
                return Some(UsbUnityVolumeTarget::DbZero);
            }
            if let Some((raw_min, raw_max)) = raw_range {
                if raw_max > raw_min {
                    return Some(UsbUnityVolumeTarget::RawMax(raw_max));
                }
            }
        }
    }
    if let Some((raw_min, raw_max)) = raw_range {
        if raw_max > raw_min {
            return Some(UsbUnityVolumeTarget::RawMax(raw_max));
        }
    }
    None
}

/// Proportional raw step fallback (`<= 0 dB`) if `snd_mixer_selem_set_playback_dB_all` rejects `0`.
#[inline]
pub fn compute_usb_raw_zero_db_fallback(
    min_db: i64,
    max_db: i64,
    raw_min: i64,
    raw_max: i64,
) -> i64 {
    if raw_max <= raw_min {
        return raw_max;
    }
    if max_db <= 0 || max_db <= min_db {
        return raw_max;
    }
    if min_db >= 0 {
        return raw_min;
    }
    let span_db = (max_db - min_db) as i128;
    let zero_off = (0i64 - min_db) as i128;
    let span_raw = (raw_max - raw_min) as i128;
    let step = raw_min as i128 + (zero_off * span_raw) / span_db;
    (step as i64).clamp(raw_min, raw_max)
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

    /// Fill `frames` stereo frames of `dst_bytes` (`frames * fmt.bytes_per_stereo_frame()`) with
    /// bit-exact `0u8` silence while advancing `SilentDrain` -> `ReadyToSwitchDevice`.
    pub fn fill_silent_drain_bytes(&mut self, dst_bytes: &mut [u8], frames: usize, fmt: PcmSampleFormat) {
        let bpf = fmt.bytes_per_stereo_frame();
        let n = frames.min(dst_bytes.len() / bpf);
        dst_bytes[..n * bpf].fill(0);
        for _ in 0..n {
            let _ = self.step_frame_gains();
        }
    }

    /// Pack interleaved stereo `f32` (`[-1.0, 1.0]`) into `dst_bytes` using `fmt` (`S32_LE`,
    /// `S24_3LE`, `S24_LE`, or `S16_LE`) with sample-by-sample `32-bit float` gain ramping,
    /// returning `(frames_packed, all_zero)`.
    pub fn pack_f32_to_pcm_bytes_with_envelope(
        &mut self,
        src_interleaved: &[f32],
        dst_bytes: &mut [u8],
        fmt: PcmSampleFormat,
        rng_state: &mut u32,
    ) -> (usize, bool) {
        let bpf = fmt.bytes_per_stereo_frame();
        let bps = fmt.bytes_per_sample();
        let frames = (src_interleaved.len() / 2).min(dst_bytes.len() / bpf);
        let mut rng = if *rng_state == 0 {
            0x9E37_79B9
        } else {
            *rng_state
        };
        let mut all_zero = true;
        for i in 0..frames {
            let (gl, gr) = self.step_frame_gains();
            let in_l = src_interleaved[i * 2];
            let in_r = src_interleaved[i * 2 + 1];
            let base = i * bpf;
            if (gl == 0.0 && gr == 0.0) || (in_l == 0.0 && in_r == 0.0) {
                dst_bytes[base..base + bpf].fill(0);
                continue;
            }
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            let r1 = ((rng & 0xFFFF) as f32) * (1.0 / 65_535.0);
            let r2 = ((rng >> 16) as f32) * (1.0 / 65_535.0);
            let tpdf = (r1 - r2) * 0.5;

            write_one_sample_le(&mut dst_bytes[base..base + bps], fmt, in_l, gl, tpdf);
            write_one_sample_le(
                &mut dst_bytes[base + bps..base + bpf],
                fmt,
                in_r,
                gr,
                -tpdf,
            );
            if all_zero && dst_bytes[base..base + bpf].iter().any(|&b| b != 0) {
                all_zero = false;
            }
        }
        *rng_state = rng;
        (frames, all_zero)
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

    #[test]
    fn usb_dac_full_scale_1khz_sine_packing_reaches_0dbfs_across_all_formats() {
        // 1. Feed a 0 dBFS (1.0f32 peak) 1 kHz sine wave at 48 kHz through RenderCore in UsbDac
        //    mode (hp35_route_is_codec = false even with 3.5mm jack inserted, flat/default DSP)
        //    and pack at 100% Brick volume (0 ddb) across S32_LE, S24_LE, S24_3LE, and S16_LE.
        let frames = 960usize; // 20 ms = 20 complete 1 kHz cycles @ 48 kHz
        let (engine, null_sink) = crate::AudioEngine::new_with_null_sink(SR, 1024);
        engine.set_hp35_jack(true);
        // Simulate UsbDac active route (`hp35_route_is_codec = false`): 3.5mm warmth shelf must NOT cut headroom!
        engine.set_hp35_route_is_codec(false);

        let mut cfg = uipod_core::config::DspConfig::default();
        cfg.direct_dac_hw0 = true;
        engine.apply_dsp(cfg, None);
        engine.set_volume_ddb(0, 0);

        // Write a full-scale 0 dBFS 1 kHz stereo WAV and render end-to-end through AudioEngine -> RenderCore
        let tmp_wav = std::env::temp_dir().join(format!(
            "uipod_usbdac_0dbfs_1khz_{}.wav",
            std::process::id()
        ));
        {
            let wav_frames = frames * 4;
            let data_bytes = (wav_frames * 4) as u32;
            let mut wav = Vec::with_capacity(44 + data_bytes as usize);
            wav.extend_from_slice(b"RIFF");
            wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
            wav.extend_from_slice(b"WAVEfmt ");
            wav.extend_from_slice(&16u32.to_le_bytes());
            wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
            wav.extend_from_slice(&2u16.to_le_bytes()); // Stereo
            wav.extend_from_slice(&SR.to_le_bytes());
            wav.extend_from_slice(&(SR * 4).to_le_bytes());
            wav.extend_from_slice(&4u16.to_le_bytes());
            wav.extend_from_slice(&16u16.to_le_bytes());
            wav.extend_from_slice(b"data");
            wav.extend_from_slice(&data_bytes.to_le_bytes());
            for i in 0..wav_frames {
                let s = (2.0 * PI * 1_000.0 * (i as f32) / (SR as f32)).sin();
                let v = (s * 32_767.0).round().clamp(-32_767.0, 32_767.0) as i16;
                wav.extend_from_slice(&v.to_le_bytes());
                wav.extend_from_slice(&(-v).to_le_bytes());
            }
            std::fs::write(&tmp_wav, &wav).expect("write test 1khz wav");
        }
        engine.set_queue(
            vec![crate::decoder::QueueTrack::from_path(
                1,
                tmp_wav.to_string_lossy().into_owned(),
            )],
            false,
            0,
        );
        engine.play_index(0, 0);
        let engine_rendered = null_sink.render_frames(frames * 2, 256);
        let _ = std::fs::remove_file(&tmp_wav);
        let engine_peak = engine_rendered[frames * 2..]
            .iter()
            .fold(0.0f32, |acc, &x| acc.max(x.abs()));
        assert!(
            engine_peak >= 0.999,
            "AudioEngine RenderCore peak in UsbDac mode had hidden attenuation: {engine_peak}"
        );

        // Also feed exact 1.0f32 0 dBFS 1 kHz stereo sine wave into all 4 PCM packers
        let mut src_sine = vec![0.0f32; frames * 2];
        for i in 0..frames {
            let phase = 2.0 * PI * 1_000.0 * (i as f32) / (SR as f32);
            let s = phase.sin();
            src_sine[i * 2] = s;
            src_sine[i * 2 + 1] = -s;
        }
        let mut dsp = crate::dsp::DspChain::new(SR);
        dsp.apply_config(&cfg, None, true);
        dsp.eq_spatial.set_hp35_route_state(true, false);
        dsp.process_post_speed_in_place(&mut src_sine);
        drop(null_sink);
        drop(engine);

        let (gain_fg_l, gain_fg_r) = compute_route_sw_gains_ddb(true, false, 0, 0, -280);
        assert_eq!((gain_fg_l, gain_fg_r), (1.0, 1.0));

        // --- S32_LE (`[-2_147_483_647, +2_147_483_647]`) ---
        let mut ctl_s32 = SinkGainController::new(SR);
        ctl_s32.set_steady_gain_immediate(false, gain_fg_l, gain_fg_r);
        let mut bytes_s32 = vec![0u8; frames * PcmSampleFormat::S32Le.bytes_per_stereo_frame()];
        let mut rng = 0x1234_5678u32;
        let (packed_s32, zero_s32) = ctl_s32.pack_f32_to_pcm_bytes_with_envelope(
            &src_sine,
            &mut bytes_s32,
            PcmSampleFormat::S32Le,
            &mut rng,
        );
        assert_eq!(packed_s32, frames);
        assert!(!zero_s32);
        let mut max_s32 = i32::MIN;
        let mut min_s32 = i32::MAX;
        for chunk in bytes_s32.chunks_exact(4) {
            let v = i32::from_le_bytes(chunk.try_into().unwrap());
            max_s32 = max_s32.max(v);
            min_s32 = min_s32.min(v);
        }
        assert!(
            (max_s32 as f64) >= 0.99 * (i32::MAX as f64),
            "S32_LE positive peak too low: {max_s32} (expected >= 99% of {})",
            i32::MAX
        );
        assert!(
            (min_s32 as f64) <= -0.99 * (i32::MAX as f64),
            "S32_LE negative peak too high: {min_s32}"
        );

        // --- S24_LE (`[-8_388_607, +8_388_607]` in low 24 bits of 32-bit word) ---
        let mut ctl_s24 = SinkGainController::new(SR);
        ctl_s24.set_steady_gain_immediate(false, gain_fg_l, gain_fg_r);
        let mut bytes_s24 = vec![0u8; frames * PcmSampleFormat::S24Le.bytes_per_stereo_frame()];
        let (packed_s24, zero_s24) = ctl_s24.pack_f32_to_pcm_bytes_with_envelope(
            &src_sine,
            &mut bytes_s24,
            PcmSampleFormat::S24Le,
            &mut rng,
        );
        assert_eq!(packed_s24, frames);
        assert!(!zero_s24);
        let mut max_s24 = i32::MIN;
        let mut min_s24 = i32::MAX;
        for chunk in bytes_s24.chunks_exact(4) {
            assert_eq!(chunk[3], 0, "S24_LE top pad byte must be 0x00");
            let raw = u32::from_le_bytes(chunk.try_into().unwrap());
            let signed24 = ((raw << 8) as i32) >> 8;
            max_s24 = max_s24.max(signed24);
            min_s24 = min_s24.min(signed24);
        }
        assert!(
            (max_s24 as f64) >= 0.99 * 8_388_607.0,
            "S24_LE positive peak too low: {max_s24}"
        );
        assert!(
            (min_s24 as f64) <= -0.99 * 8_388_607.0,
            "S24_LE negative peak too high: {min_s24}"
        );

        // --- S24_3LE (`[-8_388_607, +8_388_607]` packed 3-byte LE) ---
        let mut ctl_s24_3 = SinkGainController::new(SR);
        ctl_s24_3.set_steady_gain_immediate(false, gain_fg_l, gain_fg_r);
        let mut bytes_s24_3 =
            vec![0u8; frames * PcmSampleFormat::S24_3Le.bytes_per_stereo_frame()];
        let (packed_s24_3, zero_s24_3) = ctl_s24_3.pack_f32_to_pcm_bytes_with_envelope(
            &src_sine,
            &mut bytes_s24_3,
            PcmSampleFormat::S24_3Le,
            &mut rng,
        );
        assert_eq!(packed_s24_3, frames);
        assert!(!zero_s24_3);
        let mut max_s24_3 = i32::MIN;
        let mut min_s24_3 = i32::MAX;
        for chunk in bytes_s24_3.chunks_exact(3) {
            let raw = (chunk[0] as u32) | ((chunk[1] as u32) << 8) | ((chunk[2] as u32) << 16);
            let signed24 = ((raw << 8) as i32) >> 8;
            max_s24_3 = max_s24_3.max(signed24);
            min_s24_3 = min_s24_3.min(signed24);
        }
        assert!(
            (max_s24_3 as f64) >= 0.99 * 8_388_607.0,
            "S24_3LE positive peak too low: {max_s24_3}"
        );
        assert!(
            (min_s24_3 as f64) <= -0.99 * 8_388_607.0,
            "S24_3LE negative peak too high: {min_s24_3}"
        );

        // --- S16_LE (`[-32_767, +32_767]`) ---
        let mut ctl_s16 = SinkGainController::new(SR);
        ctl_s16.set_steady_gain_immediate(false, gain_fg_l, gain_fg_r);
        let mut bytes_s16 = vec![0u8; frames * PcmSampleFormat::S16Le.bytes_per_stereo_frame()];
        let (packed_s16, zero_s16) = ctl_s16.pack_f32_to_pcm_bytes_with_envelope(
            &src_sine,
            &mut bytes_s16,
            PcmSampleFormat::S16Le,
            &mut rng,
        );
        assert_eq!(packed_s16, frames);
        assert!(!zero_s16);
        let mut max_s16 = i16::MIN;
        let mut min_s16 = i16::MAX;
        for chunk in bytes_s16.chunks_exact(2) {
            let v = i16::from_le_bytes(chunk.try_into().unwrap());
            max_s16 = max_s16.max(v);
            min_s16 = min_s16.min(v);
        }
        assert!(
            (max_s16 as f64) >= 0.99 * 32_767.0,
            "S16_LE positive peak too low: {max_s16}"
        );
        assert!(
            (min_s16 as f64) <= -0.99 * 32_767.0,
            "S16_LE negative peak too high: {min_s16}"
        );
    }

    #[test]
    fn usb_dac_gain_ignores_bg_trim_across_foreground_and_background_modes() {
        // Even with heavy -28 dB (`-280 ddb`) or mute `-480 ddb` internal `dmix` background trim,
        // `UsbDac` software gain MUST remain identical in foreground and minimized background mode!
        for &vol_ddb in &[0, -60, -180] {
            for &bg_trim_ddb in &[-240, -300, -480] {
                let fg_gains = compute_route_sw_gains_ddb(true, false, vol_ddb, vol_ddb, bg_trim_ddb);
                let bg_gains = compute_route_sw_gains_ddb(true, true, vol_ddb, vol_ddb, bg_trim_ddb);
                assert_eq!(
                    fg_gains, bg_gains,
                    "UsbDac gain changed between foreground and background (vol_ddb={vol_ddb}, bg_trim_ddb={bg_trim_ddb})"
                );
                let expected = ddb_to_linear_gain(vol_ddb);
                assert!((fg_gains.0 - expected).abs() < 1e-6);

                // Internal speaker `dmix` still applies `bg_trim_ddb` in background mode
                let spk_bg = compute_route_sw_gains_ddb(false, true, vol_ddb, vol_ddb, bg_trim_ddb);
                assert!(spk_bg.0 < fg_gains.0);
            }
        }

        // Verify SinkGainController slewing into background mode on UsbDac preserves exact 0 dBFS peak
        let frames = 512usize;
        let mut src = vec![0.0f32; frames * 2];
        for i in 0..frames {
            let s = (2.0 * PI * 1_000.0 * (i as f32) / (SR as f32)).sin();
            src[i * 2] = s;
            src[i * 2 + 1] = s;
        }
        let mut ctl = SinkGainController::new(SR);
        let (fg_l, fg_r) = compute_route_sw_gains_ddb(true, false, 0, 0, -300);
        ctl.set_steady_gain_immediate(false, fg_l, fg_r);

        let mut fg_bytes = vec![0u8; frames * 8];
        let mut rng_a = 0xCAFE_BABEu32;
        ctl.pack_f32_to_pcm_bytes_with_envelope(
            &src,
            &mut fg_bytes,
            PcmSampleFormat::S32Le,
            &mut rng_a,
        );

        let (bg_l, bg_r) = compute_route_sw_gains_ddb(true, true, 0, 0, -300);
        ctl.set_bg_mode_and_slew(true, bg_l, bg_r);
        let mut bg_bytes = vec![0u8; frames * 8];
        let mut rng_b = 0xCAFE_BABEu32;
        ctl.pack_f32_to_pcm_bytes_with_envelope(
            &src,
            &mut bg_bytes,
            PcmSampleFormat::S32Le,
            &mut rng_b,
        );
        assert_eq!(fg_bytes, bg_bytes);

        // Verify USB UAC ALSA mixer unity target clamps >0 dB boost to 0 dB and falls back to 100% raw when max_dB <= 0
        assert_eq!(
            resolve_usb_selem_unity_target(Some((-6000, 1200)), Some((0, 100))),
            Some(UsbUnityVolumeTarget::DbZero)
        );
        assert_eq!(
            resolve_usb_selem_unity_target(Some((-6000, 0)), Some((0, 120))),
            Some(UsbUnityVolumeTarget::DbZero)
        );
        assert_eq!(
            resolve_usb_selem_unity_target(Some((-6000, -50)), Some((0, 255))),
            Some(UsbUnityVolumeTarget::RawMax(255))
        );
        assert_eq!(
            resolve_usb_selem_unity_target(None, Some((0, 64))),
            Some(UsbUnityVolumeTarget::RawMax(64))
        );
        assert!(should_init_usb_playback_selem("PCM"));
        assert!(should_init_usb_playback_selem("Headphone"));
        assert!(should_init_usb_playback_selem("FiiO KA15"));
        assert!(!should_init_usb_playback_selem("Mic"));
        assert!(!should_init_usb_playback_selem("Sidetone"));
        assert!(!should_init_usb_playback_selem("PCM Capture"));
    }
}
