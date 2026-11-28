//! Safe Rust <-> C Audio/DSP/Hardware/Video FFI bridge and all 30 `uipod_rs_host_*` callbacks.
//!
//! Strict Re-entrancy Rule:
//! All shared queue, remote-catalog, chapter, and HUD/toast state lives in `SharedBridgeState`
//! (`OnceLock<Mutex<SharedBridgeState>>` + lock-free atomics). Every Rust -> C call into
//! `uipod_legacy_*` MUST execute with zero `MutexGuard` held so re-entrant C -> Rust callbacks
//! inside `yield()` / `audio_play()` never deadlock or alias `&mut SdlNativeHost`.

#[cfg_attr(
    any(test, not(any(target_os = "linux", target_os = "android"))),
    allow(unused_imports)
)]
use std::ffi::{c_char, c_int, c_ulong, c_void, CStr, CString};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use uipod_core::{
    extract_m4b_chapters_from_reader, parse_cuesheet_bytes, ChapterTrack, TrackItem, UipodSettings,
};
use uipod_jellyfin::{
    tp_jellyfin_ensure_audio_cached, tp_jellyfin_is_audio_track_path, tp_jellyfin_prefetch_audio,
    tp_jellyfin_take_prefetch_done,
};
use uipod_lastfm::{tp_lastfm_on_track_finish, tp_lastfm_on_track_start};
use uipod_library::{JellyfinCatalog, LibraryCoordinator, MergedCatalogView, NavidromeCatalog};
use uipod_listenbrainz::{tp_listenbrainz_on_track_finish, tp_listenbrainz_on_track_start};
use uipod_navidrome::{
    tp_navidrome_enqueue_prefetch3, tp_navidrome_ensure_track_cached, tp_navidrome_is_track_path,
    tp_navidrome_notify_track_played, tp_navidrome_notify_track_start,
    tp_navidrome_take_prefetch_done,
};
use uipod_plugin_sdk::{PluginDjTelemetry, PluginLiveTelemetry, PluginTrackAnalysis};

pub const EQ_NUM_BANDS: usize = 10;
pub const RETROHH_VIDEO_MAX_CHAPTERS: usize = 99;
pub const RETROHH_VIDEO_MAX_TRACKS: usize = 16;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct UipodLegacyDspParams {
    pub volume_ddb: i32,
    pub volume_limit_ddb: i32,
    pub balance_pct: i32,
    pub channels_idx: i32,
    pub crossfeed_idx: i32,
    pub eq_enabled: bool,
    pub eq_precut_tenths_db: i32,
    pub eq_cutoff_hz: [i32; EQ_NUM_BANDS],
    pub eq_q_tenths: [i32; EQ_NUM_BANDS],
    pub eq_gain_tenths_db: [i32; EQ_NUM_BANDS],
    pub rg_type: i32,
    pub rg_noclip: bool,
    pub rg_preamp_tenths_db: i32,
    pub crossfade_mode: i32,
    pub crossfade_in_sec: i32,
    pub crossfade_out_sec: i32,
    pub dj_transition_len: i32,
    pub dj_max_stretch: i32,
    pub dj_keep_gapless: bool,
    pub dj_quick_cut: bool,
    pub repeat_mode: i32,
    pub shuffle_enabled: bool,
    pub cuesheet_enabled: bool,
    pub direct_dac_hw0: bool,
    pub hp35_low_shelf: i32,
    pub menu_click_mode: i32,
    pub tape_enabled: bool,
    pub tape_wow: i32,
    pub tape_hiss: i32,
    pub tape_crinkle: i32,
    pub tape_sat: i32,
    pub tape_hf_rolloff: i32,
    pub tape_stop_start: bool,
    pub tape_ff_sound: bool,
    pub reverb_enabled: bool,
    pub reverb_size: i32,
    pub reverb_damp: i32,
    pub reverb_predelay_ms: i32,
    pub reverb_width: i32,
    pub reverb_mix: i32,
    pub delay_enabled: bool,
    pub delay_time_ms: i32,
    pub delay_feedback: i32,
    pub delay_tone: i32,
    pub delay_pingpong: bool,
    pub delay_mix: i32,
    pub chorus_enabled: bool,
    pub chorus_rate: i32,
    pub chorus_depth: i32,
    pub chorus_mix: i32,
    pub flanger_enabled: bool,
    pub flanger_rate: i32,
    pub flanger_depth: i32,
    pub flanger_feedback: i32,
    pub flanger_mix: i32,
    pub speed_pct: i32,
    pub is_ukrainian: bool,
}

