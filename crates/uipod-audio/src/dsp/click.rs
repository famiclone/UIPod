//! Sub-millisecond 3-mode damped piezo iPod Click-Wheel detent impulse synthesizer.
//!
//! Matches `init_click_waveform` in `pcm-alsa.c` / `pcm-sdl-android.c` 1:1 (`5600 Hz` snap +
//! `2350 Hz` click body + `1180 Hz` warm housing, DC-removed, mixed at the output stage).

use std::f64::consts::PI;
use std::sync::atomic::{AtomicU32, Ordering};

pub const MAX_CLICK_FRAMES: usize = 384;
pub const CLICK_MIN_GAP_MS: u64 = 22;

pub struct ClickSynth {
    sample_rate: u32,
    len_frames: usize,
    waveform: [f32; MAX_CLICK_FRAMES],
    cursor: AtomicU32,
}

impl Default for ClickSynth {
    fn default() -> Self {
        Self::new(48_000)
    }
}

impl ClickSynth {
    pub fn new(sample_rate: u32) -> Self {
        let mut s = Self {
            sample_rate: 0,
            len_frames: 96,
            waveform: [0.0; MAX_CLICK_FRAMES],
            cursor: AtomicU32::new(MAX_CLICK_FRAMES as u32),
        };
        s.set_sample_rate(sample_rate);
        s
    }

    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        let sr = sample_rate.clamp(8_000, 192_000);
        if self.sample_rate == sr {
            return;
        }
        self.sample_rate = sr;
        // 2.0 ms physical impulse (`96` frames @ `48 kHz`)
        let n = (((sr as usize) * 2) / 1000).clamp(16, MAX_CLICK_FRAMES);
        self.len_frames = n;
        let mut tmp = [0.0f64; MAX_CLICK_FRAMES];
        let mut sum = 0.0f64;
        for (i, slot) in tmp.iter_mut().take(n).enumerate() {
            let t = (i as f64) / (sr as f64);
            let u = (i as f64) / ((n - 1).max(1) as f64);
            let atk = 1.0 - (-t / 0.00004).exp();
            let win = 0.5 * (1.0 + (PI * u).cos());
            let snap = 0.62 * (2.0 * PI * 5600.0 * t).sin() * (-t / 0.00024).exp();
            let body = 0.48 * (2.0 * PI * 2350.0 * t + 0.35).sin() * (-t / 0.00042).exp();
            let warm = 0.24 * (2.0 * PI * 1180.0 * t).sin() * (-t / 0.00065).exp();
            *slot = (snap + body + warm) * atk * win;
            sum += *slot;
        }
        let dc = sum / (n as f64);
        self.waveform.fill(0.0);
        for i in 0..n {
            let v = ((tmp[i] - dc) * (11_500.0 / 32_768.0)).clamp(-0.976, 0.976);
            self.waveform[i] = v as f32;
        }
        self.cursor.store(n as u32, Ordering::Release);
    }

    /// Arm a fresh Click-Wheel detent impulse (`O(1)` atomic store, safe from UI thread).
    #[inline]
    pub fn trigger(&self) {
        self.cursor.store(0, Ordering::Release);
    }

    #[inline]
    pub fn is_active(&self) -> bool {
        (self.cursor.load(Ordering::Acquire) as usize) < self.len_frames
    }

    /// Mix any pending Click-Wheel impulse into `dst_interleaved` (`f32` stereo) with soft clamp.
    #[inline]
    pub fn mix_into_interleaved(&self, dst_interleaved: &mut [f32]) {
        let mut cur = self.cursor.load(Ordering::Acquire) as usize;
        if cur >= self.len_frames {
            return;
        }
        let frames = dst_interleaved.len() / 2;
        let mut i = 0usize;
        while i < frames && cur < self.len_frames {
            let c = self.waveform[cur];
            dst_interleaved[i * 2] = (dst_interleaved[i * 2] + c).clamp(-1.0, 1.0);
            dst_interleaved[i * 2 + 1] = (dst_interleaved[i * 2 + 1] + c).clamp(-1.0, 1.0);
            i += 1;
            cur += 1;
        }
        self.cursor.store(cur as u32, Ordering::Release);
    }
}
