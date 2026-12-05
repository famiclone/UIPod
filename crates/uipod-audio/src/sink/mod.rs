//! Hardware output sink trait & delay-compensated `VisualizerTapRing` (`16,384` stereo frames).

pub mod gain_handoff;
pub mod sink_null;

#[cfg(all(target_os = "linux", not(target_os = "android")))]
pub mod sink_alsa;

#[cfg(target_os = "android")]
pub mod sink_sdl_android;

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub use gain_handoff::{
    compute_bg_sw_gains_ddb, compute_route_sw_gains_ddb, compute_usb_raw_zero_db_fallback,
    pack_f32_stereo_to_pcm_bytes, resolve_usb_selem_unity_target, should_init_usb_playback_selem,
    HandoffPhase, PcmSampleFormat, SinkGainController, UsbUnityVolumeTarget, HANDOFF_FADE_IN_MS,
    HANDOFF_FADE_OUT_MS, STEADY_SLEW_MS,
};
pub use sink_null::NullTestSink;

#[cfg(all(target_os = "linux", not(target_os = "android")))]
pub use sink_alsa::{
    discover_usb_audio_card, discover_usb_dac_card, parse_alsa_db_mdb, parse_amixer_usb_control,
    parse_bt_mac_from_asoundrc, read_brick_shared_sink_offset, AlsaRouteKind, AlsaSink,
    SHM_AUDIOSINK_OFFSET, TRIMPOD_SINK_BT, TRIMPOD_SINK_SPEAKER, TRIMPOD_SINK_USB,
};

#[cfg(target_os = "android")]
pub use sink_sdl_android::{
    ddb_from_android_steps, handle_android_system_volume_changed, register_android_volume_callback,
    SdlAndroidSink,
};

pub const VIZ_PCM_FRAMES: usize = 16_384;
const VIZ_PCM_MASK: usize = VIZ_PCM_FRAMES - 1;
pub const VIZ_DISPLAY_LEAD_US: u32 = 22_000;

/// Monotonic millisecond timestamp for `uipod_track_intel` audio tap synchronization.
#[inline]
pub fn monotonic_now_ms() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let base = START.get_or_init(Instant::now);
    let rel = base.elapsed().as_millis() as u64;
    if rel > 0 {
        rel
    } else {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(1)
    }
}

/// Lock-free `16,384`-frame (`~341 ms` @ `48 kHz`) pre-volume stereo `S16` visualizer ring
/// + automatic `uipod_track_intel::audio_tap_push_s16` bridge!
pub struct VisualizerTapRing {
    write_frames: AtomicU64,
    sample_rate: AtomicU32,
    out_delay_us: AtomicU32,
    stamp_ms: AtomicU64,
    pcm_s16: UnsafeCell<Box<[i16; VIZ_PCM_FRAMES * 2]>>,
    scratch_s16: UnsafeCell<Box<[i16; 4096 * 2]>>,
}

// SAFETY: Single RT writer updates `pcm_s16` & `scratch_s16` sequentially; UI visualizer readers
// read historical delay-compensated windows behind `write_frames`.
unsafe impl Send for VisualizerTapRing {}
unsafe impl Sync for VisualizerTapRing {}

impl Default for VisualizerTapRing {
    fn default() -> Self {
        Self::new()
    }
}

impl VisualizerTapRing {
    pub fn new() -> Self {
        Self {
            write_frames: AtomicU64::new(0),
            sample_rate: AtomicU32::new(48_000),
            out_delay_us: AtomicU32::new(0),
            stamp_ms: AtomicU64::new(0),
            pcm_s16: UnsafeCell::new(Box::new([0i16; VIZ_PCM_FRAMES * 2])),
            scratch_s16: UnsafeCell::new(Box::new([0i16; 4096 * 2])),
        }
    }