impl UipodLegacyDspParams {
    pub fn from_settings(s: &UipodSettings, shuffle_enabled: bool) -> Self {
        let d = &s.dsp;
        let fx_on = d.fx_enabled;
        let mut cutoff = [0i32; EQ_NUM_BANDS];
        let mut q = [0i32; EQ_NUM_BANDS];
        let mut gain = [0i32; EQ_NUM_BANDS];
        for i in 0..EQ_NUM_BANDS {
            cutoff[i] = s.eq_bands[i].cutoff_hz;
            q[i] = s.eq_bands[i].q_tenths;
            gain[i] = d.eq_bands_tenths_db[i] as i32;
        }
        // UIPod `rg_type`: 0=Off, 1=Track, 2=Album, 3=Shuffle
        // Rockbox `replaygain_types`: 0=Track, 1=Album, 2=Shuffle, 3=Off
        let rb_rg_type = match d.rg_type {
            1 => 0,
            2 => 1,
            3 => 2,
            _ => 3,
        };
        let crossfade_mode = match d.dj_mode {
            1 => 1, // Classic
            2 => 2, // DjVinyl
            3 => 3, // DjMasterTempo
            _ => 0, // Off
        };
        let speed_permille = if fx_on {
            (d.speed_permille as i32).clamp(62, 1500)
        } else {
            1000
        };
        Self {
            volume_ddb: s.volume_ddb,
            volume_limit_ddb: s.volume_limit_ddb,
            balance_pct: d.balance_pct as i32,
            channels_idx: d.channels_idx as i32,
            crossfeed_idx: d.crossfeed_idx as i32,
            eq_enabled: d.eq_enabled && !d.eq_bypass,
            eq_precut_tenths_db: -(d.eq_preamp_tenths_db as i32),
            eq_cutoff_hz: cutoff,
            eq_q_tenths: q,
            eq_gain_tenths_db: gain,
            rg_type: rb_rg_type,
            rg_noclip: d.rg_noclip,
            rg_preamp_tenths_db: (d.rg_preamp_db as i32) * 10,
            crossfade_mode,
            crossfade_in_sec: s.crossfade_fade_in_sec as i32,
            crossfade_out_sec: s.crossfade_fade_out_sec as i32,
            dj_transition_len: d.dj_length as i32,
            dj_max_stretch: d.dj_max_stretch as i32,
            dj_keep_gapless: d.dj_keep_gapless,
            dj_quick_cut: d.dj_quick_cut,
            repeat_mode: s.repeat_mode as i32,
            shuffle_enabled,
            cuesheet_enabled: true,
            direct_dac_hw0: d.direct_dac_hw0,
            hp35_low_shelf: d.hp35_low_shelf as i32,
            menu_click_mode: i32::from(d.menu_click),
            tape_enabled: fx_on && d.tape_enabled,
            tape_wow: d.tape_wow as i32,
            tape_hiss: d.tape_hiss as i32,
            tape_crinkle: d.tape_crinkle as i32,
            tape_sat: d.tape_sat as i32,
            tape_hf_rolloff: d.tape_hf_rolloff as i32,
            tape_stop_start: d.tape_stop_start,
            tape_ff_sound: d.tape_ff_sound,
            reverb_enabled: fx_on && d.reverb_enabled,
            reverb_size: d.reverb_size as i32,
            reverb_damp: d.reverb_damp as i32,
            reverb_predelay_ms: d.reverb_predelay_ms as i32,
            reverb_width: d.reverb_width as i32,
            reverb_mix: d.reverb_mix as i32,
            delay_enabled: fx_on && d.delay_enabled,
            delay_time_ms: d.delay_time_ms as i32,
            delay_feedback: d.delay_feedback as i32,
            delay_tone: d.delay_tone as i32,
            delay_pingpong: d.delay_pingpong,
            delay_mix: d.delay_mix as i32,
            chorus_enabled: fx_on && d.chorus_enabled,
            chorus_rate: d.chorus_rate as i32,
            chorus_depth: d.chorus_depth as i32,
            chorus_mix: d.chorus_mix as i32,
            flanger_enabled: fx_on && d.flanger_enabled,
            flanger_rate: d.flanger_rate as i32,
            flanger_depth: d.flanger_depth as i32,
            flanger_feedback: d.flanger_feedback as i32,
            flanger_mix: d.flanger_mix as i32,
            speed_pct: speed_permille,
            is_ukrainian: s.lang.is_uk(),
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct UipodLegacyTrackStatus {
    pub status_flags: u32,
    pub elapsed_ms: u32,
    pub length_ms: u32,
    pub sample_rate_hz: u32,
    pub bitrate_kbps: u32,
    pub codec_id: i32,
    pub seek_gen: u32,
    pub dj_active: u8,
    pub dj_mix_kind: u8,
    pub dj_bass_swap_flash: u8,
    pub _pad_dj: u8,
    pub dj_progress: f32,
    pub dj_bpm_a: f32,
    pub dj_bpm_b: f32,
    pub path: [c_char; 512],
    pub title: [c_char; 256],
    pub artist: [c_char; 256],
    pub album: [c_char; 256],
    pub codec_name: [c_char; 32],
}

impl Default for UipodLegacyTrackStatus {
    fn default() -> Self {
        Self {
            status_flags: 0,
            elapsed_ms: 0,
            length_ms: 0,
            sample_rate_hz: 44_100,
            bitrate_kbps: 0,
            codec_id: 0,
            seek_gen: 0,
            dj_active: 0,
            dj_mix_kind: 0,
            dj_bass_swap_flash: 0,
            _pad_dj: 0,
            dj_progress: 0.0,
            dj_bpm_a: 0.0,
            dj_bpm_b: 0.0,
            path: [0; 512],
            title: [0; 256],
            artist: [0; 256],
            album: [0; 256],
            codec_name: [0; 32],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CueTrackInfoC {
    pub title: [c_char; 256],
    pub performer: [c_char; 256],
    pub songwriter: [c_char; 256],
    pub offset: c_ulong,
}

#[repr(C)]
pub struct CuesheetC {
    pub path: [c_char; 512],
    pub file: [c_char; 512],
    pub title: [c_char; 256],
    pub performer: [c_char; 256],
    pub songwriter: [c_char; 256],
    pub track_count: c_int,
    pub curr_track_idx: c_int,
    pub curr_track: *mut CueTrackInfoC,
    pub tracks: [CueTrackInfoC; 128],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct RetrohhVideoTrack {
    pub stream_index: c_int,
    pub label: [c_char; 48],
    pub external: bool,
    pub ext_path: [c_char; 256],
}

impl Default for RetrohhVideoTrack {
    fn default() -> Self {
        Self {
            stream_index: -1,
            label: [0; 48],
            external: false,
            ext_path: [0; 256],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct RetrohhVideoInfo {
    pub hevc: bool,
    pub width: c_int,
    pub height: c_int,
    pub ratio_num: c_int,
    pub ratio_den: c_int,
    pub chapter_ms: [c_int; RETROHH_VIDEO_MAX_CHAPTERS],
    pub chapters: c_int,
    pub audio_tracks: [RetrohhVideoTrack; RETROHH_VIDEO_MAX_TRACKS],
    pub audio_count: c_int,
    pub sub_tracks: [RetrohhVideoTrack; RETROHH_VIDEO_MAX_TRACKS],
    pub sub_count: c_int,
}

impl Default for RetrohhVideoInfo {
    fn default() -> Self {
        Self {
            hevc: false,
            width: 0,
            height: 0,
            ratio_num: 0,
            ratio_den: 0,
            chapter_ms: [0; RETROHH_VIDEO_MAX_CHAPTERS],
            chapters: 0,
            audio_tracks: [RetrohhVideoTrack::default(); RETROHH_VIDEO_MAX_TRACKS],
            audio_count: 0,
            sub_tracks: [RetrohhVideoTrack::default(); RETROHH_VIDEO_MAX_TRACKS],
            sub_count: 0,
        }
    }
}

// ============================================================================
// Platform-Gated Native C Audio/Hardware/DJ/Intel Bindings vs. Host Test Stubs
// ============================================================================

#[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
mod raw_c {
    use super::*;

    extern "C" {
        pub fn uipod_legacy_audio_init(argc: c_int, argv: *mut *mut c_char);
        pub fn uipod_legacy_audio_shutdown();
        pub fn uipod_legacy_audio_pump(budget_us: u32);
        pub fn uipod_legacy_audio_play_current(start_elapsed_ms: u32) -> bool;
        pub fn uipod_legacy_audio_pause();
        pub fn uipod_legacy_audio_resume();
        pub fn uipod_legacy_audio_stop();
        pub fn uipod_legacy_audio_next();
        pub fn uipod_legacy_audio_prev();
        pub fn uipod_legacy_audio_seek_ms(target_ms: u32);
        pub fn uipod_legacy_audio_invalidate_lookahead();
        #[allow(dead_code)]
        pub fn uipod_legacy_audio_set_ff_rewind_motor(active: bool);
        pub fn uipod_legacy_audio_set_ff_rewind_dir(dir: c_int);
        pub fn uipod_legacy_audio_trigger_click();
        pub fn uipod_legacy_audio_is_manual_skip() -> bool;
        pub fn uipod_legacy_audio_status() -> u32;
        pub fn uipod_legacy_audio_get_track_status(out: *mut UipodLegacyTrackStatus) -> bool;
        pub fn uipod_legacy_audio_read_viz_pcm(
            ahead_ms: u32,
            out_stereo: *mut i16,
            max_frames: usize,
        ) -> usize;
        pub fn uipod_legacy_audio_apply_dsp(params: *const UipodLegacyDspParams);
        pub fn uipod_legacy_audio_set_volume_ddb(ddb: i32);
        pub fn uipod_legacy_audio_set_background_mode(headless: bool);
        pub fn uipod_legacy_audio_adjust_bg_trim_ddb(delta_ddb: i32);
        pub fn uipod_legacy_audio_get_sink_kind() -> i32;
        pub fn uipod_legacy_audio_set_hp35_jack(inserted: bool);
        pub fn uipod_legacy_audio_notify_nextui_settings_changed();
        pub fn uipod_legacy_midi_set_soundfont(sf2_path: *const c_char) -> bool;

        pub fn uipod_legacy_hw_set_brightness(step_1_to_17: c_int);
        pub fn uipod_legacy_hw_backlight_on();
        pub fn uipod_legacy_hw_backlight_off();
        pub fn uipod_legacy_hw_complete_wake();
        pub fn uipod_legacy_hw_take_woke_flag() -> bool;
        pub fn uipod_legacy_hw_is_panel_dark() -> bool;
        pub fn uipod_legacy_hw_battery_percent() -> c_int;
        pub fn uipod_legacy_hw_is_charging() -> bool;
        pub fn uipod_legacy_hw_usb_host_connected() -> bool;
        pub fn uipod_legacy_hw_cpu_get_khz() -> c_int;
        pub fn uipod_legacy_hw_cpu_set_khz(khz: c_int);
        pub fn uipod_legacy_hw_cpu_hold_dynamic(hold: bool);
        pub fn uipod_legacy_hw_charge_limit_hidden() -> bool;
        pub fn uipod_legacy_hw_charge_limit_get() -> c_int;
        pub fn uipod_legacy_hw_charge_limit_cycle(dir: c_int);
        pub fn uipod_legacy_hw_deep_sleep();
        pub fn uipod_legacy_hw_safe_poweroff();

        pub fn uipod_legacy_video_probe(path: *const c_char, out_info: *mut c_void) -> bool;
        pub fn uipod_legacy_video_start(path_or_url: *const c_char, start_ms: c_int) -> bool;
        pub fn uipod_legacy_video_stop();
        pub fn uipod_legacy_video_running() -> bool;
        pub fn uipod_legacy_video_status(
            pos_ms: *mut c_int,
            dur_ms: *mut c_int,
            playing: *mut bool,
        ) -> bool;
        pub fn uipod_legacy_video_pause(paused: bool);
        pub fn uipod_legacy_video_seek(pos_ms: c_int);
        pub fn uipod_legacy_video_set_aspect(info: *const c_void, aspect: c_int);
        pub fn uipod_legacy_video_set_audio_track(track_ordinal: c_int) -> bool;
        pub fn uipod_legacy_video_extract_srt(
            video_path: *const c_char,
            sub_ordinal: c_int,
            info: *const c_void,
            out_srt: *mut c_char,
            cap: usize,
        ) -> bool;
        #[allow(dead_code)]
        pub fn uipod_legacy_video_get_overlay(out_overlay_rows: *mut c_int) -> bool;

        // `uipod_dj.h`
        pub fn uipod_dj_note_skip_delta(toskip: c_int);
        pub fn uipod_dj_manual_session_acquire() -> bool;
        pub fn uipod_dj_manual_session_release();
        pub fn uipod_dj_manual_deck_load(
            deck: u8,
            path: *const c_char,
            start_paused: bool,
        ) -> bool;
        pub fn uipod_dj_manual_deck_set_playing(deck: u8, playing: bool, quantize: bool);
        pub fn uipod_dj_manual_deck_cue(deck: u8, cue_action: u8);
        pub fn uipod_dj_manual_deck_seek_beats(deck: u8, delta_beats: i32);
        pub fn uipod_dj_manual_set_crossfader(position: f32, bass_swap_enabled: bool);
        pub fn uipod_dj_manual_deck_set_tempo(
            deck: u8,
            target_bpm_ratio: f32,
            tempo_mode: u8,
            momentary_bend: f32,
        );
        pub fn uipod_dj_manual_deck_set_sync(deck: u8, enabled: bool);
        pub fn uipod_dj_manual_deck_set_loop(deck: u8, loop_beats: u8);
        pub fn uipod_dj_manual_deck_set_filter(deck: u8, filter_value: f32);
        pub fn uipod_dj_manual_get_telemetry(out: *mut PluginDjTelemetry) -> bool;
        pub fn uipod_dj_source_track_count(source_kind: u8) -> usize;
        pub fn uipod_dj_source_track_at(
            source_kind: u8,
            index: usize,
            path_out: *mut c_char,
            path_cap: usize,
            artist_out: *mut c_char,
            artist_cap: usize,
            title_out: *mut c_char,
            title_cap: usize,
            duration_ms_out: *mut u32,
        ) -> bool;

        // `uipod_track_intel.h`
        pub fn uipod_track_intel_ensure_for_plugin(plugin_id: *const c_char);
        pub fn uipod_track_intel_tick_live();
        pub fn uipod_track_intel_get_analysis(out: *mut PluginTrackAnalysis) -> bool;
        pub fn uipod_track_intel_get_live(out: *mut PluginLiveTelemetry) -> bool;
    }
}

#[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
mod stub_c {
    use super::*;

    pub struct StubDjSession {
        pub mixer: uipod_dj::DualDeckMixer,
        pub deck_a_track: Option<TrackItem>,
        pub deck_b_track: Option<TrackItem>,
        pub downstream_frames: usize,
        pub dj_last_pcmbuf_frame: u64,
        pub speaker_pcmbuf_frame: u64,
        pub scrub_captured_deck_b: Option<bool>,
    }

    impl Default for StubDjSession {
        fn default() -> Self {
            Self {
                mixer: uipod_dj::DualDeckMixer::new(44_100),
                deck_a_track: None,
                deck_b_track: None,
                downstream_frames: 0,
                dj_last_pcmbuf_frame: 0,
                speaker_pcmbuf_frame: 0,
                scrub_captured_deck_b: None,
            }
        }
    }

    #[derive(Default)]
    pub struct StubHwAudio {
        pub status_flags: u32,
        pub elapsed_ms: u32,
        pub seek_gen: u32,
        pub scrub_dir: i8,
        pub manual_skip: bool,
        pub audible_track: Option<TrackItem>,
        pub prefilled_next_uri: Option<String>,
        pub dj: StubDjSession,
        pub volume_ddb: i32,
        pub bg_trim_ddb: i32,
        pub brightness_step: i32,
        pub panel_dark: bool,
        pub cpu_khz: i32,
        pub charge_limit: i32,
        pub video_running: bool,
        pub video_paused: bool,
        pub video_pos_ms: i32,
        pub video_dur_ms: i32,
        pub manual_dj_acquired: bool,
        pub backlight_on_writes: u64,
        pub hw_poll_reads: u64,
    }

    pub fn stub_state() -> &'static Mutex<StubHwAudio> {
        static STUB: OnceLock<Mutex<StubHwAudio>> = OnceLock::new();
        STUB.get_or_init(|| {
            Mutex::new(StubHwAudio {
                brightness_step: 12,
                charge_limit: 80,
                video_dur_ms: 120_000,
                ..Default::default()
            })
        })
    }
}

// ---- Safe Rust Wrappers around `raw_c` / `stub_c` ----

pub unsafe fn c_audio_init(argc: c_int, argv: *mut *mut c_char) {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_audio_init(argc, argv);
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        let _ = (argc, argv);
    }
}

pub fn c_audio_shutdown() {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_audio_shutdown();
    }
}

pub fn c_audio_pump(budget_us: u32) {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_audio_pump(budget_us);
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        let _ = budget_us;
    }
}

pub fn c_audio_play_current(start_elapsed_ms: u32) -> bool {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_audio_play_current(start_elapsed_ms)
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        let cur_track = with_bridge(|b| b.current_track().cloned());
        if let Some(trk) = cur_track {
            if let Ok(mut s) = stub_c::stub_state().lock() {
                s.status_flags = 1;
                s.elapsed_ms = start_elapsed_ms;
                s.scrub_dir = 0;
                s.audible_track = Some(trk);
                s.prefilled_next_uri = None;
                s.dj.mixer.reset();
                s.dj.deck_a_track = None;
                s.dj.deck_b_track = None;
                s.dj.downstream_frames = 0;
                s.dj.dj_last_pcmbuf_frame = 0;
                s.dj.speaker_pcmbuf_frame = 0;
                s.dj.scrub_captured_deck_b = None;
            }
            true
        } else {
            false
        }
    }
}

pub fn c_audio_pause() {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_audio_pause();
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    if let Ok(mut s) = stub_c::stub_state().lock() {
        if (s.status_flags & 1) != 0 {
            s.status_flags = 3;
        }
    }
}

pub fn c_audio_resume() {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_audio_resume();
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    if let Ok(mut s) = stub_c::stub_state().lock() {
        if (s.status_flags & 1) != 0 {
            s.status_flags = 1;
            s.scrub_dir = 0;
        }
    }
}

pub fn c_audio_stop() {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_audio_stop();
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    if let Ok(mut s) = stub_c::stub_state().lock() {
        s.status_flags = 0;
        s.elapsed_ms = 0;
        s.scrub_dir = 0;
        s.audible_track = None;
        s.prefilled_next_uri = None;
        s.dj.mixer.reset();
        s.dj.deck_a_track = None;
        s.dj.deck_b_track = None;
        s.dj.downstream_frames = 0;
        s.dj.dj_last_pcmbuf_frame = 0;
        s.dj.speaker_pcmbuf_frame = 0;
        s.dj.scrub_captured_deck_b = None;
    }
}

pub fn c_audio_next(quick_cut: bool) {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_dj_note_skip_delta(if quick_cut { 1 } else { 2 });
        raw_c::uipod_legacy_audio_next();
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        let _ = quick_cut;
        if let Ok(mut s) = stub_c::stub_state().lock() {
            s.scrub_dir = 0;
        }
        STUB_MANUAL_SKIP.store(true, Ordering::Release);
        let adv = uipod_rs_host_queue_advance(1);
        STUB_MANUAL_SKIP.store(false, Ordering::Release);
        let next_trk = (adv >= 0).then(|| with_bridge(|b| b.current_track().cloned())).flatten();
        if let Ok(mut s) = stub_c::stub_state().lock() {
            if let Some(trk) = next_trk {
                s.elapsed_ms = 0;
                s.audible_track = Some(trk);
                s.prefilled_next_uri = None;
                s.dj.mixer.reset();
                s.dj.deck_a_track = None;
                s.dj.deck_b_track = None;
                s.dj.downstream_frames = 0;
                s.dj.dj_last_pcmbuf_frame = 0;
                s.dj.speaker_pcmbuf_frame = 0;
                s.dj.scrub_captured_deck_b = None;
            }
        }
    }
}

pub fn c_audio_prev() {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_dj_note_skip_delta(-1);
        raw_c::uipod_legacy_audio_prev();
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        if let Ok(mut s) = stub_c::stub_state().lock() {
            s.scrub_dir = 0;
        }
        STUB_MANUAL_SKIP.store(true, Ordering::Release);
        let adv = uipod_rs_host_queue_advance(-1);
        STUB_MANUAL_SKIP.store(false, Ordering::Release);
        let prev_trk = (adv >= 0).then(|| with_bridge(|b| b.current_track().cloned())).flatten();
        if let Ok(mut s) = stub_c::stub_state().lock() {
            if let Some(trk) = prev_trk {
                s.elapsed_ms = 0;
                s.audible_track = Some(trk);
                s.prefilled_next_uri = None;
                s.dj.mixer.reset();
                s.dj.deck_a_track = None;
                s.dj.deck_b_track = None;
                s.dj.downstream_frames = 0;
                s.dj.dj_last_pcmbuf_frame = 0;
                s.dj.speaker_pcmbuf_frame = 0;
                s.dj.scrub_captured_deck_b = None;
            }
        }
    }
}

pub fn c_audio_seek_ms(target_ms: u32) {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_audio_seek_ms(target_ms);
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        let mut need_promote_b = false;
        let mut need_rewind_a_uri: Option<String> = None;
        if let Ok(mut s) = stub_c::stub_state().lock() {
            let dj_active = s.dj.mixer.phase() != uipod_dj::MixerPhase::Idle
                || (s.dj.dj_last_pcmbuf_frame > 0
                    && s.dj.speaker_pcmbuf_frame < s.dj.dj_last_pcmbuf_frame);
            let was_deck_b = if let Some(cap) = s.dj.scrub_captured_deck_b.take() {
                cap
            } else if dj_active && s.dj.mixer.has_playhead_history() {
                let ds = if s.dj.dj_last_pcmbuf_frame > 0 {
                    s.dj.dj_last_pcmbuf_frame
                        .saturating_sub(s.dj.speaker_pcmbuf_frame) as usize
                } else {
                    s.dj.downstream_frames
                };
                s.dj.mixer.playhead_at_delay_frames(ds).is_deck_b_foreground
            } else {
                false
            };

            if dj_active {
                if was_deck_b {
                    if let Some(trk_b) = s.dj.deck_b_track.clone() {
                        let cur_is_b = s
                            .audible_track
                            .as_ref()
                            .is_some_and(|t| t.uri == trk_b.uri);
                        if !cur_is_b {
                            need_promote_b = true;
                        }
                        s.audible_track = Some(trk_b);
                    }
                } else if let Some(trk_a) = s.dj.deck_a_track.clone() {
                    let cur_is_a = s
                        .audible_track
                        .as_ref()
                        .is_some_and(|t| t.uri == trk_a.uri);
                    if !cur_is_a {
                        need_rewind_a_uri = Some(trk_a.uri.clone());
                    }
                    s.audible_track = Some(trk_a);
                }
            }

            let cur_dur = s
                .audible_track
                .as_ref()
                .map(|t| t.duration_ms)
                .unwrap_or(0);
            s.dj.mixer.on_seek(target_ms, cur_dur);
            s.dj.deck_a_track = None;
            s.dj.deck_b_track = None;
            s.dj.downstream_frames = 0;
            s.dj.dj_last_pcmbuf_frame = 0;
            s.dj.speaker_pcmbuf_frame = 0;
            s.elapsed_ms = target_ms;
            s.scrub_dir = 0;
            s.prefilled_next_uri = None;
            s.seek_gen = s.seek_gen.wrapping_add(1).max(1);
        }
        if need_promote_b {
            let _ = uipod_rs_host_queue_advance(1);
        } else if need_rewind_a_uri.is_some() {
            STUB_MANUAL_SKIP.store(true, Ordering::Release);
            let _ = uipod_rs_host_queue_advance(-1);
            STUB_MANUAL_SKIP.store(false, Ordering::Release);
        }
    }
}

pub fn c_audio_invalidate_lookahead() {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_audio_invalidate_lookahead();
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    if let Ok(mut s) = stub_c::stub_state().lock() {
        s.prefilled_next_uri = None;
    }
}

pub fn c_audio_set_ff_rewind_dir(dir: i8, _motor_sound_on: bool) {
    let norm = if dir > 0 { 1 } else if dir < 0 { -1 } else { 0 };
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_audio_set_ff_rewind_dir(norm as c_int);
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    if let Ok(mut s) = stub_c::stub_state().lock() {
        let prev = s.scrub_dir;
        s.scrub_dir = norm;
        if norm != 0 && prev == 0 {
            let dj_active = s.dj.mixer.phase() != uipod_dj::MixerPhase::Idle
                || (s.dj.dj_last_pcmbuf_frame > 0
                    && s.dj.speaker_pcmbuf_frame < s.dj.dj_last_pcmbuf_frame);
            if dj_active && s.dj.mixer.has_playhead_history() {
                let ds = if s.dj.dj_last_pcmbuf_frame > 0 {
                    s.dj.dj_last_pcmbuf_frame
                        .saturating_sub(s.dj.speaker_pcmbuf_frame) as usize
                } else {
                    s.dj.downstream_frames
                };
                s.dj.scrub_captured_deck_b =
                    Some(s.dj.mixer.playhead_at_delay_frames(ds).is_deck_b_foreground);
            }
        }
    }
}

#[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
static STUB_MANUAL_SKIP: AtomicBool = AtomicBool::new(false);

pub fn c_audio_is_manual_skip() -> bool {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_audio_is_manual_skip()
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        STUB_MANUAL_SKIP.load(Ordering::Acquire)
    }
}

pub fn c_audio_trigger_click() {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_audio_trigger_click();
    }
}

