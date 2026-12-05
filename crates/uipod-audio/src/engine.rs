//! Preemptive OS-threaded `AudioEngine`, `DecodeWorker`, and lock-free `RenderCore`
//! (`#[cfg(not(target_arch = "wasm32"))]`).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle, Thread};
use std::time::Duration;

use uipod_core::config::{DspConfig, EqBandSetting, DEFAULT_EQ_BANDS};
use uipod_dj::{
    should_respect_album_gapless, CrossfadeMode, DjConfig, DjTelemetry, DualDeckMixer,
    ManualDjCore, MaxTempoStretch, MixerPhase, TransitionLength,
};
use uipod_plugin_sdk::PluginDjTelemetry;

use crate::decoder::{open_stream_decoder, QueueTrack, ResampledDeckStream};
use crate::dsp::{ClickSynth, DspChain, TrackReplayGain, EQ_BANDS};
use crate::ring::{FrameSpanTag, SpscStereoRing};
use crate::seqlock::{AudibleStateSnapshot, PlaybackStatus, SeqLock};
use crate::sink::{AudioSink, NullTestSink, VisualizerTapRing};

const DEFAULT_RING_CAPACITY_FRAMES: usize = 8192; // ~170 ms @ 48 kHz
const LIVE_SYNTH_PREFILL_MS: usize = 24; // ~1,152 frames @ 48 kHz (+ 16.7 ms 60 Hz APU frame <= 41 ms total!)
const LIVE_SYNTH_STEP_FRAMES: usize = 256; // ~5.3 ms synthesis step quantum
const RENDERED_HISTORY_CAP: usize = 512;
const RENDERED_HISTORY_MASK: usize = RENDERED_HISTORY_CAP - 1;
const TAIL_CAPTURE_WINDOW_MS: u32 = 18_000;
const DECK_B_PREFILL_SECONDS: usize = 6;

/// Optional background stream resolver / prefetcher hook (`(track, is_foreground) -> local_path`).
pub type StreamPrepareFn =
    Arc<dyn Fn(&QueueTrack, bool) -> Result<String, String> + Send + Sync>;

/// Commands dispatched to `AudioEngine` / `DecodeWorker`.
pub enum AudioCmd {
    SetQueue {
        tracks: Vec<QueueTrack>,
        shuffle_active: bool,
        repeat_mode: u8,
    },
    /// Non-disruptive upcoming-queue edit (`Play Next`, `Add to Queue`, reorder/remove).
    /// Invalidates & hot-swaps any unplayed/pre-midpoint `Deck B` prefetch if `peek(+1)` changed!
    UpdateUpcomingQueue {
        tracks: Vec<QueueTrack>,
        shuffle_active: bool,
        repeat_mode: u8,
    },
    PlayIndex {
        index: usize,
        start_ms: u32,
    },
    Pause,
    Resume,
    Stop {
        transport_seq: u64,
    },
    SeekMs {
        target_ms: u32,
    },
    SetScrubbing {
        dir: i8,
    },
    SetNsfMuteMask {
        mask: u16,
    },
    ApplyDsp {
        cfg: DspConfig,
        eq_bands: Option<[EqBandSetting; EQ_BANDS]>,
    },
    SetVolumeDdb {
        vol_l_ddb: i32,
        vol_r_ddb: i32,
    },
    SetBackgroundMode {
        background: bool,
    },
    AttachManualDj {
        core: Arc<Mutex<ManualDjCore>>,
    },
    DetachManualDj,
    Shutdown,
}

#[derive(Clone, Copy)]
struct LiveDspOrder {
    seq: u64,
    cfg: DspConfig,
    eq_bands: [EqBandSetting; EQ_BANDS],
    has_custom_bands: bool,
    scrub_dir: i8,
    hp35_jack_inserted: bool,
    hp35_route_is_codec: bool,
    track_rg: TrackReplayGain,
    shuffle_active: bool,
}