    /// Push pre-volume `f32` stereo output frames into both the visualizer ring and `TrackIntel` tap.
    pub fn push_f32_pre_volume(
        &self,
        interleaved_f32: &[f32],
        sample_rate: u32,
        output_delay_us: u32,
        now_ms: u64,
    ) {
        let frames = interleaved_f32.len() / 2;
        if frames == 0 {
            return;
        }
        let sr = sample_rate.max(8_000);
        self.sample_rate.store(sr, Ordering::Relaxed);
        self.out_delay_us.store(output_delay_us, Ordering::Release);
        self.stamp_ms.store(now_ms, Ordering::Release);

        let mut w = self.write_frames.load(Ordering::Relaxed);
        let mut offset = 0usize;
        while offset < frames {
            let chunk = (frames - offset).min(4096);
            unsafe {
                let ring = &mut *self.pcm_s16.get();
                let scratch = &mut *self.scratch_s16.get();
                for i in 0..chunk {
                    let l = (interleaved_f32[(offset + i) * 2] * 32_767.0)
                        .round()
                        .clamp(-32_768.0, 32_767.0) as i16;
                    let r = (interleaved_f32[(offset + i) * 2 + 1] * 32_767.0)
                        .round()
                        .clamp(-32_768.0, 32_767.0) as i16;
                    scratch[i * 2] = l;
                    scratch[i * 2 + 1] = r;
                    let idx = ((w as usize) & VIZ_PCM_MASK) * 2;
                    ring[idx] = l;
                    ring[idx + 1] = r;
                    w += 1;
                }
                uipod_track_intel::audio_tap_push_s16(
                    &scratch[..chunk * 2],
                    sr,
                    output_delay_us,
                    now_ms,
                );
            }
            offset += chunk;
        }
        if uipod_codecs::get_nsf_active_chip_flags().is_some() {
            let apu = uipod_codecs::get_nsf_apu_telemetry();
            uipod_track_intel::audio_tap_push_apu(&apu);
        }
        self.write_frames.store(w, Ordering::Release);
    }

    #[inline]
    pub fn live_output_delay_us(&self, now_ms: u64) -> u32 {
        let base = self.out_delay_us.load(Ordering::Acquire);
        let st = self.stamp_ms.load(Ordering::Acquire);
        let dt_ms = now_ms.saturating_sub(st).min(250) as u32;
        base.saturating_sub(dt_ms * 1000)
    }

    /// Copy the most recent up-to `out_stereo_s16.len() / 2` stereo frames (`pcm_viz_latest`).
    pub fn read_latest(&self, out_stereo_s16: &mut [i16]) -> usize {
        let max_frames = out_stereo_s16.len() / 2;
        if max_frames == 0 {
            return 0;
        }
        let w = self.write_frames.load(Ordering::Acquire);
        let n = (max_frames.min(VIZ_PCM_FRAMES) as u64).min(w) as usize;
        let start = w - (n as u64);
        unsafe {
            let ring = &*self.pcm_s16.get();
            for i in 0..n {
                let idx = (((start + i as u64) as usize) & VIZ_PCM_MASK) * 2;
                out_stereo_s16[i * 2] = ring[idx];
                out_stereo_s16[i * 2 + 1] = ring[idx + 1];
            }
        }
        n
    }

    /// Speaker-latency-synced stereo PCM reader (`pcm_viz_read_synced`).
    pub fn read_synced(&self, out_stereo_s16: &mut [i16], now_ms: u64) -> (usize, u32) {
        let sr = self.sample_rate.load(Ordering::Relaxed).max(8_000);
        let max_frames = out_stereo_s16.len() / 2;
        if max_frames == 0 {
            return (0, sr);
        }
        let w = self.write_frames.load(Ordering::Acquire);
        let n = max_frames.min(VIZ_PCM_FRAMES / 2);
        let max_delay = VIZ_PCM_FRAMES - n - 1024;
        let raw_dly_us = self.live_output_delay_us(now_ms);
        let eff_dly_us = raw_dly_us.saturating_sub(VIZ_DISPLAY_LEAD_US);
        let delay_frames = (((eff_dly_us as u64) * (sr as u64)) / 1_000_000)
            .min(max_delay as u64);
        if w <= delay_frames {
            return (0, sr);
        }
        let speaker_frame = w - delay_frames;
        let end = (speaker_frame + (n as u64) / 2).min(w);
        let got = (n as u64).min(end) as usize;
        let start = end - (got as u64);
        unsafe {
            let ring = &*self.pcm_s16.get();
            for i in 0..got {
                let idx = (((start + i as u64) as usize) & VIZ_PCM_MASK) * 2;
                out_stereo_s16[i * 2] = ring[idx];
                out_stereo_s16[i * 2 + 1] = ring[idx + 1];
            }
        }
        (got, sr)
    }
}