pub fn c_audio_status() -> u32 {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_audio_status()
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        stub_c::stub_state()
            .lock()
            .map(|s| s.status_flags)
            .unwrap_or(0)
    }
}

pub fn c_audio_get_track_status() -> Option<UipodLegacyTrackStatus> {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        let mut st = UipodLegacyTrackStatus::default();
        if raw_c::uipod_legacy_audio_get_track_status(&mut st) {
            Some(st)
        } else {
            None
        }
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        let bridge_cur = with_bridge(|b| b.current_track().cloned());
        let Ok(s) = stub_c::stub_state().lock() else {
            return None;
        };
        if (s.status_flags & 1) == 0 {
            return None;
        }
        let dj_draining = s.dj.dj_last_pcmbuf_frame > 0
            && s.dj.speaker_pcmbuf_frame < s.dj.dj_last_pcmbuf_frame;
        let dj_active = (s.dj.mixer.phase() != uipod_dj::MixerPhase::Idle || dj_draining)
            && s.dj.mixer.has_playhead_history();

        let (trk, elapsed, dj_tel) = if dj_active {
            let ds = if s.dj.dj_last_pcmbuf_frame > 0 {
                s.dj.dj_last_pcmbuf_frame
                    .saturating_sub(s.dj.speaker_pcmbuf_frame) as usize
            } else {
                s.dj.downstream_frames
            };
            let ph = s.dj.mixer.playhead_at_delay_frames(ds);
            let fg_trk = if ph.is_deck_b_foreground {
                s.dj.deck_b_track
                    .clone()
                    .or_else(|| s.audible_track.clone())
                    .or(bridge_cur)?
            } else {
                s.dj.deck_a_track
                    .clone()
                    .or_else(|| s.audible_track.clone())
                    .or(bridge_cur)?
            };
            let fg_el = if ph.is_deck_b_foreground {
                ph.deck_b_elapsed_ms
            } else {
                ph.deck_a_elapsed_ms
            };
            (fg_trk, fg_el, ph.telemetry)
        } else {
            let fg_trk = s.audible_track.clone().or(bridge_cur)?;
            (fg_trk, s.elapsed_ms, uipod_dj::DjTelemetry::default())
        };

        let mut st = UipodLegacyTrackStatus {
            status_flags: s.status_flags,
            elapsed_ms: elapsed,
            length_ms: trk.duration_ms,
            sample_rate_hz: 44_100,
            bitrate_kbps: 320,
            codec_id: 0,
            seek_gen: s.seek_gen,
            dj_active: dj_tel.active,
            dj_mix_kind: dj_tel.mix_kind,
            dj_bass_swap_flash: dj_tel.bass_swap_flash,
            dj_progress: dj_tel.progress,
            dj_bpm_a: dj_tel.bpm_a,
            dj_bpm_b: dj_tel.bpm_b,
            ..Default::default()
        };
        write_c_arr(&mut st.path, &trk.uri);
        write_c_arr(&mut st.title, &trk.title);
        write_c_arr(&mut st.artist, &trk.artist);
        write_c_arr(&mut st.album, &trk.album);
        write_c_arr(&mut st.codec_name, &trk.codec);
        Some(st)
    }
}

