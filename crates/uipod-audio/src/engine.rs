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
    Stop,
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
    seek_anchor: SeqLock<SeekAnchorState>,
    pub click_synth: ClickSynth,
    pub viz_tap: VisualizerTapRing,

    playing: AtomicBool,
    paused: AtomicBool,
    scrubbing_dir: AtomicI32,
    audible_queue_index: AtomicUsize,
    decode_eof: AtomicBool,
    deck_b_prefilled_track_id: AtomicU64,

    cmd_sent_seq: AtomicU64,
    cmd_done_seq: AtomicU64,
    decode_thread: Mutex<Option<Thread>>,
    test_sync_mtx: Mutex<()>,
    test_sync_cv: Condvar,
    nsf_mute_state: Arc<AtomicU32>,
    test_min_prefill_frames: AtomicUsize,

    manual_dj_active: AtomicBool,
    manual_dj_slot: Mutex<Option<Arc<Mutex<ManualDjCore>>>>,
}

impl SharedEngineBridge {
    fn new(sample_rate: u32, ring_capacity_frames: usize) -> Arc<Self> {
        Arc::new(Self {
            ring: SpscStereoRing::new(ring_capacity_frames),
            audible_state: SeqLock::new(AudibleStateSnapshot::default()),
            dsp_mailbox: SeqLock::new(LiveDspOrder::default()),
            dsp_seq: AtomicU64::new(1),
            seek_anchor: SeqLock::new(SeekAnchorState::default()),
            click_synth: ClickSynth::new(sample_rate),
            viz_tap: VisualizerTapRing::new(),
            playing: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            scrubbing_dir: AtomicI32::new(0),
            audible_queue_index: AtomicUsize::new(0),
            decode_eof: AtomicBool::new(true),
            deck_b_prefilled_track_id: AtomicU64::new(0),
            cmd_sent_seq: AtomicU64::new(0),
            cmd_done_seq: AtomicU64::new(0),
            decode_thread: Mutex::new(None),
            test_sync_mtx: Mutex::new(()),
            test_sync_cv: Condvar::new(),
            nsf_mute_state: Arc::new(AtomicU32::new(0)),
            test_min_prefill_frames: AtomicUsize::new(0),
            manual_dj_active: AtomicBool::new(false),
            manual_dj_slot: Mutex::new(None),
        })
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
    pub fn is_audio_active(&self) -> bool {
        (self.playing.load(Ordering::Acquire) && !self.paused.load(Ordering::Acquire))
            || self.scrubbing_dir.load(Ordering::Acquire) != 0
            || self.manual_dj_active.load(Ordering::Acquire)
            || self.click_synth.is_active()
    }

    #[inline]
    pub fn wake_decode_worker(&self) {
        if let Ok(g) = self.decode_thread.try_lock() {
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
                || self.paused.load(Ordering::Acquire)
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
        if self.playing.load(Ordering::Acquire) {
            self.paused.store(true, Ordering::Release);
            let mut snap = self.audible_state.read();
            snap.status = PlaybackStatus::Paused;
            self.audible_state.write(snap);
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
    last_epoch: u64,
    total_rendered_frames: u64,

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
        let mut dsp = DspChain::new(sr);
        let bands_ref = if init_order.has_custom_bands {
            Some(&init_order.eq_bands)
        } else {
            None
        };
        dsp.apply_config(&init_order.cfg, bands_ref, true);
        let epoch = bridge.ring.current_epoch();
        Self {
            bridge,
            dsp,
            applied_dsp_seq: init_order.seq,
            last_epoch: epoch,
            total_rendered_frames: 0,
            history: Box::new([RenderedHistorySpan::default(); RENDERED_HISTORY_CAP]),
            history_write: 0,
            history_count: 0,
            varispeed_pull_scratch: Box::new([0.0f32; 4096 * 2]),
            varispeed_tag: None,
            varispeed_el_ms: 0.0,
            manual_dj_s16_scratch: Box::new([0i16; 4096 * 2]),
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
        if status == PlaybackStatus::Stopped {
            self.bridge.audible_state.write(AudibleStateSnapshot {
                status: PlaybackStatus::Stopped,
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
                dj_telemetry: sp.dj_telemetry,
            });
            return;
        }

        // If `speaker_frame` precedes the first frame of `epoch` (e.g. hardware FIFO is still
        // draining across `0:00` start or right after `SeekMs`), clamp cleanly to `earliest_epoch_span`!
        if let Some(first) = earliest_epoch_span {
            if speaker_frame <= first.out_start {
                let el = first.el_start_ms.round().max(0.0) as u32;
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
                dj_telemetry: last.dj_telemetry,
            });
            return;
        }

        // No post-seek frames rendered yet: hold the deterministic `SeekAnchorState`!
        let anchor = self.bridge.seek_anchor.read();
        if anchor.active && anchor.epoch == epoch {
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
                dj_telemetry: DjTelemetry::default(),
            });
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

        // 1. Apply any live DSP / Scrubbing updates in < 1 callback (`sub-15 ms` response!)
        let ord = self.bridge.dsp_mailbox.read();
        if ord.seq != self.applied_dsp_seq {
            let bands_ref = if ord.has_custom_bands {
                Some(&ord.eq_bands)
            } else {
                None
            };
            self.dsp.apply_config(&ord.cfg, bands_ref, false);
            self.dsp.tape.set_scrubbing_dir(ord.scrub_dir);
            self.dsp
                .eq_spatial
                .set_hp35_route_state(ord.hp35_jack_inserted, ord.hp35_route_is_codec);
            self.dsp
                .eq_spatial
                .set_track_replaygain(ord.track_rg, ord.shuffle_active);
            self.applied_dsp_seq = ord.seq;
        }

        // 2. Check atomic flush/seek epoch
        let epoch = self.bridge.ring.current_epoch();
        if epoch != self.last_epoch {
            self.dsp.on_seek_or_stop();
            self.varispeed_tag = None;
            self.last_epoch = epoch;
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
                    }
                }
            }
            self.dsp.process_post_speed_in_place(out_interleaved);
            let out_delay_us =
                (((hw_delay_frames as u64) * 1_000_000) / (sr as u64)) as u32 + self.dsp.tape.delay_us();
            self.bridge
                .viz_tap
                .push_f32_pre_volume(out_interleaved, sr, out_delay_us, now_ms);
            if self.dsp.config().menu_click {
                self.bridge.click_synth.mix_into_interleaved(out_interleaved);
            }
            self.total_rendered_frames += out_frames as u64;
            return;
        }

