//! Pure-Rust shared host runtime state, active `AudioEngine` registry, remote stream
//! resolver/prefetcher, `uipod-track-intel` live coordinator, and `DJ Mixer` (`ManualDjCore`)
//! session controller — 100% preemptive OS-threaded audio with zero C coroutines.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use uipod_audio::decoder::QueueTrack;
use uipod_audio::dsp::TrackReplayGain;
use uipod_audio::seqlock::PlaybackStatus;
use uipod_audio::sink::{AudioSink, NullTestSink};
use uipod_audio::AudioEngine;
use uipod_core::{
    extract_m4b_chapters_from_reader, parse_cuesheet_bytes, ChapterTrack, TrackItem,
};
use uipod_dj::{
    prepare_streaming_deck_track, register_opus_decoder_fns, DeckAtomicControls, DeckRefillWorker,
    LoadedDeckTrack, ManualDjCore, OpusHostFns, RefillCmd,
};
use uipod_jellyfin::{
    tp_jellyfin_ensure_audio_cached, tp_jellyfin_is_audio_track_path, tp_jellyfin_prefetch_audio,
};
use uipod_lastfm::{tp_lastfm_on_track_finish, tp_lastfm_on_track_start};
use uipod_library::{
    JellyfinCatalog, LibraryCoordinator, MergedCatalogView, NavidromeCatalog, CAT_MUSIC,
};
use uipod_listenbrainz::{tp_listenbrainz_on_track_finish, tp_listenbrainz_on_track_start};
use uipod_navidrome::{
    tp_navidrome_enqueue_prefetch3, tp_navidrome_ensure_track_cached, tp_navidrome_is_track_path,
    tp_navidrome_notify_track_played, tp_navidrome_notify_track_start,
};
use uipod_plugin_sdk::{
    DjCueAction, DjDeckId, DjLoopLength, DjTempoMode, PluginDjTelemetry, PluginLiveTelemetry,
    PluginTrackAnalysis,
};
use uipod_track_intel::{
    audio_tap_clear, compute_track_key_hash, normalize_track_id, publish_live_frame,
    read_active_analysis, read_live_frame, read_synced_apu_telemetry, read_synced_s16_window,
    AnalyzeRequest, LiveTelemetryEngine, TrackIntelCoordinator, TrackKeyInput,
};

use crate::storage::{load_playlist_tracks, list_all_playlists, HostPaths};
use uipod_core::host::MediaSource;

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
pub enum RuntimeHudOp {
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

pub struct SharedRuntimeState {
    pub tracks: Vec<TrackItem>,
    pub track_ids: Vec<u64>,
    pub order: Vec<usize>,
    pub cursor: usize,
    pub repeat_mode: u8,
    pub shuffle: bool,
    pub queue_context: Option<String>,
    next_track_id: u64,

    pub last_audible_track_id: u64,
    pub last_audible_uri: String,
    pub last_audible_dur_ms: u32,
    pub last_audible_elapsed_ms: u32,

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
    pub pending_hud_ops: Vec<RuntimeHudOp>,
    pub codec_dir: Option<String>,
    pub data_dir: PathBuf,
    pub paths_snapshot: Option<HostPaths>,
}

impl Default for SharedRuntimeState {
    fn default() -> Self {
        Self {
            tracks: Vec::new(),
            track_ids: Vec::new(),
            order: Vec::new(),
            cursor: 0,
            repeat_mode: 0,
            shuffle: false,
            queue_context: None,
            next_track_id: 1,
            last_audible_track_id: 0,
            last_audible_uri: String::new(),
            last_audible_dur_ms: 0,
            last_audible_elapsed_ms: 0,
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
            codec_dir: None,
            data_dir: PathBuf::new(),
            paths_snapshot: None,
        }
    }
}

impl SharedRuntimeState {
    fn alloc_track_id(&mut self) -> u64 {
        let id = self.next_track_id.max(1);
        self.next_track_id = id.wrapping_add(1).max(1);
        id
    }

    pub fn set_ordered_queue(
        &mut self,
        items: Vec<TrackItem>,
        current_idx: usize,
        context: Option<String>,
    ) {
        // Preserve existing `track_id` for the currently active `(uri, idx)` when updating upcoming queue
        let prev_active_pair = self
            .order
            .get(self.cursor)
            .and_then(|&p| Some((self.tracks.get(p)?.uri.clone(), *self.track_ids.get(p)?)));

        let n = items.len();
        let mut ids = Vec::with_capacity(n);
        let clamped_cur = if n == 0 { 0 } else { current_idx.min(n - 1) };
        for (i, it) in items.iter().enumerate() {
            if i == clamped_cur {
                if let Some((ref prev_uri, prev_id)) = prev_active_pair {
                    if prev_uri == &it.uri && prev_id != 0 {
                        ids.push(prev_id);
                        continue;
                    }
                }
            }
            ids.push(self.alloc_track_id());
        }
        self.tracks = items;
        self.track_ids = ids;
        self.order = (0..n).collect();
        self.cursor = clamped_cur;
        self.queue_context = context;
    }

    pub fn set_queue(&mut self, items: Vec<TrackItem>, start_idx: usize, seed: u64) {
        let n = items.len();
        let mut ids = Vec::with_capacity(n);
        for _ in 0..n {
            ids.push(self.alloc_track_id());
        }
        self.tracks = items;
        self.track_ids = ids;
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
        let id = self.alloc_track_id();
        if self.tracks.is_empty() {
            self.tracks.push(item);
            self.track_ids.push(id);
            self.order = vec![0];
            self.cursor = 0;
            return;
        }
        let phys_idx = self.tracks.len();
        self.tracks.push(item);
        self.track_ids.push(id);
        let ins_pos = (self.cursor + 1).min(self.order.len());
        self.order.insert(ins_pos, phys_idx);
    }

    pub fn enqueue_back(&mut self, items: &[TrackItem]) {
        for it in items {
            let id = self.alloc_track_id();
            let phys_idx = self.tracks.len();
            self.tracks.push(it.clone());
            self.track_ids.push(id);
            self.order.push(phys_idx);
        }
    }

    #[inline]
    pub fn current_track(&self) -> Option<&TrackItem> {
        let &phys = self.order.get(self.cursor)?;
        self.tracks.get(phys)
    }

    #[inline]
    pub fn current_track_id(&self) -> u64 {
        self.order
            .get(self.cursor)
            .and_then(|&phys| self.track_ids.get(phys).copied())
            .unwrap_or(0)
    }