/// Test/host simulation of Rockbox `playback.c` cooperative audio progression:
/// models the `~2.5s` `pcmbuf` gapless lookahead (`playlist_peek(1, buf, cap)`) BEFORE speaker EOF,
/// followed at speaker EOF by `playlist_peek(1, NULL, 0)` -> `playlist_next(1)` -> `PLAYING_ID3` update!
#[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
pub fn stub_advance_playback_ms(mut delta_ms: u32) {
    while delta_ms > 0 {
        let (flags, scrub_dir, cur_elapsed, cur_dur, need_prefill) = {
            let Ok(s) = stub_c::stub_state().lock() else {
                return;
            };
            if (s.status_flags & 1) == 0 || (s.status_flags & 2) != 0 || s.scrub_dir != 0 {
                return;
            }
            let dur = s
                .audible_track
                .as_ref()
                .map(|t| t.duration_ms)
                .unwrap_or(0)
                .max(1);
            (
                s.status_flags,
                s.scrub_dir,
                s.elapsed_ms,
                dur,
                s.prefilled_next_uri.is_none(),
            )
        };
        let _ = (flags, scrub_dir);

        let rem = cur_dur.saturating_sub(cur_elapsed);
        let step = delta_ms.min(rem.max(1));
        let new_elapsed = cur_elapsed.saturating_add(step);
        delta_ms -= step;

        // `pcmbuf` ~2.5s lookahead prefill (`audio_on_codec_complete` -> `playlist_peek(1, buf)`):
        // MUST NOT mutate `b.cursor` or `audible_track` (`PLAYING_ID3`)!
        if need_prefill && cur_dur.saturating_sub(new_elapsed) <= 2_500 {
            let mut uri_buf = [0 as c_char; 512];
            let peeked = unsafe { uipod_rs_host_queue_peek(1, uri_buf.as_mut_ptr(), uri_buf.len()) };
            if peeked {
                let next_u = c_arr_to_string(&uri_buf);
                if let Ok(mut s) = stub_c::stub_state().lock() {
                    s.prefilled_next_uri = Some(next_u);
                }
            }
        }

        if new_elapsed < cur_dur {
            if let Ok(mut s) = stub_c::stub_state().lock() {
                s.elapsed_ms = new_elapsed;
            }
            continue;
        }

        // Speaker crossed track boundary (`Q_AUDIO_TRACK_CHANGED` -> `audio_finalise_track_change`):
        // If `pcmbuf` already prefetched a specific `track_list[+1]` URI and it was NOT invalidated
        // via `c_audio_invalidate_lookahead()`, transition to that buffered track!
        let prefilled = stub_c::stub_state()
            .lock()
            .ok()
            .and_then(|mut s| s.prefilled_next_uri.take());
        if let Some(buf_uri) = prefilled {
            let buffered_trk = with_bridge(|b| {
                let len = b.order.len();
                if len == 0 {
                    return None;
                }
                let cand = (b.cursor + 1) % len;
                let matched_ord = if b
                    .order
                    .get(cand)
                    .and_then(|&p| b.tracks.get(p))
                    .is_some_and(|t| t.uri == buf_uri)
                {
                    Some(cand)
                } else {
                    (0..len).find(|&ord| {
                        b.order
                            .get(ord)
                            .and_then(|&p| b.tracks.get(p))
                            .is_some_and(|t| t.uri == buf_uri)
                    })
                };
                if let Some(ord) = matched_ord {
                    b.cursor = ord;
                    b.current_track().cloned()
                } else {
                    None
                }
            });
            if let Some(trk) = buffered_trk {
                if let Ok(mut s) = stub_c::stub_state().lock() {
                    s.elapsed_ms = 0;
                    s.audible_track = Some(trk);
                    s.prefilled_next_uri = None;
                }
                continue;
            }
        }

        // 1. `playlist_peek(1, NULL, 0)` -> `uipod_rs_host_queue_check(1)`
        let check_ok = uipod_rs_host_queue_check(1);
        if !check_ok {
            // End of playlist (`Repeat Off`): stop cleanly at EOF!
            if let Ok(mut s) = stub_c::stub_state().lock() {
                s.status_flags = 0;
                s.elapsed_ms = 0;
                s.audible_track = None;
                s.prefilled_next_uri = None;
            }
            return;
        }

        // 2. `playlist_next(1)` -> `uipod_rs_host_queue_advance(1)`
        let next_ord = uipod_rs_host_queue_advance(1);
        let next_trk = (next_ord >= 0)
            .then(|| with_bridge(|b| b.current_track().cloned()))
            .flatten();
        if let Some(trk) = next_trk {
            // 3. `id3_write(PLAYING_ID3, track_id3)`
            if let Ok(mut s) = stub_c::stub_state().lock() {
                s.elapsed_ms = 0;
                s.audible_track = Some(trk);
                s.prefilled_next_uri = None;
            }
        } else {
            if let Ok(mut s) = stub_c::stub_state().lock() {
                s.status_flags = 0;
                s.elapsed_ms = 0;
                s.audible_track = None;
                s.prefilled_next_uri = None;
            }
            return;
        }
    }
}

#[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
pub fn stub_scrub_dir() -> i8 {
    stub_c::stub_state()
        .lock()
        .map(|s| s.scrub_dir)
        .unwrap_or(0)
}

#[cfg(test)]
pub fn stub_with_hw_audio<R>(f: impl FnOnce(&mut stub_c::StubHwAudio) -> R) -> R {
    let mut g = stub_c::stub_state()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    f(&mut g)
}

pub fn c_audio_read_viz_pcm(ahead_ms: u32, out_stereo: &mut [i16]) -> usize {
    let max_frames = out_stereo.len() / 2;
    if max_frames == 0 {
        return 0;
    }
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_audio_read_viz_pcm(ahead_ms, out_stereo.as_mut_ptr(), max_frames)
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        let _ = ahead_ms;
        0
    }
}

pub fn c_audio_apply_dsp(params: &UipodLegacyDspParams) {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_audio_apply_dsp(params as *const UipodLegacyDspParams);
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    if let Ok(mut s) = stub_c::stub_state().lock() {
        s.volume_ddb = params.volume_ddb;
        s.dj.mixer.set_config(uipod_dj::DjConfig {
            mode: uipod_dj::CrossfadeMode::from_u8(params.crossfade_mode.clamp(0, 3) as u8),
            length: uipod_dj::TransitionLength::from_u8(params.dj_transition_len.clamp(0, 2) as u8),
            max_stretch: uipod_dj::MaxTempoStretch::from_u8(params.dj_max_stretch.clamp(0, 2) as u8),
            keep_album_gapless: params.dj_keep_gapless,
            quick_cut_on_next: params.dj_quick_cut,
        });
    }
}

pub fn c_audio_set_volume_ddb(ddb: i32) {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_audio_set_volume_ddb(ddb);
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    if let Ok(mut s) = stub_c::stub_state().lock() {
        s.volume_ddb = ddb;
    }
}

pub fn c_audio_set_background_mode(headless: bool) {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_audio_set_background_mode(headless);
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        let _ = headless;
    }
}

pub fn c_audio_adjust_bg_trim_ddb(delta_ddb: i32) {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_audio_adjust_bg_trim_ddb(delta_ddb);
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    if let Ok(mut s) = stub_c::stub_state().lock() {
        s.bg_trim_ddb += delta_ddb;
    }
}

pub fn c_audio_get_sink_kind() -> i32 {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_audio_get_sink_kind()
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        if let Ok(mut s) = stub_c::stub_state().lock() {
            s.hw_poll_reads += 1;
        }
        0
    }
}

pub fn c_audio_set_hp35_jack(inserted: bool) {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_audio_set_hp35_jack(inserted);
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        let _ = inserted;
    }
}

pub fn c_audio_notify_nextui_settings_changed() {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_audio_notify_nextui_settings_changed();
    }
}

pub fn c_midi_set_soundfont(sf2_path: Option<&str>) -> bool {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        match sf2_path.filter(|s| !s.is_empty()) {
            Some(p) => {
                let Ok(cs) = CString::new(p) else {
                    return false;
                };
                raw_c::uipod_legacy_midi_set_soundfont(cs.as_ptr())
            }
            None => raw_c::uipod_legacy_midi_set_soundfont(std::ptr::null()),
        }
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        match sf2_path {
            Some(p) => Path::new(p).exists(),
            None => true,
        }
    }
}

// ---- Hardware Power & Backlight ----

pub fn c_hw_set_brightness(step_1_to_17: i32) {
    let clamped = step_1_to_17.clamp(1, 17);
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_hw_set_brightness(clamped);
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    if let Ok(mut s) = stub_c::stub_state().lock() {
        s.brightness_step = clamped;
    }
}

pub fn c_hw_backlight_on() {
    // Strict no-op unless UIPod itself previously blanked the panel (`panel_dark == true`)!
    if !c_hw_is_panel_dark() {
        return;
    }
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_hw_backlight_on();
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    if let Ok(mut s) = stub_c::stub_state().lock() {
        s.panel_dark = false;
        s.backlight_on_writes += 1;
    }
}

pub fn c_hw_backlight_off() {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_hw_backlight_off();
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    if let Ok(mut s) = stub_c::stub_state().lock() {
        s.panel_dark = true;
    }
}

pub fn c_hw_complete_wake() {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_hw_complete_wake();
    }
}

pub fn c_hw_take_woke_flag() -> bool {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_hw_take_woke_flag()
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        false
    }
}

pub fn c_hw_is_panel_dark() -> bool {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_hw_is_panel_dark()
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        stub_c::stub_state()
            .lock()
            .map(|s| s.panel_dark)
            .unwrap_or(false)
    }
}

pub fn c_hw_battery_status() -> (u8, bool) {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        let pct = raw_c::uipod_legacy_hw_battery_percent().clamp(0, 100) as u8;
        let chg = raw_c::uipod_legacy_hw_is_charging();
        (pct, chg)
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        if let Ok(mut s) = stub_c::stub_state().lock() {
            s.hw_poll_reads += 1;
        }
        (87, false)
    }
}

pub fn c_hw_usb_host_connected() -> bool {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_hw_usb_host_connected()
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        if let Ok(mut s) = stub_c::stub_state().lock() {
            s.hw_poll_reads += 1;
        }
        false
    }
}

pub fn c_hw_cpu_get_khz() -> i32 {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_hw_cpu_get_khz()
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        stub_c::stub_state()
            .lock()
            .map(|s| s.cpu_khz)
            .unwrap_or(0)
    }
}

pub fn c_hw_cpu_set_khz(khz: i32) {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_hw_cpu_set_khz(khz);
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    if let Ok(mut s) = stub_c::stub_state().lock() {
        s.cpu_khz = khz;
    }
}

pub fn c_hw_cpu_hold_dynamic(hold: bool) {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_hw_cpu_hold_dynamic(hold);
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        let _ = hold;
    }
}

pub fn c_hw_charge_limit_pct() -> Option<u8> {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        if raw_c::uipod_legacy_hw_charge_limit_hidden() {
            return None;
        }
        let v = raw_c::uipod_legacy_hw_charge_limit_get();
        (v > 0).then_some(v.clamp(50, 100) as u8)
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        stub_c::stub_state()
            .lock()
            .ok()
            .map(|mut s| {
                s.hw_poll_reads += 1;
                s.charge_limit.clamp(50, 100) as u8
            })
    }
}

#[cfg(test)]
pub fn reset_stub_hw_counters() {
    if let Ok(mut s) = stub_c::stub_state().lock() {
        s.backlight_on_writes = 0;
        s.hw_poll_reads = 0;
        s.panel_dark = false;
    }
}

#[cfg(test)]
pub fn stub_hw_counters() -> (u64, u64) {
    stub_c::stub_state()
        .lock()
        .map(|s| (s.backlight_on_writes, s.hw_poll_reads))
        .unwrap_or((0, 0))
}

pub fn c_hw_charge_limit_cycle(dir: i8) {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_hw_charge_limit_cycle(dir as c_int);
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    if let Ok(mut s) = stub_c::stub_state().lock() {
        s.charge_limit = if s.charge_limit >= 100 {
            80
        } else {
            (s.charge_limit + if dir >= 0 { 10 } else { -10 }).clamp(70, 100)
        };
    }
}

pub fn c_hw_deep_sleep() {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_hw_deep_sleep();
    }
}

pub fn c_hw_safe_poweroff() {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_hw_safe_poweroff();
    }
}

// ---- Hardware Video ----

pub fn c_video_probe(path: &str) -> Option<RetrohhVideoInfo> {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        let cs = CString::new(path).ok()?;
        let mut info = RetrohhVideoInfo::default();
        if raw_c::uipod_legacy_video_probe(cs.as_ptr(), &mut info as *mut _ as *mut c_void) {
            Some(info)
        } else {
            None
        }
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        if path.is_empty() {
            None
        } else {
            Some(RetrohhVideoInfo {
                width: 1280,
                height: 720,
                ..Default::default()
            })
        }
    }
}

pub fn c_video_start(path_or_url: &str, start_ms: i32) -> bool {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        let Ok(cs) = CString::new(path_or_url) else {
            return false;
        };
        raw_c::uipod_legacy_video_start(cs.as_ptr(), start_ms)
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        if path_or_url.is_empty() {
            return false;
        }
        if let Ok(mut s) = stub_c::stub_state().lock() {
            s.video_running = true;
            s.video_paused = false;
            s.video_pos_ms = start_ms.max(0);
        }
        true
    }
}