impl Default for LiveDspOrder {
    fn default() -> Self {
        let mut cfg = DspConfig::default();
        cfg.eq_enabled = false;
        cfg.hp35_low_shelf = 0;
        Self {
            seq: 1,
            cfg,
            eq_bands: DEFAULT_EQ_BANDS,
            has_custom_bands: false,
            scrub_dir: 0,
            hp35_jack_inserted: false,
            hp35_route_is_codec: true,
            track_rg: TrackReplayGain::default(),
            shuffle_active: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TransportAction {
    Stop,
    Play { spin_up_from_halt: bool },
    Pause { immediate_hard: bool },
    Resume,
}

#[derive(Clone, Copy, Debug)]
struct TransportOrder {
    seq: u64,
    action: TransportAction,
}

impl Default for TransportOrder {
    fn default() -> Self {
        Self {
            seq: 0,
            action: TransportAction::Stop,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct SeekAnchorState {
    epoch: u64,
    active: bool,
    track_id: u64,
    queue_index: usize,
    target_ms: u32,
    duration_ms: u32,
    sample_rate_hz: u32,
    bitrate_kbps: u32,
}

/// Lock-free shared bridge between `AudioEngine`, `DecodeWorker`, and `RenderCore`.
pub struct SharedEngineBridge {
    pub ring: SpscStereoRing,
    pub audible_state: SeqLock<AudibleStateSnapshot>,
    dsp_mailbox: SeqLock<LiveDspOrder>,
    dsp_seq: AtomicU64,
    transport_mailbox: SeqLock<TransportOrder>,
    transport_seq: AtomicU64,
    seek_anchor: SeqLock<SeekAnchorState>,
    pub click_synth: ClickSynth,
    pub viz_tap: VisualizerTapRing,

    playing: AtomicBool,
    paused: AtomicBool,
    pause_tail_active: AtomicBool,
    tape_motor_rate_bits: AtomicU32,
    buffering: AtomicBool,
    scrubbing_dir: AtomicI32,
    audible_queue_index: AtomicUsize,
    decode_eof: AtomicBool,
    deck_b_prefilled_track_id: AtomicU64,
    deck_emitted_frames: AtomicU64,

    cmd_sent_seq: AtomicU64,
    cmd_done_seq: AtomicU64,
    decode_thread: Mutex<Option<Thread>>,
    sink_thread: Mutex<Option<Thread>>,
    test_sync_mtx: Mutex<()>,
    test_sync_cv: Condvar,
    nsf_mute_state: Arc<AtomicU32>,
    test_min_prefill_frames: AtomicUsize,

    manual_dj_active: AtomicBool,
    manual_dj_slot: Mutex<Option<Arc<Mutex<ManualDjCore>>>>,
    pub manual_dj_telemetry: SeqLock<PluginDjTelemetry>,
    stream_prepare_hook: Mutex<Option<StreamPrepareFn>>,
    seek_gen: AtomicU32,

    /// Lock-free real-time mode handoff gate (`hw:0,0 <-> dmix`) read directly on every sink quantum
    /// with zero `DecodeWorker` `AudioCmd` queue roundtrip.
    pub handoff_mute_gate: AtomicBool,
    pub bg_mode_flag: AtomicBool,
    handoff_req_seq: AtomicU64,
    handoff_ack_seq: AtomicU64,
    handoff_sync_mtx: Mutex<()>,
    handoff_sync_cv: Condvar,
}

impl SharedEngineBridge {
    fn new(sample_rate: u32, ring_capacity_frames: usize) -> Arc<Self> {
        Arc::new(Self {
            ring: SpscStereoRing::new(ring_capacity_frames),
            audible_state: SeqLock::new(AudibleStateSnapshot::default()),
            dsp_mailbox: SeqLock::new(LiveDspOrder::default()),
            dsp_seq: AtomicU64::new(1),
            transport_mailbox: SeqLock::new(TransportOrder::default()),
            transport_seq: AtomicU64::new(0),
            seek_anchor: SeqLock::new(SeekAnchorState::default()),
            click_synth: ClickSynth::new(sample_rate),
            viz_tap: VisualizerTapRing::new(),
            playing: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            pause_tail_active: AtomicBool::new(false),
            tape_motor_rate_bits: AtomicU32::new(0.0f32.to_bits()),
            buffering: AtomicBool::new(false),
            scrubbing_dir: AtomicI32::new(0),
            audible_queue_index: AtomicUsize::new(0),
            decode_eof: AtomicBool::new(true),
            deck_b_prefilled_track_id: AtomicU64::new(0),
            deck_emitted_frames: AtomicU64::new(0),
            cmd_sent_seq: AtomicU64::new(0),
            cmd_done_seq: AtomicU64::new(0),
            decode_thread: Mutex::new(None),
            sink_thread: Mutex::new(None),
            test_sync_mtx: Mutex::new(()),
            test_sync_cv: Condvar::new(),
            nsf_mute_state: Arc::new(AtomicU32::new(0)),
            test_min_prefill_frames: AtomicUsize::new(0),
            manual_dj_active: AtomicBool::new(false),
            manual_dj_slot: Mutex::new(None),
            manual_dj_telemetry: SeqLock::new(PluginDjTelemetry::default()),
            stream_prepare_hook: Mutex::new(None),
            seek_gen: AtomicU32::new(1),
            handoff_mute_gate: AtomicBool::new(false),
            bg_mode_flag: AtomicBool::new(false),
            handoff_req_seq: AtomicU64::new(0),
            handoff_ack_seq: AtomicU64::new(0),
            handoff_sync_mtx: Mutex::new(()),
            handoff_sync_cv: Condvar::new(),
        })
    }

    #[inline]
    pub fn is_handoff_mute_gated(&self) -> bool {
        self.handoff_mute_gate.load(Ordering::Acquire)
    }

    #[inline]
    pub fn is_background_mode(&self) -> bool {
        self.bg_mode_flag.load(Ordering::Acquire)
    }

    #[inline]
    pub fn handoff_req_seq(&self) -> u64 {
        self.handoff_req_seq.load(Ordering::Acquire)
    }

    #[inline]
    pub fn handoff_ack_seq(&self) -> u64 {
        self.handoff_ack_seq.load(Ordering::Acquire)
    }

    /// Arm a lock-free `Foreground <-> Background` handoff pre-gate directly on `SharedEngineBridge`.
    #[inline]
    pub fn request_mode_handoff(&self, background: bool) -> u64 {
        self.bg_mode_flag.store(background, Ordering::Release);
        self.handoff_mute_gate.store(true, Ordering::Release);
        self.handoff_req_seq.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Signal completion of Step 4 (old PCM silent & closed, HW mixer updated while silent, new PCM
    /// opened at `current_sw_gain = 0.0` ready to fade in).
    pub fn complete_mode_handoff_step4(&self, ack_seq: u64) {
        let mut cur = self.handoff_ack_seq.load(Ordering::Relaxed);
        while ack_seq > cur {
            match self.handoff_ack_seq.compare_exchange_weak(
                cur,
                ack_seq,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
        if self.handoff_ack_seq.load(Ordering::Acquire)
            >= self.handoff_req_seq.load(Ordering::Acquire)
        {
            self.handoff_mute_gate.store(false, Ordering::Release);
        }
        let _g = self.handoff_sync_mtx.lock().unwrap();
        self.handoff_sync_cv.notify_all();
    }

    /// Bounded wait (`<= timeout`) for the real-time sink thread to finish Step 4 of the mode handoff.
    pub fn wait_mode_handoff_step4(&self, req_seq: u64, timeout: Duration) -> bool {
        if self.handoff_ack_seq.load(Ordering::Acquire) >= req_seq {
            return true;
        }
        let mut g = self.handoff_sync_mtx.lock().unwrap();
        let deadline = std::time::Instant::now() + timeout;
        while self.handoff_ack_seq.load(Ordering::Acquire) < req_seq {
            let now = std::time::Instant::now();
            if now >= deadline {
                return false;
            }
            let (ng, res) = self
                .handoff_sync_cv
                .wait_timeout(g, deadline.duration_since(now))
                .unwrap();
            g = ng;
            if res.timed_out() && std::time::Instant::now() >= deadline {
                break;
            }
        }
        self.handoff_ack_seq.load(Ordering::Acquire) >= req_seq
    }

    #[inline]
    pub fn store_nsf_mute_mask(&self, mask: u16) {
        let mut cur = self.nsf_mute_state.load(Ordering::Relaxed);
        loop {
            let next_gen = ((cur >> 16) as u16).wrapping_add(1);
            let next = ((next_gen as u32) << 16) | (mask as u32);
            match self.nsf_mute_state.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
    }

    #[inline]
    pub fn is_transport_or_dj_active(&self) -> bool {
        (self.playing.load(Ordering::Acquire)
            && (!self.paused.load(Ordering::Acquire)
                || self.pause_tail_active.load(Ordering::Acquire)))
            || self.scrubbing_dir.load(Ordering::Acquire) != 0
            || self.manual_dj_active.load(Ordering::Acquire)
    }

    #[inline]
    pub fn is_audio_active(&self) -> bool {
        self.is_transport_or_dj_active() || self.click_synth.is_active()
    }

    #[inline]
    fn publish_transport_action(&self, action: TransportAction) -> u64 {
        let seq = self.transport_seq.fetch_add(1, Ordering::AcqRel) + 1;
        self.transport_mailbox.write(TransportOrder { seq, action });
        seq
    }

    #[inline]
    fn store_tape_motor_rate(&self, rate: f32) {
        self.tape_motor_rate_bits
            .store(rate.to_bits(), Ordering::Release);
    }

    #[inline]
    pub fn tape_motor_rate(&self) -> f32 {
        f32::from_bits(self.tape_motor_rate_bits.load(Ordering::Acquire))
    }

    #[inline]
    pub fn wake_decode_worker(&self) {
        if let Ok(g) = self.decode_thread.try_lock() {
            if let Some(ref th) = *g {
                th.unpark();
            }
        }
    }

    pub fn register_sink_thread(&self, th: Thread) {
        if let Ok(mut g) = self.sink_thread.lock() {
            *g = Some(th);
        }
    }

    #[inline]
    pub fn wake_sink_worker(&self) {
        if let Ok(g) = self.sink_thread.try_lock() {
            if let Some(ref th) = *g {
                th.unpark();
            }
        }
    }

    pub fn notify_test_waiters(&self) {
        let _g = self.test_sync_mtx.lock().unwrap();
        self.test_sync_cv.notify_all();
    }

    /// Used exclusively by deterministic offline `NullTestSink` tests so faster-than-realtime
    /// render loops wait for pending commands & decode bursts instead of racing OS scheduling.
    pub fn wait_producer_ready_for_test(&self, want_callback_frames: usize) {
        let mut g = self.test_sync_mtx.lock().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let sent = self.cmd_sent_seq.load(Ordering::Acquire);
            let done = self.cmd_done_seq.load(Ordering::Acquire);
            if done < sent {
                self.wake_decode_worker();
                let (ng, timeout) = self
                    .test_sync_cv
                    .wait_timeout(g, Duration::from_millis(2))
                    .unwrap();
                g = ng;
                if timeout.timed_out() && std::time::Instant::now() >= deadline {
                    break;
                }
                continue;
            }

            if !self.playing.load(Ordering::Acquire)
                || (self.paused.load(Ordering::Acquire)
                    && !self.pause_tail_active.load(Ordering::Acquire))
                || self.manual_dj_active.load(Ordering::Acquire)
            {
                break;
            }

            let ord = self.dsp_mailbox.read();
            let speed = crate::dsp::effective_speed_ratio(ord.cfg.fx_enabled, ord.cfg.speed_permille);
            let min_need = (((want_callback_frames as f64) * speed.max(1.0)).ceil() as usize + 16)
                .min(self.ring.capacity_frames() / 2);
            self.test_min_prefill_frames
                .store(min_need, Ordering::Release);

            if self.ring.available_read_frames() >= min_need
                || self.decode_eof.load(Ordering::Acquire)
            {
                self.test_min_prefill_frames.store(0, Ordering::Release);
                break;
            }

            self.wake_decode_worker();
            let (ng, timeout) = self
                .test_sync_cv
                .wait_timeout(g, Duration::from_millis(2))
                .unwrap();
            g = ng;
            if timeout.timed_out() && std::time::Instant::now() >= deadline {
                self.test_min_prefill_frames.store(0, Ordering::Release);
                break;
            }
        }
    }

    pub fn pause_immediately(&self) {
        self.pause_with_mode(false);
    }

    pub fn pause_immediately_hard(&self) {
        self.pause_with_mode(true);
    }

    fn pause_with_mode(&self, immediate_hard: bool) {
        if self.playing.load(Ordering::Acquire) {
            self.pause_tail_active.store(true, Ordering::Release);
            self.paused.store(true, Ordering::Release);
            let mut snap = self.audible_state.read();
            snap.status = PlaybackStatus::Paused;
            snap.is_playing = false;
            self.audible_state.write(snap);
            self.publish_transport_action(TransportAction::Pause { immediate_hard });
        }
    }

    pub fn update_hp35_route_is_codec(&self, is_codec: bool) {
        let mut ord = self.dsp_mailbox.read();
        if ord.hp35_route_is_codec != is_codec {
            ord.hp35_route_is_codec = is_codec;
            ord.seq = self.dsp_seq.fetch_add(1, Ordering::AcqRel) + 1;
            self.dsp_mailbox.write(ord);
        }
    }

    pub fn update_hp35_jack_inserted(&self, inserted: bool) {
        let mut ord = self.dsp_mailbox.read();
        if ord.hp35_jack_inserted != inserted {
            ord.hp35_jack_inserted = inserted;
            ord.seq = self.dsp_seq.fetch_add(1, Ordering::AcqRel) + 1;
            self.dsp_mailbox.write(ord);
        }
    }

    fn mutate_dsp_order(&self, f: impl FnOnce(&mut LiveDspOrder)) {
        let mut ord = self.dsp_mailbox.read();
        f(&mut ord);
        ord.seq = self.dsp_seq.fetch_add(1, Ordering::AcqRel) + 1;
        self.dsp_mailbox.write(ord);
    }
}

#[derive(Clone, Copy, Default)]
struct RenderedHistorySpan {
    valid: bool,
    epoch: u64,
    out_start: u64,
    out_len: u32,
    track_id: u64,
    queue_index: usize,
    duration_ms: u32,
    sample_rate_hz: u32,
    bitrate_kbps: u32,
    el_start_ms: f64,
    el_end_ms: f64,
    dj_telemetry: DjTelemetry,
}

/// Real-time allocation-free audio render coordinator executed inside the hardware sink callback.
pub struct RenderCore {
    bridge: Arc<SharedEngineBridge>,
    dsp: DspChain,
    applied_dsp_seq: u64,
    applied_transport_seq: u64,
    last_epoch: u64,
    total_rendered_frames: u64,
    pause_cosine_phase: f32,
    pause_cosine_target: f32,
    spindown_initiated_by_pause: bool,
    tape_bypass_splice_pos: usize,
    tape_bypass_splice_len: usize,
    tape_bypass_prev_out: [f32; 2],
    tape_bypass_delta: [f32; 2],

    // Pre-allocated fixed-size speaker-delay history ring (ZERO heap allocs on RT thread!)
    history: Box<[RenderedHistorySpan; RENDERED_HISTORY_CAP]>,
    history_write: usize,
    history_count: usize,

    // Pre-allocated scratch buffers for varispeed & Manual DJ
    varispeed_pull_scratch: Box<[f32; 4096 * 2]>,
    varispeed_tag: Option<FrameSpanTag>,
    varispeed_el_ms: f64,
    manual_dj_s16_scratch: Box<[i16; 4096 * 2]>,
}

impl RenderCore {
    fn new(sample_rate: u32, bridge: Arc<SharedEngineBridge>) -> Self {
        let sr = sample_rate.clamp(8_000, 192_000);
        let init_order = bridge.dsp_mailbox.read();
        let init_transport = bridge.transport_mailbox.read();
        let mut dsp = DspChain::new(sr);
        let bands_ref = if init_order.has_custom_bands {
            Some(&init_order.eq_bands)
        } else {
            None
        };
        dsp.apply_config_with_transport(&init_order.cfg, bands_ref, true, false, false);
        dsp.tape.park_stopped();
        let epoch = bridge.ring.current_epoch();
        Self {
            bridge,
            dsp,
            applied_dsp_seq: init_order.seq,
            applied_transport_seq: init_transport.seq,
            last_epoch: epoch,
            total_rendered_frames: 0,
            pause_cosine_phase: 0.0,
            pause_cosine_target: 0.0,
            spindown_initiated_by_pause: false,
            tape_bypass_splice_pos: 0,
            tape_bypass_splice_len: 0,
            tape_bypass_prev_out: [0.0; 2],
            tape_bypass_delta: [0.0; 2],
            history: Box::new([RenderedHistorySpan::default(); RENDERED_HISTORY_CAP]),
            history_write: 0,
            history_count: 0,
            varispeed_pull_scratch: Box::new([0.0f32; 4096 * 2]),
            varispeed_tag: None,
            varispeed_el_ms: 0.0,
            manual_dj_s16_scratch: Box::new([0i16; 4096 * 2]),
        }
    }

    fn apply_transport_order(&mut self, t_ord: TransportOrder) {
        match t_ord.action {
            TransportAction::Stop => {
                self.dsp.on_seek_or_stop();
                self.dsp.tape.park_stopped();
                self.spindown_initiated_by_pause = false;
                self.tape_bypass_splice_len = 0;
                self.tape_bypass_splice_pos = 0;
                self.pause_cosine_phase = 0.0;
                self.pause_cosine_target = 0.0;
                self.bridge
                    .pause_tail_active
                    .store(false, Ordering::Release);
            }
            TransportAction::Play { spin_up_from_halt } => {
                self.spindown_initiated_by_pause = false;
                self.tape_bypass_splice_len = 0;
                self.tape_bypass_splice_pos = 0;
                self.pause_cosine_phase = 1.0;
                self.pause_cosine_target = 1.0;
                self.bridge
                    .pause_tail_active
                    .store(false, Ordering::Release);
                if spin_up_from_halt && self.dsp.tape.is_pause_fx_active() {
                    self.dsp.tape.begin_cold_start();
                } else {
                    self.dsp.tape.set_running_unity();
                }
            }
            TransportAction::Pause { immediate_hard } => {
                self.pause_cosine_target = 0.0;
                if !immediate_hard && self.dsp.tape.begin_pause() {
                    self.spindown_initiated_by_pause = true;
                    self.pause_cosine_phase = 1.0;
                } else {
                    self.spindown_initiated_by_pause = false;
                    self.dsp.tape.park_stopped();
                    if immediate_hard {
                        self.pause_cosine_phase = 0.0;
                    }
                }
            }
            TransportAction::Resume => {
                self.spindown_initiated_by_pause = false;
                self.tape_bypass_splice_len = 0;
                self.tape_bypass_splice_pos = 0;
                self.bridge
                    .pause_tail_active
                    .store(false, Ordering::Release);
                self.pause_cosine_target = 1.0;
                if self.dsp.tape.is_pause_fx_active() {
                    self.pause_cosine_phase = 1.0;
                    self.dsp.tape.begin_resume();
                } else {
                    self.dsp.tape.set_running_unity();
                }
            }
        }
        self.applied_transport_seq = t_ord.seq;
    }

    #[inline]
    fn apply_tape_bypass_splice_in_place(&mut self, interleaved: &mut [f32]) {
        if self.tape_bypass_splice_len == 0 {
            return;
        }
        let frames = interleaved.len() / 2;
        if frames == 0 {
            return;
        }
        if self.tape_bypass_splice_pos == 0 {
            self.tape_bypass_delta = [
                self.tape_bypass_prev_out[0] - interleaved[0],
                self.tape_bypass_prev_out[1] - interleaved[1],
            ];
        }
        let total = self.tape_bypass_splice_len as f32;
        for i in 0..frames {
            if self.tape_bypass_splice_pos >= self.tape_bypass_splice_len {
                self.tape_bypass_splice_len = 0;
                self.tape_bypass_splice_pos = 0;
                break;
            }
            let u = ((self.tape_bypass_splice_pos + 1) as f32) / total;
            let keep = 0.5 * (1.0 + (std::f32::consts::PI * u).cos());
            interleaved[i * 2] =
                (interleaved[i * 2] + self.tape_bypass_delta[0] * keep).clamp(-1.0, 1.0);
            interleaved[i * 2 + 1] =
                (interleaved[i * 2 + 1] + self.tape_bypass_delta[1] * keep).clamp(-1.0, 1.0);
            self.tape_bypass_splice_pos += 1;
        }
        if self.tape_bypass_splice_pos >= self.tape_bypass_splice_len {
            self.tape_bypass_splice_len = 0;
            self.tape_bypass_splice_pos = 0;
        }
    }

    fn record_history(&mut self, span: RenderedHistorySpan) {
        if span.out_len == 0 {
            return;
        }
        if self.history_count > 0 {
            let prev_idx = self.history_write.wrapping_sub(1) & RENDERED_HISTORY_MASK;
            let prev = &mut self.history[prev_idx];
            if prev.valid
                && prev.epoch == span.epoch
                && prev.track_id == span.track_id
                && prev.queue_index == span.queue_index
                && prev.dj_telemetry.active == 0
                && span.dj_telemetry.active == 0
                && prev.out_start + (prev.out_len as u64) == span.out_start
                && (prev.el_end_ms - span.el_start_ms).abs() < 2.0
            {
                prev.out_len = prev.out_len.saturating_add(span.out_len);
                prev.el_end_ms = span.el_end_ms;
                return;
            }
        }
        let slot = self.history_write & RENDERED_HISTORY_MASK;
        self.history[slot] = span;
        self.history_write = self.history_write.wrapping_add(1);
        if self.history_count < RENDERED_HISTORY_CAP {
            self.history_count += 1;
        }
    }

    fn resolve_audible_snapshot(&self, epoch: u64, hw_delay_frames: usize, status: PlaybackStatus) {
        let is_playing = status == PlaybackStatus::Playing;
        if status == PlaybackStatus::Stopped {
            self.bridge.audible_state.write(AudibleStateSnapshot {
                status: PlaybackStatus::Stopped,
                is_playing: false,
                ..AudibleStateSnapshot::default()
            });
            return;
        }

        let speaker_frame = self
            .total_rendered_frames
            .saturating_sub(hw_delay_frames as u64);

        // Scan history from newest to oldest for spans matching `epoch`
        let mut earliest_epoch_span: Option<RenderedHistorySpan> = None;
        let mut matched_span: Option<(RenderedHistorySpan, f64)> = None;
        let mut latest_epoch_span: Option<RenderedHistorySpan> = None;

        for k in 0..self.history_count {
            let idx = self.history_write.wrapping_sub(1 + k) & RENDERED_HISTORY_MASK;
            let sp = self.history[idx];
            if !sp.valid || sp.epoch != epoch {
                continue;
            }
            if latest_epoch_span.is_none() {
                latest_epoch_span = Some(sp);
            }
            earliest_epoch_span = Some(sp);
            let end_f = sp.out_start + (sp.out_len as u64);
            if matched_span.is_none() && speaker_frame >= sp.out_start && speaker_frame <= end_f {
                let frac = if sp.out_len > 0 {
                    ((speaker_frame - sp.out_start) as f64) / (sp.out_len as f64)
                } else {
                    1.0
                };
                matched_span = Some((sp, frac.clamp(0.0, 1.0)));
            }
        }

        if let Some((sp, frac)) = matched_span {
            let el = (sp.el_start_ms + (sp.el_end_ms - sp.el_start_ms) * frac)
                .round()
                .max(0.0) as u32;
            let clamped_el = if sp.duration_ms > 0 {
                el.min(sp.duration_ms)
            } else {
                el
            };
            self.bridge.buffering.store(false, Ordering::Release);
            self.bridge
                .audible_queue_index
                .store(sp.queue_index, Ordering::Release);
            self.bridge.audible_state.write(AudibleStateSnapshot {
                track_id: sp.track_id,
                queue_index: sp.queue_index,
                audible_elapsed_ms: clamped_el,
                duration_ms: sp.duration_ms,
                sample_rate_hz: sp.sample_rate_hz,
                bitrate_kbps: sp.bitrate_kbps,
                status,
                is_playing,
                is_buffering: false,
                dj_telemetry: sp.dj_telemetry,
            });
            return;
        }

        // If `speaker_frame` precedes the first frame of `epoch` (e.g. hardware FIFO is still
        // draining across `0:00` start or right after `SeekMs`), clamp cleanly to `earliest_epoch_span`!
        if let Some(first) = earliest_epoch_span {
            if speaker_frame <= first.out_start {
                let el = first.el_start_ms.round().max(0.0) as u32;
                self.bridge.buffering.store(false, Ordering::Release);
                self.bridge
                    .audible_queue_index
                    .store(first.queue_index, Ordering::Release);
                self.bridge.audible_state.write(AudibleStateSnapshot {
                    track_id: first.track_id,
                    queue_index: first.queue_index,
                    audible_elapsed_ms: el,
                    duration_ms: first.duration_ms,
                    sample_rate_hz: first.sample_rate_hz,
                    bitrate_kbps: first.bitrate_kbps,
                    status,
                    is_playing,
                    is_buffering: false,
                    dj_telemetry: first.dj_telemetry,
                });
                return;
            }
        }

        if let Some(last) = latest_epoch_span {
            let el = last.el_end_ms.round().max(0.0) as u32;
            let clamped_el = if last.duration_ms > 0 {
                el.min(last.duration_ms)
            } else {
                el
            };
            self.bridge.buffering.store(false, Ordering::Release);
            self.bridge
                .audible_queue_index
                .store(last.queue_index, Ordering::Release);
            self.bridge.audible_state.write(AudibleStateSnapshot {
                track_id: last.track_id,
                queue_index: last.queue_index,
                audible_elapsed_ms: clamped_el,
                duration_ms: last.duration_ms,
                sample_rate_hz: last.sample_rate_hz,
                bitrate_kbps: last.bitrate_kbps,
                status,
                is_playing,
                is_buffering: false,
                dj_telemetry: last.dj_telemetry,
            });
            return;
        }

        // No post-seek frames rendered yet: hold the deterministic `SeekAnchorState`!
        let anchor = self.bridge.seek_anchor.read();
        if anchor.active && anchor.epoch == epoch {
            let is_buffering = self.bridge.buffering.load(Ordering::Acquire);
            self.bridge
                .audible_queue_index
                .store(anchor.queue_index, Ordering::Release);
            self.bridge.audible_state.write(AudibleStateSnapshot {
                track_id: anchor.track_id,
                queue_index: anchor.queue_index,
                audible_elapsed_ms: anchor.target_ms,
                duration_ms: anchor.duration_ms,
                sample_rate_hz: anchor.sample_rate_hz,
                bitrate_kbps: anchor.bitrate_kbps,
                status,
                is_playing,
                is_buffering,
                dj_telemetry: DjTelemetry::default(),
            });
        }
    }

    /// Pull exactly 1 post-`base_speed`, post-`eq_spatial` stereo frame from upstream (`bridge.ring` -> `varispeed` -> `eq_spatial`),
    /// returning `(frame_lr, Some(frame_start_elapsed_ms))` when available.
    fn pull_one_post_eq_frame(&mut self, eof: bool) -> Option<([f32; 2], Option<f64>)> {
        if self.dsp.varispeed.is_unity_passthrough() {
            let mut pair = [0.0f32; 2];
            let (got, tag) = self.bridge.ring.pop_span(&mut pair)?;
            if got == 0 {
                return None;
            }
            let start_ms = tag.start_elapsed_ms;
            self.varispeed_tag = Some(tag.sub_span(1));
            self.varispeed_el_ms = tag.end_elapsed_ms(1);
            self.dsp.eq_spatial.process_in_place(&mut pair);
            Some((pair, Some(start_ms)))
        } else {
            let mut rem_need = self.dsp.varispeed.needed_input_frames(1);
            while rem_need > 0 {
                let pull_cap = rem_need.min(64);
                let Some((got, tag)) = self
                    .bridge
                    .ring
                    .pop_span(&mut self.varispeed_pull_scratch[..pull_cap * 2])
                else {
                    break;
                };
                if self.varispeed_tag.is_none()
                    || self.varispeed_tag.map(|t| t.track_id) != Some(tag.track_id)
                {
                    self.varispeed_tag = Some(tag);
                    self.varispeed_el_ms = tag.start_elapsed_ms;
                }
                let pushed = self
                    .dsp
                    .varispeed
                    .push_input(&self.varispeed_pull_scratch[..got * 2]);
                rem_need = rem_need.saturating_sub(pushed);
                if pushed == 0 {
                    break;
                }
            }
            let mut pair = [0.0f32; 2];
            let (prod, in_adv) = self.dsp.varispeed.render_output(&mut pair, eof);
            if prod == 0 {
                return None;
            }
            let start_ms = self.varispeed_el_ms;
            if let Some(tag) = self.varispeed_tag {
                self.varispeed_el_ms += in_adv * tag.ms_per_frame;
            }
            self.dsp.eq_spatial.process_in_place(&mut pair);
            Some((pair, Some(start_ms)))
        }
    }

    /// Render `out_interleaved.len() / 2` stereo `f32` frames at `sink_sr`.
    /// Zero heap allocations, zero blocking mutexes.
    pub fn render_f32(
        &mut self,
        out_interleaved: &mut [f32],
        sink_sr: u32,
        hw_delay_frames: usize,
        now_ms: u64,
    ) {
        let out_frames = out_interleaved.len() / 2;
        if out_frames == 0 {
            return;
        }
        let sr = sink_sr.clamp(8_000, 192_000);
        self.dsp.set_sample_rate(sr);

        let is_playing = self.bridge.playing.load(Ordering::Acquire);
        let is_paused = self.bridge.paused.load(Ordering::Acquire);

        // 1. Check atomic flush/seek epoch
        let epoch = self.bridge.ring.current_epoch();
        if epoch != self.last_epoch {
            self.dsp.on_seek_or_stop();
            self.varispeed_tag = None;
            self.tape_bypass_splice_len = 0;
            self.tape_bypass_splice_pos = 0;
            if !is_playing || is_paused {
                self.spindown_initiated_by_pause = false;
                self.pause_cosine_phase = 0.0;
                self.pause_cosine_target = 0.0;
                self.dsp.tape.park_stopped();
            }
            self.last_epoch = epoch;
        }

        // 2. Coordinate TransportOrder and LiveDspOrder (`TransportState` is authoritative!)
        let t_ord = self.bridge.transport_mailbox.read();
        let has_new_transport = t_ord.seq != self.applied_transport_seq;
        let pending_play_or_resume = has_new_transport
            && matches!(
                t_ord.action,
                TransportAction::Play { .. } | TransportAction::Resume
            );

        if has_new_transport && !pending_play_or_resume {
            self.apply_transport_order(t_ord);
        }

        let ord = self.bridge.dsp_mailbox.read();
        if ord.seq != self.applied_dsp_seq {
            let was_tape_active = self.dsp.tape.is_tape_active();
            let prev_tape_out = self.dsp.tape.last_output_sample();
            let prev_tape_seeded = !self.dsp.tape.needs_seed();
            let bands_ref = if ord.has_custom_bands {
                Some(&ord.eq_bands)
            } else {
                None
            };
            let transport_playing_for_dsp = is_playing && !is_paused && !pending_play_or_resume;
            self.dsp.apply_config_with_transport(
                &ord.cfg,
                bands_ref,
                false,
                transport_playing_for_dsp,
                self.spindown_initiated_by_pause,
            );
            self.dsp.tape.set_scrubbing_dir(ord.scrub_dir);
            self.dsp
                .eq_spatial
                .set_hp35_route_state(ord.hp35_jack_inserted, ord.hp35_route_is_codec);
            self.dsp
                .eq_spatial
                .set_track_replaygain(ord.track_rg, ord.shuffle_active);

            let now_tape_active = self.dsp.tape.is_tape_active();
            let now_pause_fx = self.dsp.tape.is_pause_fx_active();

            if was_tape_active && !now_tape_active && prev_tape_seeded {
                // Click-free 5 ms continuity splice when clearing tape wow/flutter lookback delay
                let splice_frames = ((0.005 * (sr as f32)).round() as usize).max(16);
                self.tape_bypass_prev_out = [prev_tape_out.0, prev_tape_out.1];
                self.tape_bypass_splice_pos = 0;
                self.tape_bypass_splice_len = splice_frames;
            }

            if is_paused && self.spindown_initiated_by_pause && !now_pause_fx {
                // Toggling Tape Mode / Pause FX OFF mid-SpinningDown finishes braking cleanly via
                // the standard 5 ms raised-cosine fade to Stopped (0.0) without crawling!
                self.spindown_initiated_by_pause = false;
                self.dsp.tape.park_stopped();
                self.pause_cosine_phase = 1.0;
                self.pause_cosine_target = 0.0;
            }

            self.applied_dsp_seq = ord.seq;
        }

        if pending_play_or_resume {
            self.apply_transport_order(t_ord);
        }

        // 3. Direct lock-free Interactive Manual DJ attachment
        if self.bridge.manual_dj_active.load(Ordering::Acquire) {
            out_interleaved.fill(0.0);
            if let Ok(slot_guard) = self.bridge.manual_dj_slot.try_lock() {
                if let Some(ref core_arc) = *slot_guard {
                    if let Ok(mut dj_core) = core_arc.try_lock() {
                        dj_core.set_sample_rate(sr);
                        let mut done = 0usize;
                        let inv = 1.0 / 32_768.0f32;
                        while done < out_frames {
                            let chunk = (out_frames - done).min(4096);
                            dj_core.render_s16(&mut self.manual_dj_s16_scratch[..chunk * 2]);
                            for i in 0..chunk * 2 {
                                out_interleaved[done * 2 + i] =
                                    (self.manual_dj_s16_scratch[i] as f32) * inv;
                            }
                            done += chunk;
                        }
                        self.bridge
                            .manual_dj_telemetry
                            .write(dj_core.snapshot_telemetry(true));
                    }
                }
            }
            self.dsp.process_post_speed_in_place(out_interleaved);
            let out_delay_us =
                (((hw_delay_frames as u64) * 1_000_000) / (sr as u64)) as u32 + self.dsp.tape.delay_us();
            self.bridge
                .viz_tap
                .push_f32_pre_volume(out_interleaved, sr, out_delay_us, now_ms);
            if self.dsp.config().menu_click && self.bridge.click_synth.is_active() {
                self.bridge.click_synth.mix_into_interleaved(out_interleaved);
            }
            self.total_rendered_frames += out_frames as u64;
            return;
        }

        if !is_playing {
            self.spindown_initiated_by_pause = false;
            self.tape_bypass_splice_len = 0;
            self.tape_bypass_splice_pos = 0;
            self.pause_cosine_phase = 0.0;
            self.pause_cosine_target = 0.0;
            self.dsp.tape.park_stopped();
            self.bridge
                .pause_tail_active
                .store(false, Ordering::Release);
            self.bridge.store_tape_motor_rate(0.0);
            out_interleaved.fill(0.0);
            if self.dsp.tape.ff_sound_active() {
                self.dsp.tape.apply_scrub_and_ff_motor_in_place(out_interleaved);
            }
            if self.dsp.config().menu_click && self.bridge.click_synth.is_active() {
                self.bridge.click_synth.mix_into_interleaved(out_interleaved);
            }
            let mut cur_snap = self.bridge.audible_state.read();
            cur_snap.status = PlaybackStatus::Stopped;
            cur_snap.is_playing = false;
            self.bridge.audible_state.write(cur_snap);
            return;
        }

        if is_paused {
            self.pause_cosine_target = 0.0;
        }

        let tape_spindown_running = is_paused
            && self.spindown_initiated_by_pause
            && self.dsp.tape.is_pause_fx_active()
            && !self.dsp.tape.is_stopped_idle();
        let cosine_fadeout_running =
            is_paused && !tape_spindown_running && self.pause_cosine_phase > 0.0;

        if is_paused && !tape_spindown_running && !cosine_fadeout_running {
            self.spindown_initiated_by_pause = false;
            self.tape_bypass_splice_len = 0;
            self.tape_bypass_splice_pos = 0;
            self.bridge
                .pause_tail_active
                .store(false, Ordering::Release);
            self.dsp.tape.park_stopped();
            self.bridge.store_tape_motor_rate(0.0);
            out_interleaved.fill(0.0);
            if self.dsp.tape.ff_sound_active() {
                self.dsp.tape.apply_scrub_and_ff_motor_in_place(out_interleaved);
            }
            if self.dsp.config().menu_click && self.bridge.click_synth.is_active() {
                self.bridge.click_synth.mix_into_interleaved(out_interleaved);
            }
            let mut cur_snap = self.bridge.audible_state.read();
            cur_snap.status = PlaybackStatus::Paused;
            cur_snap.is_playing = false;
            self.bridge.audible_state.write(cur_snap);
            return;
        }

        // 4. Pull & render audio: True Varispeed Tape Motor (`SpinDown` / `SpinUp`) vs Steady `1.0x` Capstan
        let use_tape_varispeed = self.dsp.tape.is_tape_active()
            && (!self.dsp.tape.is_steady_run() || tape_spindown_running);

        if use_tape_varispeed {
            let el_start = self.varispeed_el_ms;
            let mut had_pre_tag = self.varispeed_tag.is_some();
            let mut first_pulled_el: Option<f64> = None;
            let mut produced = 0usize;
            let mut active_motor_frames = 0usize;

            for i in 0..out_frames {
                if is_paused && self.dsp.tape.is_stopped_idle() {
                    let _ = self.dsp.tape.take_pause_completed();
                    out_interleaved[i * 2..].fill(0.0);
                    produced = out_frames;
                    break;
                }

                let cur_eof = self.bridge.decode_eof.load(Ordering::Acquire)
                    && self.bridge.ring.available_read_frames() == 0;

                if self.dsp.tape.needs_seed() {
                    match self.pull_one_post_eq_frame(cur_eof) {
                        Some((pair, tag_el)) => {
                            if !had_pre_tag {
                                if let Some(el0) = tag_el {
                                    first_pulled_el = Some(el0);
                                    had_pre_tag = true;
                                }
                            }
                            self.dsp.tape.seed_from_pulled_frame(pair[0], pair[1]);
                        }
                        None => {
                            if cur_eof {
                                self.dsp.tape.seed_from_pulled_frame(0.0, 0.0);
                            } else {
                                break;
                            }
                        }
                    }
                }

                let (capstan_v, stop_fade) = self.dsp.tape.step_varispeed_envelope();
                let mut underrun = false;
                while self.dsp.tape.in_demand() >= 1.0 {
                    let demand_eof = self.bridge.decode_eof.load(Ordering::Acquire)
                        && self.bridge.ring.available_read_frames() == 0;
                    match self.pull_one_post_eq_frame(demand_eof) {
                        Some((pair, tag_el)) => {
                            if !had_pre_tag {
                                if let Some(el0) = tag_el {
                                    first_pulled_el = Some(el0);
                                    had_pre_tag = true;
                                }
                            }
                            self.dsp.tape.push_varispeed_input(pair[0], pair[1]);
                        }
                        None => {
                            if demand_eof {
                                self.dsp.tape.push_varispeed_input(0.0, 0.0);
                            } else {
                                self.dsp.tape.revert_varispeed_demand(capstan_v, stop_fade);
                                underrun = true;
                                break;
                            }
                        }
                    }
                }
                if underrun {
                    break;
                }

                let (yl, yr) = self.dsp.tape.render_varispeed_sample(capstan_v, stop_fade);
                out_interleaved[i * 2] = yl;
                out_interleaved[i * 2 + 1] = yr;
                produced = i + 1;
                active_motor_frames = i + 1;
            }

            if produced < out_frames {
                out_interleaved[produced * 2..].fill(0.0);
            }

            if active_motor_frames > 0 {
                self.dsp
                    .process_post_tape_in_place(&mut out_interleaved[..active_motor_frames * 2]);
                if let Some(tag) = self.varispeed_tag {
                    let s_ms = first_pulled_el.unwrap_or(el_start);
                    let e_ms = self.varispeed_el_ms.max(s_ms);
                    self.record_history(RenderedHistorySpan {
                        valid: true,
                        epoch: tag.epoch,
                        out_start: self.total_rendered_frames,
                        out_len: active_motor_frames as u32,
                        track_id: tag.track_id,
                        queue_index: tag.queue_index,
                        duration_ms: tag.duration_ms,
                        sample_rate_hz: tag.sample_rate_hz,
                        bitrate_kbps: tag.bitrate_kbps,
                        el_start_ms: s_ms,
                        el_end_ms: e_ms,
                        dj_telemetry: tag.dj_telemetry,
                    });
                }
            }
            if active_motor_frames < out_frames && self.dsp.tape.ff_sound_active() {
                self.dsp
                    .tape
                    .apply_scrub_and_ff_motor_in_place(&mut out_interleaved[active_motor_frames * 2..]);
            }

            if is_paused && self.dsp.tape.is_stopped_idle() {
                let _ = self.dsp.tape.take_pause_completed();
                self.spindown_initiated_by_pause = false;
                self.dsp.tape.park_stopped();
                self.pause_cosine_phase = 0.0;
                self.pause_cosine_target = 0.0;
                self.bridge
                    .pause_tail_active
                    .store(false, Ordering::Release);
            }
        } else {
            let cos_step = 1.0 / (0.005 * (sr as f32)).max(8.0);
            let want_pull_frames = if cosine_fadeout_running {
                ((self.pause_cosine_phase / cos_step).ceil() as usize).clamp(1, out_frames)
            } else {
                out_frames
            };

            if self.dsp.varispeed.is_unity_passthrough() {
                let mut written = 0usize;
                while written < want_pull_frames {
                    let dst_slice = &mut out_interleaved[written * 2..want_pull_frames * 2];
                    let Some((got, tag)) = self.bridge.ring.pop_span(dst_slice) else {
                        break;
                    };
                    self.varispeed_tag = Some(tag.sub_span(got));
                    self.varispeed_el_ms = tag.end_elapsed_ms(got);
                    let out_start = self.total_rendered_frames + (written as u64);
                    self.record_history(RenderedHistorySpan {
                        valid: true,
                        epoch: tag.epoch,
                        out_start,
                        out_len: got as u32,
                        track_id: tag.track_id,
                        queue_index: tag.queue_index,
                        duration_ms: tag.duration_ms,
                        sample_rate_hz: tag.sample_rate_hz,
                        bitrate_kbps: tag.bitrate_kbps,
                        el_start_ms: tag.start_elapsed_ms,
                        el_end_ms: tag.end_elapsed_ms(got),
                        dj_telemetry: tag.dj_telemetry,
                    });
                    written += got;
                }
                if written < out_frames {
                    out_interleaved[written * 2..].fill(0.0);
                }
            } else {
                let mut rem_need = self.dsp.varispeed.needed_input_frames(want_pull_frames);
                while rem_need > 0 {
                    let pull_cap = rem_need.min(4096);
                    let Some((got, tag)) = self
                        .bridge
                        .ring
                        .pop_span(&mut self.varispeed_pull_scratch[..pull_cap * 2])
                    else {
                        break;
                    };
                    if self.varispeed_tag.is_none()
                        || self.varispeed_tag.map(|t| t.track_id) != Some(tag.track_id)
                    {
                        self.varispeed_tag = Some(tag);
                        self.varispeed_el_ms = tag.start_elapsed_ms;
                    }
                    let pushed = self
                        .dsp
                        .varispeed
                        .push_input(&self.varispeed_pull_scratch[..got * 2]);
                    rem_need = rem_need.saturating_sub(pushed);
                    if pushed == 0 {
                        break;
                    }
                }

                let eof = self.bridge.decode_eof.load(Ordering::Acquire)
                    && self.bridge.ring.available_read_frames() == 0;
                let (prod, in_adv) = self
                    .dsp
                    .varispeed
                    .render_output(&mut out_interleaved[..want_pull_frames * 2], eof);
                if prod < out_frames {
                    out_interleaved[prod * 2..].fill(0.0);
                }
                if prod > 0 {
                    if let Some(tag) = self.varispeed_tag {
                        let el0 = self.varispeed_el_ms;
                        let el1 = el0 + in_adv * tag.ms_per_frame;
                        self.varispeed_el_ms = el1;
                        self.record_history(RenderedHistorySpan {
                            valid: true,
                            epoch: tag.epoch,
                            out_start: self.total_rendered_frames,
                            out_len: prod as u32,
                            track_id: tag.track_id,
                            queue_index: tag.queue_index,
                            duration_ms: tag.duration_ms,
                            sample_rate_hz: tag.sample_rate_hz,
                            bitrate_kbps: tag.bitrate_kbps,
                            el_start_ms: el0,
                            el_end_ms: el1,
                            dj_telemetry: tag.dj_telemetry,
                        });
                    }
                }
            }

            // 5. Post-speed DSP (`EQ/Spatial` -> `TapeDeckFx` -> `StudioFxRack` -> `5 ms Scrub Mute / FF Motor`)
            self.dsp
                .process_post_speed_in_place(&mut out_interleaved[..want_pull_frames * 2]);
            self.apply_tape_bypass_splice_in_place(&mut out_interleaved[..want_pull_frames * 2]);
            if want_pull_frames < out_frames {
                out_interleaved[want_pull_frames * 2..].fill(0.0);
                if self.dsp.tape.ff_sound_active() {
                    self.dsp
                        .tape
                        .apply_scrub_and_ff_motor_in_place(&mut out_interleaved[want_pull_frames * 2..]);
                }
            }

            // Click-free `5 ms` raised-cosine pause/resume ramp when Tape Mode is OFF
            if self.pause_cosine_phase != self.pause_cosine_target {
                for i in 0..want_pull_frames {
                    if self.pause_cosine_target < self.pause_cosine_phase {
                        self.pause_cosine_phase =
                            (self.pause_cosine_phase - cos_step).max(self.pause_cosine_target);
                        if self.pause_cosine_phase <= self.pause_cosine_target + 1e-5 {
                            self.pause_cosine_phase = self.pause_cosine_target;
                        }
                    } else {
                        self.pause_cosine_phase =
                            (self.pause_cosine_phase + cos_step).min(self.pause_cosine_target);
                        if self.pause_cosine_phase + 1e-5 >= self.pause_cosine_target {
                            self.pause_cosine_phase = self.pause_cosine_target;
                        }
                    }
                    let g = 0.5 * (1.0 - (std::f32::consts::PI * self.pause_cosine_phase).cos());
                    if g <= 0.0 || self.pause_cosine_phase <= 0.0 {
                        out_interleaved[i * 2] = 0.0;
                        out_interleaved[i * 2 + 1] = 0.0;
                    } else {
                        out_interleaved[i * 2] *= g;
                        out_interleaved[i * 2 + 1] *= g;
                    }
                }
                if is_paused && self.pause_cosine_phase <= 0.0 {
                    self.pause_cosine_phase = 0.0;
                    self.bridge
                        .pause_tail_active
                        .store(false, Ordering::Release);
                }
            } else if is_paused && self.pause_cosine_phase <= 0.0 {
                self.pause_cosine_phase = 0.0;
                self.bridge
                    .pause_tail_active
                    .store(false, Ordering::Release);
            }
        }

        if (!is_paused || tape_spindown_running || cosine_fadeout_running)
            && self.bridge.ring.available_read_frames() < 2048
            && !self.bridge.decode_eof.load(Ordering::Acquire)
        {
            self.bridge.wake_decode_worker();
        }

        let live_motor_rate = if is_paused
            && (!tape_spindown_running || self.dsp.tape.is_stopped_idle())
        {
            0.0
        } else {
            self.dsp.tape.motor_rate()
        };
        self.bridge.store_tape_motor_rate(live_motor_rate);

        self.total_rendered_frames += out_frames as u64;

        // 6. Publish speaker-delay-compensated `AudibleStateSnapshot` via wait-free `SeqLock`
        let status = if is_paused {
            PlaybackStatus::Paused
        } else {
            let end_of_queue_drained = self.bridge.decode_eof.load(Ordering::Acquire)
                && self.bridge.ring.available_read_frames() == 0
                && self.dsp.varispeed.buffered_input_frames() == 0;
            if end_of_queue_drained {
                // Keep Playing until hardware delay drains past the final rendered sample
                let latest_end = if self.history_count > 0 {
                    let idx = self.history_write.wrapping_sub(1) & RENDERED_HISTORY_MASK;
                    let sp = self.history[idx];
                    sp.out_start + (sp.out_len as u64)
                } else {
                    0
                };
                let speaker_f = self
                    .total_rendered_frames
                    .saturating_sub(hw_delay_frames as u64);
                if speaker_f >= latest_end && latest_end > 0 {
                    self.bridge.playing.store(false, Ordering::Release);
                    PlaybackStatus::Stopped
                } else {
                    PlaybackStatus::Playing
                }
            } else {
                PlaybackStatus::Playing
            }
        };

        self.resolve_audible_snapshot(epoch, hw_delay_frames, status);

        // 7. Visualizer & `TrackIntel` tap (pre-volume) + Click-Wheel piezo impulse
        let out_delay_us =
            (((hw_delay_frames as u64) * 1_000_000) / (sr as u64)) as u32 + self.dsp.tape.delay_us();
        self.bridge
            .viz_tap
            .push_f32_pre_volume(out_interleaved, sr, out_delay_us, now_ms);

        if self.dsp.config().menu_click && self.bridge.click_synth.is_active() {
            self.bridge.click_synth.mix_into_interleaved(out_interleaved);
        }
    }
}

struct ActiveDeck {
    queue_index: usize,
    track: QueueTrack,
    stream: ResampledDeckStream,
    duration_ms: u32,
    sample_rate_hz: u32,
    bitrate_kbps: u32,
    emitted_frames: u64,
    prefill_f32: VecDeque<f32>,
}

impl ActiveDeck {
    fn open(
        queue_index: usize,
        track: QueueTrack,
        engine_sr: u32,
        nsf_mute_state: Arc<AtomicU32>,
        prepare_hook: Option<&StreamPrepareFn>,
        is_foreground: bool,
    ) -> Result<Self, String> {
        let mut resolved_track = track.clone();
        if let Some(hook) = prepare_hook {
            let local_uri = hook(&track, is_foreground)?;
            if !local_uri.is_empty() {
                resolved_track.uri = local_uri;
            }
        }
        Self::open_resolved(queue_index, track, resolved_track, engine_sr, nsf_mute_state)
    }

    fn open_resolved(
        queue_index: usize,
        track: QueueTrack,
        resolved_track: QueueTrack,
        engine_sr: u32,
        nsf_mute_state: Arc<AtomicU32>,
    ) -> Result<Self, String> {
        let mut dec = open_stream_decoder(&resolved_track, engine_sr)?;
        dec.bind_nsf_mute_atomic(nsf_mute_state);
        let src_sr = dec.sample_rate().max(8_000);
        let dur_ms = if track.duration_ms > 0 {
            track.duration_ms
        } else {
            dec.duration_ms()
        };
        let br = dec.bitrate_kbps();
        let stream = ResampledDeckStream::new(dec, engine_sr);
        Ok(Self {
            queue_index,
            track,
            stream,
            duration_ms: dur_ms,
            sample_rate_hz: src_sr,
            bitrate_kbps: br,
            emitted_frames: 0,
            prefill_f32: VecDeque::new(),
        })
    }

    fn pull_f32(&mut self, dst: &mut [f32], loop_forever: bool) -> usize {
        let want_frames = dst.len() / 2;
        if want_frames == 0 {
            return 0;
        }
        let mut got = 0usize;
        if !self.prefill_f32.is_empty() {
            let avail = self.prefill_f32.len() / 2;
            let take = avail.min(want_frames);
            for i in 0..take * 2 {
                dst[i] = self.prefill_f32.pop_front().unwrap_or(0.0);
            }
            got += take;
        }
        if got < want_frames {
            got += self
                .stream
                .decode_engine_sr_f32(&mut dst[got * 2..], loop_forever);
        }
        got
    }

    #[inline]
    fn is_exhausted(&self) -> bool {
        self.prefill_f32.is_empty() && self.stream.is_eof()
    }

    #[inline]
    fn remaining_ms(&self, engine_sr: u32) -> u32 {
        if self.duration_ms == 0 {
            return u32::MAX;
        }
        let el_ms = ((self.emitted_frames * 1000) / (engine_sr.max(1) as u64)) as u32;
        self.duration_ms.saturating_sub(el_ms)
    }
}

fn dj_config_from_dsp(dsp: &DspConfig) -> DjConfig {
    DjConfig {
        mode: CrossfadeMode::from_u8(dsp.dj_mode),
        length: TransitionLength::from_u8(dsp.dj_length),
        max_stretch: MaxTempoStretch::from_u8(dsp.dj_max_stretch),
        keep_album_gapless: dsp.dj_keep_gapless,
        quick_cut_on_next: dsp.dj_quick_cut,
    }
}

struct PendingStreamPrepare {
    epoch: u64,
    index: usize,
    start_ms: u32,
    track: QueueTrack,
    rx: Receiver<Result<String, String>>,
}

struct DecodeWorker {
    engine_sr: u32,
    cmd_rx: Receiver<(u64, AudioCmd)>,
    bridge: Arc<SharedEngineBridge>,

    queue: Vec<QueueTrack>,
    shuffle_active: bool,
    repeat_mode: u8, // 0=Off, 1=All, 2=One
    dsp_cfg: DspConfig,

    deck_a: Option<ActiveDeck>,
    deck_b: Option<ActiveDeck>,
    pending_prepare: Option<PendingStreamPrepare>,

    // Dual-Deck Smart DJ Crossfade coordinator state
    dj_mixer: DualDeckMixer,
    dj_active_transition: bool,
    dj_crossed_midpoint: bool,
    dj_capture_start_frames: u64,
    dj_tail_a_backup_s16: Vec<i16>,
    dj_deck_b_pushed_frames: u64,

    // Staging chunk if `SpscStereoRing` hits backpressure mid-chunk
    staged_f32: Vec<f32>,
    staged_cursor_frames: usize,
    staged_tag: FrameSpanTag,

    decode_scratch_f32: Vec<f32>,
    mix_scratch_s16: Vec<i16>,
}

impl DecodeWorker {
    fn new(
        engine_sr: u32,
        cmd_rx: Receiver<(u64, AudioCmd)>,
        bridge: Arc<SharedEngineBridge>,
    ) -> Self {
        let sr = engine_sr.clamp(8_000, 192_000);
        let init_dsp = bridge.dsp_mailbox.read().cfg;
        let mut dj_mixer = DualDeckMixer::new(sr);
        dj_mixer.set_config(dj_config_from_dsp(&init_dsp));
        Self {
            engine_sr: sr,
            cmd_rx,
            bridge,
            queue: Vec::new(),
            shuffle_active: false,
            repeat_mode: 0,
            dsp_cfg: init_dsp,
            deck_a: None,
            deck_b: None,
            pending_prepare: None,
            dj_mixer,
            dj_active_transition: false,
            dj_crossed_midpoint: false,
            dj_capture_start_frames: 0,
            dj_tail_a_backup_s16: Vec::new(),
            dj_deck_b_pushed_frames: 0,
            staged_f32: Vec::with_capacity(2048),
            staged_cursor_frames: 0,
            staged_tag: FrameSpanTag::default(),
            decode_scratch_f32: vec![0.0f32; 1024 * 2],
            mix_scratch_s16: vec![0i16; 1024 * 2],
        }
    }

    fn next_queue_index(&self, cur_idx: usize) -> Option<usize> {
        if self.queue.is_empty() {
            return None;
        }
        if self.repeat_mode == 2 {
            // Repeat One
            return Some(cur_idx.min(self.queue.len() - 1));
        }
        if cur_idx + 1 < self.queue.len() {
            Some(cur_idx + 1)
        } else if self.repeat_mode == 1 {
            // Repeat All
            Some(0)
        } else {
            None
        }
    }

    fn reset_dj_transition(&mut self) {
        self.dj_mixer.reset();
        self.dj_active_transition = false;
        self.dj_crossed_midpoint = false;
        self.dj_capture_start_frames = 0;
        self.dj_tail_a_backup_s16.clear();
        self.dj_deck_b_pushed_frames = 0;
    }

    fn clear_deck_b(&mut self) {
        self.deck_b = None;
        self.bridge
            .deck_b_prefilled_track_id
            .store(0, Ordering::Release);
    }

    fn clear_staged(&mut self) {
        self.staged_f32.clear();
        self.staged_cursor_frames = 0;
    }

    fn activate_opened_deck(
        &mut self,
        epoch: u64,
        index: usize,
        start_ms: u32,
        track: QueueTrack,
        mut deck: ActiveDeck,
    ) {
        if start_ms > 0 {
            deck.stream.seek_ms(start_ms);
            deck.emitted_frames = ((start_ms as u64) * (self.engine_sr as u64)) / 1000;
        }
        self.bridge
            .deck_emitted_frames
            .store(deck.emitted_frames, Ordering::Release);
        let dur = deck.duration_ms;
        let sr = deck.sample_rate_hz;
        let br = deck.bitrate_kbps;

        let shuffle = self.shuffle_active;
        self.bridge.mutate_dsp_order(|ord| {
            ord.track_rg = track.replaygain;
            ord.shuffle_active = shuffle;
        });
        self.bridge.buffering.store(false, Ordering::Release);
        self.bridge.seek_anchor.write(SeekAnchorState {
            epoch,
            active: true,
            track_id: track.track_id,
            queue_index: index,
            target_ms: start_ms,
            duration_ms: dur,
            sample_rate_hz: sr,
            bitrate_kbps: br,
        });
        let cur_paused = self.bridge.paused.load(Ordering::Acquire);
        self.bridge.audible_queue_index.store(index, Ordering::Release);
        self.bridge.audible_state.write(AudibleStateSnapshot {
            track_id: track.track_id,
            queue_index: index,
            audible_elapsed_ms: start_ms,
            duration_ms: dur,
            sample_rate_hz: sr,
            bitrate_kbps: br,
            status: if cur_paused {
                PlaybackStatus::Paused
            } else {
                PlaybackStatus::Playing
            },
            is_playing: !cur_paused,
            is_buffering: false,
            dj_telemetry: DjTelemetry::default(),
        });
        self.bridge.decode_eof.store(false, Ordering::Release);
        self.bridge.playing.store(true, Ordering::Release);
        self.deck_a = Some(deck);
        self.bridge.notify_test_waiters();
    }

    fn poll_pending_prepare(&mut self) -> bool {
        let Some(ref p_ref) = self.pending_prepare else {
            return false;
        };
        if self.bridge.ring.current_epoch() != p_ref.epoch
            || !self.bridge.playing.load(Ordering::Acquire)
        {
            self.pending_prepare = None;
            self.bridge.buffering.store(false, Ordering::Release);
            return false;
        }
        match p_ref.rx.try_recv() {
            Ok(Ok(local_uri)) => {
                let p = self.pending_prepare.take().unwrap();
                let mut resolved = p.track.clone();
                if !local_uri.is_empty() {
                    resolved.uri = local_uri;
                }
                match ActiveDeck::open_resolved(
                    p.index,
                    p.track.clone(),
                    resolved,
                    self.engine_sr,
                    Arc::clone(&self.bridge.nsf_mute_state),
                ) {
                    Ok(deck) => {
                        self.activate_opened_deck(p.epoch, p.index, p.start_ms, p.track, deck);
                        true
                    }
                    Err(e) => {
                        eprintln!("uipod-audio: failed to open track {}: {e}", p.track.uri);
                        self.bridge.buffering.store(false, Ordering::Release);
                        self.bridge.playing.store(false, Ordering::Release);
                        self.bridge.decode_eof.store(true, Ordering::Release);
                        self.bridge.audible_state.write(AudibleStateSnapshot::default());
                        self.bridge.notify_test_waiters();
                        false
                    }
                }
            }
            Ok(Err(e)) => {
                let p = self.pending_prepare.take().unwrap();
                eprintln!("uipod-audio: stream prepare failed for {}: {e}", p.track.uri);
                self.bridge.buffering.store(false, Ordering::Release);
                self.bridge.playing.store(false, Ordering::Release);
                self.bridge.decode_eof.store(true, Ordering::Release);
                self.bridge.audible_state.write(AudibleStateSnapshot::default());
                self.bridge.notify_test_waiters();
                false
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.pending_prepare = None;
                self.bridge.buffering.store(false, Ordering::Release);
                self.bridge.playing.store(false, Ordering::Release);
                self.bridge.decode_eof.store(true, Ordering::Release);
                self.bridge.audible_state.write(AudibleStateSnapshot::default());
                self.bridge.notify_test_waiters();
                false
            }
            Err(mpsc::TryRecvError::Empty) => false,
        }
    }

    fn start_track_at(&mut self, index: usize, start_ms: u32) {
        self.pending_prepare = None;
        self.clear_staged();
        self.reset_dj_transition();
        self.clear_deck_b();
        self.deck_a = None;

        let epoch = self.bridge.ring.producer_sync_to_epoch();

        let Some(track) = self.queue.get(index).cloned() else {
            self.bridge.buffering.store(false, Ordering::Release);
            self.bridge.playing.store(false, Ordering::Release);
            self.bridge.decode_eof.store(true, Ordering::Release);
            self.bridge.audible_state.write(AudibleStateSnapshot::default());
            return;
        };

        let hook = self
            .bridge
            .stream_prepare_hook
            .lock()
            .ok()
            .and_then(|g| g.clone());

        if let Some(hook_fn) = hook {
            let (tx, rx) = mpsc::channel();
            let track_for_hook = track.clone();
            let bridge_for_hook = Arc::clone(&self.bridge);
            let _ = thread::Builder::new()
                .name("uipod-stream-prep".to_string())
                .spawn(move || {
                    let res = hook_fn(&track_for_hook, true);
                    let _ = tx.send(res);
                    bridge_for_hook.wake_decode_worker();
                });

            // Fast-path: if `hook_fn` resolves immediately (`<= 2 ms`, e.g. local/cached file),
            // open the deck right away without flashing `is_buffering = true` on local tracks!
            match rx.recv_timeout(Duration::from_millis(2)) {
                Ok(Ok(local_uri)) => {
                    let mut resolved = track.clone();
                    if !local_uri.is_empty() {
                        resolved.uri = local_uri;
                    }
                    match ActiveDeck::open_resolved(
                        index,
                        track.clone(),
                        resolved,
                        self.engine_sr,
                        Arc::clone(&self.bridge.nsf_mute_state),
                    ) {
                        Ok(deck) => {
                            self.activate_opened_deck(epoch, index, start_ms, track, deck);
                        }
                        Err(e) => {
                            eprintln!("uipod-audio: failed to open track {}: {e}", track.uri);
                            self.bridge.buffering.store(false, Ordering::Release);
                            self.bridge.playing.store(false, Ordering::Release);
                            self.bridge.decode_eof.store(true, Ordering::Release);
                            self.bridge.audible_state.write(AudibleStateSnapshot::default());
                        }
                    }
                    return;
                }
                Ok(Err(e)) => {
                    eprintln!("uipod-audio: stream prepare failed for {}: {e}", track.uri);
                    self.bridge.buffering.store(false, Ordering::Release);
                    self.bridge.playing.store(false, Ordering::Release);
                    self.bridge.decode_eof.store(true, Ordering::Release);
                    self.bridge.audible_state.write(AudibleStateSnapshot::default());
                    return;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.bridge.buffering.store(false, Ordering::Release);
                    self.bridge.playing.store(false, Ordering::Release);
                    self.bridge.decode_eof.store(true, Ordering::Release);
                    self.bridge.audible_state.write(AudibleStateSnapshot::default());
                    return;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    // Remote fetch / prefill is taking > 2 ms: publish `is_buffering = true`
                    // and return to `run_loop` so skip/stop commands remain instant!
                    self.bridge.buffering.store(true, Ordering::Release);
                    self.bridge.seek_anchor.write(SeekAnchorState {
                        epoch,
                        active: true,
                        track_id: track.track_id,
                        queue_index: index,
                        target_ms: start_ms,
                        duration_ms: track.duration_ms,
                        sample_rate_hz: 0,
                        bitrate_kbps: 0,
                    });
                    let cur_paused = self.bridge.paused.load(Ordering::Acquire);
                    self.bridge.audible_queue_index.store(index, Ordering::Release);
                    self.bridge.audible_state.write(AudibleStateSnapshot {
                        track_id: track.track_id,
                        queue_index: index,
                        audible_elapsed_ms: start_ms,
                        duration_ms: track.duration_ms,
                        sample_rate_hz: 0,
                        bitrate_kbps: 0,
                        status: if cur_paused {
                            PlaybackStatus::Paused
                        } else {
                            PlaybackStatus::Playing
                        },
                        is_playing: !cur_paused,
                        is_buffering: true,
                        dj_telemetry: DjTelemetry::default(),
                    });
                    self.bridge.decode_eof.store(false, Ordering::Release);
                    self.bridge.playing.store(true, Ordering::Release);
                    self.pending_prepare = Some(PendingStreamPrepare {
                        epoch,
                        index,
                        start_ms,
                        track,
                        rx,
                    });
                    return;
                }
            }
        }

        match ActiveDeck::open_resolved(
            index,
            track.clone(),
            track.clone(),
            self.engine_sr,
            Arc::clone(&self.bridge.nsf_mute_state),
        ) {
            Ok(deck) => {
                self.activate_opened_deck(epoch, index, start_ms, track, deck);
            }
            Err(e) => {
                eprintln!("uipod-audio: failed to open track {}: {e}", track.uri);
                self.bridge.buffering.store(false, Ordering::Release);
                self.bridge.playing.store(false, Ordering::Release);
                self.bridge.decode_eof.store(true, Ordering::Release);
                self.bridge.audible_state.write(AudibleStateSnapshot::default());
            }
        }
    }

    fn handle_seek(&mut self, target_ms: u32) {
        self.clear_staged();
        let epoch = self.bridge.ring.producer_sync_to_epoch();

        if let Some(ref mut pending) = self.pending_prepare {
            let clamped = if pending.track.duration_ms > 0 {
                target_ms.min(pending.track.duration_ms)
            } else {
                target_ms
            };
            pending.epoch = epoch;
            pending.start_ms = clamped;
            self.bridge.seek_anchor.write(SeekAnchorState {
                epoch,
                active: true,
                track_id: pending.track.track_id,
                queue_index: pending.index,
                target_ms: clamped,
                duration_ms: pending.track.duration_ms,
                sample_rate_hz: 0,
                bitrate_kbps: 0,
            });
            return;
        }

        // If Dual-Deck already crossed midpoint at the speaker, seek `Deck B` (now audible foreground)!
        let speaker_idx = self.bridge.audible_queue_index.load(Ordering::Acquire);
        if self.dj_active_transition && self.dj_crossed_midpoint {
            if let Some(b) = self.deck_b.take() {
                if b.queue_index == speaker_idx {
                    self.deck_a = Some(b);
                }
            }
        }

        // Cancel any pre-midpoint Deck B prefetch so queue index stays locked on the audible track!
        self.clear_deck_b();
        self.reset_dj_transition();

        let Some(ref mut deck_a) = self.deck_a else {
            return;
        };

        let clamped_ms = if deck_a.duration_ms > 0 {
            target_ms.min(deck_a.duration_ms)
        } else {
            target_ms
        };
        deck_a.prefill_f32.clear();
        deck_a.stream.seek_ms(clamped_ms);
        deck_a.emitted_frames = ((clamped_ms as u64) * (self.engine_sr as u64)) / 1000;
        self.bridge
            .deck_emitted_frames
            .store(deck_a.emitted_frames, Ordering::Release);
        self.dj_mixer.on_seek(clamped_ms, deck_a.duration_ms);

        self.bridge.seek_anchor.write(SeekAnchorState {
            epoch,
            active: true,
            track_id: deck_a.track.track_id,
            queue_index: deck_a.queue_index,
            target_ms: clamped_ms,
            duration_ms: deck_a.duration_ms,
            sample_rate_hz: deck_a.sample_rate_hz,
            bitrate_kbps: deck_a.bitrate_kbps,
        });
        self.bridge.decode_eof.store(false, Ordering::Release);
    }

    fn handle_update_upcoming_queue(
        &mut self,
        new_tracks: Vec<QueueTrack>,
        shuffle_active: bool,
        repeat_mode: u8,
    ) {
        self.shuffle_active = shuffle_active;
        self.repeat_mode = repeat_mode;

        // Re-locate active foreground track index in `new_tracks`
        if let Some(ref mut a) = self.deck_a {
            if let Some(pos) = new_tracks
                .iter()
                .position(|t| t.track_id == a.track.track_id && t.uri == a.track.uri)
            {
                a.queue_index = pos;
            }
        }
        if let Some(ref mut b) = self.deck_b {
            if let Some(pos) = new_tracks
                .iter()
                .position(|t| t.track_id == b.track.track_id && t.uri == b.track.uri)
            {
                b.queue_index = pos;
            }
        }
        self.queue = new_tracks;

        let Some(ref a) = self.deck_a else {
            return;
        };
        let a_idx = a.queue_index;

        // If `Deck B` has NOT crossed midpoint yet, check whether `peek(+1)` changed!
        if !self.dj_crossed_midpoint {
            let want_next = self.next_queue_index(a_idx).and_then(|i| self.queue.get(i));
            let b_matches = match (&self.deck_b, want_next) {
                (Some(b), Some(wn)) => b.track.uri == wn.uri && b.track.track_id == wn.track_id,
                (None, None) => true,
                _ => false,
            };

            if !b_matches {
                if self.dj_active_transition {
                    // Recover unemitted `Deck A` tail frames from `dj_tail_a_backup_s16`!
                    let snap = self.dj_mixer.playhead_at_delay_frames(0);
                    let cur_a_frame =
                        ((snap.deck_a_elapsed_ms as u64) * (self.engine_sr as u64)) / 1000;
                    let rel_a = cur_a_frame.saturating_sub(self.dj_capture_start_frames) as usize;
                    let total_backup_frames = self.dj_tail_a_backup_s16.len() / 2;
                    let rem_frames = total_backup_frames.saturating_sub(rel_a);
                    let inv = 1.0 / 32_768.0f32;
                    if let Some(ref mut deck_a_mut) = self.deck_a {
                        deck_a_mut.prefill_f32.clear();
                        for s in &self.dj_tail_a_backup_s16[rel_a * 2..(rel_a + rem_frames) * 2] {
                            deck_a_mut.prefill_f32.push_back((*s as f32) * inv);
                        }
                        deck_a_mut.emitted_frames = cur_a_frame;
                    }
                    self.reset_dj_transition();
                }

                self.clear_deck_b();
                self.bridge.decode_eof.store(false, Ordering::Release);
                self.ensure_deck_b_prefilled();
            }
        }
    }

    fn ensure_deck_b_prefilled(&mut self) {
        if self.deck_b.is_some() {
            return;
        }
        let Some(ref a) = self.deck_a else {
            return;
        };
        if a.remaining_ms(self.engine_sr) > TAIL_CAPTURE_WINDOW_MS && !a.is_exhausted() {
            return;
        }
        let Some(next_idx) = self.next_queue_index(a.queue_index) else {
            return;
        };
        let Some(next_track) = self.queue.get(next_idx).cloned() else {
            return;
        };

        let hook = self
            .bridge
            .stream_prepare_hook
            .lock()
            .ok()
            .and_then(|g| g.clone());
        if let Ok(mut b) = ActiveDeck::open(
            next_idx,
            next_track,
            self.engine_sr,
            Arc::clone(&self.bridge.nsf_mute_state),
            hook.as_ref(),
            false,
        ) {
            let want_prefill = if b.stream.is_live_synth()
                && CrossfadeMode::from_u8(self.dsp_cfg.dj_mode) == CrossfadeMode::Off
            {
                LIVE_SYNTH_STEP_FRAMES * 2
            } else {
                self.engine_sr as usize * DECK_B_PREFILL_SECONDS
            };
            let mut buf = vec![0.0f32; 1024 * 2];
            let mut prefilled = 0usize;
            while prefilled < want_prefill && !b.stream.is_eof() {
                let got = b.stream.decode_engine_sr_f32(&mut buf, false);
                if got == 0 {
                    break;
                }
                b.prefill_f32.extend(&buf[..got * 2]);
                prefilled += got;
            }
            self.bridge
                .deck_b_prefilled_track_id
                .store(b.track.track_id, Ordering::Release);
            self.deck_b = Some(b);
        }
    }

    fn maybe_begin_dj_crossfade(&mut self) -> bool {
        if self.dj_active_transition {
            return true;
        }
        let dj_cfg = dj_config_from_dsp(&self.dsp_cfg);
        if dj_cfg.mode == CrossfadeMode::Off {
            return false;
        }
        let (a_rem_ms, a_exhausted, album_a, trk_num_a) = match self.deck_a {
            Some(ref a) => (
                a.remaining_ms(self.engine_sr),
                a.is_exhausted(),
                a.track.album.clone(),
                a.track.track_num,
            ),
            None => return false,
        };
        if a_rem_ms > TAIL_CAPTURE_WINDOW_MS || a_exhausted {
            return false;
        }

        self.ensure_deck_b_prefilled();
        let Some(ref b) = self.deck_b else {
            return false;
        };
        if should_respect_album_gapless(
            dj_cfg.keep_album_gapless,
            self.shuffle_active,
            &album_a,
            trk_num_a,
            &b.track.album,
            b.track.track_num,
        ) {
            return false;
        }

        // Capture `Deck A` remaining tail (`<= 18s`) into `dj_tail_a_backup_s16` + `DualDeckMixer`
        let a = self.deck_a.as_mut().unwrap();
        let cap_start_frames = a.emitted_frames;
        let cap_start_ms = ((cap_start_frames * 1000) / (self.engine_sr as u64)) as u32;
        let max_tail_frames = self.engine_sr as usize * DualDeckMixer::MAX_DECK_A_SECONDS;

        let mut tail_s16 = Vec::with_capacity(max_tail_frames * 2);
        let mut pull_f32 = [0.0f32; 1024 * 2];
        while (tail_s16.len() / 2) < max_tail_frames && !a.is_exhausted() {
            let got = a.pull_f32(&mut pull_f32, false);
            if got == 0 {
                break;
            }
            for &s in &pull_f32[..got * 2] {
                tail_s16.push((s * 32_767.0).round().clamp(-32_768.0, 32_767.0) as i16);
            }
        }
        let captured_a_frames = (tail_s16.len() / 2) as u64;
        a.emitted_frames += captured_a_frames;
        if a.duration_ms == 0 {
            a.duration_ms = (((cap_start_frames + captured_a_frames) * 1000)
                / (self.engine_sr as u64)) as u32;
        }

        // Convert `Deck B` prefilled intro to S16
        let b_mut = self.deck_b.as_mut().unwrap();
        let mut intro_b_s16 = Vec::with_capacity(b_mut.prefill_f32.len());
        while let Some(s) = b_mut.prefill_f32.pop_front() {
            intro_b_s16.push((s * 32_767.0).round().clamp(-32_768.0, 32_767.0) as i16);
        }
        let intro_b_frames = (intro_b_s16.len() / 2) as u64;
        let b_eof = b_mut.stream.is_eof();

        self.dj_mixer.set_config(dj_cfg);
        self.dj_mixer.begin_deck_a_capture(
            self.engine_sr,
            &a.track.album,
            a.track.track_num,
            self.shuffle_active,
            false,
        );
        self.dj_mixer
            .set_track_timing(cap_start_ms, a.duration_ms, b_mut.duration_ms);
        self.dj_mixer
            .set_deck_intel_hints(a.track.bpm_hint, b_mut.track.bpm_hint);
        self.dj_mixer.push_deck_a_frames(&tail_s16);
        self.dj_mixer.finish_deck_a_and_begin_deck_b(
            &b_mut.track.album,
            b_mut.track.track_num,
            b_mut.stream.is_native_nsf(),
        );
        self.dj_mixer.set_deck_b_duration_ms(b_mut.duration_ms);
        self.dj_mixer.push_deck_b_frames(&intro_b_s16, b_eof);

        // Top up `Deck B` until `DualDeckMixer` commits its `TransitionPlan`
        while self.dj_mixer.phase() == MixerPhase::CapturingDeckB && !b_mut.stream.is_eof() {
            let got = b_mut.stream.decode_engine_sr_f32(&mut pull_f32, false);
            if got == 0 {
                self.dj_mixer.push_deck_b_frames(&[], true);
                break;
            }
            let mut more_s16 = Vec::with_capacity(got * 2);
            for &s in &pull_f32[..got * 2] {
                more_s16.push((s * 32_767.0).round().clamp(-32_768.0, 32_767.0) as i16);
            }
            self.dj_deck_b_pushed_frames += got as u64;
            let now_eof = b_mut.stream.is_eof();
            if self.dj_mixer.push_deck_b_frames(&more_s16, now_eof) {
                break;
            }
        }
        self.dj_deck_b_pushed_frames += intro_b_frames;
        self.dj_capture_start_frames = cap_start_frames;
        self.dj_tail_a_backup_s16 = tail_s16;
        self.dj_active_transition = true;
        self.dj_crossed_midpoint = false;
        true
    }

    fn flush_staged_to_ring(&mut self) -> bool {
        let total_staged = self.staged_f32.len() / 2;
        if self.staged_cursor_frames >= total_staged {
            self.clear_staged();
            return true;
        }
        let rem_slice = &self.staged_f32[self.staged_cursor_frames * 2..];
        let sub_tag = self.staged_tag.sub_span(self.staged_cursor_frames);
        let pushed = self.bridge.ring.push_tagged(rem_slice, sub_tag);
        if pushed > 0 {
            self.staged_cursor_frames += pushed;
            self.bridge.notify_test_waiters();
        }
        if self.staged_cursor_frames >= total_staged {
            self.clear_staged();
            true
        } else {
            false
        }
    }

    fn stage_and_push(&mut self, samples_f32: &[f32], tag: FrameSpanTag) -> bool {
        let pushed = self.bridge.ring.push_tagged(samples_f32, tag);
        if pushed > 0 {
            self.bridge.notify_test_waiters();
        }
        let total_frames = samples_f32.len() / 2;
        if pushed < total_frames {
            self.staged_f32.clear();
            self.staged_f32.extend_from_slice(&samples_f32[pushed * 2..]);
            self.staged_cursor_frames = 0;
            self.staged_tag = tag.sub_span(pushed);
            false
        } else {
            true
        }
    }

    fn step_decode(&mut self) -> bool {
        if !self.bridge.playing.load(Ordering::Acquire) {
            return false;
        }
        if self.bridge.paused.load(Ordering::Acquire) {
            if !self.bridge.pause_tail_active.load(Ordering::Acquire) {
                return false;
            }
            let tape_pause_fx =
                self.dsp_cfg.fx_enabled && self.dsp_cfg.tape_enabled && self.dsp_cfg.tape_stop_start;
            let needed_tail_frames = if tape_pause_fx { 4096 } else { 512 };
            if self.bridge.ring.available_read_frames() >= needed_tail_frames {
                return false;
            }
        }
        if self.bridge.ring.available_write_frames() < 128 {
            return false;
        }
        if !self.flush_staged_to_ring() {
            return false;
        }
        if self.pending_prepare.is_some() {
            if self.poll_pending_prepare() {
                return self.step_decode();
            }
            return false;
        }
        if self.deck_a.is_none() {
            self.bridge.decode_eof.store(true, Ordering::Release);
            self.bridge.notify_test_waiters();
            return false;
        }

        // 1. Check / drive active Dual-Deck Smart DJ transition
        let _ = self.maybe_begin_dj_crossfade();
        if self.dj_active_transition {
            // Keep `Deck B` fed inside `DualDeckMixer` while `Mixing` needs incoming audio
            if let Some(ref mut b) = self.deck_b {
                if self.dj_mixer.phase() == MixerPhase::Mixing
                    && !b.stream.is_eof()
                    && self.dj_deck_b_pushed_frames
                        < (self.engine_sr as u64) * (DualDeckMixer::MAX_DECK_B_SECONDS as u64)
                {
                    if b.stream.is_native_nsf() {
                        uipod_codecs::set_nsf_tempo_ratio(self.dj_mixer.recommended_nsf_tempo_b());
                    }
                    let got_b = b
                        .stream
                        .decode_engine_sr_f32(&mut self.decode_scratch_f32[..1024 * 2], false);
                    if got_b > 0 {
                        for i in 0..got_b * 2 {
                            self.mix_scratch_s16[i] = (self.decode_scratch_f32[i] * 32_767.0)
                                .round()
                                .clamp(-32_768.0, 32_767.0)
                                as i16;
                        }
                        self.dj_deck_b_pushed_frames += got_b as u64;
                        let b_eof = b.stream.is_eof();
                        self.dj_mixer
                            .push_deck_b_frames(&self.mix_scratch_s16[..got_b * 2], b_eof);
                    } else if b.stream.is_eof() {
                        self.dj_mixer.push_deck_b_frames(&[], true);
                    }
                }
            }

            let chunk_cap = 512.min(self.bridge.ring.available_write_frames());
            if chunk_cap == 0 {
                return false;
            }
            let (n, crossed_mid, _) = self
                .dj_mixer
                .render_s16_timed(&mut self.mix_scratch_s16[..chunk_cap * 2]);

            if n > 0 {
                // Note: `crossed_mid == true` marks the FINAL pre-midpoint chunk (ending right at `p = 0.50`)!
                let chunk_is_b = self.dj_crossed_midpoint;
                let snap_start = self.dj_mixer.playhead_at_delay_frames(n);
                let snap_mid = self.dj_mixer.playhead_at_delay_frames(n / 2 + 1);
                let snap_end = self.dj_mixer.playhead_at_delay_frames(0);

                if crossed_mid {
                    self.dj_crossed_midpoint = true;
                    if let Some(ref b) = self.deck_b {
                        let rg = b.track.replaygain;
                        let shuf = self.shuffle_active;
                        self.bridge.mutate_dsp_order(|ord| {
                            ord.track_rg = rg;
                            ord.shuffle_active = shuf;
                        });
                    }
                }

                let inv = 1.0 / 32_768.0f32;
                for i in 0..n * 2 {
                    self.decode_scratch_f32[i] = (self.mix_scratch_s16[i] as f32) * inv;
                }

                let epoch = self.bridge.ring.current_epoch();
                let tag = if chunk_is_b {
                    let b = self.deck_b.as_ref().or(self.deck_a.as_ref()).unwrap();
                    let el0 = snap_start.deck_b_elapsed_ms as f64;
                    let el1 = (snap_end.deck_b_elapsed_ms as f64).max(el0);
                    FrameSpanTag {
                        epoch,
                        track_id: b.track.track_id,
                        queue_index: b.queue_index,
                        duration_ms: b.duration_ms,
                        sample_rate_hz: b.sample_rate_hz,
                        bitrate_kbps: b.bitrate_kbps,
                        start_elapsed_ms: el0,
                        ms_per_frame: (el1 - el0) / (n as f64),
                        dj_telemetry: snap_mid.telemetry,
                    }
                } else {
                    let a = self.deck_a.as_ref().unwrap();
                    let el0 = snap_start.deck_a_elapsed_ms as f64;
                    let el1 = (snap_end.deck_a_elapsed_ms as f64).max(el0);
                    FrameSpanTag {
                        epoch,
                        track_id: a.track.track_id,
                        queue_index: a.queue_index,
                        duration_ms: a.duration_ms,
                        sample_rate_hz: a.sample_rate_hz,
                        bitrate_kbps: a.bitrate_kbps,
                        start_elapsed_ms: el0,
                        ms_per_frame: (el1 - el0) / (n as f64),
                        dj_telemetry: snap_mid.telemetry,
                    }
                };

                let slice_copy = self.decode_scratch_f32[..n * 2].to_vec();
                let _ = self.stage_and_push(&slice_copy, tag);
            }

            if self.dj_mixer.phase() == MixerPhase::Idle {
                uipod_codecs::set_nsf_tempo_ratio(1.0);
                let consumed_b = self.dj_deck_b_pushed_frames;
                if let Some(mut b) = self.deck_b.take() {
                    b.emitted_frames = consumed_b;
                    self.deck_a = Some(b);
                } else {
                    self.deck_a = None;
                }
                self.bridge
                    .deck_b_prefilled_track_id
                    .store(0, Ordering::Release);
                self.reset_dj_transition();
            }
            return n > 0;
        }

        // 2. Standard 0-Sample Gapless Dual-Deck Streaming (`Deck A` + prefilled `Deck B`)
        self.ensure_deck_b_prefilled();

        // Keep real-time synthesized chiptunes/MIDI (`.nsf`, `.gsf`, `.mid`) on a tight `~35 ms`
        // SPSC prefill (`<= 40–60 ms`, zero SD card I/O) so live APU channel mute toggles & `.sf2`
        // swaps become audible in `< 40 ms` without flushing or skipping song melody!
        let is_live_synth = self
            .deck_a
            .as_ref()
            .is_some_and(|a| a.stream.is_live_synth());
        let max_step = if is_live_synth {
            let base_cap = ((self.engine_sr as usize) * LIVE_SYNTH_PREFILL_MS / 1000).max(1024);
            let test_floor = self.bridge.test_min_prefill_frames.load(Ordering::Acquire);
            let live_cap = base_cap
                .max(test_floor)
                .min(self.bridge.ring.capacity_frames());
            let in_ring = self.bridge.ring.available_read_frames();
            if in_ring >= live_cap {
                return false;
            }
            LIVE_SYNTH_STEP_FRAMES.min(live_cap - in_ring)
        } else {
            512
        };

        let want = max_step.min(self.bridge.ring.available_write_frames());
        if want == 0 {
            return false;
        }

        let loop_one = self.repeat_mode == 2;
        let got = {
            let a = self.deck_a.as_mut().unwrap();
            a.pull_f32(&mut self.decode_scratch_f32[..want * 2], loop_one)
        };

        if got > 0 {
            let epoch = self.bridge.ring.current_epoch();
            let tag = {
                let a = self.deck_a.as_mut().unwrap();
                let start_ms =
                    ((a.emitted_frames as f64) * 1000.0) / (self.engine_sr as f64);
                a.emitted_frames += got as u64;
                self.bridge
                    .deck_emitted_frames
                    .store(a.emitted_frames, Ordering::Release);
                FrameSpanTag {
                    epoch,
                    track_id: a.track.track_id,
                    queue_index: a.queue_index,
                    duration_ms: a.duration_ms,
                    sample_rate_hz: a.sample_rate_hz,
                    bitrate_kbps: a.bitrate_kbps,
                    start_elapsed_ms: start_ms,
                    ms_per_frame: 1000.0 / (self.engine_sr as f64),
                    dj_telemetry: DjTelemetry::default(),
                }
            };
            let slice_copy = self.decode_scratch_f32[..got * 2].to_vec();
            let _ = self.stage_and_push(&slice_copy, tag);
            return true;
        }

        // `Deck A` hit exact EOF -> promote prefilled `Deck B` immediately for 0-sample gapless splice!
        if let Some(b) = self.deck_b.take() {
            self.bridge
                .deck_b_prefilled_track_id
                .store(0, Ordering::Release);
            let rg = b.track.replaygain;
            let shuf = self.shuffle_active;
            self.bridge.mutate_dsp_order(|ord| {
                ord.track_rg = rg;
                ord.shuffle_active = shuf;
            });
            self.deck_a = Some(b);
            // Prefill upcoming `Deck B` (`+1`) on the next iteration while immediately splicing `Deck A`!
            return self.step_decode();
        }

        self.deck_a = None;
        self.bridge.decode_eof.store(true, Ordering::Release);
        self.bridge.notify_test_waiters();
        false
    }

    fn run_loop(mut self) {
        loop {
            // 1. Drain all queued `AudioCmd` messages first
            let mut should_exit = false;
            while let Ok((seq, cmd)) = self.cmd_rx.try_recv() {
                if self.process_cmd(cmd) {
                    should_exit = true;
                }
                self.bridge.cmd_done_seq.store(seq, Ordering::Release);
                self.bridge.notify_test_waiters();
                if should_exit {
                    return;
                }
            }

            // 2. Top up `SpscStereoRing` until full or EOF
            let mut did_work = false;
            while self.bridge.cmd_done_seq.load(Ordering::Acquire)
                == self.bridge.cmd_sent_seq.load(Ordering::Acquire)
                && self.step_decode()
            {
                did_work = true;
            }

            if !did_work {
                thread::park_timeout(Duration::from_millis(5));
            }
        }
    }

    fn process_cmd(&mut self, cmd: AudioCmd) -> bool {
        match cmd {
            AudioCmd::SetQueue {
                tracks,
                shuffle_active,
                repeat_mode,
            } => {
                self.queue = tracks;
                self.shuffle_active = shuffle_active;
                self.repeat_mode = repeat_mode;
                self.clear_deck_b();
            }
            AudioCmd::UpdateUpcomingQueue {
                tracks,
                shuffle_active,
                repeat_mode,
            } => {
                self.handle_update_upcoming_queue(tracks, shuffle_active, repeat_mode);
            }
            AudioCmd::PlayIndex { index, start_ms } => {
                self.start_track_at(index, start_ms);
            }
            AudioCmd::Pause | AudioCmd::Resume => {
                // Handled synchronously and lock-free via `SharedEngineBridge::transport_mailbox`
                // so `AudibleStateSnapshot` & `RenderCore` react on the very next frame without
                // async `cmd_rx` replay races.
            }
            AudioCmd::Stop { transport_seq } => {
                self.pending_prepare = None;
                self.clear_staged();
                self.reset_dj_transition();
                self.clear_deck_b();
                self.deck_a = None;
                self.bridge.deck_emitted_frames.store(0, Ordering::Release);
                uipod_codecs::reset_nsf_runtime_session();
                self.bridge.store_nsf_mute_mask(0);
                if self.bridge.transport_seq.load(Ordering::Acquire) == transport_seq {
                    let _ = self.bridge.ring.producer_sync_to_epoch();
                    self.bridge.buffering.store(false, Ordering::Release);
                    self.bridge.playing.store(false, Ordering::Release);
                    self.bridge.paused.store(false, Ordering::Release);
                    self.bridge
                        .pause_tail_active
                        .store(false, Ordering::Release);
                    self.bridge.decode_eof.store(true, Ordering::Release);
                    self.bridge.audible_state.write(AudibleStateSnapshot::default());
                }
            }
            AudioCmd::SeekMs { target_ms } => {
                self.handle_seek(target_ms);
            }
            AudioCmd::SetScrubbing { .. } => {
                // Handled synchronously and lock-free in `AudioEngine::set_scrubbing` via
                // `SharedEngineBridge::scrubbing_dir` + `dsp_mailbox` without async replay races.
            }
            AudioCmd::SetNsfMuteMask { mask } => {
                uipod_codecs::set_nsf_channel_mute_mask(mask);
                self.bridge.store_nsf_mute_mask(mask);
            }
            AudioCmd::ApplyDsp { cfg, .. } => {
                self.dsp_cfg = cfg;
                self.dj_mixer.set_config(dj_config_from_dsp(&cfg));
            }
            AudioCmd::SetVolumeDdb { .. } | AudioCmd::SetBackgroundMode { .. } => {}
            AudioCmd::AttachManualDj { core } => {
                if let Ok(mut slot) = self.bridge.manual_dj_slot.lock() {
                    *slot = Some(core);
                }
                self.bridge.manual_dj_active.store(true, Ordering::Release);
            }
            AudioCmd::DetachManualDj => {
                self.bridge.manual_dj_active.store(false, Ordering::Release);
                if let Ok(mut slot) = self.bridge.manual_dj_slot.lock() {
                    *slot = None;
                }
            }
            AudioCmd::Shutdown => {
                return true;
            }
        }
        false
    }
}

/// High-level preemptive OS-threaded Rust audio engine (`crates/uipod-audio`).
pub struct AudioEngine {
    cmd_tx: Mutex<Sender<(u64, AudioCmd)>>,
    bridge: Arc<SharedEngineBridge>,
    sink: Box<dyn AudioSink>,
    decode_handle: Option<JoinHandle<()>>,
}

impl AudioEngine {
    /// Construct a deterministic `AudioEngine` backed by `NullTestSink` (no physical soundcard required).
    pub fn new_with_null_sink(
        sample_rate: u32,
        hw_latency_frames: usize,
    ) -> (Self, NullTestSink) {
        let sr = sample_rate.clamp(8_000, 192_000);
        let bridge = SharedEngineBridge::new(sr, DEFAULT_RING_CAPACITY_FRAMES);
        let render_core = RenderCore::new(sr, Arc::clone(&bridge));
        let null_sink = NullTestSink::new(sr, hw_latency_frames, render_core, Arc::clone(&bridge));
        let engine = Self::spawn_with_sink(sr, bridge, Box::new(null_sink.clone()));
        (engine, null_sink)
    }

    /// Construct an `AudioEngine` with a custom `AudioSink` factory (e.g. `AlsaSink` or `SdlAndroidSink`).
    pub fn new_with_sink_factory<F>(
        engine_sample_rate: u32,
        ring_capacity_frames: usize,
        factory: F,
    ) -> Result<Self, String>
    where
        F: FnOnce(RenderCore, Arc<SharedEngineBridge>) -> Result<Box<dyn AudioSink>, String>,
    {
        let sr = engine_sample_rate.clamp(8_000, 192_000);
        let bridge = SharedEngineBridge::new(sr, ring_capacity_frames);
        let render_core = RenderCore::new(sr, Arc::clone(&bridge));
        let sink = factory(render_core, Arc::clone(&bridge))?;
        Ok(Self::spawn_with_sink(sr, bridge, sink))
    }

    fn spawn_with_sink(
        engine_sr: u32,
        bridge: Arc<SharedEngineBridge>,
        sink: Box<dyn AudioSink>,
    ) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let bridge_w = Arc::clone(&bridge);
        let decode_handle = thread::Builder::new()
            .name("uipod-audio-decode".to_string())
            .stack_size(2 * 1024 * 1024)
            .spawn(move || {
                let worker = DecodeWorker::new(engine_sr, cmd_rx, bridge_w);
                worker.run_loop();
            })
            .expect("Failed to spawn uipod-audio-decode OS thread");

        if let Ok(mut g) = bridge.decode_thread.lock() {
            *g = Some(decode_handle.thread().clone());
        }

        Self {
            cmd_tx: Mutex::new(cmd_tx),
            bridge,
            sink,
            decode_handle: Some(decode_handle),
        }
    }

    fn send_cmd(&self, cmd: AudioCmd) -> u64 {
        let seq = self.bridge.cmd_sent_seq.fetch_add(1, Ordering::AcqRel) + 1;
        if let Ok(tx) = self.cmd_tx.lock() {
            let _ = tx.send((seq, cmd));
        }
        self.bridge.wake_decode_worker();
        seq
    }

    /// Wait until all previously submitted commands have been processed by `DecodeWorker`.
    pub fn sync_commands(&self) {
        let target = self.bridge.cmd_sent_seq.load(Ordering::Acquire);
        let mut g = self.bridge.test_sync_mtx.lock().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while self.bridge.cmd_done_seq.load(Ordering::Acquire) < target {
            self.bridge.wake_decode_worker();
            let (ng, timeout) = self
                .bridge
                .test_sync_cv
                .wait_timeout(g, Duration::from_millis(2))
                .unwrap();
            g = ng;
            if timeout.timed_out() && std::time::Instant::now() >= deadline {
                break;
            }
        }
    }

    /// Wait-free UI read of the speaker-delay-compensated `AudibleStateSnapshot`.
    #[inline]
    pub fn audible_state(&self) -> AudibleStateSnapshot {
        self.bridge.audible_state.read()
    }

    /// Track ID currently prefilled in `Deck B` (`0` if `Deck B` is idle).
    #[inline]
    pub fn deck_b_prefilled_track_id(&self) -> u64 {
        self.bridge.deck_b_prefilled_track_id.load(Ordering::Acquire)
    }

    #[inline]
    pub fn visualizer_tap(&self) -> &VisualizerTapRing {
        &self.bridge.viz_tap
    }

    #[inline]
    pub fn deck_emitted_frames(&self) -> u64 {
        self.bridge.deck_emitted_frames.load(Ordering::Acquire)
    }

    #[inline]
    pub fn ring_read_frames(&self) -> u64 {
        self.bridge.ring.total_read_frames()
    }

    #[inline]
    pub fn trigger_menu_click(&self) {
        self.bridge.click_synth.trigger();
        self.bridge.wake_sink_worker();
    }

    pub fn set_queue(&self, tracks: Vec<QueueTrack>, shuffle_active: bool, repeat_mode: u8) {
        self.send_cmd(AudioCmd::SetQueue {
            tracks,
            shuffle_active,
            repeat_mode,
        });
    }

    pub fn update_upcoming_queue(
        &self,
        tracks: Vec<QueueTrack>,
        shuffle_active: bool,
        repeat_mode: u8,
    ) {
        self.send_cmd(AudioCmd::UpdateUpcomingQueue {
            tracks,
            shuffle_active,
            repeat_mode,
        });
    }

    /// Live cassette capstan motor speed (`0.0 ..= ~1.04`, `1.0` at nominal speed, `0.0` when parked).
    #[inline]
    pub fn tape_motor_rate(&self) -> f32 {
        self.bridge.tape_motor_rate()
    }

    pub fn play_index(&self, index: usize, start_ms: u32) {
        let was_halted = !self.bridge.playing.load(Ordering::Acquire)
            || self.bridge.paused.load(Ordering::Acquire);
        let _ = self.bridge.ring.bump_flush_epoch();
        self.bridge.buffering.store(false, Ordering::Release);
        self.bridge
            .pause_tail_active
            .store(false, Ordering::Release);
        self.bridge.playing.store(true, Ordering::Release);
        self.bridge.paused.store(false, Ordering::Release);
        self.bridge.decode_eof.store(false, Ordering::Release);
        self.bridge.audible_queue_index.store(index, Ordering::Release);
        self.bridge.audible_state.write(AudibleStateSnapshot {
            queue_index: index,
            audible_elapsed_ms: start_ms,
            status: PlaybackStatus::Playing,
            is_playing: true,
            is_buffering: false,
            ..AudibleStateSnapshot::default()
        });
        self.bridge.publish_transport_action(TransportAction::Play {
            spin_up_from_halt: was_halted,
        });
        self.bridge.wake_sink_worker();
        self.send_cmd(AudioCmd::PlayIndex { index, start_ms });
    }

    pub fn pause(&self) {
        self.bridge.pause_immediately();
        self.send_cmd(AudioCmd::Pause);
    }

    pub fn resume(&self) {
        self.bridge
            .pause_tail_active
            .store(false, Ordering::Release);
        self.bridge.paused.store(false, Ordering::Release);
        let mut snap = self.bridge.audible_state.read();
        if self.bridge.playing.load(Ordering::Acquire) {
            snap.status = PlaybackStatus::Playing;
            snap.is_playing = true;
            self.bridge.audible_state.write(snap);
            self.bridge
                .publish_transport_action(TransportAction::Resume);
        }
        self.bridge.wake_sink_worker();
        self.send_cmd(AudioCmd::Resume);
    }

    pub fn stop(&self) {
        let _ = self.bridge.ring.bump_flush_epoch();
        self.bridge.buffering.store(false, Ordering::Release);
        self.bridge
            .pause_tail_active
            .store(false, Ordering::Release);
        self.bridge.playing.store(false, Ordering::Release);
        self.bridge.paused.store(false, Ordering::Release);
        self.bridge.store_tape_motor_rate(0.0);
        self.bridge.audible_state.write(AudibleStateSnapshot::default());
        let transport_seq = self.bridge.publish_transport_action(TransportAction::Stop);
        self.send_cmd(AudioCmd::Stop { transport_seq });
    }

    #[inline]
    pub fn current_flush_epoch(&self) -> u64 {
        self.bridge.ring.current_epoch()
    }

    /// Deterministic `O(1)` atomic seek re-anchor: flushes `SpscStereoRing` immediately,
    /// anchors `audible_elapsed_ms = target_ms` with zero backward snap, and seeks `DecodeWorker`.
    pub fn seek_ms(&self, target_ms: u32) {
        let new_epoch = self.bridge.ring.bump_flush_epoch();
        let next_sg = self.bridge.seek_gen.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        if next_sg == 0 {
            self.bridge.seek_gen.store(1, Ordering::Release);
        }
        let cur = self.bridge.audible_state.read();
        let clamped_ms = if cur.duration_ms > 0 {
            target_ms.min(cur.duration_ms)
        } else {
            target_ms
        };
        self.bridge.seek_anchor.write(SeekAnchorState {
            epoch: new_epoch,
            active: true,
            track_id: cur.track_id,
            queue_index: cur.queue_index,
            target_ms: clamped_ms,
            duration_ms: cur.duration_ms,
            sample_rate_hz: cur.sample_rate_hz,
            bitrate_kbps: cur.bitrate_kbps,
        });
        self.bridge.audible_state.write(AudibleStateSnapshot {
            audible_elapsed_ms: clamped_ms,
            dj_telemetry: DjTelemetry::default(),
            ..cur
        });
        self.bridge.decode_eof.store(false, Ordering::Release);
        self.send_cmd(AudioCmd::SeekMs {
            target_ms: clamped_ms,
        });
    }

    /// Sub-millisecond live DSP update (`EQ`, `fx_enabled`, `Speed 1.0x..1/16x`, `Tape`, `Studio FX`).
    pub fn apply_dsp(&self, cfg: DspConfig, eq_bands: Option<[EqBandSetting; EQ_BANDS]>) {
        self.sink.set_direct_dac_hw0(cfg.direct_dac_hw0);
        self.bridge.mutate_dsp_order(|ord| {
            ord.cfg = cfg;
            if let Some(b) = eq_bands {
                ord.eq_bands = b;
                ord.has_custom_bands = true;
            }
        });
        self.send_cmd(AudioCmd::ApplyDsp { cfg, eq_bands });
    }

    /// Sub-millisecond FF / Rewind scrub control (`-1 = Rewind, 0 = Off, +1 = Fast-Forward`).
    pub fn set_scrubbing(&self, dir: i8) {
        let clamped = dir.clamp(-1, 1);
        self.bridge
            .scrubbing_dir
            .store(clamped as i32, Ordering::Release);
        self.bridge.mutate_dsp_order(|ord| {
            ord.scrub_dir = clamped;
        });
        if clamped != 0 {
            self.bridge.wake_sink_worker();
        }
        self.send_cmd(AudioCmd::SetScrubbing { dir: clamped });
    }

    /// Sub-quantum live NES APU / expansion channel mute mask (`bit 0 = Pulse 1`, etc.).
    /// Applies immediately via shared `AtomicU32` before the very next `128`-frame (`~2.7 ms`)
    /// `uipod-nsf` render quantum with zero `AudioCmd` queue lag.
    pub fn set_nsf_mute_mask(&self, mask: u16) {
        uipod_codecs::set_nsf_channel_mute_mask(mask);
        self.bridge.store_nsf_mute_mask(mask);
        self.send_cmd(AudioCmd::SetNsfMuteMask { mask });
    }

    pub fn set_volume_ddb(&self, vol_l_ddb: i32, vol_r_ddb: i32) {
        self.sink.set_volume_ddb(vol_l_ddb, vol_r_ddb);
        self.send_cmd(AudioCmd::SetVolumeDdb {
            vol_l_ddb,
            vol_r_ddb,
        });
    }

    /// Synchronously arm the lock-free RT handoff pre-gate (`handoff_mute_gate` + `bg_mode_flag`)
    /// and wait (`<= 35 ms` bounded condvar/atomic ack; `< 2 ms` when paused/stopped) for the
    /// hardware sink to fade out to `0.0`, flush 1 silent period, close the old PCM handle,
    /// reconfigure `hw:audiocodec` while silent, and reopen at `current_sw_gain = 0.0`.
    pub fn begin_background_handoff(&self, background: bool) {
        if self.bridge.is_background_mode() == background
            && self.bridge.handoff_ack_seq() >= self.bridge.handoff_req_seq()
        {
            return;
        }
        let req_seq = self.bridge.request_mode_handoff(background);
        self.sink.begin_background_handoff(background, req_seq);
        if self.sink.supports_async_handoff() {
            if !self
                .bridge
                .wait_mode_handoff_step4(req_seq, Duration::from_millis(35))
            {
                // Timeout fail-safe so UI can never hang even if a kernel driver stalls
                self.bridge.complete_mode_handoff_step4(req_seq);
            }
        } else {
            self.bridge.complete_mode_handoff_step4(req_seq);
        }
        self.send_cmd(AudioCmd::SetBackgroundMode { background });
    }

    pub fn set_background_mode(&self, background: bool) {
        self.begin_background_handoff(background);
    }

    pub fn adjust_background_volume_steps(&self, delta_steps: i32) {
        self.sink.adjust_background_volume_steps(delta_steps);
    }

    pub fn attach_manual_dj(&self, core: Arc<Mutex<ManualDjCore>>) {
        if let Ok(mut slot) = self.bridge.manual_dj_slot.lock() {
            *slot = Some(Arc::clone(&core));
        }
        self.bridge.manual_dj_active.store(true, Ordering::Release);
        self.bridge.wake_sink_worker();
        self.send_cmd(AudioCmd::AttachManualDj { core });
    }

    pub fn detach_manual_dj(&self) {
        self.bridge.manual_dj_active.store(false, Ordering::Release);
        if let Ok(mut slot) = self.bridge.manual_dj_slot.lock() {
            *slot = None;
        }
        self.bridge
            .manual_dj_telemetry
            .write(PluginDjTelemetry::default());
        self.send_cmd(AudioCmd::DetachManualDj);
    }

    #[inline]
    pub fn manual_dj_telemetry(&self) -> PluginDjTelemetry {
        self.bridge.manual_dj_telemetry.read()
    }

    #[inline]
    pub fn set_manual_dj_telemetry(&self, tel: PluginDjTelemetry) {
        self.bridge.manual_dj_telemetry.write(tel);
    }

    pub fn set_stream_prepare_hook(&self, hook: Option<StreamPrepareFn>) {
        if let Ok(mut g) = self.bridge.stream_prepare_hook.lock() {
            *g = hook;
        }
    }

    #[inline]
    pub fn set_hp35_jack(&self, inserted: bool) {
        self.bridge.update_hp35_jack_inserted(inserted);
    }

    #[inline]
    pub fn set_hp35_route_is_codec(&self, is_codec: bool) {
        self.bridge.update_hp35_route_is_codec(is_codec);
    }

    #[inline]
    pub fn notify_nextui_settings_changed(&self) {
        self.sink.notify_external_mixer_changed();
    }

    #[inline]
    pub fn set_sink_suspended(&self, suspended: bool) {
        self.sink.set_suspended(suspended);
    }

    #[inline]
    pub fn active_sink_kind(&self) -> i32 {
        self.sink.active_sink_kind()
    }

    #[inline]
    pub fn sample_rate(&self) -> u32 {
        self.sink.sample_rate()
    }

    #[inline]
    pub fn hardware_latency_frames(&self) -> usize {
        self.sink.hardware_latency_frames()
    }

    #[inline]
    pub fn seek_generation(&self) -> u32 {
        self.bridge.seek_gen.load(Ordering::Acquire)
    }

    #[inline]
    pub fn scrubbing_dir(&self) -> i8 {
        self.bridge.scrubbing_dir.load(Ordering::Acquire).clamp(-1, 1) as i8
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        let _ = self.bridge.ring.bump_flush_epoch();
        self.send_cmd(AudioCmd::Shutdown);
        if let Some(th) = self.decode_handle.take() {
            let _ = th.join();
        }
        self.sink.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sink::SinkGainController;
    use std::f64::consts::PI;
    use std::io::Write;
    use std::path::PathBuf;

    const TEST_SR: u32 = 48_000;
    const QUANTUM_FRAMES: usize = 512;

    struct TempWavFile(PathBuf);

    impl Drop for TempWavFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn write_440hz_stereo_wav(tag: &str, frames: usize, invert_right: bool) -> TempWavFile {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "uipod_tape_pause_spec_{tag}_{}_{id}.wav",
            std::process::id()
        ));
        let channels = 2u16;
        let bits_per_sample = 16u16;
        let byte_rate = TEST_SR * (channels as u32) * (bits_per_sample as u32 / 8);
        let block_align = channels * (bits_per_sample / 8);
        let data_bytes = (frames * 4) as u32;
        let mut buf = Vec::with_capacity(44 + data_bytes as usize);

        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&(36u32 + data_bytes).to_le_bytes());
        buf.extend_from_slice(b"WAVEfmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
        buf.extend_from_slice(&channels.to_le_bytes());
        buf.extend_from_slice(&TEST_SR.to_le_bytes());
        buf.extend_from_slice(&byte_rate.to_le_bytes());
        buf.extend_from_slice(&block_align.to_le_bytes());
        buf.extend_from_slice(&bits_per_sample.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_bytes.to_le_bytes());

        let amp = 26_214.0f64; // ~0.80 FS
        for i in 0..frames {
            let s = (2.0 * PI * 440.0 * (i as f64) / (TEST_SR as f64)).sin() * amp;
            let l = s.round().clamp(-32_768.0, 32_767.0) as i16;
            let r = if invert_right { -l } else { l };
            buf.extend_from_slice(&l.to_le_bytes());
            buf.extend_from_slice(&r.to_le_bytes());
        }

        let mut f = std::fs::File::create(&path).expect("create temp wav");
        f.write_all(&buf).expect("write temp wav");
        TempWavFile(path)
    }

    fn clean_base_dsp() -> DspConfig {
        let mut cfg = DspConfig::default();
        cfg.fx_enabled = false;
        cfg.tape_enabled = false;
        cfg.eq_enabled = false;
        cfg.hp35_low_shelf = 0;
        cfg.menu_click = false;
        cfg.rg_type = 0;
        cfg.rg_noclip = false;
        cfg
    }

    fn measure_zero_crossing_hz(interleaved: &[f32], ch: usize, sr: u32) -> f64 {
        let frames = interleaved.len() / 2;
        let mut crossings = Vec::new();
        for i in 1..frames {
            let y0 = interleaved[(i - 1) * 2 + ch] as f64;
            let y1 = interleaved[i * 2 + ch] as f64;
            if y0 <= 0.0 && y1 > 0.0 {
                let frac = -y0 / (y1 - y0);
                crossings.push((i - 1) as f64 + frac);
            }
        }
        assert!(
            crossings.len() >= 4,
            "expected >= 4 upward zero crossings, got {}",
            crossings.len()
        );
        let span_cycles = (crossings.len() - 1) as f64;
        let span_frames = crossings.last().unwrap() - crossings.first().unwrap();
        (span_cycles * (sr as f64)) / span_frames
    }

    fn measure_440hz_residual_db(interleaved: &[f32], ch: usize, sr: u32) -> f64 {
        let n = interleaved.len() / 2;
        assert!(n > 256);
        // Project onto exact 440 Hz sin/cos basis via least-squares DFT bin to measure total
        // harmonic + aliasing + buzzing residual (`THD+N`).
        let mut sum_s = 0.0f64;
        let mut sum_c = 0.0f64;
        let mut ss = 0.0f64;
        let mut cc = 0.0f64;
        let mut sc = 0.0f64;
        for i in 0..n {
            let y = interleaved[i * 2 + ch] as f64;
            let ph = 2.0 * PI * 440.0 * (i as f64) / (sr as f64);
            let s = ph.sin();
            let c = ph.cos();
            sum_s += y * s;
            sum_c += y * c;
            ss += s * s;
            cc += c * c;
            sc += s * c;
        }
        let det = ss * cc - sc * sc;
        let a_sin = (sum_s * cc - sum_c * sc) / det;
        let a_cos = (sum_c * ss - sum_s * sc) / det;

        let mut sig_pow = 0.0f64;
        let mut err_pow = 0.0f64;
        for i in 0..n {
            let y = interleaved[i * 2 + ch] as f64;
            let ph = 2.0 * PI * 440.0 * (i as f64) / (sr as f64);
            let fit = a_sin * ph.sin() + a_cos * ph.cos();
            let err = y - fit;
            sig_pow += fit * fit;
            err_pow += err * err;
        }
        assert!(sig_pow > 1e-6, "expected audible 440 Hz signal");
        10.0 * (err_pow / sig_pow).max(1e-20).log10()
    }

    #[test]
    fn test_1_pause_with_effects_off_and_tape_off_ramps_to_exact_bit_zero_and_halts_playhead() {
        let wav = write_440hz_stereo_wav("t1", TEST_SR as usize * 6, false);
        let (engine, sink) = AudioEngine::new_with_null_sink(TEST_SR, 0);

        let cfg = clean_base_dsp();
        engine.apply_dsp(cfg, None);
        let mut trk = QueueTrack::from_path(1, wav.0.to_string_lossy().to_string());
        trk.duration_ms = 6_000;
        engine.set_queue(vec![trk], false, 0);
        engine.play_index(0, 0);
        engine.sync_commands();

        let pre = sink.render_frames(QUANTUM_FRAMES * 8, QUANTUM_FRAMES);
        let pre_peak = pre.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!(pre_peak > 0.70, "expected active 440 Hz playback, got peak={pre_peak}");
        assert!(engine.audible_state().is_playing);

        // Call pause() with Effects = OFF & Tape Mode = OFF
        engine.pause();
        engine.sync_commands();

        // Within <= 10 ms (`480` frames @ `48 kHz`), the 5 ms (`240`-frame) cosine fade must reach 0.0
        let ramp_10ms = sink.render_frames(480, 240);
        let ramp_peak = ramp_10ms.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!(
            ramp_peak <= pre_peak + 1e-3,
            "pause ramp must never spike above steady peak: {ramp_peak} > {pre_peak}"
        );
        let tail_after_5ms = &ramp_10ms[240 * 2..];
        let tail_max = tail_after_5ms.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert_eq!(
            tail_max, 0.0,
            "pause ramp must reach exact 0.0 within <= 10 ms (5 ms cosine fade)"
        );

        // Snapshot Deck & ring playheads once settled in Paused
        let ring_pos_0 = engine.ring_read_frames();
        let deck_pos_0 = engine.deck_emitted_frames();
        let elapsed_0 = engine.audible_state().audible_elapsed_ms;

        // Render 50 quanta (`50 * 512 = 25,600` frames) and also verify S16 TPDF quantizer output!
        let mut gain_ctl = SinkGainController::new(TEST_SR);
        gain_ctl.set_steady_gain_immediate(false, 0.95, 0.95);
        let mut dither_rng = 0xA5A5_5A5Au32;
        let mut q_f32 = vec![0.0f32; QUANTUM_FRAMES * 2];
        let mut q_s16 = vec![0i16; QUANTUM_FRAMES * 2];

        for q in 0..50 {
            sink.render_callback_into(&mut q_f32);
            let max_f32 = q_f32.iter().fold(0.0f32, |m, v| m.max(v.abs()));
            assert_eq!(max_f32, 0.0, "quantum {q}: paused f32 output must be exact 0.0");

            gain_ctl.quantize_f32_to_s16_with_envelope(&q_f32, &mut q_s16, &mut dither_rng);
            let max_i16 = q_s16.iter().fold(0i32, |m, &v| m.max((v as i32).abs()));
            assert_eq!(
                max_i16, 0,
                "quantum {q}: paused S16 output must bypass TPDF dither and be exact bit-zero"
            );
        }

        assert!(!engine.audible_state().is_playing);
        assert_eq!(engine.audible_state().status, PlaybackStatus::Paused);
        assert_eq!(engine.tape_motor_rate(), 0.0);
        assert_eq!(
            engine.ring_read_frames() - ring_pos_0,
            0,
            "ring read cursor must advance by 0 frames while paused"
        );
        assert_eq!(
            engine.deck_emitted_frames() - deck_pos_0,
            0,
            "Deck decode playhead must advance by 0 frames while paused"
        );
        assert_eq!(engine.audible_state().audible_elapsed_ms, elapsed_0);
    }

    #[test]
    fn test_2_enable_tape_mode_while_paused_stays_paused_silent_then_resumes_spinning_up() {
        let wav = write_440hz_stereo_wav("t2", TEST_SR as usize * 8, false);
        let (engine, sink) = AudioEngine::new_with_null_sink(TEST_SR, 0);

        let mut cfg = clean_base_dsp();
        engine.apply_dsp(cfg, None);
        let mut trk = QueueTrack::from_path(2, wav.0.to_string_lossy().to_string());
        trk.duration_ms = 8_000;
        engine.set_queue(vec![trk], false, 0);
        engine.play_index(0, 0);
        engine.sync_commands();

        let _ = sink.render_frames(QUANTUM_FRAMES * 6, QUANTUM_FRAMES);
        engine.pause();
        engine.sync_commands();
        let _ = sink.render_frames(QUANTUM_FRAMES * 2, QUANTUM_FRAMES);
        assert!(!engine.audible_state().is_playing);

        let ring_pos_before = engine.ring_read_frames();
        let deck_pos_before = engine.deck_emitted_frames();
        let elapsed_before = engine.audible_state().audible_elapsed_ms;

        // Enable Effects = ON + Tape Mode = ON while Paused!
        cfg.fx_enabled = true;
        cfg.tape_enabled = true;
        cfg.tape_stop_start = true;
        cfg.tape_wow = 0;
        cfg.tape_hiss = 0;
        cfg.tape_crinkle = 0;
        cfg.tape_sat = 0;
        cfg.tape_hf_rolloff = 0;
        engine.apply_dsp(cfg, None);
        engine.sync_commands();

        let mut q_f32 = vec![0.0f32; QUANTUM_FRAMES * 2];
        for q in 0..20 {
            sink.render_callback_into(&mut q_f32);
            let max_abs = q_f32.iter().fold(0.0f32, |m, v| m.max(v.abs()));
            assert_eq!(
                max_abs, 0.0,
                "quantum {q}: enabling Tape Mode while Paused MUST stay completely silent"
            );
            assert!(
                !engine.audible_state().is_playing,
                "quantum {q}: enabling Tape Mode while Paused MUST NOT unpause playback"
            );
            assert_eq!(engine.audible_state().status, PlaybackStatus::Paused);
            assert_eq!(
                engine.tape_motor_rate(),
                0.0,
                "quantum {q}: motor_rate must remain 0.0 while Paused"
            );
        }

        assert_eq!(
            engine.ring_read_frames() - ring_pos_before,
            0,
            "ring playhead must advance 0 frames when Tape Mode is toggled ON while Paused"
        );
        assert_eq!(
            engine.deck_emitted_frames() - deck_pos_before,
            0,
            "Deck playhead must advance 0 frames when Tape Mode is toggled ON while Paused"
        );
        assert_eq!(engine.audible_state().audible_elapsed_ms, elapsed_before);

        // Now call resume() -> SpinningUp must engage and ramp smoothly up to 440 Hz!
        engine.resume();
        engine.sync_commands();

        let early_spinup = sink.render_frames(QUANTUM_FRAMES, QUANTUM_FRAMES);
        let early_rate = engine.tape_motor_rate();
        assert!(
            early_rate > 0.10 && early_rate < 0.60,
            "expected SpinningUp fractional motor_rate right after resume(), got {early_rate}"
        );
        assert!(early_spinup.iter().any(|v| v.abs() > 0.05));

        // Render past the 280 ms SpinUp window (`~400 ms` = `19,200` frames) and measure 440 Hz
        let _ = sink.render_frames(19_200, QUANTUM_FRAMES);
        assert!(engine.audible_state().is_playing);
        assert!(
            (engine.tape_motor_rate() - 1.0).abs() < 1e-4,
            "expected settled motor_rate == 1.0 after SpinUp, got {}",
            engine.tape_motor_rate()
        );

        let steady = sink.render_frames(12_000, QUANTUM_FRAMES);
        let hz = measure_zero_crossing_hz(&steady, 0, TEST_SR);
        assert!(
            (hz - 440.0).abs() <= 2.0,
            "expected settled 440 Hz +/- 2 Hz after resume SpinUp, got {hz:.2} Hz"
        );
    }

    #[test]
    fn test_3_disable_tape_mode_and_effects_while_playing_preserves_exact_1x_440hz_low_thd() {
        // Use inverted right channel (`R = -L`) to simultaneously verify stereo `(L, R)` framing!
        let wav = write_440hz_stereo_wav("t3", TEST_SR as usize * 10, true);
        let (engine, sink) = AudioEngine::new_with_null_sink(TEST_SR, 0);

        let mut cfg = clean_base_dsp();
        cfg.fx_enabled = true;
        cfg.tape_enabled = true;
        cfg.tape_stop_start = true;
        engine.apply_dsp(cfg, None);

        let mut trk = QueueTrack::from_path(3, wav.0.to_string_lossy().to_string());
        trk.duration_ms = 10_000;
        engine.set_queue(vec![trk], false, 0);
        engine.play_index(0, 0);
        engine.sync_commands();

        // Render 450 ms so Tape Mode is in steady `Running` (`1.0x`) with active wow/flutter/sat/hiss
        let _ = sink.render_frames(21_600, QUANTUM_FRAMES);
        assert!(engine.audible_state().is_playing);
        assert!((engine.tape_motor_rate() - 1.0).abs() < 1e-4);

        // 1) Disable `Tape Mode = OFF` while Playing
        cfg.tape_enabled = false;
        engine.apply_dsp(cfg, None);
        engine.sync_commands();

        // Render 1 transition quantum (`512` frames = `10.7 ms`, containing the `5 ms` click-free splice)
        let trans = sink.render_frames(QUANTUM_FRAMES, QUANTUM_FRAMES);
        assert!(engine.audible_state().is_playing);
        assert!((engine.tape_motor_rate() - 1.0).abs() < 1e-6);
        assert!(trans.iter().all(|v| v.is_finite() && v.abs() <= 1.0));

        // Measure 0.5 s (`24,000` frames) of post-toggle audio
        let clean_after_tape_off = sink.render_frames(24_000, QUANTUM_FRAMES);
        assert!(engine.audible_state().is_playing);
        let hz_l = measure_zero_crossing_hz(&clean_after_tape_off, 0, TEST_SR);
        let hz_r = measure_zero_crossing_hz(&clean_after_tape_off, 1, TEST_SR);
        assert!(
            (hz_l - 440.0).abs() <= 2.0 && (hz_r - 440.0).abs() <= 2.0,
            "expected 440 Hz +/- 2 Hz on L & R after Tape Mode OFF, got L={hz_l:.2} Hz, R={hz_r:.2} Hz"
        );

        let thd_l_db = measure_440hz_residual_db(&clean_after_tape_off, 0, TEST_SR);
        let thd_r_db = measure_440hz_residual_db(&clean_after_tape_off, 1, TEST_SR);
        assert!(
            thd_l_db < -60.0 && thd_r_db < -60.0,
            "expected THD+N < -60 dB after Tape Mode OFF, got L={thd_l_db:.2} dB, R={thd_r_db:.2} dB"
        );

        // Verify intact stereo `(L, R)` framing (`R == -L`, zero channel stride slip!)
        let max_lr_sum = (0..24_000)
            .map(|i| (clean_after_tape_off[i * 2] + clean_after_tape_off[i * 2 + 1]).abs())
            .fold(0.0f32, f32::max);
        assert!(
            max_lr_sum < 1e-4,
            "stereo L/R framing corrupted (expected R == -L, max |L+R| = {max_lr_sum})"
        );

        // 2) Re-enable `Tape Mode = ON` live (`OFF -> ON` while Playing must stay Running @ 1.0x),
        //    set `speed_permille = 750`, then disable `Effects = OFF` (`fx_enabled = false`)!
        cfg.tape_enabled = true;
        cfg.set_speed_permille(750);
        engine.apply_dsp(cfg, None);
        engine.sync_commands();
        let _ = sink.render_frames(4_800, QUANTUM_FRAMES);
        assert!(engine.audible_state().is_playing);
        assert!((engine.tape_motor_rate() - 1.0).abs() < 1e-4);

        cfg.fx_enabled = false;
        engine.apply_dsp(cfg, None);
        engine.sync_commands();

        // Allow 1 quantum (`10.7 ms`) for varispeed slew + 5 ms splice to settle, then measure 0.5 s
        let _ = sink.render_frames(QUANTUM_FRAMES, QUANTUM_FRAMES);
        let clean_after_fx_off = sink.render_frames(24_000, QUANTUM_FRAMES);
        assert!(engine.audible_state().is_playing);
        let fx_off_hz_l = measure_zero_crossing_hz(&clean_after_fx_off, 0, TEST_SR);
        let fx_off_thd_l = measure_440hz_residual_db(&clean_after_fx_off, 0, TEST_SR);
        assert!(
            (fx_off_hz_l - 440.0).abs() <= 2.0,
            "expected 440 Hz +/- 2 Hz after Effects OFF, got {fx_off_hz_l:.2} Hz"
        );
        assert!(
            fx_off_thd_l < -60.0,
            "expected THD+N < -60 dB after Effects OFF, got {fx_off_thd_l:.2} dB"
        );
    }

    #[test]
    fn test_4_disable_tape_mode_mid_spindown_after_pause_brakes_to_exact_zero_within_15ms() {
        let wav = write_440hz_stereo_wav("t4", TEST_SR as usize * 8, false);
        let (engine, sink) = AudioEngine::new_with_null_sink(TEST_SR, 0);

        let mut cfg = clean_base_dsp();
        cfg.fx_enabled = true;
        cfg.tape_enabled = true;
        cfg.tape_stop_start = true;
        engine.apply_dsp(cfg, None);

        let mut trk = QueueTrack::from_path(4, wav.0.to_string_lossy().to_string());
        trk.duration_ms = 8_000;
        engine.set_queue(vec![trk], false, 0);
        engine.play_index(0, 0);
        engine.sync_commands();

        // Reach steady Running (`1.0x`)
        let _ = sink.render_frames(21_600, QUANTUM_FRAMES);
        assert!((engine.tape_motor_rate() - 1.0).abs() < 1e-4);

        // Call pause() with Tape Mode = ON, render 80 ms (`3,840` frames @ `48 kHz`) -> mid-SpinDown!
        engine.pause();
        engine.sync_commands();
        let mid_brake_pcm = sink.render_frames(3_840, 240);
        let mid_rate = engine.tape_motor_rate();
        assert!(
            mid_rate > 0.15 && mid_rate < 0.85,
            "expected mid-SpinDown fractional motor_rate at 80 ms, got {mid_rate}"
        );
        assert!(mid_brake_pcm.iter().any(|v| v.abs() > 0.05));

        // Disable Tape Mode = OFF mid-SpinningDown!
        cfg.tape_enabled = false;
        engine.apply_dsp(cfg, None);
        engine.sync_commands();

        // Render 15 ms (`720` frames @ `48 kHz`): must finish braking via 5 ms cosine fade to 0.0!
        let brake_15ms = sink.render_frames(720, 240);
        // Samples after 10 ms (`480..720`, well within the 15 ms budget) must already be exact 0.0
        let tail_max_in_15ms = brake_15ms[480 * 2..]
            .iter()
            .fold(0.0f32, |m, v| m.max(v.abs()));
        assert_eq!(
            tail_max_in_15ms, 0.0,
            "mid-SpinDown Tape Mode disable must reach exact 0.0 within 15 ms"
        );

        // Verify it stays at exact 0.0 with 0 frames consumed across 30 more quanta (`15,360` frames)
        let ring_after_brake = engine.ring_read_frames();
        let deck_after_brake = engine.deck_emitted_frames();
        let post_silence = sink.render_frames(QUANTUM_FRAMES * 30, QUANTUM_FRAMES);
        let post_max = post_silence.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert_eq!(post_max, 0.0, "output must stay at exact 0.0 after braking");
        assert_eq!(engine.tape_motor_rate(), 0.0);
        assert!(!engine.audible_state().is_playing);
        assert_eq!(engine.ring_read_frames() - ring_after_brake, 0);
        assert_eq!(engine.deck_emitted_frames() - deck_after_brake, 0);
    }

    #[test]
    fn simulated_hung_or_stalled_usb_sink_never_blocks_ui_control_methods_beyond_10ms() {
        use std::time::Instant;

        struct StalledUsbMockSink {
            running: Arc<AtomicBool>,
            want_vol_l: Arc<AtomicI32>,
            want_vol_r: Arc<AtomicI32>,
            want_direct: Arc<AtomicBool>,
            worker_handle: Thread,
            worker: Option<JoinHandle<()>>,
        }

        impl AudioSink for StalledUsbMockSink {
            fn sample_rate(&self) -> u32 {
                TEST_SR
            }

            fn hardware_latency_frames(&self) -> usize {
                1024
            }

            fn set_volume_ddb(&self, vol_l_ddb: i32, vol_r_ddb: i32) {
                self.want_vol_l.store(vol_l_ddb, Ordering::Release);
                self.want_vol_r.store(vol_r_ddb, Ordering::Release);
                self.worker_handle.unpark();
            }

            fn set_background_mode(&self, _background: bool) {
                self.worker_handle.unpark();
            }

            fn supports_async_handoff(&self) -> bool {
                false
            }

            fn adjust_background_volume_steps(&self, _delta_steps: i32) {
                self.worker_handle.unpark();
            }

            fn set_direct_dac_hw0(&self, enabled: bool) {
                self.want_direct.store(enabled, Ordering::Release);
                self.worker_handle.unpark();
            }

            fn active_sink_kind(&self) -> i32 {
                2 // UsbDac
            }

            fn shutdown(&mut self) {
                self.running.store(false, Ordering::Release);
                self.worker_handle.unpark();
                if let Some(th) = self.worker.take() {
                    let _ = th.join();
                }
            }
        }

        let wav = write_440hz_stereo_wav("hung_usb_sink", TEST_SR as usize * 4, false);
        let hw_io_lock = Arc::new(Mutex::new(()));
        let hw_io_lock_w = Arc::clone(&hw_io_lock);
        let stall_entered = Arc::new(AtomicBool::new(false));
        let stall_entered_w = Arc::clone(&stall_entered);

        let engine = AudioEngine::new_with_sink_factory(TEST_SR, DEFAULT_RING_CAPACITY_FRAMES, move |mut rc, br| {
            let running = Arc::new(AtomicBool::new(true));
            let run_w = Arc::clone(&running);
            let want_vol_l = Arc::new(AtomicI32::new(-120));
            let want_vol_r = Arc::new(AtomicI32::new(-120));
            let want_direct = Arc::new(AtomicBool::new(true));
            let br_w = Arc::clone(&br);

            let worker = thread::spawn(move || {
                let mut f32_buf = [0.0f32; 1024 * 2];
                // Simulate a 500 ms stalled USB-C DAC `open()` / `write()` holding its internal HW lock
                {
                    let _hw_guard = hw_io_lock_w.lock().unwrap();
                    stall_entered_w.store(true, Ordering::Release);
                    let deadline = Instant::now() + Duration::from_millis(500);
                    while run_w.load(Ordering::Acquire) && Instant::now() < deadline {
                        thread::sleep(Duration::from_millis(10));
                    }
                }
                // After stall, simulate WouldBlock/Stalled non-blocking retries without hanging
                while run_w.load(Ordering::Acquire) {
                    rc.render_f32(&mut f32_buf, TEST_SR, 1024, crate::sink::monotonic_now_ms());
                    br_w.wake_decode_worker();
                    thread::park_timeout(Duration::from_millis(10));
                }
            });
            let worker_handle = worker.thread().clone();
            br.register_sink_thread(worker_handle.clone());
            Ok(Box::new(StalledUsbMockSink {
                running,
                want_vol_l,
                want_vol_r,
                want_direct,
                worker_handle,
                worker: Some(worker),
            }))
        })
        .expect("construct stalled mock sink engine");

        // Wait until the sink worker is actively inside the 500 ms hardware open/write stall
        let wait_start = Instant::now();
        while !stall_entered.load(Ordering::Acquire)
            && wait_start.elapsed() < Duration::from_millis(200)
        {
            thread::sleep(Duration::from_millis(1));
        }
        assert!(stall_entered.load(Ordering::Acquire));

        let mut trk = QueueTrack::from_path(101, wav.0.to_string_lossy().to_string());
        trk.duration_ms = 4_000;

        let t0 = Instant::now();
        engine.set_queue(vec![trk], false, 0);
        assert!(
            t0.elapsed() < Duration::from_millis(10),
            "set_queue blocked UI for {:?}",
            t0.elapsed()
        );

        let t_play = Instant::now();
        engine.play_index(0, 0);
        let play_dt = t_play.elapsed();
        assert!(
            play_dt < Duration::from_millis(10),
            "play_index(0, 0) blocked UI for {play_dt:?} (>= 10 ms) while sink stalled!"
        );

        let t_pause = Instant::now();
        engine.pause();
        let pause_dt = t_pause.elapsed();
        assert!(
            pause_dt < Duration::from_millis(10),
            "pause() blocked UI for {pause_dt:?} (>= 10 ms) while sink stalled!"
        );

        let t_resume = Instant::now();
        engine.resume();
        let resume_dt = t_resume.elapsed();
        assert!(
            resume_dt < Duration::from_millis(10),
            "resume() blocked UI for {resume_dt:?} (>= 10 ms) while sink stalled!"
        );

        let t_vol = Instant::now();
        engine.set_volume_ddb(-60, -60);
        assert!(
            t_vol.elapsed() < Duration::from_millis(10),
            "set_volume_ddb blocked UI for {:?}",
            t_vol.elapsed()
        );

        let t_dsp = Instant::now();
        engine.apply_dsp(clean_base_dsp(), None);
        assert!(
            t_dsp.elapsed() < Duration::from_millis(10),
            "apply_dsp blocked UI for {:?}",
            t_dsp.elapsed()
        );

        let t_stop = Instant::now();
        engine.stop();
        assert!(
            t_stop.elapsed() < Duration::from_millis(10),
            "stop() blocked UI for {:?}",
            t_stop.elapsed()
        );
    }

    #[test]
    fn usb_dac_cold_boot_paused_to_play_streams_continuous_idle_zeros_and_packs_s32_s24_s16() {
        use crate::sink::{pack_f32_stereo_to_pcm_bytes, PcmSampleFormat};

        // 1. Verify PCM sample packing for S32_LE, S24_3LE, S24_LE, and S16_LE
        let silence_f32 = [0.0f32; 8];
        for fmt in PcmSampleFormat::USB_DAC_CANDIDATES {
            let mut out = vec![0xFFu8; 4 * fmt.bytes_per_stereo_frame()];
            let mut rng = 0x1234_5678u32;
            let (frames, all_zero) =
                pack_f32_stereo_to_pcm_bytes(&silence_f32, &mut out, fmt, 1.0, 1.0, &mut rng);
            assert_eq!(frames, 4);
            assert!(all_zero, "{fmt:?} idle silence must be bit-zero");
            assert!(out.iter().all(|&b| b == 0), "{fmt:?} emitted non-zero byte on silence");
        }

        // Full-scale +1.0 L / -1.0 R unity gain (`1.0`) packing verification
        let full_scale_lr = [1.0f32, -1.0f32];
        let mut rng = 0xA5A5_5A5Au32;

        // S32_LE: +2147483647 (`0x7FFF_FFFF`), -2147483647 (`0x8000_0001`)
        let mut s32_bytes = [0u8; 8];
        let (n32, z32) = pack_f32_stereo_to_pcm_bytes(
            &full_scale_lr,
            &mut s32_bytes,
            PcmSampleFormat::S32Le,
            1.0,
            1.0,
            &mut rng,
        );
        assert_eq!(n32, 1);
        assert!(!z32);
        assert_eq!(
            i32::from_le_bytes(s32_bytes[0..4].try_into().unwrap()),
            2_147_483_647
        );
        assert_eq!(
            i32::from_le_bytes(s32_bytes[4..8].try_into().unwrap()),
            -2_147_483_647
        );

        // S24_3LE: +8388607 (`[0xFF, 0xFF, 0x7F]`), -8388607 (`[0x01, 0x00, 0x80]`)
        let mut s24_3_bytes = [0u8; 6];
        let (n24_3, z24_3) = pack_f32_stereo_to_pcm_bytes(
            &full_scale_lr,
            &mut s24_3_bytes,
            PcmSampleFormat::S24_3Le,
            1.0,
            1.0,
            &mut rng,
        );
        assert_eq!(n24_3, 1);
        assert!(!z24_3);
        assert_eq!(&s24_3_bytes[0..3], &[0xFF, 0xFF, 0x7F]);
        assert_eq!(&s24_3_bytes[3..6], &[0x01, 0x00, 0x80]);

        // S24_LE: 24-bit signed in low 3 bytes of 32-bit word (`0x007F_FFFF`, `0x0080_0001`)
        let mut s24_bytes = [0u8; 8];
        let (n24, z24) = pack_f32_stereo_to_pcm_bytes(
            &full_scale_lr,
            &mut s24_bytes,
            PcmSampleFormat::S24Le,
            1.0,
            1.0,
            &mut rng,
        );
        assert_eq!(n24, 1);
        assert!(!z24);
        assert_eq!(
            u32::from_le_bytes(s24_bytes[0..4].try_into().unwrap()),
            0x007F_FFFF
        );
        assert_eq!(
            u32::from_le_bytes(s24_bytes[4..8].try_into().unwrap()),
            0x0080_0001
        );

        // S16_LE: +32767 (`0x7FFF`), -32767 (`-32767i16`)
        let mut s16_bytes = [0u8; 4];
        let (n16, z16) = pack_f32_stereo_to_pcm_bytes(
            &full_scale_lr,
            &mut s16_bytes,
            PcmSampleFormat::S16Le,
            1.0,
            1.0,
            &mut rng,
        );
        assert_eq!(n16, 1);
        assert!(!z16);
        assert_eq!(i16::from_le_bytes([s16_bytes[0], s16_bytes[1]]), 32_767);
        assert_eq!(i16::from_le_bytes([s16_bytes[2], s16_bytes[3]]), -32_767);

        // 2. Cold-boot UsbDac continuous zero-fill while Stopped/Paused -> immediate Quantum 1 on Play & Resume
        #[derive(Clone)]
        struct UsbDacContinuousTestSink {
            inner: Arc<Mutex<(RenderCore, SinkGainController, u32)>>,
            bridge: Arc<SharedEngineBridge>,
        }

        impl AudioSink for UsbDacContinuousTestSink {
            fn sample_rate(&self) -> u32 {
                TEST_SR
            }
            fn hardware_latency_frames(&self) -> usize {
                1024
            }
            fn set_volume_ddb(&self, vol_l_ddb: i32, vol_r_ddb: i32) {
                let gl = crate::sink::ddb_to_linear_gain(vol_l_ddb);
                let gr = crate::sink::ddb_to_linear_gain(vol_r_ddb);
                if let Ok(mut g) = self.inner.lock() {
                    g.1.set_steady_gain_immediate(false, gl, gr);
                }
            }
            fn set_background_mode(&self, _background: bool) {}
            fn adjust_background_volume_steps(&self, _delta_steps: i32) {}
            fn set_direct_dac_hw0(&self, _enabled: bool) {}
            fn active_sink_kind(&self) -> i32 {
                2 // UsbDac
            }
            fn shutdown(&mut self) {}
        }

        impl UsbDacContinuousTestSink {
            fn step_usb_quantum(&self, frames: usize, fmt: PcmSampleFormat) -> (Vec<u8>, bool) {
                self.bridge.wait_producer_ready_for_test(frames);
                let mut f32_buf = vec![0.0f32; frames * 2];
                let mut out_bytes = vec![0u8; frames * fmt.bytes_per_stereo_frame()];
                let mut guard = self.inner.lock().unwrap();
                let (ref mut rc, ref mut gain_ctl, ref mut dither_rng) = *guard;
                rc.render_f32(&mut f32_buf, TEST_SR, 1024, crate::sink::monotonic_now_ms());
                self.bridge.wake_decode_worker();
                gain_ctl.set_sample_rate(TEST_SR);
                let (_, all_zero) = gain_ctl.pack_f32_to_pcm_bytes_with_envelope(
                    &f32_buf,
                    &mut out_bytes,
                    fmt,
                    dither_rng,
                );
                (out_bytes, all_zero)
            }
        }

        let wav = write_440hz_stereo_wav("usb_cold_boot_play", TEST_SR as usize * 4, false);
        let mut captured_sink: Option<UsbDacContinuousTestSink> = None;
        let engine = AudioEngine::new_with_sink_factory(TEST_SR, DEFAULT_RING_CAPACITY_FRAMES, |rc, br| {
            let mut gain_ctl = SinkGainController::new(TEST_SR);
            gain_ctl.set_steady_gain_immediate(false, 1.0, 1.0);
            let s = UsbDacContinuousTestSink {
                inner: Arc::new(Mutex::new((rc, gain_ctl, 0xA5A5_5A5Au32))),
                bridge: br,
            };
            captured_sink = Some(s.clone());
            Ok(Box::new(s))
        })
        .expect("init UsbDac engine");
        let usb_sink = captured_sink.unwrap();

        assert_eq!(engine.active_sink_kind(), 2);
        engine.apply_dsp(clean_base_dsp(), None);
        engine.set_volume_ddb(0, 0); // Unity 0 dB

        // Cold-boot `Stopped`: USB stream continuously drains pure bit-zero `S24_3LE` frames (not parked!)
        for _ in 0..6 {
            let (bytes, all_zero) = usb_sink.step_usb_quantum(1024, PcmSampleFormat::S24_3Le);
            assert!(all_zero);
            assert!(bytes.iter().all(|&b| b == 0));
        }

        // Load queue, press Play (`play_index(0, 0)`) -> frames MUST flow immediately on Quantum 1!
        let mut trk = QueueTrack::from_path(202, wav.0.to_string_lossy().to_string());
        trk.duration_ms = 4_000;
        engine.set_queue(vec![trk], false, 0);
        engine.play_index(0, 0);
        engine.sync_commands();

        let (q1_bytes, q1_zero) = usb_sink.step_usb_quantum(1024, PcmSampleFormat::S24_3Le);
        assert!(
            !q1_zero && q1_bytes.iter().any(|&b| b != 0),
            "USB-C DAC must emit decoded non-zero PCM immediately on Quantum 1 after Play!"
        );

        // Pause mid-track -> drains cleanly to continuous bit-zero silence (never parks/drops USB stream)
        engine.pause();
        engine.sync_commands();
        let _ = usb_sink.step_usb_quantum(1024, PcmSampleFormat::S24_3Le); // cosine pause ramp
        for _ in 0..4 {
            let (paused_bytes, paused_zero) =
                usb_sink.step_usb_quantum(1024, PcmSampleFormat::S24_3Le);
            assert!(paused_zero);
            assert!(paused_bytes.iter().all(|&b| b == 0));
        }

        // Press Play (`resume()`) from Paused -> decoded audio flows immediately on Quantum 1!
        engine.resume();
        engine.sync_commands();
        let (res_bytes, res_zero) = usb_sink.step_usb_quantum(1024, PcmSampleFormat::S24_3Le);
        assert!(
            !res_zero && res_bytes.iter().any(|&b| b != 0),
            "USB-C DAC must emit decoded non-zero PCM immediately on Quantum 1 after Resume!"
        );
    }
}