/// Hardware or test audio sink lifecycle interface.
pub trait AudioSink: Send + Sync {
    fn sample_rate(&self) -> u32;
    fn hardware_latency_frames(&self) -> usize;
    fn set_volume_ddb(&self, vol_l_ddb: i32, vol_r_ddb: i32);
    fn set_background_mode(&self, background: bool);
    fn begin_background_handoff(&self, background: bool, _req_seq: u64) {
        self.set_background_mode(background);
    }
    fn supports_async_handoff(&self) -> bool {
        false
    }
    fn adjust_background_volume_steps(&self, delta_steps: i32);
    fn set_direct_dac_hw0(&self, enabled: bool);
    fn set_suspended(&self, _suspended: bool) {}
    fn notify_external_mixer_changed(&self) {}
    fn active_sink_kind(&self) -> i32 {
        0
    }
    fn shutdown(&mut self);
}

/// TPDF-dithered `f32` (`[-1.0, 1.0]`) + linear software gain -> `S16_LE` converter so deep
/// software remainders (`0..1.16 dB` or background trim) never suffer quantization distortion.
#[inline]
pub fn quantize_f32_to_s16_dithered(
    src_interleaved: &[f32],
    dst_interleaved: &mut [i16],
    gain_l: f32,
    gain_r: f32,
    rng_state: &mut u32,
) {
    let frames = (src_interleaved.len() / 2).min(dst_interleaved.len() / 2);
    let mut rng = if *rng_state == 0 {
        0x9E37_79B9
    } else {
        *rng_state
    };
    for i in 0..frames {
        let in_l = src_interleaved[i * 2];
        let in_r = src_interleaved[i * 2 + 1];
        if (gain_l == 0.0 && gain_r == 0.0) || (in_l == 0.0 && in_r == 0.0) {
            dst_interleaved[i * 2] = 0;
            dst_interleaved[i * 2 + 1] = 0;
            continue;
        }
        rng ^= rng << 13;
        rng ^= rng >> 17;
        rng ^= rng << 5;
        let r1 = ((rng & 0xFFFF) as f32) * (1.0 / 65_535.0);
        let r2 = ((rng >> 16) as f32) * (1.0 / 65_535.0);
        let tpdf = (r1 - r2) * 0.5; // [-0.5, +0.5] LSB triangular PDF dither

        let sl = if gain_l == 0.0 || in_l == 0.0 {
            0
        } else {
            (in_l * gain_l * 32_767.0 + tpdf)
                .round()
                .clamp(-32_768.0, 32_767.0) as i16
        };
        let sr = if gain_r == 0.0 || in_r == 0.0 {
            0
        } else {
            (in_r * gain_r * 32_767.0 - tpdf)
                .round()
                .clamp(-32_768.0, 32_767.0) as i16
        };
        dst_interleaved[i * 2] = sl;
        dst_interleaved[i * 2 + 1] = sr;
    }
    *rng_state = rng;
}

/// Convert tenth-dB attenuation (`<= 0`, `<= -600` = hard mute) into linear amplitude gain `[0.0..=1.0]`.
#[inline]
pub fn ddb_to_linear_gain(ddb: i32) -> f32 {
    if ddb <= -600 {
        0.0
    } else if ddb >= 0 {
        1.0
    } else {
        10.0f32.powf((ddb as f32) / 200.0)
    }
}