pub fn c_video_stop() {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_video_stop();
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    if let Ok(mut s) = stub_c::stub_state().lock() {
        s.video_running = false;
    }
}

pub fn c_video_running() -> bool {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_video_running()
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        stub_c::stub_state()
            .lock()
            .map(|s| s.video_running)
            .unwrap_or(false)
    }
}

pub fn c_video_status() -> Option<(u32, u32, bool)> {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        let mut pos: c_int = 0;
        let mut dur: c_int = 0;
        let mut playing = false;
        if raw_c::uipod_legacy_video_status(&mut pos, &mut dur, &mut playing) {
            Some((pos.max(0) as u32, dur.max(0) as u32, playing))
        } else {
            None
        }
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        let s = stub_c::stub_state().lock().ok()?;
        if !s.video_running {
            return None;
        }
        Some((
            s.video_pos_ms.max(0) as u32,
            s.video_dur_ms.max(0) as u32,
            !s.video_paused,
        ))
    }
}

pub fn c_video_pause(paused: bool) {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_video_pause(paused);
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    if let Ok(mut s) = stub_c::stub_state().lock() {
        s.video_paused = paused;
    }
}

pub fn c_video_seek(pos_ms: i32) {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_video_seek(pos_ms);
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    if let Ok(mut s) = stub_c::stub_state().lock() {
        s.video_pos_ms = pos_ms.max(0);
    }
}

pub fn c_video_set_aspect(info: &RetrohhVideoInfo, stretch: bool) {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_video_set_aspect(
            info as *const _ as *const c_void,
            if stretch { 1 } else { 0 },
        );
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        let _ = (info, stretch);
    }
}

pub fn c_video_set_audio_track(ordinal: i32) -> bool {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_legacy_video_set_audio_track(ordinal)
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        ordinal >= 0
    }
}

pub fn c_video_extract_srt(
    video_path: &str,
    sub_ordinal: i32,
    info: &RetrohhVideoInfo,
) -> Option<PathBuf> {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        let cs = CString::new(video_path).ok()?;
        let mut buf = [0 as c_char; 512];
        if raw_c::uipod_legacy_video_extract_srt(
            cs.as_ptr(),
            sub_ordinal,
            info as *const _ as *const c_void,
            buf.as_mut_ptr(),
            buf.len(),
        ) {
            let s = cstr_to_string(buf.as_ptr());
            (!s.is_empty()).then(|| PathBuf::from(s))
        } else {
            None
        }
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        let _ = (video_path, sub_ordinal, info);
        None
    }
}

// ---- Track Intel & Manual Dual-Deck DJ (`ABI v11`) ----

pub fn c_intel_ensure_for_plugin(plugin_id: &str) {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    if let Ok(cs) = CString::new(plugin_id) {
        unsafe {
            raw_c::uipod_track_intel_ensure_for_plugin(cs.as_ptr());
        }
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        let _ = plugin_id;
    }
}

pub fn c_intel_tick_live() {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_track_intel_tick_live();
    }
}

pub unsafe fn c_intel_get_analysis(out: *mut PluginTrackAnalysis) -> bool {
    if out.is_null() {
        return false;
    }
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_track_intel_get_analysis(out)
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        if let Some(rec) = uipod_track_intel::read_active_analysis() {
            unsafe { *out = rec };
            true
        } else {
            false
        }
    }
}

pub unsafe fn c_intel_get_live(out: *mut PluginLiveTelemetry) -> bool {
    if out.is_null() {
        return false;
    }
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_track_intel_get_live(out)
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        unsafe { *out = uipod_track_intel::read_live_frame() };
        true
    }
}

pub fn c_dj_session_acquire() -> bool {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_dj_manual_session_acquire()
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        if let Ok(mut s) = stub_c::stub_state().lock() {
            s.manual_dj_acquired = true;
        }
        true
    }
}

pub fn c_dj_session_release() {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_dj_manual_session_release();
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    if let Ok(mut s) = stub_c::stub_state().lock() {
        s.manual_dj_acquired = false;
    }
}

pub unsafe fn c_dj_deck_load(deck: u8, path: *const c_char, start_paused: bool) -> bool {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_dj_manual_deck_load(deck, path, start_paused)
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        let _ = (deck, start_paused);
        !path.is_null()
    }
}

pub fn c_dj_deck_set_playing(deck: u8, playing: bool, quantize: bool) {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_dj_manual_deck_set_playing(deck, playing, quantize);
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        let _ = (deck, playing, quantize);
    }
}

pub fn c_dj_deck_cue(deck: u8, cue_action: u8) {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_dj_manual_deck_cue(deck, cue_action);
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        let _ = (deck, cue_action);
    }
}

pub fn c_dj_deck_seek_beats(deck: u8, delta_beats: i32) {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_dj_manual_deck_seek_beats(deck, delta_beats);
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        let _ = (deck, delta_beats);
    }
}

pub fn c_dj_set_crossfader(position: f32, bass_swap_enabled: bool) {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_dj_manual_set_crossfader(position, bass_swap_enabled);
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        let _ = (position, bass_swap_enabled);
    }
}

pub fn c_dj_deck_set_tempo(
    deck: u8,
    target_bpm_ratio: f32,
    tempo_mode: u8,
    momentary_bend: f32,
) {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_dj_manual_deck_set_tempo(deck, target_bpm_ratio, tempo_mode, momentary_bend);
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        let _ = (deck, target_bpm_ratio, tempo_mode, momentary_bend);
    }
}

pub fn c_dj_deck_set_sync(deck: u8, enabled: bool) {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_dj_manual_deck_set_sync(deck, enabled);
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        let _ = (deck, enabled);
    }
}

pub fn c_dj_deck_set_loop(deck: u8, loop_beats: u8) {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_dj_manual_deck_set_loop(deck, loop_beats);
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        let _ = (deck, loop_beats);
    }
}

pub fn c_dj_deck_set_filter(deck: u8, filter_value: f32) {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_dj_manual_deck_set_filter(deck, filter_value);
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        let _ = (deck, filter_value);
    }
}

pub unsafe fn c_dj_get_telemetry(out: *mut PluginDjTelemetry) -> bool {
    if out.is_null() {
        return false;
    }
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_dj_manual_get_telemetry(out)
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        unsafe { *out = PluginDjTelemetry::default() };
        true
    }
}

pub fn c_dj_source_track_count(source_kind: u8) -> usize {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_dj_source_track_count(source_kind)
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        match source_kind {
            0 => uipod_rs_host_queue_len().max(0) as usize,
            _ => uipod_rs_host_library_music_count().max(0) as usize,
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn c_dj_source_track_at(
    source_kind: u8,
    index: usize,
    path_out: *mut c_char,
    path_cap: usize,
    artist_out: *mut c_char,
    artist_cap: usize,
    title_out: *mut c_char,
    title_cap: usize,
    duration_ms_out: *mut u32,
) -> bool {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_c::uipod_dj_source_track_at(
            source_kind,
            index,
            path_out,
            path_cap,
            artist_out,
            artist_cap,
            title_out,
            title_cap,
            duration_ms_out,
        )
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    unsafe {
        let _ = source_kind;
        uipod_rs_host_library_music_at(
            index as c_int,
            path_out,
            path_cap,
            artist_out,
            artist_cap,
            title_out,
            title_cap,
            duration_ms_out,
        )
    }
}

// ============================================================================
// Thread-Safe `SharedBridgeState` + Lock-Free Atomics
// ============================================================================

static IS_HEADLESS: AtomicBool = AtomicBool::new(false);
static DRAWABLE_W: AtomicI32 = AtomicI32::new(1024);
static DRAWABLE_H: AtomicI32 = AtomicI32::new(768);
static ANALOG_LX: AtomicI32 = AtomicI32::new(0);
static ANALOG_LY: AtomicI32 = AtomicI32::new(0);
static ANALOG_RX: AtomicI32 = AtomicI32::new(0);
static ANALOG_RY: AtomicI32 = AtomicI32::new(0);
static ANALOG_DPAD_SUPPRESSED: AtomicBool = AtomicBool::new(false);
static SINK_DISCONNECTED: AtomicBool = AtomicBool::new(false);
static ANDROID_VOL_SEQ: AtomicU32 = AtomicU32::new(0);
static ANDROID_VOL_DDB: AtomicI32 = AtomicI32::new(0);
static LAST_SEEN_ANDROID_VOL_SEQ: AtomicU32 = AtomicU32::new(0);
static NEXT_HUD_HANDLE: AtomicU32 = AtomicU32::new(1);

#[derive(Debug, Clone)]
pub enum BridgeHudOp {
    Begin {
        handle: u32,
        title: String,
        detail: String,
        progress: Option<f32>,
    },
    Update {
        handle: u32,
        title: String,
        detail: String,
        progress: Option<f32>,
    },
    End {
        handle: u32,
    },
}

pub struct SharedBridgeState {
    pub tracks: Vec<TrackItem>,
    pub order: Vec<usize>,
    pub cursor: usize,
    pub repeat_mode: u8,
    pub shuffle: bool,
    pub queue_context: Option<String>,

    pub lib_coord: Arc<LibraryCoordinator>,
    pub nav_catalog: Arc<Mutex<NavidromeCatalog>>,
    pub jf_catalog: Arc<Mutex<JellyfinCatalog>>,
    pub merged_cache: Option<Arc<MergedCatalogView>>,
    pub remote_gen: u32,
    pub offline_mode: bool,

    pub chapters_uri: String,
    pub chapters: Vec<ChapterTrack>,

    pub pending_resume: Option<(String, u32, u32)>,
    pub pending_toasts: Vec<String>,
    pub pending_hud_ops: Vec<BridgeHudOp>,
    pub android_pump_hook: Option<fn()>,
}

impl Default for SharedBridgeState {
    fn default() -> Self {
        Self {
            tracks: Vec::new(),
            order: Vec::new(),
            cursor: 0,
            repeat_mode: 0,
            shuffle: false,
            queue_context: None,
            lib_coord: Arc::new(LibraryCoordinator::new()),
            nav_catalog: Arc::new(Mutex::new(NavidromeCatalog::default())),
            jf_catalog: Arc::new(Mutex::new(JellyfinCatalog::default())),
            merged_cache: None,
            remote_gen: 1,
            offline_mode: false,
            chapters_uri: String::new(),
            chapters: Vec::new(),
            pending_resume: None,
            pending_toasts: Vec::new(),
            pending_hud_ops: Vec::new(),
            android_pump_hook: None,
        }
    }
}

impl SharedBridgeState {
    pub fn set_ordered_queue(
        &mut self,
        items: Vec<TrackItem>,
        current_idx: usize,
        context: Option<String>,
    ) {
        let n = items.len();
        self.tracks = items;
        self.order = (0..n).collect();
        self.cursor = if n == 0 {
            0
        } else {
            current_idx.min(n - 1)
        };
        self.queue_context = context;
    }

    pub fn set_queue(&mut self, items: Vec<TrackItem>, start_idx: usize, seed: u64) {
        self.tracks = items;
        let n = self.tracks.len();
        self.order = (0..n).collect();
        if n == 0 {
            self.cursor = 0;
            return;
        }
        let clamped_start = start_idx.min(n - 1);
        if self.shuffle && n > 1 {
            self.apply_shuffle_keeping(clamped_start, seed);
        } else {
            self.cursor = clamped_start;
        }
    }

    pub fn apply_shuffle_keeping(&mut self, active_track_idx: usize, seed: u64) {
        let n = self.tracks.len();
        self.order = (0..n).collect();
        if n <= 1 {
            self.cursor = 0;
            return;
        }
        let anchor = active_track_idx.min(n - 1);
        self.order.swap(0, anchor);
        let mut rng = seed ^ 0x9E37_79B9_7F4A_7C15;
        for i in (2..n).rev() {
            rng = rng
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let j = 1 + (((rng >> 32) as usize) % i);
            self.order.swap(i, j);
        }
        self.cursor = 0;
    }

    pub fn set_shuffle(&mut self, enabled: bool, seed: u64) {
        if self.shuffle == enabled {
            return;
        }
        let cur_phys = self.order.get(self.cursor).copied().unwrap_or(0);
        self.shuffle = enabled;
        let n = self.tracks.len();
        if n == 0 {
            return;
        }
        if enabled && n > 1 {
            self.apply_shuffle_keeping(cur_phys, seed);
        } else {
            self.order = (0..n).collect();
            self.cursor = cur_phys.min(n - 1);
        }
    }

    pub fn enqueue_next(&mut self, item: TrackItem) {
        if self.tracks.is_empty() {
            self.tracks.push(item);
            self.order = vec![0];
            self.cursor = 0;
            return;
        }
        let phys_idx = self.tracks.len();
        self.tracks.push(item);
        let ins_pos = (self.cursor + 1).min(self.order.len());
        self.order.insert(ins_pos, phys_idx);
    }

    pub fn enqueue_back(&mut self, items: &[TrackItem]) {
        for it in items {
            let phys_idx = self.tracks.len();
            self.tracks.push(it.clone());
            self.order.push(phys_idx);
        }
    }

    #[inline]
    pub fn current_track(&self) -> Option<&TrackItem> {
        let &phys = self.order.get(self.cursor)?;
        self.tracks.get(phys)
    }

    pub fn resolve_steps(&self, steps: i32) -> Option<usize> {
        let n = self.order.len();
        if n == 0 {
            return None;
        }
        if steps == 0 {
            return (self.cursor < n).then_some(self.cursor);
        }
        // Match Rockbox `playlist.c:get_next_index`: in `REPEAT_ONE (2)`, all non-manual
        // lookahead/auto-advance steps repeat `self.cursor`, while manual Next/Prev steps
        // across the queue like `REPEAT_ALL (1)`.
        let eff_repeat = if self.repeat_mode == 2 {
            if c_audio_is_manual_skip() {
                1
            } else {
                return (self.cursor < n).then_some(self.cursor);
            }
        } else {
            self.repeat_mode
        };
        let raw = (self.cursor as isize) + (steps as isize);
        if raw >= 0 && (raw as usize) < n {
            Some(raw as usize)
        } else if eff_repeat == 1 || eff_repeat == 3 {
            // REPEAT_ALL (1) or REPEAT_SHUFFLE (3)
            Some((raw.rem_euclid(n as isize)) as usize)
        } else {
            None
        }
    }

    pub fn skip_broken(&mut self, steps: i32) {
        if let Some(target_ord) = self.resolve_steps(steps) {
            let removed_phys = self.order.remove(target_ord);
            self.tracks.remove(removed_phys);
            for idx in &mut self.order {
                if *idx > removed_phys {
                    *idx -= 1;
                }
            }
            if self.order.is_empty() {
                self.cursor = 0;
            } else if target_ord < self.cursor || self.cursor >= self.order.len() {
                self.cursor = self.cursor.saturating_sub(1).min(self.order.len() - 1);
            }
        }
    }

    pub fn ensure_merged_view(&mut self) -> Arc<MergedCatalogView> {
        let l_gen = self.lib_coord.generation();
        let r_gen = self.remote_gen;
        let offline = self.offline_mode;
        if let Some(ref existing) = self.merged_cache {
            if existing.local_gen == l_gen
                && existing.remote_gen == r_gen
                && existing.offline_mode == offline
            {
                return Arc::clone(existing);
            }
        }
        let local_snap = self.lib_coord.snapshot();
        let built = {
            let nav = self.nav_catalog.lock().unwrap_or_else(|e| e.into_inner());
            let jf = self.jf_catalog.lock().unwrap_or_else(|e| e.into_inner());
            Arc::new(MergedCatalogView::build(
                &local_snap,
                &nav,
                &jf,
                offline,
                l_gen,
                r_gen,
            ))
        };
        self.merged_cache = Some(Arc::clone(&built));
        built
    }
}

fn bridge_slot() -> &'static Mutex<SharedBridgeState> {
    static STATE: OnceLock<Mutex<SharedBridgeState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(SharedBridgeState::default()))
}