    pub fn resolve_steps(&self, steps: i32, manual_skip: bool) -> Option<usize> {
        let n = self.order.len();
        if n == 0 {
            return None;
        }
        if steps == 0 {
            return (self.cursor < n).then_some(self.cursor);
        }
        let eff_repeat = if self.repeat_mode == 2 {
            if manual_skip {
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
            Some((raw.rem_euclid(n as isize)) as usize)
        } else {
            None
        }
    }

    pub fn build_engine_queue_tracks(&self) -> Vec<QueueTrack> {
        let codec_dir = self.codec_dir.clone();
        self.order
            .iter()
            .filter_map(|&phys| {
                let t = self.tracks.get(phys)?;
                let tid = self.track_ids.get(phys).copied().unwrap_or(1);
                let kh = compute_track_key_for_item(t);
                let bpm_hint = (kh != 0)
                    .then(|| TrackIntelCoordinator::global().lookup(kh))
                    .flatten()
                    .filter(|r| r.bpm > 0.0 && r.bpm_confidence > 0.0)
                    .map(|r| (r.bpm, r.bpm_confidence, Some(r.first_beat_offset_ms)));
                Some(QueueTrack {
                    track_id: tid,
                    uri: t.uri.clone(),
                    title: t.title.clone(),
                    artist: t.artist.clone(),
                    album: t.album.clone(),
                    track_num: t.track_num as i32,
                    duration_ms: t.duration_ms,
                    subrange_start_ms: 0,
                    subrange_end_ms: None,
                    replaygain: TrackReplayGain::default(),
                    bpm_hint,
                    codec_dir: codec_dir.clone(),
                    mock_codec_header_addr: None,
                })
            })
            .collect()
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

fn runtime_slot() -> &'static Mutex<SharedRuntimeState> {
    static STATE: OnceLock<Mutex<SharedRuntimeState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(SharedRuntimeState::default()))
}

#[cfg(test)]
pub static TEST_HOST_SERIAL: Mutex<()> = Mutex::new(());

pub fn with_runtime<R>(f: impl FnOnce(&mut SharedRuntimeState) -> R) -> R {
    let mut guard = runtime_slot().lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard)
}

pub fn ensure_merged_view_lock_free() -> Arc<MergedCatalogView> {
    let (l_gen, r_gen, offline, lib_coord, nav_arc, jf_arc) = {
        let guard = runtime_slot().lock().unwrap_or_else(|e| e.into_inner());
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

    let mut guard = runtime_slot().lock().unwrap_or_else(|e| e.into_inner());
    if guard.lib_coord.generation() == l_gen
        && guard.remote_gen == r_gen
        && guard.offline_mode == offline
    {
        guard.merged_cache = Some(Arc::clone(&built));
    }
    built
}

// ============================================================================
// Active `AudioEngine` Lifecycle & Deterministic Test Sink Driver
// ============================================================================

struct ActiveEngineSlot {
    engine: Option<Arc<AudioEngine>>,
    null_sink: Option<NullTestSink>,
}

fn engine_slot() -> &'static Mutex<ActiveEngineSlot> {
    static SLOT: OnceLock<Mutex<ActiveEngineSlot>> = OnceLock::new();
    SLOT.get_or_init(|| {
        Mutex::new(ActiveEngineSlot {
            engine: None,
            null_sink: None,
        })
    })
}

pub fn resolve_codec_dir(paths: &HostPaths) -> Option<String> {
    let rb_codecs = paths.rb_dir.join("codecs");
    if rb_codecs.exists() {
        return Some(rb_codecs.to_string_lossy().into_owned());
    }
    if let Some(native_dir) = std::env::var_os("UIPOD_NATIVE_LIB_DIR") {
        let p = PathBuf::from(native_dir);
        if p.exists() {
            return Some(p.to_string_lossy().into_owned());
        }
    }
    Some(rb_codecs.to_string_lossy().into_owned())
}

pub fn create_platform_audio_engine(
    paths: &HostPaths,
    start_headless: bool,
) -> (Arc<AudioEngine>, Option<NullTestSink>) {
    let codec_dir = resolve_codec_dir(paths);
    with_runtime(|rt| {
        rt.codec_dir = codec_dir;
        rt.data_dir = paths.data_dir.clone();
        rt.paths_snapshot = Some(paths.clone());
    });

    TrackIntelCoordinator::global().init(paths.data_dir.join("track_intel.db"), None);

    #[cfg(all(not(test), target_os = "linux", not(target_os = "android")))]
    let (engine, null_sink) = {
        let audiodev_env = std::env::var("AUDIODEV")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let eng = AudioEngine::new_with_sink_factory(48_000, 8192, move |rc, br| {
            let sink = uipod_audio::sink::AlsaSink::start(
                audiodev_env,
                rc,
                br,
                Some(Arc::new(mark_sink_disconnected)),
            );
            Ok(Box::new(sink))
        })
        .expect("Failed to initialize AlsaSink AudioEngine");
        (Arc::new(eng), None)
    };

    #[cfg(all(not(test), target_os = "android"))]
    let (engine, null_sink) = {
        uipod_audio::sink::register_android_volume_callback(Arc::new(notify_android_volume_ddb));
        match AudioEngine::new_with_sink_factory(48_000, 8192, |rc, br| {
            let sink = uipod_audio::sink::SdlAndroidSink::open(rc, br)?;
            Ok(Box::new(sink))
        }) {
            Ok(eng) => (Arc::new(eng), None),
            Err(_) => {
                let (eng, ns) = AudioEngine::new_with_null_sink(48_000, 2048);
                (Arc::new(eng), Some(ns))
            }
        }
    };

    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    let (engine, null_sink) = {
        let (eng, ns) = AudioEngine::new_with_null_sink(48_000, 2048);
        (Arc::new(eng), Some(ns))
    };

    engine.set_stream_prepare_hook(Some(Arc::new(prepare_remote_stream_for_engine)));
    if start_headless {
        engine.set_background_mode(true);
    }

    if let Ok(mut g) = engine_slot().lock() {
        g.engine = Some(Arc::clone(&engine));
        g.null_sink = null_sink.clone();
    }
    (engine, null_sink)
}

pub fn active_engine() -> Option<Arc<AudioEngine>> {
    engine_slot()
        .lock()
        .ok()
        .and_then(|g| g.engine.as_ref().map(Arc::clone))
}

pub fn shutdown_active_engine() {
    if let Ok(mut g) = engine_slot().lock() {
        if let Some(ref eng) = g.engine {
            eng.stop();
        }
        g.null_sink = None;
        g.engine = None;
    }
}

/// Deterministic offline render step (`ms` of `48 kHz` audio) for host tests using `NullTestSink`.
pub fn test_step_audio_ms(delta_ms: u32) -> Vec<f32> {
    let (eng_opt, ns_opt) = engine_slot()
        .lock()
        .ok()
        .map(|g| (g.engine.clone(), g.null_sink.clone()))
        .unwrap_or((None, None));
    let (Some(eng), Some(ns)) = (eng_opt, ns_opt) else {
        return Vec::new();
    };
    eng.sync_commands();
    let sr = ns.sample_rate().max(8_000);
    let total_frames = (((sr as u64) * (delta_ms as u64)) / 1000) as usize;
    if total_frames == 0 {
        return Vec::new();
    }
    ns.render_frames(total_frames, 512)
}

/// Compute L/R hardware/sink attenuation (`ddb`, tenths of dB) from master volume, limit, and balance.
pub fn compute_stereo_volume_ddb(volume_ddb: i32, limit_ddb: i32, balance_pct: i8) -> (i32, i32) {
    let base = volume_ddb.min(limit_ddb).clamp(-600, 60);
    let bal = balance_pct.clamp(-100, 100) as i32;
    if bal == 0 {
        return (base, base);
    }
    let atten_ddb = |keep_pct: i32| -> i32 {
        if keep_pct <= 0 {
            -600
        } else {
            let lin = (keep_pct as f64) / 100.0;
            (base + (200.0 * lin.log10()).round() as i32).clamp(-600, 60)
        }
    };
    if bal > 0 {
        (atten_ddb(100 - bal), base)
    } else {
        (base, atten_ddb(100 + bal))
    }
}

// ============================================================================
// Atomics for Analog Sticks, Sink Disconnect & Android Volume
// ============================================================================

#[inline]
pub fn set_analog_sticks_atomic(lx: i32, ly: i32, rx: i32, ry: i32) {
    ANALOG_LX.store(lx, Ordering::Relaxed);
    ANALOG_LY.store(ly, Ordering::Relaxed);
    ANALOG_RX.store(rx, Ordering::Relaxed);
    ANALOG_RY.store(ry, Ordering::Relaxed);
}

#[inline]
pub fn get_analog_sticks_atomic() -> (i16, i16, i16, i16) {
    (
        ANALOG_LX.load(Ordering::Relaxed).clamp(-32_768, 32_767) as i16,
        ANALOG_LY.load(Ordering::Relaxed).clamp(-32_768, 32_767) as i16,
        ANALOG_RX.load(Ordering::Relaxed).clamp(-32_768, 32_767) as i16,
        ANALOG_RY.load(Ordering::Relaxed).clamp(-32_768, 32_767) as i16,
    )
}

#[inline]
pub fn set_analog_dpad_suppressed(suppressed: bool) {
    ANALOG_DPAD_SUPPRESSED.store(suppressed, Ordering::Release);
}

#[inline]
pub fn is_analog_dpad_suppressed() -> bool {
    ANALOG_DPAD_SUPPRESSED.load(Ordering::Acquire)
}

#[inline]
pub fn mark_sink_disconnected() {
    SINK_DISCONNECTED.store(true, Ordering::Release);
}

#[inline]
pub fn take_sink_disconnected() -> bool {
    SINK_DISCONNECTED.swap(false, Ordering::AcqRel)
}

#[inline]
pub fn notify_android_volume_ddb(ddb: i32) {
    ANDROID_VOL_DDB.store(ddb, Ordering::Release);
    ANDROID_VOL_SEQ.fetch_add(1, Ordering::AcqRel);
}

#[inline]
pub fn take_android_volume_ddb() -> Option<i32> {
    let cur = ANDROID_VOL_SEQ.load(Ordering::Acquire);
    let prev = LAST_SEEN_ANDROID_VOL_SEQ.swap(cur, Ordering::AcqRel);
    (cur != prev).then(|| ANDROID_VOL_DDB.load(Ordering::Acquire))
}

// ============================================================================
// String, Chapters & Minimal Track Helpers
// ============================================================================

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

pub fn build_minimal_track_item(uri: &str) -> TrackItem {
    let coord = with_runtime(|rt| Arc::clone(&rt.lib_coord));
    crate::storage::resolve_any_track_uri(uri, &coord)
}

pub fn track_needs_tag_enrichment(trk: &TrackItem) -> bool {
    if trk.uri.trim().is_empty() {
        return false;
    }
    let base = uipod_nsf::SubtrackUri::parse(&trk.uri).file_path;
    let stem = Path::new(base)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(base);
    trk.title.trim().is_empty()
        || trk.title == stem
        || trk.title == trk.uri
        || trk.artist.trim().is_empty()
        || trk.album.trim().is_empty()
        || trk.duration_ms == 0
}

pub fn enrich_track_item_in_place(trk: &mut TrackItem) {
    if !track_needs_tag_enrichment(trk) {
        return;
    }
    let coord = with_runtime(|rt| Arc::clone(&rt.lib_coord));
    let rich = crate::storage::resolve_any_track_uri(&trk.uri, &coord);
    let base = uipod_nsf::SubtrackUri::parse(&trk.uri).file_path;
    let stem = Path::new(base)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(base);

    if (trk.title.trim().is_empty() || trk.title == stem || trk.title == trk.uri)
        && !rich.title.trim().is_empty()
    {
        trk.title = rich.title;
    }
    if trk.artist.trim().is_empty() && !rich.artist.trim().is_empty() {
        trk.artist = rich.artist;
    }
    if trk.album.trim().is_empty() && !rich.album.trim().is_empty() {
        trk.album = rich.album;
    }
    if trk.genre.trim().is_empty() && !rich.genre.trim().is_empty() {
        trk.genre = rich.genre;
    }
    if trk.codec.trim().is_empty() && !rich.codec.trim().is_empty() {
        trk.codec = rich.codec;
    }
    if trk.samplerate.trim().is_empty() && !rich.samplerate.trim().is_empty() {
        trk.samplerate = rich.samplerate;
    }
    if trk.duration_ms == 0 && rich.duration_ms > 0 {
        trk.duration_ms = rich.duration_ms;
    }
    if trk.track_num == 0 && rich.track_num > 0 {
        trk.track_num = rich.track_num;
    }
    if trk.disc_num == 0 && rich.disc_num > 0 {
        trk.disc_num = rich.disc_num;
    }
    trk.is_nsf |= rich.is_nsf;
    if trk.nsf_subtrack.is_none() {
        trk.nsf_subtrack = rich.nsf_subtrack;
    }
    if trk.nsf_chip_flags == 0 {
        trk.nsf_chip_flags = rich.nsf_chip_flags;
    }
    if trk.nsf_loop_ms.is_none() {
        trk.nsf_loop_ms = rich.nsf_loop_ms;
    }
    trk.is_remote |= rich.is_remote;
    trk.is_cached = rich.is_cached;
}

pub fn load_chapters_pure(
    audio_path: &str,
    embedded_cue_bytes: Option<&[u8]>,
) -> Option<(String, String, String, String, Vec<ChapterTrack>)> {
    let base_path = uipod_nsf::SubtrackUri::parse(audio_path).file_path;
    let path_obj = Path::new(base_path);
    let parent_dir = path_obj.parent().and_then(|p| p.to_str());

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
// Remote Stream Resolver & Prefetcher (Navidrome & Jellyfin)
// ============================================================================

#[derive(Clone)]
pub(crate) struct RemoteLookupInfo {
    pub is_jellyfin: bool,
    pub local_path: String,
    pub song_id: String,
    pub cover_id: String,
    pub suffix: String,
}

pub(crate) fn lookup_remote_track_info(uri: &str) -> Option<RemoteLookupInfo> {
    let clean = uri
        .strip_prefix("uipod-nd://")
        .or_else(|| uri.strip_prefix("uipod-jf://"))
        .unwrap_or(uri);
    let (nav_arc, jf_arc) =
        with_runtime(|rt| (Arc::clone(&rt.nav_catalog), Arc::clone(&rt.jf_catalog)));

    if let Ok(nav) = nav_arc.lock() {
        if let Some(r) = nav
            .lookup_by_path(uri)
            .or_else(|| nav.lookup_by_path(clean))
            .or_else(|| nav.lookup_by_song_id(clean))
        {
            return Some(RemoteLookupInfo {
                is_jellyfin: false,
                local_path: nav.arena.get(r.path).to_string(),
                song_id: nav.arena.get(r.song_id).to_string(),
                cover_id: nav.arena.get(r.cover_id).to_string(),
                suffix: nav.arena.get(r.suffix).to_string(),
            });
        }
    }

    if let Ok(jf) = jf_arc.lock() {
        if let Some(r) = jf
            .lookup_track_by_path(uri)
            .or_else(|| jf.lookup_track_by_path(clean))
            .or_else(|| jf.lookup_track_by_song_id(clean))
        {
            return Some(RemoteLookupInfo {
                is_jellyfin: true,
                local_path: jf.arena.get(r.path).to_string(),
                song_id: jf.arena.get(r.song_id).to_string(),
                cover_id: jf.arena.get(r.cover_id).to_string(),
                suffix: jf.arena.get(r.suffix).to_string(),
            });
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
    let upcoming: Vec<String> = with_runtime(|rt| {
        let mut out = Vec::with_capacity(3);
        for step in 1..=3 {
            if let Some(ord) = rt.resolve_steps(step, false) {
                if let Some(&phys) = rt.order.get(ord) {
                    if let Some(t) = rt.tracks.get(phys) {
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
                    tp_jellyfin_prefetch_audio(lp.as_ptr(), sid.as_ptr(), suf.as_ptr(), cid.as_ptr());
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

unsafe extern "C" fn stream_epoch_cancel_trampoline(ctx: *mut c_void) -> u8 {
    if ctx.is_null() {
        return 0;
    }
    let start_epoch = unsafe { *(ctx as *const u64) };
    u8::from(active_engine().is_some_and(|eng| eng.current_flush_epoch() != start_epoch))
}

pub fn prepare_remote_stream_for_engine(
    track: &QueueTrack,
    is_foreground: bool,
) -> Result<String, String> {
    let base_uri = uipod_nsf::SubtrackUri::parse(&track.uri).file_path;
    let Some(info) = lookup_remote_track_info(&track.uri) else {
        return Ok(track.uri.clone());
    };

    if Path::new(&info.local_path).is_file() {
        enqueue_upcoming_remote_prefetches();
        return Ok(info.local_path);
    }

    let offline = with_runtime(|rt| rt.offline_mode);
    if offline {
        return Err("Offline Mode enabled".to_string());
    }

    if !is_foreground {
        enqueue_upcoming_remote_prefetches();
        return Err("Prefetching remote track in background".to_string());
    }

    let start_epoch = active_engine()
        .map(|eng| eng.current_flush_epoch())
        .unwrap_or(0);
    let cancel_ctx_ptr = &start_epoch as *const u64 as *mut c_void;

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
                    Some(stream_epoch_cancel_trampoline),
                    cancel_ctx_ptr,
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
                Some(stream_epoch_cancel_trampoline),
                cancel_ctx_ptr,
                err.as_mut_ptr(),
                err.len(),
            )
        }
    } else {
        -1
    };

    if rc < 0 {
        let msg = unsafe { cstr_to_string(err.as_ptr()) };
        if msg == "Cancelled" {
            return Err(msg);
        }
        if !msg.is_empty() {
            with_runtime(|rt| rt.pending_toasts.push(msg.clone()));
            return Err(msg);
        }
        return Err(format!("Failed to stream {base_uri}"));
    }

    enqueue_upcoming_remote_prefetches();
    Ok(info.local_path)
}

// ============================================================================
// Scrobble + Bookmark + `TrackIntel` Audible Transition & Live Telemetry
// ============================================================================

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(1_700_000_000)
}

fn now_mono_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

pub fn compute_track_key_for_item(trk: &TrackItem) -> u64 {
    if trk.uri.is_empty() {
        return 0;
    }
    let norm = normalize_track_id(&trk.uri, trk.nsf_subtrack);
    if norm.canonical_source_id.is_empty() {
        return 0;
    }
    let (file_size, mtime_sec) = std::fs::metadata(&norm.fs_path)
        .ok()
        .map(|m| {
            let mt = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            (m.len(), mt)
        })
        .unwrap_or((trk.duration_ms as u64, 0));
    compute_track_key_hash(&TrackKeyInput {
        canonical_source_id: &norm.canonical_source_id,
        file_size: file_size.max(1),
        mtime_sec,
        subtrack_index: norm.subtrack_index,
    })
}

pub fn build_analyze_request_for_item(trk: &TrackItem, high_priority: bool) -> AnalyzeRequest {
    let norm = normalize_track_id(&trk.uri, trk.nsf_subtrack);
    let (file_size, mtime_sec) = std::fs::metadata(&norm.fs_path)
        .ok()
        .map(|m| {
            let mt = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            (m.len(), mt)
        })
        .unwrap_or((trk.duration_ms as u64, 0));
    let key_hash = if norm.canonical_source_id.is_empty() {
        0
    } else {
        compute_track_key_hash(&TrackKeyInput {
            canonical_source_id: &norm.canonical_source_id,
            file_size: file_size.max(1),
            mtime_sec,
            subtrack_index: norm.subtrack_index,
        })
    };
    AnalyzeRequest {
        key_hash,
        fs_path: norm.fs_path,
        subtrack_index: norm.subtrack_index,
        slice_start_ms: 0,
        duration_ms: trk.duration_ms,
        sample_rate_hint: 48_000,
        title: trk.title.clone(),
        artist: trk.artist.clone(),
        album: trk.album.clone(),
        genre: trk.genre.clone(),
        tag_tbpm: None,
        high_priority,
    }
}

pub fn notify_audible_track_stopped() {
    let prev = with_runtime(|rt| {
        if rt.last_audible_track_id == 0 {
            None
        } else {
            rt.last_audible_track_id = 0;
            let u = std::mem::take(&mut rt.last_audible_uri);
            let el = rt.last_audible_elapsed_ms;
            let dur = rt.last_audible_dur_ms;
            rt.last_audible_elapsed_ms = 0;
            rt.last_audible_dur_ms = 0;
            Some((u, el, dur))
        }
    });
    if let Some((prev_uri, el_ms, dur_ms)) = prev {
        with_runtime(|rt| {
            rt.pending_resume = Some((prev_uri.clone(), el_ms, dur_ms));
        });
        finish_scrobble_for_uri(&prev_uri, el_ms, dur_ms);
        TrackIntelCoordinator::global().clear_active();
        audio_tap_clear();
    }
}

fn finish_scrobble_for_uri(uri: &str, elapsed_ms: u32, length_ms: u32) {
    if let Some(info) = lookup_remote_track_info(uri) {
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

pub fn notify_audible_track_transition(track_id: u64, trk: &TrackItem, elapsed_ms: u32) {
    if track_id == 0 || trk.uri.is_empty() {
        return;
    }
    let (changed, prev_finish, next_trk) = with_runtime(|rt| {
        if rt.last_audible_track_id == track_id {
            rt.last_audible_elapsed_ms = elapsed_ms;
            if trk.duration_ms > 0 {
                rt.last_audible_dur_ms = trk.duration_ms;
            }
            return (false, None, None);
        }
        let prev = (!rt.last_audible_uri.is_empty()).then(|| {
            (
                rt.last_audible_uri.clone(),
                rt.last_audible_elapsed_ms,
                rt.last_audible_dur_ms,
            )
        });
        rt.last_audible_track_id = track_id;
        rt.last_audible_uri = trk.uri.clone();
        rt.last_audible_elapsed_ms = elapsed_ms;
        rt.last_audible_dur_ms = trk.duration_ms;
        let upcoming = rt
            .resolve_steps(1, false)
            .and_then(|ord| rt.order.get(ord))
            .and_then(|&phys| rt.tracks.get(phys).cloned());
        (true, prev, upcoming)
    });

    if !changed {
        return;
    }

    if let Some((prev_uri, prev_el, prev_dur)) = prev_finish {
        with_runtime(|rt| {
            rt.pending_resume = Some((prev_uri.clone(), prev_el, prev_dur));
        });
        finish_scrobble_for_uri(&prev_uri, prev_el, prev_dur);
    }

    // 1. Start TrackIntel analysis for active track + prefetch `+1`
    let req = build_analyze_request_for_item(trk, false);
    let _ = TrackIntelCoordinator::global().on_track_start(req);
    if let Some(ref up) = next_trk {
        TrackIntelCoordinator::global().prefetch_track(build_analyze_request_for_item(up, false));
    }

    // 2. Refresh chapters cache
    if let Some((_, _, _, _, chaps)) = load_chapters_pure(&trk.uri, None) {
        with_runtime(|rt| {
            rt.chapters_uri = trk.uri.clone();
            rt.chapters = chaps;
        });
    } else {
        with_runtime(|rt| {
            rt.chapters_uri.clear();
            rt.chapters.clear();
        });
    }

    // 3. Remote stream start + Last.fm / ListenBrainz Now Playing
    let is_remote = is_remote_track_uri(&trk.uri);
    if let Some(info) = lookup_remote_track_info(&trk.uri) {
        if !info.is_jellyfin {
            if let Ok(sid) = CString::new(info.song_id) {
                unsafe { tp_navidrome_notify_track_start(sid.as_ptr()) };
            }
        }
        enqueue_upcoming_remote_prefetches();
    }

    let c_uri = CString::new(trk.uri.as_str()).unwrap_or_default();
    let c_art = CString::new(trk.artist.as_str()).unwrap_or_default();
    let c_tit = CString::new(trk.title.as_str()).unwrap_or_default();
    let c_alb = CString::new(trk.album.as_str()).unwrap_or_default();
    let empty = CString::default();
    let now_u = now_unix_secs();
    let now_m = now_mono_ms();
    unsafe {
        let _ = tp_lastfm_on_track_start(
            c_uri.as_ptr(),
            c_art.as_ptr(),
            c_tit.as_ptr(),
            c_alb.as_ptr(),
            empty.as_ptr(),
            trk.track_num,
            trk.duration_ms as u64,
            is_remote,
            now_u,
            now_m,
        );
        let _ = tp_listenbrainz_on_track_start(
            c_uri.as_ptr(),
            c_art.as_ptr(),
            c_tit.as_ptr(),
            c_alb.as_ptr(),
            empty.as_ptr(),
            trk.track_num,
            trk.duration_ms as u64,
            is_remote,
            now_u,
            now_m,
        );
    }
}

static LIVE_TELEMETRY_ENG: Mutex<Option<LiveTelemetryEngine>> = Mutex::new(None);
static LAST_LIVE_TICK_MS: AtomicU64 = AtomicU64::new(0);

/// Synchronizes the audible `AudioEngine` track with `SharedRuntimeState`, enriches any missing
/// tags (e.g. `.m3u8` / unindexed tracks), and dispatches `notify_audible_track_transition`
/// so plugins (`Sound Racer`, etc.) receive live `(artist, album, title, duration_ms)` on frame 1
/// and on every auto-advance / crossfade / manual skip.
pub fn sync_audible_track_for_plugin() -> Option<(TrackItem, u32, u32)> {
    let snap = active_engine().map(|e| e.audible_state());
    let active = snap
        .map(|s| s.status != PlaybackStatus::Stopped)
        .unwrap_or(false);

    let (phys_idx, mut trk, matched_tid) = with_runtime(|rt| {
        if rt.order.is_empty() {
            return (None, None, 0u64);
        }
        let len = rt.order.len();
        let matched_ord = if let Some(s) = snap.filter(|s| s.status != PlaybackStatus::Stopped) {
            if s.track_id != 0 {
                rt.order
                    .iter()
                    .position(|&p| rt.track_ids.get(p).copied() == Some(s.track_id))
                    .unwrap_or_else(|| s.queue_index.min(len - 1))
            } else {
                s.queue_index.min(len - 1)
            }
        } else {
            rt.cursor.min(len - 1)
        };
        if active {
            rt.cursor = matched_ord;
        }
        let phys = rt.order.get(matched_ord).copied();
        let trk = phys.and_then(|p| rt.tracks.get(p).cloned());
        let tid = phys
            .and_then(|p| rt.track_ids.get(p).copied())
            .or_else(|| snap.map(|s| s.track_id))
            .unwrap_or(0);
        (phys, trk, tid)
    });

    let Some(ref mut cur_trk) = trk else {
        if !active {
            notify_audible_track_stopped();
        }
        return None;
    };

    if track_needs_tag_enrichment(cur_trk) {
        enrich_track_item_in_place(cur_trk);
        if let Some(p) = phys_idx {
            let updated = cur_trk.clone();
            with_runtime(|rt| {
                if let Some(slot) = rt.tracks.get_mut(p) {
                    if slot.uri == updated.uri {
                        *slot = updated;
                    }
                }
            });
        }
    }

    let pos_ms = snap
        .filter(|s| s.status != PlaybackStatus::Stopped)
        .map(|s| s.audible_elapsed_ms)
        .unwrap_or(0);
    let len_ms = snap
        .filter(|s| s.status != PlaybackStatus::Stopped && s.duration_ms > 0)
        .map(|s| s.duration_ms)
        .unwrap_or(cur_trk.duration_ms);
    if cur_trk.duration_ms == 0 && len_ms > 0 {
        cur_trk.duration_ms = len_ms;
    }

    if active && matched_tid != 0 {
        notify_audible_track_transition(matched_tid, cur_trk, pos_ms);
    } else if !active {
        notify_audible_track_stopped();
    }

    Some((cur_trk.clone(), pos_ms, len_ms))
}

pub fn tick_live_intel(now_ms: u64) {
    let prev_ms = LAST_LIVE_TICK_MS.load(Ordering::Relaxed);
    if prev_ms != 0 && now_ms > prev_ms && (now_ms - prev_ms) < 7 {
        return;
    }
    let _ = sync_audible_track_for_plugin();
    let Ok(mut guard) = LIVE_TELEMETRY_ENG.try_lock() else {
        return;
    };
    let dt_sec = if prev_ms == 0 || now_ms <= prev_ms {
        1.0 / 60.0
    } else {
        (((now_ms - prev_ms).min(100)) as f32) * 0.001
    };
    LAST_LIVE_TICK_MS.store(now_ms, Ordering::Relaxed);

    let (status, key_hash, playhead_ms, dur_ms, out_lat_ms) = if let Some(eng) = active_engine() {
        let snap = eng.audible_state();
        let st = match snap.status {
            PlaybackStatus::Playing => 1u8,
            PlaybackStatus::Paused => 2u8,
            PlaybackStatus::Stopped => 0u8,
        };
        let kh = with_runtime(|rt| {
            rt.order
                .iter()
                .find_map(|&phys| {
                    (*rt.track_ids.get(phys)? == snap.track_id).then(|| rt.tracks.get(phys))?
                })
                .or_else(|| rt.current_track())
                .map(compute_track_key_for_item)
                .unwrap_or(0)
        });
        let lat_ms =
            (eng.visualizer_tap().live_output_delay_us(now_ms) as f32) * 0.001;
        (st, kh, snap.audible_elapsed_ms, snap.duration_ms, lat_ms)
    } else {
        (0, 0, 0, 0, 0.0)
    };

    let live_eng = guard.get_or_insert_with(LiveTelemetryEngine::new);
    let mut pcm_win = [0i16; 1024 * 2];
    let (got_frames, sr, spk_frame) = if status == 1 {
        read_synced_s16_window(&mut pcm_win, now_ms)
    } else {
        (0, 48_000, 0)
    };
    let apu_opt = if status == 1 && uipod_codecs::get_nsf_active_chip_flags().is_some() {
        read_synced_apu_telemetry(spk_frame)
    } else {
        None
    };
    let active_rec = read_active_analysis();
    let frame = live_eng.step(
        status,
        key_hash,
        playhead_ms,
        dur_ms,
        out_lat_ms,
        dt_sec,
        &pcm_win[..got_frames * 2],
        sr,
        apu_opt,
        active_rec.as_ref(),
    );
    publish_live_frame(&frame);
}

/// Non-blocking (`< 1 ms`) rhythm-plugin beatmap kick-off:
/// - Non-rhythm plugins perform **zero** upfront `TrackIntel` file decoding on launch.
/// - Rhythm plugins (`sound_racer`, `beat_stack`, `pulsar_vanguard`) immediately load any cached
///   `TrackAnalysisRecord` or enqueue async background analysis on `uipod-intel-bg` without
///   blocking the UI thread, hot-swapping `ACTIVE_ANALYSIS_SLOT` once ready.
pub fn ensure_intel_for_plugin(plugin_id: &str) {
    let is_rhythm = matches!(
        plugin_id,
        "sound_racer"
            | "sound-racer"
            | "beat_stack"
            | "beat-stack"
            | "pulsar_vanguard"
            | "pulsar-vanguard"
    );
    if !is_rhythm {
        return;
    }
    let Some((trk, _, _)) = sync_audible_track_for_plugin() else {
        return;
    };
    let req = build_analyze_request_for_item(&trk, true);
    if req.key_hash != 0 {
        let _ = TrackIntelCoordinator::global().on_track_start(req);
    }
}

pub unsafe fn get_active_intel_analysis(out: *mut PluginTrackAnalysis) -> bool {
    if out.is_null() {
        return false;
    }
    if let Some(rec) = read_active_analysis() {
        unsafe { *out = rec };
        true
    } else {
        false
    }
}

pub unsafe fn get_live_intel_telemetry(out: *mut PluginLiveTelemetry) -> bool {
    if out.is_null() {
        return false;
    }
    unsafe { *out = read_live_frame() };
    true
}

// ============================================================================
// Interactive Dual-Deck `DJ Mixer` Session (`ManualDjCore` -> `AudioEngine`)
// ============================================================================

struct ManualDjHostSession {
    core: Arc<Mutex<ManualDjCore>>,
    decks: [Arc<DeckAtomicControls>; 2],
    pending_load: [Arc<Mutex<Option<(LoadedDeckTrack, bool, u64)>>>; 2],
    crossfader_bits: Arc<AtomicU32>,
    bass_swap_enabled: Arc<AtomicBool>,
    worker: DeckRefillWorker,
    active: AtomicBool,
    sample_rate: AtomicU32,
}

fn manual_dj_session() -> &'static ManualDjHostSession {
    static SESSION: OnceLock<ManualDjHostSession> = OnceLock::new();
    SESSION.get_or_init(|| {
        let core_val = ManualDjCore::new(48_000);
        let decks = [
            Arc::clone(&core_val.controls[0]),
            Arc::clone(&core_val.controls[1]),
        ];
        let pending_load = [
            Arc::clone(&core_val.pending_load[0]),
            Arc::clone(&core_val.pending_load[1]),
        ];
        let crossfader_bits = Arc::clone(&core_val.crossfader_bits);
        let bass_swap_enabled = Arc::clone(&core_val.bass_swap_enabled);
        ManualDjHostSession {
            core: Arc::new(Mutex::new(core_val)),
            decks,
            pending_load,
            crossfader_bits,
            bass_swap_enabled,
            worker: DeckRefillWorker::spawn(),
            active: AtomicBool::new(false),
            sample_rate: AtomicU32::new(48_000),
        }
    })
}

fn ensure_opus_registered_for_dj() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        #[cfg(unix)]
        unsafe {
            const RTLD_NOW: c_int = 2;
            extern "C" {
                fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
                fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
            }
            let Some(dir) = with_runtime(|rt| rt.codec_dir.clone()) else {
                return;
            };
            let candidates = [
                format!("{dir}/opus.codec"),
                format!("{dir}/libcodec_opus.so"),
            ];
            for cand in candidates {
                let Ok(cs) = CString::new(cand) else { continue };
                let h = dlopen(cs.as_ptr(), RTLD_NOW);
                if h.is_null() {
                    continue;
                }
                let gs = dlsym(h, b"opus_decoder_get_size\0".as_ptr() as *const c_char);
                let ini = dlsym(h, b"opus_decoder_init\0".as_ptr() as *const c_char);
                let dec = dlsym(h, b"opus_decode\0".as_ptr() as *const c_char);
                if !gs.is_null() && !ini.is_null() && !dec.is_null() {
                    register_opus_decoder_fns(OpusHostFns {
                        get_size: std::mem::transmute(gs),
                        init: std::mem::transmute(ini),
                        decode: std::mem::transmute(dec),
                    });
                    break;
                }
            }
        }
    });
}

pub fn dj_session_acquire() -> bool {
    ensure_opus_registered_for_dj();
    let Some(eng) = active_engine() else {
        return false;
    };
    let sess = manual_dj_session();
    if sess.active.load(Ordering::Acquire) {
        return true;
    }

    let sr = eng.sample_rate().clamp(8_000, 192_000);
    sess.sample_rate.store(sr, Ordering::Release);
    sess.worker.send(RefillCmd::ClearAll);

    // Capture current playback track + playhead to seed Deck A seamlessly
    let snap = eng.audible_state();
    let was_playing = snap.status == PlaybackStatus::Playing;
    let seed_track = with_runtime(|rt| rt.current_track().cloned());

    if let Ok(mut core) = sess.core.lock() {
        core.set_sample_rate(sr);
        core.reset_session();
        eng.set_manual_dj_telemetry(core.snapshot_telemetry(true));
    }

    // Pause standard queue decoder and attach `ManualDjCore` directly to `AudioEngine`!
    eng.pause();
    sess.active.store(true, Ordering::Release);
    eng.attach_manual_dj(Arc::clone(&sess.core));

    if let Some(trk) = seed_track {
        if Path::new(uipod_nsf::SubtrackUri::parse(&trk.uri).file_path).is_file() {
            let _ = dj_deck_load_internal(0, &trk, snap.audible_elapsed_ms, !was_playing);
        }
    }
    true
}

pub fn dj_session_release() {
    let sess = manual_dj_session();
    if !sess.active.swap(false, Ordering::AcqRel) {
        return;
    }
    sess.worker.send(RefillCmd::ClearAll);

    if let Some(eng) = active_engine() {
        eng.detach_manual_dj();
    }
    if let Ok(mut core) = sess.core.lock() {
        core.reset_session();
    }
}

fn dj_deck_load_internal(
    deck: u8,
    trk: &TrackItem,
    start_ms: u32,
    start_paused: bool,
) -> bool {
    if trk.uri.is_empty() {
        return false;
    }
    let sess = manual_dj_session();
    let sr = sess.sample_rate.load(Ordering::Acquire).max(8_000);
    let deck_id = DjDeckId::from_u8(deck);
    let idx = deck_id.index();

    let mut bpm = 120.0f32;
    let mut first_beat_ms = 0u32;
    let mut dur_ms = trk.duration_ms;
    let mut contour = [128u8; 256];
    let mut title = trk.title.clone();
    let mut artist = trk.artist.clone();

    let req = build_analyze_request_for_item(trk, true);
    if req.key_hash != 0 {
        if let Some(rec) = TrackIntelCoordinator::global()
            .lookup(req.key_hash)
            .or_else(|| TrackIntelCoordinator::global().ensure_analyzed(req, Duration::ZERO))
        {
            if (50.0..=220.0).contains(&rec.bpm) {
                bpm = rec.bpm;
            }
            first_beat_ms = rec.first_beat_offset_ms;
            if dur_ms == 0 && rec.duration_ms > 0 {
                dur_ms = rec.duration_ms;
            }
            contour = rec.energy_contour;
            if title.is_empty() {
                let t = uipod_track_intel::read_fixed_utf8(&rec.title);
                if !t.is_empty() {
                    title = t.to_string();
                }
            }
            if artist.is_empty() {
                let a = uipod_track_intel::read_fixed_utf8(&rec.artist);
                if !a.is_empty() {
                    artist = a.to_string();
                }
            }
        }
    }

    let eff_start_ms = if start_paused && start_ms == 0 {
        first_beat_ms.min(dur_ms.saturating_sub(500))
    } else {
        start_ms
    };

    let local_path = if is_remote_track_uri(&trk.uri) {
        let qt = QueueTrack::from_path(1, trk.uri.clone());
        match prepare_remote_stream_for_engine(&qt, true) {
            Ok(p) => p,
            Err(_) => return false,
        }
    } else {
        uipod_nsf::SubtrackUri::parse(&trk.uri).file_path.to_string()
    };

    let loaded = prepare_streaming_deck_track(
        &sess.worker,
        deck_id,
        &local_path,
        &title,
        &artist,
        sr,
        dur_ms,
        eff_start_ms,
        start_paused,
        bpm,
        first_beat_ms,
        contour,
        None,
    );
    let start_frame = (((eff_start_ms as u64) * (sr as u64)) / 1000).min(loaded.total_frames);

    sess.decks[idx].reset_for_new_track(start_paused);
    if let Ok(mut slot) = sess.pending_load[idx].lock() {
        *slot = Some((loaded, start_paused, start_frame));
    } else {
        return false;
    }

    if let Ok(mut core) = sess.core.try_lock() {
        core.step_idle_controls();
        if let Some(eng) = active_engine() {
            eng.set_manual_dj_telemetry(core.snapshot_telemetry(sess.active.load(Ordering::Acquire)));
        }
    }
    true
}

pub unsafe fn dj_deck_load(deck: u8, path: *const c_char, start_paused: bool) -> bool {
    let uri = unsafe { cstr_to_string(path) };
    if uri.is_empty() {
        return false;
    }
    let trk = with_runtime(|rt| rt.tracks.iter().find(|t| t.uri == uri).cloned())
        .unwrap_or_else(|| build_minimal_track_item(&uri));
    dj_deck_load_internal(deck, &trk, 0, start_paused)
}

pub fn dj_deck_set_playing(deck: u8, playing: bool, quantize: bool) {
    let c = &manual_dj_session().decks[DjDeckId::from_u8(deck).index()];
    if playing && quantize {
        c.quantize_on_start.store(true, Ordering::Release);
    }
    c.playing.store(playing, Ordering::Release);
}

pub fn dj_deck_cue(deck: u8, cue_action: u8) {
    let c = &manual_dj_session().decks[DjDeckId::from_u8(deck).index()];
    let code = match DjCueAction::from_u8(cue_action) {
        DjCueAction::CueReturn => 1u8,
        DjCueAction::CueStutter => 2u8,
        DjCueAction::SetCueHere => 3u8,
    };
    c.pending_cue_cmd.store(code, Ordering::Release);
}

pub fn dj_deck_seek_beats(deck: u8, delta_beats: i32) {
    let c = &manual_dj_session().decks[DjDeckId::from_u8(deck).index()];
    c.pending_seek_beats.fetch_add(delta_beats, Ordering::AcqRel);
}

pub fn dj_set_crossfader(position: f32, bass_swap_enabled: bool) {
    let sess = manual_dj_session();
    sess.crossfader_bits
        .store(position.clamp(0.0, 1.0).to_bits(), Ordering::Release);
    sess.bass_swap_enabled
        .store(bass_swap_enabled, Ordering::Release);
}

pub fn dj_deck_set_tempo(
    deck: u8,
    target_bpm_ratio: f32,
    tempo_mode: u8,
    momentary_bend: f32,
) {
    let c = &manual_dj_session().decks[DjDeckId::from_u8(deck).index()];
    c.target_bpm_ratio_bits.store(
        target_bpm_ratio.clamp(0.5, 2.0).to_bits(),
        Ordering::Release,
    );
    c.tempo_mode
        .store(DjTempoMode::from_u8(tempo_mode) as u8, Ordering::Release);
    c.momentary_bend_bits.store(
        momentary_bend.clamp(-0.25, 0.25).to_bits(),
        Ordering::Release,
    );
}

pub fn dj_deck_set_sync(deck: u8, enabled: bool) {
    let c = &manual_dj_session().decks[DjDeckId::from_u8(deck).index()];
    c.sync_locked.store(enabled, Ordering::Release);
    if enabled {
        c.pending_sync_snap.store(true, Ordering::Release);
    }
}

pub fn dj_deck_set_loop(deck: u8, loop_beats: u8) {
    let c = &manual_dj_session().decks[DjDeckId::from_u8(deck).index()];
    c.loop_beats
        .store(DjLoopLength::from_u8(loop_beats) as u8, Ordering::Release);
}

pub fn dj_deck_set_filter(deck: u8, filter_value: f32) {
    let c = &manual_dj_session().decks[DjDeckId::from_u8(deck).index()];
    c.filter_val_bits
        .store(filter_value.clamp(-1.0, 1.0).to_bits(), Ordering::Release);
}

pub unsafe fn dj_get_telemetry(out: *mut PluginDjTelemetry) -> bool {
    if out.is_null() {
        return false;
    }
    let mut tel = active_engine()
        .map(|e| e.manual_dj_telemetry())
        .unwrap_or_default();
    if tel.session_active == 0 && manual_dj_session().active.load(Ordering::Acquire) {
        if let Ok(mut core) = manual_dj_session().core.try_lock() {
            core.step_idle_controls();
            tel = core.snapshot_telemetry(true);
        }
    }
    let (lx, ly, rx, ry) = get_analog_sticks_atomic();
    tel.analog_lx = lx;
    tel.analog_ly = ly;
    tel.analog_rx = rx;
    tel.analog_ry = ry;
    unsafe { *out = tel };
    true
}

fn load_favourites_tracks() -> Vec<TrackItem> {
    let (paths_opt, coord) = with_runtime(|rt| (rt.paths_snapshot.clone(), Arc::clone(&rt.lib_coord)));
    let Some(paths) = paths_opt else {
        return Vec::new();
    };
    let all = list_all_playlists(&paths, MediaSource::Local);
    let fav = all.into_iter().find(|p| {
        let lc = p.name.to_ascii_lowercase();
        lc == "favourites" || lc == "favorites"
    });
    match fav {
        Some(pl) => load_playlist_tracks(&pl.id, &coord),
        None => Vec::new(),
    }
}

pub fn dj_source_track_count(source_kind: u8) -> usize {
    match source_kind {
        0 => with_runtime(|rt| rt.order.len()),
        2 => load_favourites_tracks().len(),
        _ => ensure_merged_view_lock_free()
            .tracks
            .iter()
            .filter(|t| t.category == CAT_MUSIC)
            .count(),
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn dj_source_track_at(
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
    match source_kind {
        0 => {
            let trk = with_runtime(|rt| {
                let &phys = rt.order.get(index)?;
                rt.tracks.get(phys).cloned()
            });
            let Some(t) = trk else { return false };
            unsafe {
                write_c_buf(path_out, path_cap, &t.uri);
                write_c_buf(artist_out, artist_cap, &t.artist);
                write_c_buf(title_out, title_cap, &t.title);
                if !duration_ms_out.is_null() {
                    *duration_ms_out = t.duration_ms;
                }
            }
            true
        }
        2 => {
            let favs = load_favourites_tracks();
            let Some(t) = favs.get(index) else { return false };
            unsafe {
                write_c_buf(path_out, path_cap, &t.uri);
                write_c_buf(artist_out, artist_cap, &t.artist);
                write_c_buf(title_out, title_cap, &t.title);
                if !duration_ms_out.is_null() {
                    *duration_ms_out = t.duration_ms;
                }
            }
            true
        }
        _ => unsafe {
            library_music_at(
                index,
                path_out,
                path_cap,
                artist_out,
                artist_cap,
                title_out,
                title_cap,
                duration_ms_out,
            )
        },
    }
}

pub fn library_music_count() -> usize {
    ensure_merged_view_lock_free()
        .tracks
        .iter()
        .filter(|t| t.category == CAT_MUSIC)
        .count()
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn library_music_at(
    index: usize,
    path_out: *mut c_char,
    path_cap: usize,
    artist_out: *mut c_char,
    artist_cap: usize,
    title_out: *mut c_char,
    title_cap: usize,
    duration_ms_out: *mut u32,
) -> bool {
    let merged = ensure_merged_view_lock_free();
    let Some(t) = merged
        .tracks
        .iter()
        .filter(|t| t.category == CAT_MUSIC)
        .nth(index)
    else {
        return false;
    };
    let artist = if !t.artist.is_empty() {
        &t.artist
    } else {
        &t.browse_artist
    };
    unsafe {
        write_c_buf(path_out, path_cap, &t.path);
        write_c_buf(artist_out, artist_cap, artist);
        write_c_buf(title_out, title_cap, &t.title);
        if !duration_ms_out.is_null() {
            *duration_ms_out = t.duration_ms;
        }
    }
    true
}