        let is_playing = self.bridge.playing.load(Ordering::Acquire);
        let is_paused = self.bridge.paused.load(Ordering::Acquire);

        if !is_playing || is_paused {
            out_interleaved.fill(0.0);
            if self.dsp.tape.ff_sound_active() {
                self.dsp.tape.apply_scrub_and_ff_motor_in_place(out_interleaved);
            }
            if self.dsp.config().menu_click {
                self.bridge.click_synth.mix_into_interleaved(out_interleaved);
            }
            let mut cur_snap = self.bridge.audible_state.read();
            cur_snap.status = if is_playing {
                PlaybackStatus::Paused
            } else {
                PlaybackStatus::Stopped
            };
            self.bridge.audible_state.write(cur_snap);
            return;
        }

        // 4. Pull source audio from `SpscStereoRing` (1:1 unity passthrough vs fractional Varispeed)
        if self.dsp.varispeed.is_unity_passthrough() {
            let mut written = 0usize;
            while written < out_frames {
                let dst_slice = &mut out_interleaved[written * 2..out_frames * 2];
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
            let mut rem_need = self.dsp.varispeed.needed_input_frames(out_frames);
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
            let (prod, in_adv) = self.dsp.varispeed.render_output(out_interleaved, eof);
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

        if self.bridge.ring.available_read_frames() < 2048
            && !self.bridge.decode_eof.load(Ordering::Acquire)
        {
            self.bridge.wake_decode_worker();
        }

        // 5. Post-speed DSP (`EQ/Spatial` -> `TapeDeckFx` -> `StudioFxRack` -> `5 ms Scrub Mute / FF Motor`)
        self.dsp.process_post_speed_in_place(out_interleaved);

        self.total_rendered_frames += out_frames as u64;

        // 6. Publish speaker-delay-compensated `AudibleStateSnapshot` via wait-free `SeqLock`
        let end_of_queue_drained = self.bridge.decode_eof.load(Ordering::Acquire)
            && self.bridge.ring.available_read_frames() == 0
            && self.dsp.varispeed.buffered_input_frames() == 0;
        let status = if end_of_queue_drained {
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
        };

        self.resolve_audible_snapshot(epoch, hw_delay_frames, status);

        // 7. Visualizer & `TrackIntel` tap (pre-volume) + Click-Wheel piezo impulse
        let out_delay_us =
            (((hw_delay_frames as u64) * 1_000_000) / (sr as u64)) as u32 + self.dsp.tape.delay_us();
        self.bridge
            .viz_tap
            .push_f32_pre_volume(out_interleaved, sr, out_delay_us, now_ms);

        if self.dsp.config().menu_click {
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
    ) -> Result<Self, String> {
        let mut dec = open_stream_decoder(&track, engine_sr)?;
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

    fn start_track_at(&mut self, index: usize, start_ms: u32) {
        self.clear_staged();
        self.reset_dj_transition();
        self.clear_deck_b();
        self.deck_a = None;

        let epoch = self.bridge.ring.producer_sync_to_epoch();

        let Some(track) = self.queue.get(index).cloned() else {
            self.bridge.playing.store(false, Ordering::Release);
            self.bridge.decode_eof.store(true, Ordering::Release);
            self.bridge.audible_state.write(AudibleStateSnapshot::default());
            return;
        };

        match ActiveDeck::open(
            index,
            track.clone(),
            self.engine_sr,
            Arc::clone(&self.bridge.nsf_mute_state),
        ) {
            Ok(mut deck) => {
                if start_ms > 0 {
                    deck.stream.seek_ms(start_ms);
                    deck.emitted_frames =
                        ((start_ms as u64) * (self.engine_sr as u64)) / 1000;
                }
                let dur = deck.duration_ms;
                let sr = deck.sample_rate_hz;
                let br = deck.bitrate_kbps;

                let shuffle = self.shuffle_active;
                self.bridge.mutate_dsp_order(|ord| {
                    ord.track_rg = track.replaygain;
                    ord.shuffle_active = shuffle;
                });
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
                self.bridge.audible_queue_index.store(index, Ordering::Release);
                self.bridge.audible_state.write(AudibleStateSnapshot {
                    track_id: track.track_id,
                    queue_index: index,
                    audible_elapsed_ms: start_ms,
                    duration_ms: dur,
                    sample_rate_hz: sr,
                    bitrate_kbps: br,
                    status: PlaybackStatus::Playing,
                    dj_telemetry: DjTelemetry::default(),
                });
                self.bridge.decode_eof.store(false, Ordering::Release);
                self.bridge.paused.store(false, Ordering::Release);
                self.bridge.playing.store(true, Ordering::Release);
                self.deck_a = Some(deck);
            }
            Err(e) => {
                eprintln!("uipod-audio: failed to open track {}: {e}", track.uri);
                self.bridge.playing.store(false, Ordering::Release);
                self.bridge.decode_eof.store(true, Ordering::Release);
            }
        }
    }

    fn handle_seek(&mut self, target_ms: u32) {
        self.clear_staged();
        let epoch = self.bridge.ring.producer_sync_to_epoch();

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

        if let Ok(mut b) = ActiveDeck::open(
            next_idx,
            next_track,
            self.engine_sr,
            Arc::clone(&self.bridge.nsf_mute_state),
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
        if self.bridge.ring.available_write_frames() < 128 {
            return false;
        }
        if !self.flush_staged_to_ring() {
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
            AudioCmd::Pause => {
                self.bridge.paused.store(true, Ordering::Release);
            }
            AudioCmd::Resume => {
                self.bridge.paused.store(false, Ordering::Release);
            }
            AudioCmd::Stop => {
                self.clear_staged();
                self.reset_dj_transition();
                self.clear_deck_b();
                self.deck_a = None;
                let _ = self.bridge.ring.producer_sync_to_epoch();
                self.bridge.playing.store(false, Ordering::Release);
                self.bridge.paused.store(false, Ordering::Release);
                self.bridge.decode_eof.store(true, Ordering::Release);
                uipod_codecs::reset_nsf_runtime_session();
                self.bridge.store_nsf_mute_mask(0);
                self.bridge.audible_state.write(AudibleStateSnapshot::default());
            }
            AudioCmd::SeekMs { target_ms } => {
                self.handle_seek(target_ms);
            }
            AudioCmd::SetScrubbing { dir } => {
                self.bridge
                    .scrubbing_dir
                    .store(dir as i32, Ordering::Release);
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
    cmd_tx: Sender<(u64, AudioCmd)>,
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
            cmd_tx,
            bridge,
            sink,
            decode_handle: Some(decode_handle),
        }
    }

    fn send_cmd(&self, cmd: AudioCmd) -> u64 {
        let seq = self.bridge.cmd_sent_seq.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self.cmd_tx.send((seq, cmd));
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
    pub fn trigger_menu_click(&self) {
        self.bridge.click_synth.trigger();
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

    pub fn play_index(&self, index: usize, start_ms: u32) {
        let _ = self.bridge.ring.bump_flush_epoch();
        self.bridge.playing.store(true, Ordering::Release);
        self.bridge.paused.store(false, Ordering::Release);
        self.bridge.decode_eof.store(false, Ordering::Release);
        self.send_cmd(AudioCmd::PlayIndex { index, start_ms });
    }

    pub fn pause(&self) {
        self.bridge.pause_immediately();
        self.send_cmd(AudioCmd::Pause);
    }

    pub fn resume(&self) {
        self.bridge.paused.store(false, Ordering::Release);
        let mut snap = self.bridge.audible_state.read();
        if self.bridge.playing.load(Ordering::Acquire) {
            snap.status = PlaybackStatus::Playing;
            self.bridge.audible_state.write(snap);
        }
        self.send_cmd(AudioCmd::Resume);
    }

    pub fn stop(&self) {
        let _ = self.bridge.ring.bump_flush_epoch();
        self.bridge.playing.store(false, Ordering::Release);
        self.bridge.paused.store(false, Ordering::Release);
        self.bridge.audible_state.write(AudibleStateSnapshot::default());
        self.send_cmd(AudioCmd::Stop);
    }

    /// Deterministic `O(1)` atomic seek re-anchor: flushes `SpscStereoRing` immediately,
    /// anchors `audible_elapsed_ms = target_ms` with zero backward snap, and seeks `DecodeWorker`.
    pub fn seek_ms(&self, target_ms: u32) {
        let new_epoch = self.bridge.ring.bump_flush_epoch();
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

    pub fn set_background_mode(&self, background: bool) {
        self.sink.set_background_mode(background);
        self.send_cmd(AudioCmd::SetBackgroundMode { background });
    }

    pub fn adjust_background_volume_steps(&self, delta_steps: i32) {
        self.sink.adjust_background_volume_steps(delta_steps);
    }

    pub fn attach_manual_dj(&self, core: Arc<Mutex<ManualDjCore>>) {
        if let Ok(mut slot) = self.bridge.manual_dj_slot.lock() {
            *slot = Some(Arc::clone(&core));
        }
        self.bridge.manual_dj_active.store(true, Ordering::Release);
        self.send_cmd(AudioCmd::AttachManualDj { core });
    }

    pub fn detach_manual_dj(&self) {
        self.bridge.manual_dj_active.store(false, Ordering::Release);
        if let Ok(mut slot) = self.bridge.manual_dj_slot.lock() {
            *slot = None;
        }
        self.send_cmd(AudioCmd::DetachManualDj);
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