/// Builds or retrieves the cached `Arc<MergedCatalogView>` WITHOUT holding `bridge_slot().lock()`
/// across `MergedCatalogView::build`, so UI/audio callbacks never contend with catalog merging.
pub fn ensure_merged_view_lock_free() -> Arc<MergedCatalogView> {
    let (l_gen, r_gen, offline, lib_coord, nav_arc, jf_arc) = {
        let guard = bridge_slot().lock().unwrap_or_else(|e| e.into_inner());
        let l_gen = guard.lib_coord.generation();
        let r_gen = guard.remote_gen;
        let offline = guard.offline_mode;
        if let Some(ref existing) = guard.merged_cache {
            if existing.local_gen == l_gen
                && existing.remote_gen == r_gen
                && existing.offline_mode == offline
            {
                return Arc::clone(existing);
            }
        }
        (
            l_gen,
            r_gen,
            offline,
            Arc::clone(&guard.lib_coord),
            Arc::clone(&guard.nav_catalog),
            Arc::clone(&guard.jf_catalog),
        )
    };

    let local_snap = lib_coord.snapshot();
    let built = {
        let nav = nav_arc.lock().unwrap_or_else(|e| e.into_inner());
        let jf = jf_arc.lock().unwrap_or_else(|e| e.into_inner());
        Arc::new(MergedCatalogView::build(
            &local_snap,
            &nav,
            &jf,
            offline,
            l_gen,
            r_gen,
        ))
    };

    let mut guard = bridge_slot().lock().unwrap_or_else(|e| e.into_inner());
    if guard.lib_coord.generation() == l_gen
        && guard.remote_gen == r_gen
        && guard.offline_mode == offline
    {
        guard.merged_cache = Some(Arc::clone(&built));
    }
    built
}

pub fn with_bridge<R>(f: impl FnOnce(&mut SharedBridgeState) -> R) -> R {
    let mut guard = bridge_slot().lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard)
}

#[inline]
pub fn set_headless_flag(headless: bool) {
    IS_HEADLESS.store(headless, Ordering::Release);
}

#[inline]
pub fn is_headless_flag() -> bool {
    IS_HEADLESS.load(Ordering::Acquire)
}

#[inline]
pub fn set_drawable_size_atomic(w: i32, h: i32) {
    DRAWABLE_W.store(w.max(1), Ordering::Release);
    DRAWABLE_H.store(h.max(1), Ordering::Release);
}

#[inline]
pub fn get_drawable_size_atomic() -> (u32, u32) {
    (
        DRAWABLE_W.load(Ordering::Acquire).max(1) as u32,
        DRAWABLE_H.load(Ordering::Acquire).max(1) as u32,
    )
}

#[inline]
pub fn set_analog_sticks_atomic(lx: i32, ly: i32, rx: i32, ry: i32) {
    ANALOG_LX.store(lx, Ordering::Relaxed);
    ANALOG_LY.store(ly, Ordering::Relaxed);
    ANALOG_RX.store(rx, Ordering::Relaxed);
    ANALOG_RY.store(ry, Ordering::Relaxed);
}

#[inline]
pub fn is_analog_dpad_suppressed() -> bool {
    ANALOG_DPAD_SUPPRESSED.load(Ordering::Acquire)
}

#[inline]
pub fn take_sink_disconnected() -> bool {
    SINK_DISCONNECTED.swap(false, Ordering::AcqRel)
}

#[inline]
pub fn take_android_volume_ddb() -> Option<i32> {
    let cur = ANDROID_VOL_SEQ.load(Ordering::Acquire);
    let prev = LAST_SEEN_ANDROID_VOL_SEQ.swap(cur, Ordering::AcqRel);
    if cur != prev {
        Some(ANDROID_VOL_DDB.load(Ordering::Acquire))
    } else {
        None
    }
}

// ---- String / C-Buffer Helpers ----

#[inline]
pub unsafe fn cstr_to_string(ptr: *const c_char) -> String {
    if ptr.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned()
    }
}

pub fn c_arr_to_string<const N: usize>(arr: &[c_char; N]) -> String {
    let bytes: &[u8] = unsafe { std::slice::from_raw_parts(arr.as_ptr() as *const u8, N) };
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(N);
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

pub fn write_c_arr<const N: usize>(dst: &mut [c_char; N], s: &str) {
    dst.fill(0);
    if N == 0 {
        return;
    }
    let bytes = s.as_bytes();
    let mut n = bytes.len().min(N - 1);
    while n > 0 && !s.is_char_boundary(n) {
        n -= 1;
    }
    for (i, &b) in bytes[..n].iter().enumerate() {
        dst[i] = b as c_char;
    }
}

pub unsafe fn write_c_buf(dst: *mut c_char, cap: usize, s: &str) -> usize {
    if dst.is_null() || cap == 0 {
        return 0;
    }
    let bytes = s.as_bytes();
    let mut n = bytes.len().min(cap - 1);
    while n > 0 && !s.is_char_boundary(n) {
        n -= 1;
    }
    unsafe {
        if n > 0 {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst as *mut u8, n);
        }
        *dst.add(n) = 0;
    }
    n
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(1_700_000_000)
}

