//! Deterministic offline / manual-clock `NullTestSink` for unit & integration tests on any OS
//! (`macOS`, `Linux`, headless CI without physical soundcards).

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::engine::{RenderCore, SharedEngineBridge};
use crate::sink::AudioSink;

#[derive(Clone)]
pub struct NullTestSink {
    sample_rate: u32,
    hw_latency_frames: Arc<AtomicUsize>,
    vol_l_ddb: Arc<AtomicI32>,
    vol_r_ddb: Arc<AtomicI32>,
    bg_mode: Arc<AtomicBool>,
    direct_hw0: Arc<AtomicBool>,
    render_core: Arc<Mutex<RenderCore>>,
    bridge: Arc<SharedEngineBridge>,
    simulated_clock_ms: Arc<Mutex<f64>>,
}

impl NullTestSink {
    pub fn new(
        sample_rate: u32,
        hw_latency_frames: usize,
        render_core: RenderCore,
        bridge: Arc<SharedEngineBridge>,
    ) -> Self {
        Self {
            sample_rate: sample_rate.clamp(8_000, 192_000),
            hw_latency_frames: Arc::new(AtomicUsize::new(hw_latency_frames)),
            vol_l_ddb: Arc::new(AtomicI32::new(0)),
            vol_r_ddb: Arc::new(AtomicI32::new(0)),
            bg_mode: Arc::new(AtomicBool::new(false)),
            direct_hw0: Arc::new(AtomicBool::new(true)),
            render_core: Arc::new(Mutex::new(render_core)),
            bridge,
            simulated_clock_ms: Arc::new(Mutex::new(100.0)),
        }
    }

    pub fn set_hardware_latency_frames(&self, frames: usize) {
        self.hw_latency_frames.store(frames, Ordering::Release);
    }

    /// Deterministically step one `callback_frames` RT callback (synchronizing with `DecodeWorker`
    /// so faster-than-realtime tests never observe spurious thread-scheduling underruns) and
    /// append the rendered stereo `f32` output into `out_interleaved`.
    pub fn render_callback_into(&self, out_interleaved: &mut [f32]) {
        let frames = out_interleaved.len() / 2;
        if frames == 0 {
            return;
        }
        // Synchronize pending commands & decode prefill deterministically for offline tests
        self.bridge.wait_producer_ready_for_test(frames);

        let hw_lat = self.hw_latency_frames.load(Ordering::Acquire);
        let now_ms = {
            let mut clk = self.simulated_clock_ms.lock().unwrap();
            let cur = *clk;
            *clk += (frames as f64) * 1000.0 / (self.sample_rate as f64);
            cur.round() as u64
        };

        let mut core = self.render_core.lock().unwrap();
        core.render_f32(out_interleaved, self.sample_rate, hw_lat, now_ms);
        drop(core);

        self.bridge.wake_decode_worker();
    }

    /// Render `total_frames` stereo frames in fixed `period_frames` callbacks and return the
    /// interleaved `Vec<f32>` (`len == total_frames * 2`).
    pub fn render_frames(&self, total_frames: usize, period_frames: usize) -> Vec<f32> {
        let period = period_frames.max(16);
        let mut out = vec![0.0f32; total_frames * 2];
        let mut done = 0usize;
        while done < total_frames {
            let n = (total_frames - done).min(period);
            self.render_callback_into(&mut out[done * 2..(done + n) * 2]);
            done += n;
        }
        out
    }
}

impl AudioSink for NullTestSink {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn hardware_latency_frames(&self) -> usize {
        self.hw_latency_frames.load(Ordering::Acquire)
    }

    fn set_volume_ddb(&self, vol_l_ddb: i32, vol_r_ddb: i32) {
        self.vol_l_ddb.store(vol_l_ddb, Ordering::Release);
        self.vol_r_ddb.store(vol_r_ddb, Ordering::Release);
    }

    fn set_background_mode(&self, background: bool) {
        self.bg_mode.store(background, Ordering::Release);
    }

    fn begin_background_handoff(&self, background: bool, req_seq: u64) {
        self.bg_mode.store(background, Ordering::Release);
        self.bridge.complete_mode_handoff_step4(req_seq);
    }

    fn adjust_background_volume_steps(&self, _delta_steps: i32) {}

    fn set_direct_dac_hw0(&self, enabled: bool) {
        self.direct_hw0.store(enabled, Ordering::Release);
    }

    fn shutdown(&mut self) {}
}
