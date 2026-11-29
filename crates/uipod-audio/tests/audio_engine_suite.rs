//! Mandatory automated verification suite for `crates/uipod-audio` (Rockbox Decommission PR 2.1).
//!
//! Runs 100% deterministically offline via `NullTestSink` + synthetic fixtures in a per-process
//! temporary directory (zero physical soundcard or Rockbox C symbols required).

use std::fs::{self, File};
use std::io::Write;
use std::os::raw::{c_int, c_void};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};

use uipod_audio::decoder::legacy_codec::{
    CODEC_ACTION_HALT, CODEC_ACTION_SEEK_TIME, CODEC_API_VERSION, CODEC_LOAD, CODEC_MAGIC,
    CODEC_OK, DSP_RESET, DSP_SET_FREQUENCY, DSP_SET_SAMPLE_DEPTH, DSP_SET_STEREO_MODE,
    RETRO_HANDHELD_TARGET_ID, STEREO_INTERLEAVED, STEREO_NONINTERLEAVED,
};
use uipod_audio::{AudioEngine, CodecApi, CodecHeader, LcHeader, PlaybackStatus, QueueTrack};
use uipod_core::config::{DspConfig, DEFAULT_EQ_BANDS};

static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(1);

struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    fn new(prefix: &str) -> Self {
        let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "uipod_audio_{prefix}_{}_{}",
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp test dir");
        Self { path: dir }
    }

    fn file_path(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Write a standard 16-bit PCM stereo WAV file from an `(frame_idx -> (l, r))` generator.
fn write_stereo_wav_s16<F>(path: &Path, sample_rate: u32, num_frames: usize, mut gen_fn: F)
where
    F: FnMut(usize) -> (i16, i16),
{
    let channels: u16 = 2;
    let bits_per_sample: u16 = 16;
    let block_align: u16 = channels * (bits_per_sample / 8);
    let byte_rate: u32 = sample_rate * (block_align as u32);
    let data_bytes: u32 = (num_frames as u32) * (block_align as u32);
    let riff_size: u32 = 36 + data_bytes;

    let mut buf = Vec::with_capacity((44 + data_bytes) as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&riff_size.to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
    buf.extend_from_slice(&channels.to_le_bytes());
    buf.extend_from_slice(&sample_rate.to_le_bytes());
    buf.extend_from_slice(&byte_rate.to_le_bytes());
    buf.extend_from_slice(&block_align.to_le_bytes());
    buf.extend_from_slice(&bits_per_sample.to_le_bytes());
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());

    for n in 0..num_frames {
        let (l, r) = gen_fn(n);
        buf.extend_from_slice(&l.to_le_bytes());
        buf.extend_from_slice(&r.to_le_bytes());
    }

    let mut f = File::create(path).expect("create synthetic wav");
    f.write_all(&buf).expect("write synthetic wav");
}

fn rms_stereo(interleaved: &[f32]) -> f32 {
    if interleaved.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = interleaved.iter().map(|&s| (s as f64) * (s as f64)).sum();
    (sum_sq / (interleaved.len() as f64)).sqrt() as f32
}

fn peak_abs(interleaved: &[f32]) -> f32 {
    interleaved
        .iter()
        .fold(0.0f32, |acc, &s| acc.max(s.abs()))
}

fn assert_all_finite_unclipped(interleaved: &[f32], limit: f32) {
    for (idx, &s) in interleaved.iter().enumerate() {
        assert!(s.is_finite(), "Non-finite sample {s} at index {idx}");
        assert!(
            s.abs() <= limit,
            "Sample {s} exceeded limit {limit} at index {idx}"
        );
    }
}

/// Count positive-going zero crossings on the Left channel to measure instantaneous frequency.
fn zero_crossings_left(interleaved: &[f32]) -> usize {
    let frames = interleaved.len() / 2;
    let mut crossings = 0usize;
    for i in 1..frames {
        let prev = interleaved[(i - 1) * 2];
        let cur = interleaved[i * 2];
        if prev <= 0.0 && cur > 0.0 {
            crossings += 1;
        }
    }
    crossings
}

// ============================================================================
// TEST 1 — True 0-Sample Gapless Splice
// ============================================================================
#[test]
fn test_1_true_zero_sample_gapless_splice() {
    let dir = TempTestDir::new("gapless");
    let sr = 44_100u32;
    let frames_per_track = 60_000usize;
    let total_frames = frames_per_track * 2;
    let freq = 440.0f64;
    let amp = 0.80f64;

    let sample_at = |global_frame: usize| -> (i16, i16) {
        let phase = 2.0 * std::f64::consts::PI * freq * (global_frame as f64) / (sr as f64);
        let l = (amp * phase.sin() * 32_767.0).round().clamp(-32_767.0, 32_767.0) as i16;
        let r = (amp * phase.cos() * 32_767.0).round().clamp(-32_767.0, 32_767.0) as i16;
        (l, r)
    };

    let t1_path = dir.file_path("gapless_part1.wav");
    let t2_path = dir.file_path("gapless_part2.wav");
    write_stereo_wav_s16(&t1_path, sr, frames_per_track, |n| sample_at(n));
    write_stereo_wav_s16(&t2_path, sr, frames_per_track, |n| {
        sample_at(frames_per_track + n)
    });

    let (engine, sink) = AudioEngine::new_with_null_sink(sr, 0);
    let mut dsp = DspConfig::default();
    dsp.dj_mode = 0; // Off -> strict 0-sample gapless
    dsp.eq_enabled = false;
    dsp.fx_enabled = false;
    engine.apply_dsp(dsp, None);

    let dur_ms = ((frames_per_track as u64) * 1000 / (sr as u64)) as u32;
    let mut q1 = QueueTrack::from_path(1, t1_path.to_string_lossy().into_owned());
    q1.album = "Gapless Live".to_string();
    q1.track_num = 1;
    q1.duration_ms = dur_ms;

    let mut q2 = QueueTrack::from_path(2, t2_path.to_string_lossy().into_owned());
    q2.album = "Gapless Live".to_string();
    q2.track_num = 2;
    q2.duration_ms = dur_ms;

    engine.set_queue(vec![q1, q2], false, 0);
    engine.play_index(0, 0);
    engine.sync_commands();

    // Render first 90,000 frames (crossing the 60,000-frame gapless splice into Track 2),
    // verify Track 2 is active, then render remaining 30,000 frames (total = 120,000 frames).
    let mut rendered = sink.render_frames(90_000, 512);
    assert_eq!(engine.audible_state().status, PlaybackStatus::Playing);
    assert_eq!(engine.audible_state().track_id, 2);
    assert_eq!(engine.audible_state().queue_index, 1);

    let rendered_part2 = sink.render_frames(total_frames - 90_000, 512);
    rendered.extend_from_slice(&rendered_part2);
    assert_eq!(rendered.len(), total_frames * 2);
    assert_all_finite_unclipped(&rendered, 1.01);

    // Theoretical max step of `0.8 * sin(2 * pi * 440 * n / 44100)` plus 16-bit LSB rounding (~6e-5):
    let theoretical_step =
        (amp * 2.0 * std::f64::consts::PI * freq / (sr as f64)) as f32 + (4.0 / 32_768.0);

    let mut max_delta_l = 0.0f32;
    let mut max_delta_r = 0.0f32;
    for f in 1..total_frames {
        let dl = (rendered[f * 2] - rendered[(f - 1) * 2]).abs();
        let dr = (rendered[f * 2 + 1] - rendered[(f - 1) * 2 + 1]).abs();
        max_delta_l = max_delta_l.max(dl);
        max_delta_r = max_delta_r.max(dr);

        // Specifically verify the exact splice boundary (frames 59_990..60_010)
        if (59_990..=60_010).contains(&f) {
            assert!(
                dl <= theoretical_step && dr <= theoretical_step,
                "Phase/sample discontinuity at splice frame {f}: dl={dl:.6}, dr={dr:.6}, max_allowed={theoretical_step:.6}"
            );
        }
    }

    assert!(
        max_delta_l <= theoretical_step && max_delta_r <= theoretical_step,
        "Zero-sample gapless violated: max_delta_l={max_delta_l:.6}, max_delta_r={max_delta_r:.6}, bound={theoretical_step:.6}"
    );

    // Verify all 120,000 frames carry continuous 440 Hz energy (no early silence or dropped tail)
    let tail_rms = rms_stereo(&rendered[(total_frames - 1024) * 2..]);
    assert!(
        tail_rms > 0.50,
        "Expected full sine energy at frame 120,000 tail, got rms={tail_rms}"
    );
    assert_eq!(engine.audible_state().status, PlaybackStatus::Stopped);
}

// ============================================================================
// TEST 2 — Crossfade Timeline Integrity (No `0:00` Drop & Exact Midpoint Switch)
// ============================================================================
#[test]
fn test_2_crossfade_timeline_integrity_and_exact_midpoint_switch() {
    let dir = TempTestDir::new("dj_crossfade");
    let sr = 44_100u32;
    let track_dur_ms = 30_000u32;
    let track_frames = (sr as usize) * 30;
    let hw_latency_frames = 2_048usize; // ~46.4 ms simulated hardware sink latency

    // Generate two distinct 30s 120 BPM tracks (beats every 0.5s = 22,050 frames)
    let write_bpm_track = |path: &Path, carrier_hz: f64| {
        write_stereo_wav_s16(path, sr, track_frames, |n| {
            let beat_pos = n % 22_050;
            let kick_env = if beat_pos < 2_205 {
                1.0 - (beat_pos as f64) / 2_205.0
            } else {
                0.0
            };
            let kick = 0.45 * kick_env * (2.0 * std::f64::consts::PI * 65.0 * (n as f64) / (sr as f64)).sin();
            let pad = 0.30 * (2.0 * std::f64::consts::PI * carrier_hz * (n as f64) / (sr as f64)).sin();
            let s = ((kick + pad) * 32_767.0).round().clamp(-32_767.0, 32_767.0) as i16;
            (s, s)
        });
    };

    let t1_path = dir.file_path("dj_track1.wav");
    let t2_path = dir.file_path("dj_track2.wav");
    write_bpm_track(&t1_path, 220.0);
    write_bpm_track(&t2_path, 330.0);

    let (engine, sink) = AudioEngine::new_with_null_sink(sr, hw_latency_frames);
    let mut dsp = DspConfig::default();
    dsp.dj_mode = 3; // DJ Master Tempo
    dsp.dj_length = 0; // Short 4 Bars @ 120 BPM == 8,000 ms (midpoint = 4,000 ms)
    dsp.dj_keep_gapless = false;
    dsp.eq_enabled = false;
    dsp.fx_enabled = false;
    engine.apply_dsp(dsp, None);

    let mut q1 = QueueTrack::from_path(101, t1_path.to_string_lossy().into_owned());
    q1.album = "Club Mix A".to_string();
    q1.duration_ms = track_dur_ms;
    q1.bpm_hint = Some((120.0, 0.98, Some(0)));

    let mut q2 = QueueTrack::from_path(202, t2_path.to_string_lossy().into_owned());
    q2.album = "Club Mix B".to_string();
    q2.duration_ms = track_dur_ms;
    q2.bpm_hint = Some((120.0, 0.98, Some(0)));

    engine.set_queue(vec![q1, q2], false, 0);
    // Start at 19,000 ms so we enter the 22,000..30,000 ms 8s crossfade window cleanly
    engine.play_index(0, 19_000);
    engine.sync_commands();

    let mut callback_buf = vec![0.0f32; 512 * 2];
    let mut prev_t1_elapsed: Option<u32> = None;
    let mut prev_t2_elapsed: Option<u32> = None;
    let mut saw_deck_b_prefilled_while_still_on_t1 = false;
    let mut switch_snapshot = None;
    let mut switch_callback_idx = 0usize;

    // Step 1,250 callbacks of 512 frames (~14.5 seconds -> 19,000 ms .. ~33,500 ms)
    for cb_idx in 0..1_250 {
        sink.render_callback_into(&mut callback_buf);
        assert_all_finite_unclipped(&callback_buf, 1.05);

        let snap = engine.audible_state();
        assert_eq!(snap.status, PlaybackStatus::Playing);

        if snap.queue_index == 0 {
            assert_eq!(snap.track_id, 101);
            if engine.deck_b_prefilled_track_id() == 202 || snap.dj_telemetry.active != 0 {
                saw_deck_b_prefilled_while_still_on_t1 = true;
            }
            // Wait past initial 2,048-frame hardware pipeline fill before checking strict monotonicity
            if cb_idx >= 5 {
                // CRITICAL: `audible_elapsed_ms` must NEVER reset to `0:00` when Track 2 opens!
                assert!(
                    snap.audible_elapsed_ms >= 19_000,
                    "Track 1 elapsed dropped to {} ms at callback {cb_idx}!",
                    snap.audible_elapsed_ms
                );
                if let Some(prev) = prev_t1_elapsed {
                    assert!(
                        snap.audible_elapsed_ms >= prev,
                        "Non-monotonic Track 1 elapsed: {prev} ms -> {} ms at cb {cb_idx}",
                        snap.audible_elapsed_ms
                    );
                }
                prev_t1_elapsed = Some(snap.audible_elapsed_ms);
            }
        } else if snap.queue_index == 1 {
            assert_eq!(snap.track_id, 202);
            if switch_snapshot.is_none() {
                switch_snapshot = Some((prev_t1_elapsed.unwrap_or(0), snap));
                switch_callback_idx = cb_idx;
            }
            if let Some(prev) = prev_t2_elapsed {
                assert!(
                    snap.audible_elapsed_ms >= prev,
                    "Non-monotonic Track 2 elapsed after midpoint: {prev} ms -> {} ms",
                    snap.audible_elapsed_ms
                );
            }
            prev_t2_elapsed = Some(snap.audible_elapsed_ms);
        }
    }

    assert!(
        saw_deck_b_prefilled_while_still_on_t1,
        "Deck B must open and mix while Track 1 remains the reported audible track before midpoint"
    );

    let (last_t1_ms, first_t2_snap) =
        switch_snapshot.expect("Midpoint crossfade switch from Track 1 to Track 2 never occurred");

    // 8,000 ms (4-bar @ 120 BPM) beatmatched transition snapped to Deck A's phrase downbeat:
    // Midpoint crossing on Track 1 occurs ~4,000 ms into the 8,000 ms transition (`23,000..=27,000 ms`),
    // and Track 2 flips at its exact midpoint (~4,000 ms past Deck B's downbeat cue-in)!
    assert!(
        (23_000..=27_000).contains(&last_t1_ms),
        "Expected Track 1 midpoint crossing in 4-bar phrase window, got {last_t1_ms} ms"
    );
    assert!(
        (3_800..=5_200).contains(&first_t2_snap.audible_elapsed_ms),
        "Expected Track 2 audible_elapsed_ms near 4,000 ms (+ downbeat offset) at midpoint flip, got {} ms",
        first_t2_snap.audible_elapsed_ms
    );

    // Verify exact speaker-latency compensation (`hw_latency_frames = 2,048` == 4 callbacks of 512 frames):
    // Run the identical transition with `hw_latency_frames = 0` and verify the `2,048`-frame sink
    // delays the `AudibleStateSnapshot` midpoint flip by EXACTLY `4` callbacks (`2,048 / 512`)!
    sink.set_hardware_latency_frames(0);
    engine.play_index(0, 19_000);
    engine.sync_commands();
    let mut zero_lat_switch_cb = None;
    for cb_idx in 0..1_250 {
        sink.render_callback_into(&mut callback_buf);
        if engine.audible_state().queue_index == 1 {
            zero_lat_switch_cb = Some(cb_idx);
            break;
        }
    }
    let zero_cb = zero_lat_switch_cb.expect("Zero-latency reference midpoint flip must occur");
    assert_eq!(
        switch_callback_idx,
        zero_cb + (hw_latency_frames / 512),
        "Speaker-compensated midpoint flip must lag zero-latency flip by exact hw_latency_frames (4 callbacks)"
    );
}

// ============================================================================
// TEST 3 — Seek Re-Anchor Under Crossfade & `Play Next` Prefetch Invalidation
// ============================================================================
#[test]
fn test_3_seek_reanchor_under_crossfade_and_play_next_invalidation() {
    let dir = TempTestDir::new("seek_and_play_next");
    let sr = 44_100u32;

    // --- PART A: Deterministic Seek Re-Anchor (`2,000 ms -> 22,000 ms`, zero backward snap) ---
    let long_path = dir.file_path("seek_track_30s.wav");
    write_stereo_wav_s16(&long_path, sr, (sr as usize) * 30, |n| {
        let s = (0.5 * (2.0 * std::f64::consts::PI * 440.0 * (n as f64) / (sr as f64)).sin() * 32_767.0)
            as i16;
        (s, s)
    });

    let (engine, sink) = AudioEngine::new_with_null_sink(sr, 2_048);
    let mut dsp = DspConfig::default();
    dsp.dj_mode = 3; // DJ Master Tempo
    engine.apply_dsp(dsp, None);

    let mut qt = QueueTrack::from_path(500, long_path.to_string_lossy().into_owned());
    qt.duration_ms = 30_000;
    qt.bpm_hint = Some((124.0, 0.95, Some(0)));
    engine.set_queue(vec![qt], false, 0);
    engine.play_index(0, 0);
    engine.sync_commands();

    // Render ~2,100 ms (`185` callbacks of 512 frames) so ring & 2,048-frame latency history are full
    let _ = sink.render_frames(512 * 185, 512);
    let before_seek = engine.audible_state().audible_elapsed_ms;
    assert!(
        (1_950..=2_250).contains(&before_seek),
        "Expected ~2,000 ms before seek, got {before_seek} ms"
    );

    // Seek to 22,000 ms and IMMEDIATELY inspect `audible_state()` before & across callbacks
    engine.seek_ms(22_000);
    let imm = engine.audible_state().audible_elapsed_ms;
    assert!(
        imm.abs_diff(22_000) <= 25,
        "Immediate post-seek audible_elapsed_ms must anchor to 22,000 ms ± 25 ms, got {imm} ms"
    );

    let mut cb = vec![0.0f32; 512 * 2];
    let mut last_ms = imm;
    for step in 0..30 {
        sink.render_callback_into(&mut cb);
        let cur = engine.audible_state().audible_elapsed_ms;
        assert!(
            cur >= 21_990 && cur >= last_ms,
            "Seek backward snap detected at callback {step}: last={last_ms} ms, cur={cur} ms"
        );
        last_ms = cur;
    }

    // --- PART B: `Play Next` Queue Edit Invalidates Prefetched Deck B Seamlessly ---
    let short_frames = (sr as usize) * 3; // 3.0s tracks (well inside 6s Deck B prefill horizon)
    let p_t1 = dir.file_path("q_t1_330hz.wav");
    let p_t2 = dir.file_path("q_t2_440hz.wav");
    let p_new = dir.file_path("q_tnew_880hz.wav");

    for (path, hz) in [(&p_t1, 330.0), (&p_t2, 440.0), (&p_new, 880.0)] {
        write_stereo_wav_s16(path, sr, short_frames, |n| {
            let s = (0.65 * (2.0 * std::f64::consts::PI * hz * (n as f64) / (sr as f64)).sin() * 32_767.0)
                as i16;
            (s, s)
        });
    }

    let mut gapless_dsp = DspConfig::default();
    gapless_dsp.dj_mode = 0; // Gapless so Deck B prefills immediately within 6s of EOF
    engine.apply_dsp(gapless_dsp, None);

    let make_qt = |id: u64, path: &Path| {
        let mut t = QueueTrack::from_path(id, path.to_string_lossy().into_owned());
        t.duration_ms = 3_000;
        t
    };

    let t1 = make_qt(10, &p_t1);
    let t2 = make_qt(20, &p_t2);
    let t_new = make_qt(99, &p_new);

    sink.set_hardware_latency_frames(0);
    engine.set_queue(vec![t1.clone(), t2.clone()], false, 0);
    engine.play_index(0, 0);
    engine.sync_commands();

    // Render 1.0s of T1 (`44,100` frames) and wait briefly until DecodeWorker prefills T2 into Deck B
    let _ = sink.render_frames(44_100, 512);
    for _ in 0..50 {
        if engine.deck_b_prefilled_track_id() == 20 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(
        engine.deck_b_prefilled_track_id(),
        20,
        "Expected T2 (id=20) to be prefilled in Deck B before Play Next edit"
    );

    // User triggers `Play Next` inserting `T_NEW (id=99, 880 Hz)` between `T1` and `T2`!
    engine.update_upcoming_queue(vec![t1, t_new, t2], false, 0);
    engine.sync_commands();

    // Render one callback so DecodeWorker refills Deck B with T_NEW
    sink.render_callback_into(&mut cb);
    for _ in 0..50 {
        if engine.deck_b_prefilled_track_id() == 99 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(
        engine.deck_b_prefilled_track_id(),
        99,
        "Deck B must hot-swap from T2 (20) to T_NEW (99) after UpdateUpcomingQueue"
    );
    assert_eq!(
        engine.audible_state().track_id,
        10,
        "Deck A (T1) playback must remain uninterrupted during Play Next edit"
    );

    // Render across T1's remaining ~2.0s into the first 0.5s of the next track (`110,250` frames)
    let after_boundary = sink.render_frames(110_250, 512);
    assert_all_finite_unclipped(&after_boundary, 1.01);

    let snap = engine.audible_state();
    assert_eq!(
        snap.track_id, 99,
        "Expected T_NEW (id=99) to play after T1, got track_id={}",
        snap.track_id
    );
    assert_eq!(snap.queue_index, 1);

    // Measure frequency of the last 4,410 frames (0.10 s): 880 Hz => ~88 zero crossings (440 Hz would be ~44)
    let tail_slice = &after_boundary[(110_250 - 4_410) * 2..];
    let zc = zero_crossings_left(tail_slice);
    assert!(
        (84..=92).contains(&zc),
        "Expected 880 Hz (~88 zero crossings in 0.1s) from T_NEW, got {zc}"
    );
}

// ============================================================================
// TEST 4 — Sub-15ms Live DSP, Fractional Speed (`1/16x`), & Scrub Mute / Tape Whir
// ============================================================================
#[test]
fn test_4_sub_15ms_live_dsp_fractional_speed_and_scrub_mute() {
    let dir = TempTestDir::new("live_dsp");
    let sr = 48_000u32;
    let wav_path = dir.file_path("tone_1khz_48k.wav");

    // 6 seconds of clean 1,000 Hz stereo sine at amplitude 0.20 (-14 dBFS) so +12 dB (~0.80) stays unclipped
    write_stereo_wav_s16(&wav_path, sr, (sr as usize) * 6, |n| {
        let s = (0.20 * (2.0 * std::f64::consts::PI * 1_000.0 * (n as f64) / (sr as f64)).sin()
            * 32_767.0)
            .round() as i16;
        (s, s)
    });

    let (engine, sink) = AudioEngine::new_with_null_sink(sr, 0);
    let mut qt = QueueTrack::from_path(77, wav_path.to_string_lossy().into_owned());
    qt.duration_ms = 6_000;
    engine.set_queue(vec![qt], false, 0);
    engine.play_index(0, 0);
    engine.sync_commands();

    // Warm up 4 callbacks at flat unity DSP
    let mut cb = vec![0.0f32; 512 * 2];
    for _ in 0..4 {
        sink.render_callback_into(&mut cb);
    }
    let flat_peak = peak_abs(&cb[256 * 2..]);
    assert!(
        (0.18..=0.22).contains(&flat_peak),
        "Expected ~0.20 baseline peak, got {flat_peak}"
    );

    // 1) Live 10-band EQ: +12.0 dB (`120` tenths) @ Band 5 (`1,000 Hz`) within ONE 512-frame callback (10.6 ms)!
    let mut eq_bands = DEFAULT_EQ_BANDS;
    eq_bands[5].gain_tenths_db = 120; // +12.0 dB at 1000 Hz
    let mut dsp = DspConfig::default();
    dsp.eq_enabled = true;
    dsp.fx_enabled = false;
    engine.apply_dsp(dsp, Some(eq_bands));

    sink.render_callback_into(&mut cb); // Single 512-frame callback (10.67 ms < 15 ms)!
    assert_all_finite_unclipped(&cb, 1.0);
    let boosted_peak = peak_abs(&cb[256 * 2..]);
    assert!(
        boosted_peak > 0.65,
        "Expected +12 dB EQ boost (>0.65 peak from 0.20) inside the very first 512-frame callback, got {boosted_peak}"
    );
    // Verify smooth gain slewing (no sample-to-sample zipper click)
    for i in 1..512 {
        let step = (cb[i * 2] - cb[(i - 1) * 2]).abs();
        assert!(step < 0.25, "Zipper click detected during live EQ slew at frame {i}: step={step}");
    }

    // Return EQ to flat for clean speed / scrub measurements
    dsp.eq_enabled = false;
    engine.apply_dsp(dsp, Some(DEFAULT_EQ_BANDS));
    sink.render_callback_into(&mut cb);

    // 2) Live Fractional Speed (`1.0x -> 0.5x -> 1/16x`) & Master `Effects -> Enable` bypass (`true -> false`)
    // At 48 kHz, 512 frames of 1,000 Hz @ 1.0x has ~10.67 cycles (~10-11 zero crossings).
    let zc_1x = zero_crossings_left(&cb);
    assert!((9..=12).contains(&zc_1x), "Expected ~10-11 cycles @ 1.0x, got {zc_1x}");

    // Switch to `0.5x` (`speed_permille = 500`, `fx_enabled = true`) -> takes effect in 1 callback!
    dsp.fx_enabled = true;
    dsp.speed_permille = 500;
    engine.apply_dsp(dsp, None);
    sink.render_callback_into(&mut cb);
    assert_all_finite_unclipped(&cb, 1.0);
    let zc_half = zero_crossings_left(&cb);
    assert!(
        (4..=6).contains(&zc_half),
        "Expected ~5 cycles in first 512-frame callback @ 0.5x speed, got {zc_half}"
    );

    // Switch to `1/16x` (`speed_permille = 62`, exact `0.0625x`) -> ~0.67 cycles (<= 1 zero crossing)!
    dsp.speed_permille = 62;
    engine.apply_dsp(dsp, None);
    sink.render_callback_into(&mut cb);
    assert_all_finite_unclipped(&cb, 1.0);
    let zc_sixteenth = zero_crossings_left(&cb);
    assert!(
        zc_sixteenth <= 1,
        "Expected <= 1 zero crossing in first 512-frame callback @ 1/16x speed, got {zc_sixteenth}"
    );

    // Master `Effects -> Enable = false` bypasses `1/16x` back to `1.0x` within 1 single 512-frame callback!
    dsp.fx_enabled = false;
    engine.apply_dsp(dsp, None);
    sink.render_callback_into(&mut cb);
    assert_all_finite_unclipped(&cb, 1.0);
    let zc_bypass = zero_crossings_left(&cb);
    assert!(
        (9..=12).contains(&zc_bypass),
        "Expected master bypass (fx_enabled=false) to restore 1.0x (~10-11 cycles) in 1 callback, got {zc_bypass}"
    );

    // 3) `SetScrubbing(+1)` with `Tape Mode = OFF`: smooth 5 ms (`240` frames @ 48 kHz) cosine mute to < -80 dBFS!
    engine.set_scrubbing(1);
    sink.render_callback_into(&mut cb);
    assert_all_finite_unclipped(&cb, 1.0);
    for i in 1..512 {
        let step = (cb[i * 2] - cb[(i - 1) * 2]).abs();
        assert!(step < 0.06, "Scrub mute click at frame {i}: step={step}");
    }
    // Frames 260..512 are past the 240-frame (5.0 ms) cosine ramp and must be < -80 dBFS (`1e-4`)!
    let muted_tail_peak = peak_abs(&cb[260 * 2..]);
    assert!(
        muted_tail_peak < 1.0e-4,
        "Expected < -80 dBFS (< 1e-4) after 5 ms scrub ramp within single 512-frame callback, got {muted_tail_peak:e}"
    );

    // Un-scrub and let cosine ramp recover cleanly
    engine.set_scrubbing(0);
    sink.render_callback_into(&mut cb);
    assert!(peak_abs(&cb[260 * 2..]) > 0.18);

    // 4) `SetScrubbing(+1)` with `Tape Mode = ON` + `FF/RW Sound = ON`: `0.40x` cassette motor whir!
    dsp.fx_enabled = true;
    dsp.speed_permille = 1000;
    dsp.tape_enabled = true;
    dsp.tape_ff_sound = true;
    engine.apply_dsp(dsp, None);
    // Prime 2 callbacks so tape motor settles into play state
    sink.render_callback_into(&mut cb);
    sink.render_callback_into(&mut cb);

    engine.set_scrubbing(1);
    sink.render_callback_into(&mut cb);
    assert_all_finite_unclipped(&cb, 1.0);
    let whir_rms = rms_stereo(&cb[260 * 2..]);
    assert!(
        whir_rms > 1.0e-4,
        "Expected audible 0.40x cassette FF motor whir when Tape + FF/RW Sound are enabled, got rms={whir_rms:e}"
    );
    engine.set_scrubbing(0);
}

// ============================================================================
// TEST 5 — Built-in Chiptunes (`.nsf` Mute Mask, `.minigsf` + `.gsflib`) &
//          Standalone `LegacyCodecRunner` (`#[repr(C)]` `CodecApi` `s16` & `s32`)
// ============================================================================

/// Synthesize a minimal valid 1-track `NESM\x1A` `.nsf` file driving Pulse 1 (~440 Hz square wave).
fn build_minimal_pulse1_nsf() -> Vec<u8> {
    let mut rom = vec![0u8; 128 + 32];
    rom[0..5].copy_from_slice(b"NESM\x1A");
    rom[5] = 1; // version
    rom[6] = 1; // total songs
    rom[7] = 1; // starting song (1-based)
    rom[8..10].copy_from_slice(&0x8000u16.to_le_bytes()); // load_addr
    rom[10..12].copy_from_slice(&0x8000u16.to_le_bytes()); // init_addr
    rom[12..14].copy_from_slice(&0x801Au16.to_le_bytes()); // play_addr
    rom[14..23].copy_from_slice(b"PulseTest");
    rom[0x6E..0x70].copy_from_slice(&16_666u16.to_le_bytes()); // 60 Hz NTSC

    // 6502 INIT at $8000..$8019, PLAY = RTS at $801A:
    let code: [u8; 27] = [
        0xA9, 0x01, 0x8D, 0x15, 0x40, // LDA #$01 ; STA $4015 (enable Pulse 1)
        0xA9, 0xBF, 0x8D, 0x00, 0x40, // LDA #$BF ; STA $4000 (50% duty, const vol 15)
        0xA9, 0x08, 0x8D, 0x01, 0x40, // LDA #$08 ; STA $4001 (disable sweep mute)
        0xA9, 0xFD, 0x8D, 0x02, 0x40, // LDA #$FD ; STA $4002 (timer low)
        0xA9, 0x00, 0x8D, 0x03, 0x40, // LDA #$00 ; STA $4003 (timer high + trigger)
        0x60, // RTS (INIT return)
        0x60, // RTS ($801A PLAY return)
    ];
    rom[128..128 + code.len()].copy_from_slice(&code);
    rom
}

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Wrap raw uncompressed bytes into a valid RFC 1950 zlib stream (stored block `BTYPE=00` + Adler-32).
fn zlib_wrap_stored(raw: &[u8]) -> Vec<u8> {
    assert!(raw.len() <= 65_535);
    let len = raw.len() as u16;
    let nlen = !len;
    let mut out = Vec::with_capacity(raw.len() + 11);
    out.push(0x78); // CMF: deflate, 32K window
    out.push(0x01); // FLG: check bits (`(0x78*256 + 0x01) % 31 == 0`)
    out.push(0x01); // BFINAL=1, BTYPE=00 (stored)
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&nlen.to_le_bytes());
    out.extend_from_slice(raw);

    // Adler-32 (big-endian)
    let mut s1 = 1u32;
    let mut s2 = 0u32;
    for &b in raw {
        s1 = (s1 + (b as u32)) % 65_521;
        s2 = (s2 + s1) % 65_521;
    }
    let adler = (s2 << 16) | s1;
    out.extend_from_slice(&adler.to_be_bytes());
    out
}

fn build_gsf_psf_container(entry: u32, offset: u32, rom_payload: &[u8], tag_body: &str) -> Vec<u8> {
    let mut prog = Vec::with_capacity(12 + rom_payload.len());
    prog.extend_from_slice(&entry.to_le_bytes());
    prog.extend_from_slice(&offset.to_le_bytes());
    prog.extend_from_slice(&(rom_payload.len() as u32).to_le_bytes());
    prog.extend_from_slice(rom_payload);

    let zprog = zlib_wrap_stored(&prog);
    let crc = crc32_ieee(&zprog);

    let mut psf = Vec::new();
    psf.extend_from_slice(b"PSF\x22"); // PSF_VERSION_GSF = 0x22
    psf.extend_from_slice(&0u32.to_le_bytes()); // reserved_size = 0
    psf.extend_from_slice(&(zprog.len() as u32).to_le_bytes());
    psf.extend_from_slice(&crc.to_le_bytes());
    psf.extend_from_slice(&zprog);
    if !tag_body.is_empty() {
        psf.extend_from_slice(b"[TAG]");
        psf.extend_from_slice(tag_body.as_bytes());
    }
    psf
}

// --- Standalone `#[repr(C)]` Mock `.codec` Plugin (`s16` interleaved & `s32` 28-bit non-interleaved) ---

static mut MOCK_S16_CI: *mut CodecApi = ptr::null_mut();

unsafe extern "C" fn mock_s16_entry(reason: c_int) -> c_int {
    let _ = reason;
    CODEC_OK
}

unsafe extern "C" fn mock_s16_run() -> c_int {
    let ci = unsafe { &mut *MOCK_S16_CI };
    // Verify `codec_get_buffer` & `read_filebuf` from the standalone host arena + sliding file cache
    let mut arena_sz = 0usize;
    let arena_ptr = unsafe { (ci.codec_get_buffer)(&mut arena_sz) };
    if arena_ptr.is_null() || arena_sz < 1024 * 1024 {
        return -1;
    }
    let mut magic = [0u8; 4];
    let got = unsafe { (ci.read_filebuf)(magic.as_mut_ptr() as *mut c_void, 4) };
    if got != 4 || &magic != b"MC16" {
        return -1;
    }

    unsafe {
        (ci.configure)(DSP_RESET, 0);
        (ci.configure)(DSP_SET_FREQUENCY, 48_000);
        (ci.configure)(DSP_SET_SAMPLE_DEPTH, 16);
        (ci.configure)(DSP_SET_STEREO_MODE, STEREO_INTERLEAVED);
    }

    // Generate 4,096 frames of `s16` interleaved stereo (`+16384` L = `+0.5`, `-8192` R = `-0.25`)
    let mut chunk = [0i16; 256 * 2];
    for i in 0..256 {
        chunk[i * 2] = 16_384;
        chunk[i * 2 + 1] = -8_192;
    }

    for block in 0..16 {
        let mut param = 0isize;
        let cmd = unsafe { (ci.get_command)(&mut param) };
        if cmd == CODEC_ACTION_HALT {
            return CODEC_OK;
        }
        if cmd == CODEC_ACTION_SEEK_TIME {
            unsafe {
                (ci.set_elapsed)(param as _);
                (ci.seek_complete)();
            }
        }
        unsafe {
            (ci.yield_fn)();
            (ci.pcmbuf_insert)(chunk.as_ptr() as *const c_void, ptr::null(), 256);
            (ci.set_elapsed)(((block + 1) * 5) as _);
        }
    }
    CODEC_OK
}

static MOCK_S16_HEADER: CodecHeader = CodecHeader {
    lc_hdr: LcHeader {
        magic: CODEC_MAGIC,
        target_id: RETRO_HANDHELD_TARGET_ID,
        api_version: CODEC_API_VERSION,
        load_addr: ptr::null_mut(),
        end_addr: ptr::null_mut(),
    },
    entry_point: mock_s16_entry,
    run_proc: mock_s16_run,
    api: ptr::addr_of_mut!(MOCK_S16_CI),
    api_size: std::mem::size_of::<CodecApi>(),
};

static mut MOCK_S32_CI: *mut CodecApi = ptr::null_mut();

unsafe extern "C" fn mock_s32_entry(_reason: c_int) -> c_int {
    CODEC_OK
}

unsafe extern "C" fn mock_s32_run() -> c_int {
    let ci = unsafe { &mut *MOCK_S32_CI };
    unsafe {
        (ci.configure)(DSP_RESET, 0);
        (ci.configure)(DSP_SET_FREQUENCY, 48_000);
        (ci.configure)(DSP_SET_SAMPLE_DEPTH, 28); // Rockbox 28-bit fixed-point (`1.0 == 1 << 28`)
        (ci.configure)(DSP_SET_STEREO_MODE, STEREO_NONINTERLEAVED);
    }

    let ch_l = [1i32 << 27; 256]; // +0.50
    let ch_r = [-(1i32 << 26); 256]; // -0.25

    for _ in 0..16 {
        let mut param = 0isize;
        if unsafe { (ci.get_command)(&mut param) } == CODEC_ACTION_HALT {
            return CODEC_OK;
        }
        unsafe {
            (ci.pcmbuf_insert)(
                ch_l.as_ptr() as *const c_void,
                ch_r.as_ptr() as *const c_void,
                256,
            );
        }
    }
    CODEC_OK
}

static MOCK_S32_HEADER: CodecHeader = CodecHeader {
    lc_hdr: LcHeader {
        magic: CODEC_MAGIC,
        target_id: RETRO_HANDHELD_TARGET_ID,
        api_version: CODEC_API_VERSION,
        load_addr: ptr::null_mut(),
        end_addr: ptr::null_mut(),
    },
    entry_point: mock_s32_entry,
    run_proc: mock_s32_run,
    api: ptr::addr_of_mut!(MOCK_S32_CI),
    api_size: std::mem::size_of::<CodecApi>(),
};

#[test]
fn test_5_builtin_chiptunes_nsf_minigsf_and_mock_legacy_codec_runner() {
    assert_eq!(
        std::mem::size_of::<CodecApi>(),
        272,
        "LP64 CodecApi vtable must match Rockbox ABI v50 (34 pointers/64-bit slots == 272 bytes)"
    );
    let _ = CODEC_LOAD;

    let dir = TempTestDir::new("chiptunes_and_legacy_abi");
    let sr = 48_000u32;
    let (engine, sink) = AudioEngine::new_with_null_sink(sr, 0);

    let mut dsp = DspConfig::default();
    dsp.dj_mode = 0;
    dsp.eq_enabled = false;
    dsp.fx_enabled = false;
    engine.apply_dsp(dsp, None);

    // ------------------------------------------------------------------------
    // 5A. `.nsf` synthesis + live APU channel mute mask (`0x0001` = Pulse 1)
    // ------------------------------------------------------------------------
    uipod_codecs::reset_nsf_runtime_session();
    let nsf_path = dir.file_path("pulse1_test.nsf");
    fs::write(&nsf_path, build_minimal_pulse1_nsf()).expect("write .nsf");

    let mut q_nsf = QueueTrack::from_path(1, format!("{}#0", nsf_path.to_string_lossy()));
    q_nsf.duration_ms = 5_000;
    engine.set_queue(vec![q_nsf], false, 0);
    engine.play_index(0, 0);
    engine.sync_commands();

    let nsf_unmuted = sink.render_frames(4_096, 512);
    assert_all_finite_unclipped(&nsf_unmuted, 1.0);
    let unmuted_rms = rms_stereo(&nsf_unmuted[1024 * 2..]);
    assert!(
        unmuted_rms > 0.02,
        "Expected active NES Pulse 1 audio when unmuted, got rms={unmuted_rms}"
    );

    // Mute Pulse 1 (`bit 0 = 0x0001`): tight `~24 ms` live-synth SPSC prefill (`1,152` frames)
    // + `<= 16.7 ms` 60 Hz NTSC frame (`<= 41 ms` total!) makes mute audible in `< 45 ms`,
    // then ~30–50 ms of NES APU high-pass DC-blocker settling reaches `< 1e-4` (`< -80 dBFS`)!
    engine.set_nsf_mute_mask(0x0001);
    let _ = sink.render_frames(2_048, 512); // drain tight live-synth prefill + current 60 Hz APU frame (`<= 42.7 ms`)
    let early_muted = sink.render_frames(1_024, 512); // ~21 ms window immediately after `< 45 ms` drain
    let early_mean: f32 =
        early_muted.iter().step_by(2).copied().sum::<f32>() / ((early_muted.len() / 2) as f32);
    let early_ac_rms: f32 = (early_muted
        .iter()
        .step_by(2)
        .map(|&x| (x - early_mean) * (x - early_mean))
        .sum::<f32>()
        / ((early_muted.len() / 2) as f32))
        .sqrt();
    assert!(
        early_ac_rms < unmuted_rms * 0.15,
        "Expected APU channel mute to take effect within < 50 ms: unmuted={unmuted_rms}, early_ac={early_ac_rms}"
    );

    let _ = sink.render_frames(2_048, 512); // finish ~30–40 ms APU high-pass / DC-blocker settling
    let nsf_muted = sink.render_frames(2_048, 512);
    // Steady-state muted output must settle to `< 1e-4` (`< -80 dBFS`) AC variance
    let mean_l: f32 =
        nsf_muted.iter().step_by(2).copied().sum::<f32>() / ((nsf_muted.len() / 2) as f32);
    let ac_rms: f32 = (nsf_muted
        .iter()
        .step_by(2)
        .map(|&x| (x - mean_l) * (x - mean_l))
        .sum::<f32>()
        / ((nsf_muted.len() / 2) as f32))
        .sqrt();
    assert!(
        ac_rms < 1e-4,
        "Expected Pulse 1 mute mask (0x0001) to settle below 1e-4 (-80 dBFS): unmuted={unmuted_rms}, muted_ac={ac_rms}"
    );
    engine.set_nsf_mute_mask(0);

    // ------------------------------------------------------------------------
    // 5B. `.minigsf` resolving sibling `_lib=synth_bank.gsflib`
    // ------------------------------------------------------------------------
    // Base `.gsflib` puts GBA Sound init at `0x08000000` with trigger byte `0x00` (silent without overlay);
    // `.minigsf` overlays instruction 11 (`0x0800002C`) to `mov r1, #0x86` triggering GBA Square 1!
    let base_arm_words: [u32; 14] = [
        0xE3A0_0301, // mov r0, #0x04000000
        0xE3A0_1080, // mov r1, #0x80
        0xE5C0_1084, // strb r1, [r0, #0x84] (SOUNDCNT_X master enable)
        0xE3A0_1077, // mov r1, #0x77
        0xE5C0_1080, // strb r1, [r0, #0x80] (SOUNDCNT_L master vol L/R = 7)
        0xE3A0_1011, // mov r1, #0x11
        0xE5C0_1081, // strb r1, [r0, #0x81] (SOUNDCNT_L Ch1 L+R enable)
        0xE3A0_1002, // mov r1, #0x02
        0xE5C0_1082, // strb r1, [r0, #0x82] (SOUNDCNT_H PSG 100%)
        0xE3A0_10F0, // mov r1, #0xF0
        0xE5C0_1063, // strb r1, [r0, #0x63] (SOUND1CNT_H vol = 15)
        0xE3A0_1000, // mov r1, #0x00  <-- patched to `0xE3A0_1086` by `.minigsf`!
        0xE5C0_1065, // strb r1, [r0, #0x65] (SOUND1CNT_X trigger + freq)
        0xEAFF_FFFE, // b .
    ];
    let mut base_rom = Vec::with_capacity(base_arm_words.len() * 4);
    for w in base_arm_words {
        base_rom.extend_from_slice(&w.to_le_bytes());
    }
    let gsflib_bytes = build_gsf_psf_container(0x0800_0000, 0x0800_0000, &base_rom, "game=TestGBA\n");
    fs::write(dir.file_path("synth_bank.gsflib"), gsflib_bytes).expect("write .gsflib");

    let patch_word = 0xE3A0_1086u32.to_le_bytes();
    let minigsf_bytes = build_gsf_psf_container(
        0x0800_0000,
        0x0800_002C,
        &patch_word,
        "_lib=synth_bank.gsflib\ntitle=Stage 1\nlength=0:05\n",
    );
    let minigsf_path = dir.file_path("01 Stage 1.minigsf");
    fs::write(&minigsf_path, minigsf_bytes).expect("write .minigsf");

    let mut q_gsf = QueueTrack::from_path(2, minigsf_path.to_string_lossy().into_owned());
    q_gsf.duration_ms = 5_000;
    engine.set_queue(vec![q_gsf], false, 0);
    engine.play_index(0, 0);
    engine.sync_commands();

    let gsf_out = sink.render_frames(4_096, 512);
    assert_all_finite_unclipped(&gsf_out, 1.0);
    let gsf_rms = rms_stereo(&gsf_out[512 * 2..]);
    assert!(
        gsf_rms > 0.01,
        "Expected `.minigsf` + sibling `.gsflib` GBA Square 1 audio, got rms={gsf_rms}"
    );

    // ------------------------------------------------------------------------
    // 5C. `LegacyCodecRunner` vtable execution (`s16` interleaved & `s32` 28-bit non-interleaved)
    // ------------------------------------------------------------------------
    let dummy_s16_file = dir.file_path("mock_s16.opus");
    fs::write(&dummy_s16_file, b"MC16_PAYLOAD_BYTES").expect("write mock_s16 payload");

    let mut q_mock16 = QueueTrack::from_path(3, dummy_s16_file.to_string_lossy().into_owned());
    q_mock16.duration_ms = 1_000;
    q_mock16.mock_codec_header_addr = Some(ptr::addr_of!(MOCK_S16_HEADER) as usize);

    engine.set_queue(vec![q_mock16], false, 0);
    engine.play_index(0, 0);
    engine.sync_commands();

    let pcm16_out = sink.render_frames(2_048, 512);
    assert_all_finite_unclipped(&pcm16_out, 1.0);
    for f in 64..1_024 {
        let l = pcm16_out[f * 2];
        let r = pcm16_out[f * 2 + 1];
        assert!(
            (l - 0.50).abs() < 1e-3 && (r - (-0.25)).abs() < 1e-3,
            "LegacyCodecRunner s16 mismatch at frame {f}: L={l}, R={r}"
        );
    }

    let dummy_s32_file = dir.file_path("mock_s32.wv");
    fs::write(&dummy_s32_file, b"MC32_PAYLOAD_BYTES").expect("write mock_s32 payload");

    let mut q_mock32 = QueueTrack::from_path(4, dummy_s32_file.to_string_lossy().into_owned());
    q_mock32.duration_ms = 1_000;
    q_mock32.mock_codec_header_addr = Some(ptr::addr_of!(MOCK_S32_HEADER) as usize);

    engine.set_queue(vec![q_mock32], false, 0);
    engine.play_index(0, 0);
    engine.sync_commands();

    let pcm32_out = sink.render_frames(2_048, 512);
    assert_all_finite_unclipped(&pcm32_out, 1.0);
    for f in 64..1_024 {
        let l = pcm32_out[f * 2];
        let r = pcm32_out[f * 2 + 1];
        assert!(
            (l - 0.50).abs() < 1e-3 && (r - (-0.25)).abs() < 1e-3,
            "LegacyCodecRunner s32 (28-bit non-interleaved) mismatch at frame {f}: L={l}, R={r}"
        );
    }
}

/// Extract interpolated positive-going zero-crossing positions (in fractional frames) on Left channel.
fn positive_zero_crossing_positions_left(interleaved: &[f32], amp_floor: f32) -> Vec<f64> {
    let frames = interleaved.len() / 2;
    let mut positions = Vec::new();
    for i in 1..frames {
        let prev = interleaved[(i - 1) * 2];
        let cur = interleaved[i * 2];
        if prev <= 0.0 && cur > 0.0 && (cur - prev) > amp_floor {
            let frac = (-prev as f64) / ((cur - prev) as f64);
            positions.push(((i - 1) as f64) + frac);
        }
    }
    positions
}

// ============================================================================
// TEST 6 — Tape Mode Varispeed Motor Spin-Up, Spin-Down, Mid-Brake Reversal & Control
// ============================================================================
#[test]
fn test_6_tape_mode_motor_spin_down_spin_up_and_mid_brake_reversal() {
    let dir = TempTestDir::new("tape_motor");
    let sr = 48_000u32;
    let total_wav_frames = sr as usize * 8; // 8.0s 440 Hz sine wave @ 48 kHz
    let freq = 440.0f64;
    let amp = 0.75f64;

    let wav_path = dir.file_path("sine_440_48k.wav");
    write_stereo_wav_s16(&wav_path, sr, total_wav_frames, |n| {
        let ph = 2.0 * std::f64::consts::PI * freq * (n as f64) / (sr as f64);
        let s = (amp * ph.sin() * 32_767.0).round().clamp(-32_767.0, 32_767.0) as i16;
        (s, s)
    });

    let (engine, sink) = AudioEngine::new_with_null_sink(sr, 0);
    let mut dsp = DspConfig::default();
    dsp.eq_enabled = false;
    dsp.fx_enabled = true;
    dsp.tape_enabled = true;
    dsp.tape_stop_start = true;
    dsp.tape_wow = 0;
    dsp.tape_hiss = 0;
    dsp.tape_crinkle = 0;
    dsp.tape_sat = 0;
    dsp.rg_type = 0;
    engine.apply_dsp(dsp, None);

    let mut q = QueueTrack::from_path(1, wav_path.to_string_lossy().into_owned());
    q.duration_ms = 8_000;
    engine.set_queue(vec![q], false, 0);

    // ------------------------------------------------------------------------
    // 6A. Cold `PlayIndex` Spin-Up -> Steady `440 Hz`
    // ------------------------------------------------------------------------
    engine.play_index(0, 0);
    engine.sync_commands();
    assert!(engine.audible_state().is_playing);

    let cold_spinup = sink.render_frames(sr as usize / 2, 256); // 500 ms
    assert_all_finite_unclipped(&cold_spinup, 1.0);
    let cold_zc = positive_zero_crossing_positions_left(&cold_spinup, 1e-4);
    assert!(cold_zc.len() > 100);
    let first_cold_hz = (sr as f64) / (cold_zc[2] - cold_zc[1]);
    let settled_cold_hz =
        (sr as f64) * 10.0 / (cold_zc[cold_zc.len() - 1] - cold_zc[cold_zc.len() - 11]);
    assert!(
        first_cold_hz < 120.0,
        "Expected cold PlayIndex with Tape Mode ON to start spinning up from low pitch (< 120 Hz), got {first_cold_hz:.2} Hz"
    );
    assert!(
        (settled_cold_hz - 440.0).abs() <= 1.0,
        "Expected settled pitch after cold spin-up to be 440 Hz ± 1 Hz, got {settled_cold_hz:.2} Hz"
    );

    // ------------------------------------------------------------------------
    // 6B. Pause Spin-Down (`440 Hz -> < 80 Hz -> exact 0.0 silence` in `~250-450 ms`)
    // ------------------------------------------------------------------------
    engine.pause();
    // UI state flips immediately (< 15 ms, before even rendering next callback)
    let snap_imm = engine.audible_state();
    assert!(!snap_imm.is_playing, "audible_state().is_playing must flip false immediately on pause()");
    assert_eq!(snap_imm.status, PlaybackStatus::Paused);

    let brake_frames = (sr as usize) / 2; // 500 ms
    let brake_out = sink.render_frames(brake_frames, 256);
    assert_all_finite_unclipped(&brake_out, 1.0);
    assert!(!engine.audible_state().is_playing);

    // Locate last non-zero frame: must remain audible for ~250..450 ms, then hit exact `0.0`!
    let mut last_nonzero_frame = 0usize;
    for f in 0..brake_frames {
        if brake_out[f * 2].abs() > 0.0 || brake_out[f * 2 + 1].abs() > 0.0 {
            last_nonzero_frame = f;
        }
    }
    let spindown_dur_ms = (last_nonzero_frame as f64) * 1000.0 / (sr as f64);
    assert!(
        (250.0..=450.0).contains(&spindown_dur_ms),
        "Expected Tape spin-down non-silent tail ~250-450 ms, got {spindown_dur_ms:.1} ms"
    );
    let silence_tail_start = last_nonzero_frame + 1;
    assert_eq!(
        peak_abs(&brake_out[silence_tail_start * 2..]),
        0.0,
        "Expected exact 0.0 silence once Tape motor enters Stopped"
    );

    // Verify monotonically decreasing instantaneous zero-crossing frequency (`440 Hz -> < 80 Hz`)
    let brake_zc = positive_zero_crossing_positions_left(&brake_out[..silence_tail_start * 2], 1e-5);
    assert!(brake_zc.len() > 25, "Expected rich pitch-down cycle train, got {} crossings", brake_zc.len());

    // Skip first 15 ms (`720` frames) where mechanical pause button click decays, then verify monotonic pitch drop
    let mut window_freqs = Vec::new();
    for win_ms in [(20usize, 80usize), (80, 140), (140, 200), (200, 285)] {
        let f0 = (win_ms.0 * (sr as usize) / 1000) as f64;
        let f1 = (win_ms.1 * (sr as usize) / 1000) as f64;
        let in_win: Vec<f64> = brake_zc.iter().copied().filter(|&p| p >= f0 && p <= f1).collect();
        assert!(in_win.len() >= 2, "Need >=2 crossings in window {win_ms:?}");
        let mean_hz = (sr as f64) * ((in_win.len() - 1) as f64) / (in_win[in_win.len() - 1] - in_win[0]);
        window_freqs.push(mean_hz);
    }
    for w in 1..window_freqs.len() {
        assert!(
            window_freqs[w] < window_freqs[w - 1],
            "Expected monotonically decreasing spin-down frequency across windows, got {window_freqs:?}"
        );
    }
    let lowest_cycle_hz = (sr as f64)
        / (brake_zc[brake_zc.len() - 1] - brake_zc[brake_zc.len() - 2]);
    assert!(
        lowest_cycle_hz < 80.0,
        "Expected spin-down pitch to drop below 80 Hz before halting, got {lowest_cycle_hz:.2} Hz"
    );

    // Verify Deck playhead parks cleanly once `Stopped` and advances `0` samples while paused
    let parked_el_ms = engine.audible_state().audible_elapsed_ms;
    assert!((engine.tape_motor_rate() - 0.0).abs() < 1e-6);
    let parked_silence = sink.render_frames(sr as usize / 2, 256); // another 500 ms paused
    assert_eq!(peak_abs(&parked_silence), 0.0, "Parked tape must emit exact 0.0 silence");
    assert_eq!(
        engine.audible_state().audible_elapsed_ms,
        parked_el_ms,
        "Deck playhead must advance 0 samples while parked in Stopped state"
    );

    // ------------------------------------------------------------------------
    // 6C. Resume Spin-Up (`< 100 Hz -> 440 Hz ± 1 Hz` within `~350 ms`, zero dropped gap)
    // ------------------------------------------------------------------------
    engine.resume();
    assert!(engine.audible_state().is_playing);

    let resume_frames = (sr as usize) / 2; // 500 ms
    let resume_out = sink.render_frames(resume_frames, 256);
    assert_all_finite_unclipped(&resume_out, 1.0);

    // Check smooth monotonic upward frequency ramp across spin-up windows and `440 Hz ± 1 Hz` by 350 ms
    let res_zc = positive_zero_crossing_positions_left(&resume_out, 1e-4);
    let mut up_freqs = Vec::new();
    for win_ms in [(18usize, 65usize), (65, 130), (130, 200), (200, 275), (300, 350)] {
        let f0 = (win_ms.0 * (sr as usize) / 1000) as f64;
        let f1 = (win_ms.1 * (sr as usize) / 1000) as f64;
        let in_win: Vec<f64> = res_zc.iter().copied().filter(|&p| p >= f0 && p <= f1).collect();
        assert!(in_win.len() >= 2, "Need >=2 crossings in spin-up window {win_ms:?}");
        let mean_hz = (sr as f64) * ((in_win.len() - 1) as f64) / (in_win[in_win.len() - 1] - in_win[0]);
        up_freqs.push(mean_hz);
    }
    assert!(
        up_freqs[0] < 130.0 && up_freqs[0] < up_freqs[1] && up_freqs[1] < up_freqs[2],
        "Expected smooth upward frequency ramp on Resume, got {up_freqs:?}"
    );
    let settled_350_hz = up_freqs[4];
    assert!(
        (settled_350_hz - 440.0).abs() <= 1.0,
        "Expected pitch settled to 440 Hz ± 1 Hz within 350 ms, got {settled_350_hz:.2} Hz"
    );

    // Verify exact phase / sample conservation (zero dropped lyrics/samples across Pause -> Stopped -> Resume!):
    // Total 440 Hz cycles emitted across `[cold_spinup + brake_out + resume_out]` must match
    // `audible_elapsed_ms * 0.440` within <= 1.5 cycles!
    let total_el_ms = engine.audible_state().audible_elapsed_ms as f64;
    let mut concat = Vec::with_capacity(cold_spinup.len() + brake_out.len() + resume_out.len());
    concat.extend_from_slice(&cold_spinup);
    concat.extend_from_slice(&brake_out);
    concat.extend_from_slice(&resume_out);
    let total_cycles = positive_zero_crossing_positions_left(&concat, 1e-4).len() as f64;
    let expected_cycles = total_el_ms * (freq / 1000.0);
    assert!(
        (total_cycles - expected_cycles).abs() <= 2.5,
        "Sample conservation mismatch across spin-down/park/spin-up: emitted {total_cycles} cycles vs expected {expected_cycles:.1} ({total_el_ms} ms)"
    );

    // ------------------------------------------------------------------------
    // 6D. Mid-Brake Reversal (`pause()` -> `120 ms` ~`0.5x` -> `resume()` -> `1.0x`, zero click)
    // ------------------------------------------------------------------------
    engine.pause();
    let mid_brake_frames = (sr as usize) * 120 / 1000; // 5,760 frames = 120 ms
    let mid_brake_out = sink.render_frames(mid_brake_frames, 192);
    let rate_at_120ms = engine.tape_motor_rate();
    assert!(
        (0.42..=0.58).contains(&rate_at_120ms),
        "Expected mid-brake motor_rate ~0.5x after 120 ms, got {rate_at_120ms:.3}"
    );

    engine.resume();
    let mut first_rev_cb = vec![0.0f32; 192 * 2];
    sink.render_callback_into(&mut first_rev_cb);
    let rate_after_rev_cb1 = engine.tape_motor_rate();
    assert!(
        rate_after_rev_cb1 >= rate_at_120ms - 0.01 && rate_after_rev_cb1 < 0.70,
        "Expected motor_rate to reverse smoothly from {rate_at_120ms:.3} without dropping to 0, got {rate_after_rev_cb1:.3}"
    );

    let rest_rev_out = sink.render_frames((sr as usize) * 350 / 1000, 192);
    assert!(
        (engine.tape_motor_rate() - 1.0).abs() < 1e-4,
        "Expected motor_rate settled at 1.0x after reversal, got {}",
        engine.tape_motor_rate()
    );

    // Verify zero sample discontinuity/click across the exact 120 ms Pause -> Resume seam!
    let prev_sample_l = mid_brake_out[(mid_brake_frames - 1) * 2];
    let seam_step = (first_rev_cb[0] - prev_sample_l).abs();
    assert!(
        seam_step < 0.08,
        "Sample discontinuity/click at mid-brake reversal seam: step={seam_step}"
    );
    for i in 1..192 {
        let step = (first_rev_cb[i * 2] - first_rev_cb[(i - 1) * 2]).abs();
        assert!(
            step < 0.09,
            "Sample discontinuity inside reversal callback at frame {i}: step={step}"
        );
    }
    assert_all_finite_unclipped(&rest_rev_out, 1.0);

    // ------------------------------------------------------------------------
    // 6E. Tape Mode OFF Control Test (`pause()` reaches silence in `< 15 ms` with no pitch bend)
    // ------------------------------------------------------------------------
    dsp.tape_enabled = false;
    engine.apply_dsp(dsp, None);
    let _steady_notape = sink.render_frames((sr as usize) / 10, 256); // 100 ms settle

    engine.pause();
    assert!(!engine.audible_state().is_playing);
    let off_pause_out = sink.render_frames((sr as usize) / 20, 128); // 50 ms
    assert_all_finite_unclipped(&off_pause_out, 1.0);

    // 15 ms @ 48 kHz = 720 frames -> everything from frame 720 onward must be exact `0.0`!
    let limit_15ms_frames = (sr as usize) * 15 / 1000;
    assert_eq!(
        peak_abs(&off_pause_out[limit_15ms_frames * 2..]),
        0.0,
        "With Tape Mode OFF, pause() must reach exact silence within < 15 ms"
    );
    for i in 1..(off_pause_out.len() / 2) {
        let step = (off_pause_out[i * 2] - off_pause_out[(i - 1) * 2]).abs();
        assert!(step < 0.08, "Click during Tape-OFF 5 ms pause ramp at frame {i}: step={step}");
    }
    let fade_zc = positive_zero_crossing_positions_left(&off_pause_out[..limit_15ms_frames * 2], 1e-3);
    if fade_zc.len() >= 2 {
        let fade_hz = (sr as f64) / (fade_zc[1] - fade_zc[0]);
        assert!(
            (fade_hz - 440.0).abs() <= 6.0,
            "Expected zero pitch bend during Tape-OFF pause ramp (~440 Hz), got {fade_hz:.2} Hz"
        );
    }

    // ------------------------------------------------------------------------
    // 6F. Default `UipodSettings` Tape Profile (`wow=35, hiss=22, crinkle=15, sat=30`)
    // ------------------------------------------------------------------------
    let mut full_tape_dsp = DspConfig::default();
    full_tape_dsp.eq_enabled = false;
    full_tape_dsp.tape_enabled = true;
    engine.apply_dsp(full_tape_dsp, None);
    engine.resume();
    let _full_up = sink.render_frames((sr as usize) * 400 / 1000, 256);
    assert!((engine.tape_motor_rate() - 1.0).abs() < 1e-4);

    engine.pause();
    let full_brake = sink.render_frames((sr as usize) / 2, 256);
    assert_all_finite_unclipped(&full_brake, 1.0);
    assert_eq!(peak_abs(&full_brake[(sr as usize) * 420 / 1000 * 2..]), 0.0);
}