fn now_mono_ms() -> u64 {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

/// Loads `.cue` (embedded or sidecar) or `.m4b` / MP4 chapters for `audio_path` in pure Rust.
pub fn load_chapters_pure(
    audio_path: &str,
    embedded_cue_bytes: Option<&[u8]>,
) -> Option<(String, String, String, String, Vec<ChapterTrack>)> {
    let base_path = uipod_nsf::SubtrackUri::parse(audio_path).file_path;
    let path_obj = Path::new(base_path);
    let parent_dir = path_obj.parent().and_then(|p| p.to_str());

    // 1. Embedded cuesheet text (from FLAC/APE/WV VORBIS_COMMENT or ID3)
    if let Some(raw) = embedded_cue_bytes.filter(|b| !b.is_empty()) {
        if let Some(cue) = parse_cuesheet_bytes(raw, parent_dir) {
            if cue.tracks.len() >= 2 {
                return Some((
                    base_path.to_string(),
                    cue.title,
                    cue.performer,
                    cue.songwriter,
                    cue.tracks,
                ));
            }
        }
    }

    // 2. Sidecar `<stem>.cue` (case-insensitive) in the same directory
    if let (Some(parent), Some(stem)) = (path_obj.parent(), path_obj.file_stem()) {
        let exact_cue = parent.join(format!("{}.cue", stem.to_string_lossy()));
        if let Ok(bytes) = std::fs::read(&exact_cue) {
            if let Some(cue) = parse_cuesheet_bytes(&bytes, parent_dir) {
                if !cue.tracks.is_empty() {
                    return Some((
                        exact_cue.to_string_lossy().into_owned(),
                        cue.title,
                        cue.performer,
                        cue.songwriter,
                        cue.tracks,
                    ));
                }
            }
        } else if let Ok(rd) = std::fs::read_dir(parent) {
            let fname_lc = path_obj
                .file_name()
                .and_then(|f| f.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            for ent in rd.flatten() {
                let p = ent.path();
                if p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("cue"))
                {
                    if let Ok(bytes) = std::fs::read(&p) {
                        if let Some(cue) = parse_cuesheet_bytes(&bytes, parent_dir) {
                            let cue_target_lc = Path::new(&cue.file)
                                .file_name()
                                .and_then(|f| f.to_str())
                                .unwrap_or("")
                                .to_ascii_lowercase();
                            if !fname_lc.is_empty()
                                && cue_target_lc == fname_lc
                                && !cue.tracks.is_empty()
                            {
                                return Some((
                                    p.to_string_lossy().into_owned(),
                                    cue.title,
                                    cue.performer,
                                    cue.songwriter,
                                    cue.tracks,
                                ));
                            }
                        }
                    }
                }
            }
        }
    }

    // 3. `.m4b` / `.m4a` / `.mp4` QuickTime `tref/chap` or Nero `chpl` chapters
    let ext_lc = path_obj
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(ext_lc.as_str(), "m4b" | "m4a" | "mp4") {
        if let Ok(mut f) = File::open(path_obj) {
            if let Ok(meta) = f.metadata() {
                let chaps = extract_m4b_chapters_from_reader(&mut f, meta.len());
                if chaps.len() >= 2 {
                    return Some((
                        base_path.to_string(),
                        String::new(),
                        String::new(),
                        String::new(),
                        chaps,
                    ));
                }
            }
        }
    }

    None
}

// ============================================================================
// Remote Track Lookup & Prefetch Helpers (Navidrome & Jellyfin)
// ============================================================================

#[derive(Clone)]
struct RemoteLookupInfo {
    is_jellyfin: bool,
    local_path: String,
    song_id: String,
    cover_id: String,
    suffix: String,
    title: String,
    artist: String,
    album: String,
    duration_ms: u32,
    bitrate_kbps: u32,
    sample_rate: u32,
}

fn lookup_remote_track_info(uri: &str) -> Option<RemoteLookupInfo> {
    let clean = uri
        .strip_prefix("uipod-nd://")
        .or_else(|| uri.strip_prefix("uipod-jf://"))
        .unwrap_or(uri);

    let (nav_arc, jf_arc) = with_bridge(|b| (Arc::clone(&b.nav_catalog), Arc::clone(&b.jf_catalog)));

    if let Ok(nav) = nav_arc.lock() {
        for r in &nav.tracks {
            let p = nav.arena.get(r.path);
            let sid = nav.arena.get(r.song_id);
            if p == uri || p == clean || (!sid.is_empty() && sid == clean) {
                return Some(RemoteLookupInfo {
                    is_jellyfin: false,
                    local_path: p.to_string(),
                    song_id: sid.to_string(),
                    cover_id: nav.arena.get(r.cover_id).to_string(),
                    suffix: nav.arena.get(r.suffix).to_string(),
                    title: nav.arena.get(r.title).to_string(),
                    artist: nav.arena.get(r.artist).to_string(),
                    album: nav.arena.get(r.album).to_string(),
                    duration_ms: r.duration_ms,
                    bitrate_kbps: r.bitrate_kbps as u32,
                    sample_rate: r.sample_rate.max(44_100),
                });
            }
        }
    }

    if let Ok(jf) = jf_arc.lock() {
        for r in &jf.tracks {
            let p = jf.arena.get(r.path);
            let sid = jf.arena.get(r.song_id);
            if p == uri || p == clean || (!sid.is_empty() && sid == clean) {
                return Some(RemoteLookupInfo {
                    is_jellyfin: true,
                    local_path: p.to_string(),
                    song_id: sid.to_string(),
                    cover_id: jf.arena.get(r.cover_id).to_string(),
                    suffix: jf.arena.get(r.suffix).to_string(),
                    title: jf.arena.get(r.title).to_string(),
                    artist: jf.arena.get(r.artist).to_string(),
                    album: jf.arena.get(r.album).to_string(),
                    duration_ms: r.duration_ms,
                    bitrate_kbps: r.bitrate_kbps as u32,
                    sample_rate: r.sample_rate.max(44_100),
                });
            }
        }
    }
    None
}

pub fn is_remote_track_uri(uri: &str) -> bool {
    if uri.is_empty() {
        return false;
    }
    if uri.starts_with("uipod-nd://") || uri.starts_with("uipod-jf://") {
        return true;
    }
    if let Ok(cs) = CString::new(uri) {
        unsafe {
            if tp_navidrome_is_track_path(cs.as_ptr())
                || tp_jellyfin_is_audio_track_path(cs.as_ptr())
            {
                return true;
            }
        }
    }
    lookup_remote_track_info(uri).is_some()
}

fn enqueue_upcoming_remote_prefetches() {
    let upcoming: Vec<String> = with_bridge(|b| {
        let mut out = Vec::with_capacity(3);
        for step in 1..=3 {
            if let Some(ord) = b.resolve_steps(step) {
                if let Some(&phys) = b.order.get(ord) {
                    if let Some(t) = b.tracks.get(phys) {
                        out.push(t.uri.clone());
                    }
                }
            }
        }
        out
    });

    let mut nav_batch: Vec<(CString, CString, CString)> = Vec::new();
    for u in upcoming {
        let Some(info) = lookup_remote_track_info(&u) else {
            continue;
        };
        if info.is_jellyfin {
            if let (Ok(lp), Ok(sid), Ok(suf), Ok(cid)) = (
                CString::new(info.local_path),
                CString::new(info.song_id),
                CString::new(info.suffix),
                CString::new(info.cover_id),
            ) {
                unsafe {
                    tp_jellyfin_prefetch_audio(
                        lp.as_ptr(),
                        sid.as_ptr(),
                        suf.as_ptr(),
                        cid.as_ptr(),
                    );
                }
            }
        } else if nav_batch.len() < 3 {
            if let (Ok(lp), Ok(sid), Ok(cid)) = (
                CString::new(info.local_path),
                CString::new(info.song_id),
                CString::new(info.cover_id),
            ) {
                nav_batch.push((lp, sid, cid));
            }
        }
    }

    if !nav_batch.is_empty() {
        let empty = CString::default();
        let p = |idx: usize| -> (*const c_char, *const c_char, *const c_char) {
            nav_batch
                .get(idx)
                .map(|(a, b, c)| (a.as_ptr(), b.as_ptr(), c.as_ptr()))
                .unwrap_or((empty.as_ptr(), empty.as_ptr(), empty.as_ptr()))
        };
        let (p1, s1, c1) = p(0);
        let (p2, s2, c2) = p(1);
        let (p3, s3, c3) = p(2);
        unsafe {
            tp_navidrome_enqueue_prefetch3(p1, s1, c1, p2, s2, c2, p3, s3, c3);
        }
    }
}

// ============================================================================
// All 30 `uipod_rs_host_*` C -> Rust Callbacks (`apps/uipod_legacy_audio_bridge.h`)
// ============================================================================

#[no_mangle]
pub extern "C" fn uipod_rs_host_queue_check(steps: c_int) -> bool {
    with_bridge(|b| b.resolve_steps(steps).is_some())
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_host_queue_peek(
    steps: c_int,
    out_uri: *mut c_char,
    cap: usize,
) -> bool {
    let uri_opt = with_bridge(|b| {
        let ord = b.resolve_steps(steps)?;
        let &phys = b.order.get(ord)?;
        b.tracks.get(phys).map(|t| t.uri.clone())
    });
    match uri_opt {
        Some(u) if !u.is_empty() => {
            unsafe { write_c_buf(out_uri, cap, &u) };
            true
        }
        _ => {
            if !out_uri.is_null() && cap > 0 {
                unsafe { *out_uri = 0 };
            }
            false
        }
    }
}

#[no_mangle]
pub extern "C" fn uipod_rs_host_queue_advance(steps: c_int) -> c_int {
    with_bridge(|b| {
        if let Some(next_ord) = b.resolve_steps(steps) {
            b.cursor = next_ord;
            next_ord as c_int
        } else {
            -1
        }
    })
}

#[no_mangle]
pub extern "C" fn uipod_rs_host_queue_skip_broken(steps: c_int) {
    with_bridge(|b| b.skip_broken(steps));
}

#[no_mangle]
pub extern "C" fn uipod_rs_host_queue_index() -> c_int {
    with_bridge(|b| {
        if b.order.is_empty() {
            -1
        } else {
            b.cursor.min(b.order.len() - 1) as c_int
        }
    })
}

#[no_mangle]
pub extern "C" fn uipod_rs_host_queue_len() -> c_int {
    with_bridge(|b| b.order.len() as c_int)
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_host_queue_at(
    index: c_int,
    out_uri: *mut c_char,
    cap: usize,
) -> bool {
    if index < 0 {
        return false;
    }
    let uri_opt = with_bridge(|b| {
        let &phys = b.order.get(index as usize)?;
        b.tracks.get(phys).map(|t| t.uri.clone())
    });
    match uri_opt {
        Some(u) if !u.is_empty() => {
            unsafe { write_c_buf(out_uri, cap, &u) };
            true
        }
        _ => false,
    }
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_host_on_resume_update(
    uri: *const c_char,
    elapsed_ms: u32,
    length_ms: u32,
) {
    let u = unsafe { cstr_to_string(uri) };
    if !u.is_empty() {
        with_bridge(|b| {
            b.pending_resume = Some((u, elapsed_ms, length_ms));
        });
    }
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_host_is_remote_uri(uri: *const c_char) -> bool {
    let u = unsafe { cstr_to_string(uri) };
    is_remote_track_uri(&u)
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_host_fill_remote_metadata(
    uri: *const c_char,
    title: *mut c_char,
    title_cap: usize,
    artist: *mut c_char,
    artist_cap: usize,
    album: *mut c_char,
    album_cap: usize,
    length_ms: *mut u32,
    bitrate_kbps: *mut u32,
    freq_hz: *mut u32,
) -> bool {
    let u = unsafe { cstr_to_string(uri) };
    let Some(info) = lookup_remote_track_info(&u) else {
        return false;
    };
    unsafe {
        write_c_buf(title, title_cap, &info.title);
        write_c_buf(artist, artist_cap, &info.artist);
        write_c_buf(album, album_cap, &info.album);
        if !length_ms.is_null() {
            *length_ms = info.duration_ms;
        }
        if !bitrate_kbps.is_null() {
            *bitrate_kbps = info.bitrate_kbps;
        }
        if !freq_hz.is_null() {
            *freq_hz = info.sample_rate;
        }
    }
    true
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_host_prepare_remote_uri(
    uri: *const c_char,
    local_out: *mut c_char,
    local_cap: usize,
) -> c_int {
    let u = unsafe { cstr_to_string(uri) };
    let (offline, cur_uri) = with_bridge(|b| {
        (
            b.offline_mode,
            b.current_track().map(|t| t.uri.clone()).unwrap_or_default(),
        )
    });

    let Some(info) = lookup_remote_track_info(&u) else {
        if Path::new(&u).is_file() {
            unsafe { write_c_buf(local_out, local_cap, &u) };
            return 0;
        }
        return -1;
    };

    unsafe { write_c_buf(local_out, local_cap, &info.local_path) };

    if Path::new(&info.local_path).is_file() {
        enqueue_upcoming_remote_prefetches();
        return 0;
    }
    if offline {
        return -1;
    }

    // If preparing a lookahead track while another track is already playing, kick off background
    // prefetch and return 0 so `playback.c` pauses RAM buffering cleanly without stalling audio!
    let is_foreground_target = u == cur_uri || info.local_path == cur_uri || (c_audio_status() & 1) == 0;
    if !is_foreground_target {
        enqueue_upcoming_remote_prefetches();
        return 0;
    }

    let mut err = [0 as c_char; 160];
    let rc = if info.is_jellyfin {
        if let (Ok(lp), Ok(sid), Ok(suf), Ok(cid)) = (
            CString::new(info.local_path.as_str()),
            CString::new(info.song_id.as_str()),
            CString::new(info.suffix.as_str()),
            CString::new(info.cover_id.as_str()),
        ) {
            unsafe {
                tp_jellyfin_ensure_audio_cached(
                    lp.as_ptr(),
                    sid.as_ptr(),
                    suf.as_ptr(),
                    cid.as_ptr(),
                    0,
                    None,
                    std::ptr::null_mut(),
                    err.as_mut_ptr(),
                    err.len(),
                )
            }
        } else {
            -1
        }
    } else if let (Ok(lp), Ok(sid), Ok(cid)) = (
        CString::new(info.local_path.as_str()),
        CString::new(info.song_id.as_str()),
        CString::new(info.cover_id.as_str()),
    ) {
        unsafe {
            tp_navidrome_ensure_track_cached(
                lp.as_ptr(),
                sid.as_ptr(),
                cid.as_ptr(),
                None,
                std::ptr::null_mut(),
                err.as_mut_ptr(),
                err.len(),
            )
        }
    } else {
        -1
    };

    if rc < 0 {
        let msg = unsafe { cstr_to_string(err.as_ptr()) };
        if !msg.is_empty() {
            with_bridge(|b| b.pending_toasts.push(msg));
        }
        return -1;
    }

    enqueue_upcoming_remote_prefetches();
    0
}

#[no_mangle]
pub extern "C" fn uipod_rs_host_allow_peek_offset(steps: c_int) -> bool {
    steps <= 3
}

#[no_mangle]
pub extern "C" fn uipod_rs_host_take_prefetch_done() -> bool {
    tp_navidrome_take_prefetch_done() || tp_jellyfin_take_prefetch_done()
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_host_on_track_change(
    uri: *const c_char,
    title: *const c_char,
    artist: *const c_char,
    album: *const c_char,
    length_ms: u32,
) {
    let u = unsafe { cstr_to_string(uri) };
    let is_remote = is_remote_track_uri(&u);

    if let Some(info) = lookup_remote_track_info(&u) {
        if !info.is_jellyfin {
            if let Ok(sid) = CString::new(info.song_id) {
                unsafe { tp_navidrome_notify_track_start(sid.as_ptr()) };
            }
        }
        enqueue_upcoming_remote_prefetches();
    }

    // Refresh cached chapters for the active track
    if let Some((_, _, _, _, chaps)) = load_chapters_pure(&u, None) {
        with_bridge(|b| {
            b.chapters_uri = u.clone();
            b.chapters = chaps;
        });
    } else {
        with_bridge(|b| {
            if b.chapters_uri != u {
                b.chapters_uri.clear();
                b.chapters.clear();
            }
        });
    }

    let empty = CString::default();
    let now_u = now_unix_secs();
    let now_m = now_mono_ms();
    unsafe {
        let _ = tp_lastfm_on_track_start(
            if uri.is_null() { empty.as_ptr() } else { uri },
            if artist.is_null() { empty.as_ptr() } else { artist },
            if title.is_null() { empty.as_ptr() } else { title },
            if album.is_null() { empty.as_ptr() } else { album },
            empty.as_ptr(),
            0,
            length_ms as u64,
            is_remote,
            now_u,
            now_m,
        );
        let _ = tp_listenbrainz_on_track_start(
            if uri.is_null() { empty.as_ptr() } else { uri },
            if artist.is_null() { empty.as_ptr() } else { artist },
            if title.is_null() { empty.as_ptr() } else { title },
            if album.is_null() { empty.as_ptr() } else { album },
            empty.as_ptr(),
            0,
            length_ms as u64,
            is_remote,
            now_u,
            now_m,
        );
    }
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_host_on_track_finish(
    uri: *const c_char,
    _title: *const c_char,
    _artist: *const c_char,
    _album: *const c_char,
    elapsed_ms: u32,
    length_ms: u32,
) {
    let u = unsafe { cstr_to_string(uri) };
    if let Some(info) = lookup_remote_track_info(&u) {
        if !info.is_jellyfin {
            if let Ok(sid) = CString::new(info.song_id) {
                unsafe {
                    tp_navidrome_notify_track_played(
                        sid.as_ptr(),
                        elapsed_ms / 1000,
                        length_ms / 1000,
                    );
                }
            }
        }
    }
    let now_m = now_mono_ms();
    let _ = tp_lastfm_on_track_finish(now_m);
    let _ = tp_listenbrainz_on_track_finish(now_m);
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_host_load_chapters(
    audio_path: *const c_char,
    embedded_cue_text: *const c_char,
    embedded_cue_len: usize,
    out_cue: *mut CuesheetC,
) -> bool {
    if audio_path.is_null() || out_cue.is_null() {
        return false;
    }
    let ap = unsafe { cstr_to_string(audio_path) };
    if ap.is_empty() {
        return false;
    }
    let emb_slice = if !embedded_cue_text.is_null() && embedded_cue_len > 0 {
        Some(unsafe { std::slice::from_raw_parts(embedded_cue_text as *const u8, embedded_cue_len) })
    } else {
        None
    };

    let Some((src_path, cue_title, cue_perf, cue_songw, chaps)) = load_chapters_pure(&ap, emb_slice)
    else {
        return false;
    };
    if chaps.is_empty() {
        return false;
    }

    unsafe {
        std::ptr::write_bytes(out_cue as *mut u8, 0, std::mem::size_of::<CuesheetC>());
        let dst = &mut *out_cue;
        write_c_arr(&mut dst.path, &src_path);
        write_c_arr(&mut dst.file, &ap);
        write_c_arr(&mut dst.title, &cue_title);
        write_c_arr(&mut dst.performer, &cue_perf);
        write_c_arr(&mut dst.songwriter, &cue_songw);
        let cnt = chaps.len().min(128);
        dst.track_count = cnt as c_int;
        dst.curr_track_idx = 0;
        dst.curr_track = std::ptr::null_mut();
        for (i, ch) in chaps.iter().take(cnt).enumerate() {
            write_c_arr(&mut dst.tracks[i].title, &ch.title);
            write_c_arr(&mut dst.tracks[i].performer, &ch.performer);
            write_c_arr(&mut dst.tracks[i].songwriter, &ch.songwriter);
            dst.tracks[i].offset = ch.start_ms as c_ulong;
        }
    }

    with_bridge(|b| {
        b.chapters_uri = ap;
        b.chapters = chaps;
    });
    true
}

#[no_mangle]
pub extern "C" fn uipod_rs_host_library_music_count() -> c_int {
    with_bridge(|b| {
        let merged = b.ensure_merged_view();
        merged
            .tracks
            .iter()
            .filter(|t| t.category == uipod_library::CAT_MUSIC)
            .count() as c_int
    })
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_host_library_music_at(
    index: c_int,
    path_out: *mut c_char,
    path_cap: usize,
    artist_out: *mut c_char,
    artist_cap: usize,
    title_out: *mut c_char,
    title_cap: usize,
    duration_ms_out: *mut u32,
) -> bool {
    if index < 0 {
        return false;
    }
    let found = with_bridge(|b| {
        let merged = b.ensure_merged_view();
        merged
            .tracks
            .iter()
            .filter(|t| t.category == uipod_library::CAT_MUSIC)
            .nth(index as usize)
            .cloned()
    });
    let Some(t) = found else {
        return false;
    };
    unsafe {
        write_c_buf(path_out, path_cap, &t.path);
        let artist = if !t.artist.is_empty() {
            &t.artist
        } else {
            &t.browse_artist
        };
        write_c_buf(artist_out, artist_cap, artist);
        write_c_buf(title_out, title_cap, &t.title);
        if !duration_ms_out.is_null() {
            *duration_ms_out = t.duration_ms;
        }
    }
    true
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_host_play_single_at_ms(
    path: *const c_char,
    seek_ms: u32,
) -> bool {
    let p = unsafe { cstr_to_string(path) };
    if p.is_empty() {
        return false;
    }
    let item = build_minimal_track_item(&p);
    with_bridge(|b| {
        b.set_queue(vec![item], 0, now_mono_ms());
    });
    // Bridge lock dropped BEFORE calling C audio!
    c_audio_play_current(seek_ms)
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_host_hud_progress_begin(
    title: *const c_char,
    detail: *const c_char,
    progress: f32,
) -> u32 {
    let handle = NEXT_HUD_HANDLE.fetch_add(1, Ordering::Relaxed).max(1);
    let t = unsafe { cstr_to_string(title) };
    let d = unsafe { cstr_to_string(detail) };
    let prog = (progress >= 0.0).then_some(progress.clamp(0.0, 1.0));
    with_bridge(|b| {
        b.pending_hud_ops.push(BridgeHudOp::Begin {
            handle,
            title: t,
            detail: d,
            progress: prog,
        });
    });
    handle
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_host_hud_progress_update(
    handle: u32,
    title: *const c_char,
    detail: *const c_char,
    progress: f32,
) {
    let t = unsafe { cstr_to_string(title) };
    let d = unsafe { cstr_to_string(detail) };
    let prog = (progress >= 0.0).then_some(progress.clamp(0.0, 1.0));
    with_bridge(|b| {
        b.pending_hud_ops.push(BridgeHudOp::Update {
            handle,
            title: t,
            detail: d,
            progress: prog,
        });
    });
}

#[no_mangle]
pub extern "C" fn uipod_rs_host_hud_progress_end(handle: u32) {
    with_bridge(|b| {
        b.pending_hud_ops.push(BridgeHudOp::End { handle });
    });
}

#[no_mangle]
pub extern "C" fn uipod_rs_host_is_headless() -> bool {
    is_headless_flag()
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_host_get_drawable_size(out_w: *mut c_int, out_h: *mut c_int) {
    let (w, h) = get_drawable_size_atomic();
    unsafe {
        if !out_w.is_null() {
            *out_w = w as c_int;
        }
        if !out_h.is_null() {
            *out_h = h as c_int;
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_host_get_analog_sticks(
    lx: *mut c_int,
    ly: *mut c_int,
    rx: *mut c_int,
    ry: *mut c_int,
) {
    unsafe {
        if !lx.is_null() {
            *lx = ANALOG_LX.load(Ordering::Relaxed);
        }
        if !ly.is_null() {
            *ly = ANALOG_LY.load(Ordering::Relaxed);
        }
        if !rx.is_null() {
            *rx = ANALOG_RX.load(Ordering::Relaxed);
        }
        if !ry.is_null() {
            *ry = ANALOG_RY.load(Ordering::Relaxed);
        }
    }
}

#[no_mangle]
pub extern "C" fn uipod_rs_host_set_analog_dpad_suppressed(suppressed: bool) {
    ANALOG_DPAD_SUPPRESSED.store(suppressed, Ordering::Release);
}

#[no_mangle]
pub extern "C" fn uipod_rs_host_on_sink_disconnected() {
    SINK_DISCONNECTED.store(true, Ordering::Release);
}

#[no_mangle]
pub extern "C" fn uipod_rs_host_on_android_volume_ddb(ddb: i32) {
    ANDROID_VOL_DDB.store(ddb, Ordering::Release);
    ANDROID_VOL_SEQ.fetch_add(1, Ordering::AcqRel);
}

#[no_mangle]
pub extern "C" fn uipod_rs_host_android_pump_events() {
    let hook = with_bridge(|b| b.android_pump_hook);
    if let Some(f) = hook {
        f();
    }
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_host_toast(msg: *const c_char) {
    let s = unsafe { cstr_to_string(msg) };
    if !s.is_empty() {
        with_bridge(|b| b.pending_toasts.push(s));
    }
}

pub fn build_minimal_track_item(uri: &str) -> TrackItem {
    let parsed_nsf = uipod_nsf::SubtrackUri::parse(uri);
    let base = parsed_nsf.file_path;
    let fname = base.rsplit('/').next().unwrap_or(base);
    let title = fname
        .rsplit_once('.')
        .map(|(s, _)| s)
        .unwrap_or(fname)
        .to_string();
    let ext = fname
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_uppercase())
        .unwrap_or_default();
    TrackItem {
        id: uri.to_string(),
        uri: uri.to_string(),
        title,
        codec: ext,
        is_nsf: parsed_nsf.subtrack_index.is_some() || uipod_nsf::is_nsf_path(base),
        nsf_subtrack: parsed_nsf.subtrack_index,
        is_remote: is_remote_track_uri(uri),
        is_cached: Path::new(base).is_file(),
        ..Default::default()
    }
}
