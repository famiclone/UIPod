//! `SdlNativeHost` implementing `uipod_core::PlatformHost` for TrimUI Brick (`Linux`)
//! and Android (`arm64-v8a`), driving `uipod_audio::AudioEngine` directly alongside
//! `uipod-library`, AutoEQ, Navidrome, Jellyfin, Last.fm, ListenBrainz, Downloads, and Plugins.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use uipod_audio::seqlock::PlaybackStatus;
use uipod_audio::AudioEngine;
use uipod_codecs::{
    get_nsf_active_chip_flags, get_nsf_apu_telemetry, get_nsf_channel_mute_mask,
    get_nsf_endless_loop, set_nsf_endless_loop,
};
use uipod_core::chapters::ChapterTrack;
use uipod_core::config::{EqBandSetting, UipodSettings};
use uipod_core::find_chapter_in_slice;
use uipod_core::host::{
    ArtistAlbumItem, AudioSinkKind, AudioTelemetry, AutoEqEntry, BackgroundTaskStatus, DownloadRow,
    EqPresetItem, FsEntry, LastFmState, LibrarySongFilter, ListenBrainzState, MediaSource,
    PlatformHost, PlaylistSummary, PluginListEntry, ServerConfig, SoundFontEntry, TrackItem,
    TvEpisodeItem, TvSeasonItem, TvShowItem, VideoItem, VideoPlaybackState,
};
use uipod_library::{ConfiguredRoot, MergedTrack, CAT_AUDIOBOOK, CAT_MUSIC, CAT_PODCAST};
use uipod_nsf::{is_nsf_path, parse_subtrack_uri, ChipFlags};
use uipod_plugin_sdk::PluginCategory;
use uipod_plugins::{list_plugins_in_category, rescan_plugin_registry};

use crate::autoeq::{
    list_local_eq_presets, load_local_eq_preset, save_local_eq_preset, AutoEqCatalog,
};
use crate::hw_bridge::{
    hw_battery_status, hw_charge_limit_cycle, hw_charge_limit_pct, hw_cpu_get_khz, hw_cpu_set_khz,
    hw_deep_sleep, hw_set_brightness, hw_usb_host_connected,
};
use crate::plugin_host::configure_host_plugins_deferred;
use crate::runtime_state::{
    build_minimal_track_item, compute_stereo_volume_ddb, create_platform_audio_engine,
    enrich_track_item_in_place, ensure_merged_view_lock_free, is_remote_track_uri,
    load_chapters_pure, notify_audible_track_stopped, notify_audible_track_transition,
    track_needs_tag_enrichment, with_runtime, RuntimeHudOp,
};
use crate::services::ServicesManager;
use crate::storage::{
    add_track_to_local_playlist, collect_folder_tracks_recursive, collect_local_videos,
    create_local_playlist, delete_fs_path_with_cascade, delete_local_playlist, ext_uppercase_tag,
    is_midi_path, is_video_ext, list_all_playlists, list_directory, load_active_soundfont,
    load_browse_last_dir, load_library_folders, load_media_source, load_offline_mode,
    load_persisted_settings, load_playlist_tracks, load_resume_queue,
    remove_track_from_local_playlist, rename_fs_path_with_cascade, rename_local_playlist,
    save_active_soundfont, save_browse_last_dir, save_library_folders, save_media_source,
    save_offline_mode, save_persisted_settings, save_resume_queue, scan_nsf_subtracks_for_ui,
    scan_soundfonts, AlbumArtCache, BookmarkLru, HostPaths, SavedResumeQueue,
};
use crate::video::VideoController;

pub const HW_POLL_INTERVAL: Duration = Duration::from_millis(2_500);

pub struct SdlNativeHost {
    paths: HostPaths,
    audio: Arc<AudioEngine>,
    source: MediaSource,
    offline: bool,
    active_autoeq_profile: String,
    active_soundfont: Option<String>,
    jack_plugged: bool,

    last_volume_ddb: i32,
    last_volume_limit_ddb: i32,
    last_balance_pct: i8,

    autoeq: AutoEqCatalog,
    art_cache: AlbumArtCache,
    m4b_bookmarks: BookmarkLru,
    m4b_bookmarks_loaded: bool,
    soundfont_applied: bool,
    post_boot_done: bool,
    chapters_cache_uri: String,
    chapters_cache: Vec<ChapterTrack>,

    video: VideoController,
    services: ServicesManager,

    scan_was_running: bool,
    last_observed_lib_gen: u32,
    initial_loaded_existing: Option<bool>,
    deferred_rescan_usb: bool,
    sleep_deadline: Option<Instant>,

    // Throttled (`>= 2500 ms`) hardware/sysfs/PMIC cache so 60 FPS rendering & maintenance
    // never touch AXP2202/AXP717 I2C, UDC sysfs, or `/dev/shm/SharedSettings` per frame.
    last_hw_poll: Instant,
    cached_battery: (u8, bool),
    cached_usb_mtp: bool,
    cached_sink_kind: i32,
    cached_charge_limit: Option<u8>,
    hw_poll_count: u64,
    maint_tick_count: u64,
}

impl SdlNativeHost {
    pub fn new(paths: HostPaths) -> Self {
        let (audio, _) = create_platform_audio_engine(&paths, false);
        Self::new_with_engine(paths, audio)
    }

    pub fn new_with_engine(paths: HostPaths, audio: Arc<AudioEngine>) -> Self {
        let source = load_media_source(&paths);
        let offline = load_offline_mode(&paths);
        let active_soundfont = load_active_soundfont(&paths);

        let lib_coord = with_runtime(|rt| {
            rt.offline_mode = offline;
            Arc::clone(&rt.lib_coord)
        });
        let loaded_existing = lib_coord.open(paths.library_db_path());
        let initial_gen = lib_coord.generation();

        configure_host_plugins_deferred(&paths);

        let video = VideoController::new(&paths);
        let services = ServicesManager::new_deferred(paths.clone());

        let cached_battery = hw_battery_status();
        let cached_usb_mtp = hw_usb_host_connected();
        let cached_sink_kind = audio.active_sink_kind();
        let cached_charge_limit = hw_charge_limit_pct();

        Self {
            paths,
            audio,
            source,
            offline,
            active_autoeq_profile: String::new(),
            active_soundfont,
            jack_plugged: true,
            last_volume_ddb: -120,
            last_volume_limit_ddb: 0,
            last_balance_pct: 0,
            autoeq: AutoEqCatalog::default(),
            art_cache: AlbumArtCache::default(),
            m4b_bookmarks: BookmarkLru::default(),
            m4b_bookmarks_loaded: false,
            soundfont_applied: false,
            post_boot_done: false,
            chapters_cache_uri: String::new(),
            chapters_cache: Vec::new(),
            video,
            services,
            scan_was_running: false,
            last_observed_lib_gen: initial_gen,
            initial_loaded_existing: Some(loaded_existing),
            deferred_rescan_usb: false,
            sleep_deadline: None,
            last_hw_poll: Instant::now(),
            cached_battery,
            cached_usb_mtp,
            cached_sink_kind,
            cached_charge_limit,
            hw_poll_count: 0,
            maint_tick_count: 0,
        }
    }

    #[inline]
    pub fn audio_engine(&self) -> &Arc<AudioEngine> {
        &self.audio
    }

    fn sync_engine_queue(&self, upcoming_only: bool) {
        let (q_tracks, shuf, rep) =
            with_runtime(|rt| (rt.build_engine_queue_tracks(), rt.shuffle, rt.repeat_mode));
        if upcoming_only {
            self.audio.update_upcoming_queue(q_tracks, shuf, rep);
        } else {
            self.audio.set_queue(q_tracks, shuf, rep);
        }
    }

    fn apply_midi_soundfont_internal(path: Option<&str>) -> bool {
        match path.map(str::trim).filter(|s| !s.is_empty()) {
            Some(p) => uipod_codecs::midi::set_custom_soundfont_from_disk(p).is_ok(),
            None => {
                uipod_codecs::midi::clear_custom_soundfont();
                true
            }
        }
    }

    fn ensure_m4b_bookmarks_loaded(&mut self) {
        if !self.m4b_bookmarks_loaded {
            self.m4b_bookmarks_loaded = true;
            self.m4b_bookmarks = BookmarkLru::load_from(&self.paths.data_dir.join("m4b_resume.tsv"));
        }
    }

    fn ensure_post_boot_init(&mut self) {
        if self.post_boot_done {
            return;
        }
        self.post_boot_done = true;

        if !self.soundfont_applied {
            self.soundfont_applied = true;
            if let Some(ref sf2) = self.active_soundfont {
                let _ = Self::apply_midi_soundfont_internal(Some(sf2));
            }
        }
        self.ensure_m4b_bookmarks_loaded();
        self.video.ensure_bookmarks_loaded();
        self.services.ensure_initialized();
    }

    fn refresh_hw_cache_now(&mut self) {
        self.last_hw_poll = Instant::now();
        self.cached_battery = hw_battery_status();
        self.cached_usb_mtp = hw_usb_host_connected();
        self.cached_sink_kind = self.audio.active_sink_kind();
        self.cached_charge_limit = hw_charge_limit_pct();
        self.hw_poll_count += 1;
    }

    #[inline]
    pub fn hw_poll_count(&self) -> u64 {
        self.hw_poll_count
    }

    #[inline]
    pub fn maint_tick_count(&self) -> u64 {
        self.maint_tick_count
    }

    pub fn start_initial_library_scan(&mut self) {
        self.ensure_post_boot_init();
        let Some(loaded_existing) = self.initial_loaded_existing.take() else {
            return;
        };
        self.deferred_rescan_usb = false;

        let roots = self.collect_configured_roots();
        let coord = with_runtime(|rt| Arc::clone(&rt.lib_coord));
        if roots.is_empty() {
            coord.clear_empty();
            self.last_observed_lib_gen = coord.generation();
            self.scan_was_running = false;
            return;
        }

        if loaded_existing {
            let snap = coord.snapshot();
            let roots_match = snap.roots.len() == roots.len()
                && snap
                    .roots
                    .iter()
                    .zip(roots.iter())
                    .all(|(sr, cr)| sr.category == cr.category && snap.arena.get(sr.path) == cr.path);
            if roots_match {
                return;
            }
        }

        coord.start_scan(roots, !loaded_existing);
        self.scan_was_running = true;
    }

    #[inline]
    pub fn paths(&self) -> &HostPaths {
        &self.paths
    }

    #[inline]
    pub fn set_jack_plugged(&mut self, plugged: bool) {
        self.jack_plugged = plugged;
    }

    pub fn restore_resume_queue_if_present(&mut self) -> Option<u32> {
        let saved = load_resume_queue(&self.paths)?;
        let elapsed = saved.elapsed_ms;
        with_runtime(|rt| {
            rt.repeat_mode = saved.repeat_mode;
            rt.shuffle = saved.shuffle;
            rt.set_ordered_queue(saved.tracks, saved.index, saved.context);
        });
        self.sync_engine_queue(false);
        Some(elapsed)
    }

    pub fn persist_resume_queue(&self) {
        let snap_st = self.audio.audible_state();
        let elapsed = if snap_st.status != PlaybackStatus::Stopped {
            snap_st.audible_elapsed_ms
        } else {
            0
        };
        let saved = with_runtime(|rt| {
            let ordered_tracks: Vec<TrackItem> = rt
                .order
                .iter()
                .filter_map(|&phys| rt.tracks.get(phys).cloned())
                .collect();
            let cur_idx = if ordered_tracks.is_empty() {
                0
            } else {
                rt.cursor.min(ordered_tracks.len() - 1)
            };
            SavedResumeQueue {
                tracks: ordered_tracks,
                index: cur_idx,
                elapsed_ms: elapsed,
                repeat_mode: rt.repeat_mode,
                shuffle: rt.shuffle,
                context: rt.queue_context.clone(),
            }
        });
        save_resume_queue(&self.paths, &saved);
    }

    pub fn tick_maintenance(&mut self) {
        self.maint_tick_count += 1;

        if self.last_hw_poll.elapsed() >= HW_POLL_INTERVAL {
            self.refresh_hw_cache_now();
        }

        if let Some((uri, pos_ms, dur_ms)) = with_runtime(|rt| rt.pending_resume.take()) {
            self.save_resume_bookmark_ms(&uri, pos_ms, dur_ms);
        }

        if self.deferred_rescan_usb && !self.cached_usb_mtp {
            self.deferred_rescan_usb = false;
            self.trigger_library_scan(false);
        }

        let is_playing = self.audio.audible_state().status == PlaybackStatus::Playing;
        self.services.tick_playback(is_playing);

        if let Some(deadline) = self.sleep_deadline {
            if Instant::now() >= deadline {
                self.sleep_deadline = None;
                self.persist_resume_queue();
                self.audio.pause();
                hw_deep_sleep();
            }
        }
    }

    fn collect_configured_roots(&self) -> Vec<ConfiguredRoot> {
        let mut roots = Vec::new();
        for (kind, cat) in [
            (0u8, CAT_MUSIC),
            (1u8, CAT_PODCAST),
            (2u8, CAT_AUDIOBOOK),
        ] {
            for p in load_library_folders(&self.paths, kind) {
                let norm = if p.len() > 1 {
                    p.trim_end_matches('/').to_string()
                } else {
                    p
                };
                if !norm.is_empty() && Path::new(&norm).exists() {
                    if !roots
                        .iter()
                        .any(|r: &ConfiguredRoot| r.path == norm && r.category == cat)
                    {
                        roots.push(ConfiguredRoot {
                            path: norm,
                            category: cat,
                        });
                    }
                }
            }
        }
        roots
    }

    fn trigger_library_scan(&mut self, force_full: bool) {
        let roots = self.collect_configured_roots();
        let coord = with_runtime(|rt| Arc::clone(&rt.lib_coord));
        if roots.is_empty() {
            coord.clear_empty();
            self.scan_was_running = false;
            return;
        }
        coord.start_scan(roots, force_full);
        self.scan_was_running = true;
    }

    fn merged_track_to_item(t: &MergedTrack) -> TrackItem {
        let parsed_nsf = parse_subtrack_uri(&t.path);
        let nsf = parsed_nsf.subtrack_index.is_some() || is_nsf_path(parsed_nsf.file_path);
        let is_rem = is_remote_track_uri(&t.path);
        let is_cached = !is_rem || Path::new(parsed_nsf.file_path).is_file();
        TrackItem {
            id: t.path.clone(),
            uri: t.path.clone(),
            title: if t.title.is_empty() {
                parsed_nsf
                    .file_path
                    .rsplit('/')
                    .next()
                    .unwrap_or(&t.path)
                    .to_string()
            } else {
                t.title.clone()
            },
            artist: if !t.artist.is_empty() {
                t.artist.clone()
            } else {
                t.browse_artist.clone()
            },
            album: t.album.clone(),
            genre: t.genre.clone(),
            codec: ext_uppercase_tag(&t.path),
            duration_ms: t.duration_ms,
            track_num: t.track_num as u32,
            disc_num: t.disc_num as u32,
            is_nsf: nsf,
            nsf_subtrack: parsed_nsf.subtrack_index,
            is_remote: is_rem,
            is_cached,
            ..Default::default()
        }
    }

    fn ensure_chapters_for(&mut self, uri: &str) {
        if uri.is_empty() {
            self.chapters_cache_uri.clear();
            self.chapters_cache.clear();
            return;
        }
        let base = parse_subtrack_uri(uri).file_path;
        if self.chapters_cache_uri == base {
            return;
        }
        let cached_chaps = with_runtime(|rt| {
            (rt.chapters_uri == base || rt.chapters_uri == uri).then(|| rt.chapters.clone())
        });
        if let Some(ch) = cached_chaps {
            self.chapters_cache_uri = base.to_string();
            self.chapters_cache = ch;
            return;
        }
        self.chapters_cache_uri = base.to_string();
        self.chapters_cache = load_chapters_pure(base, None)
            .map(|(_, _, _, _, ch)| ch)
            .unwrap_or_default();
    }
}

impl PlatformHost for SdlNativeHost {
    fn is_native_device(&self) -> bool {
        true
    }

    fn is_linux_brick(&self) -> bool {
        cfg!(all(target_os = "linux", not(target_os = "android")))
    }

    fn is_android(&self) -> bool {
        cfg!(target_os = "android")
    }

    fn uses_in_process_plugins(&self) -> bool {
        false
    }

    fn handles_native_auto_advance(&self) -> bool {
        true
    }

    // ---- Settings & Persistence ----

    fn load_settings(&mut self) -> UipodSettings {
        let mut s = load_persisted_settings(&self.paths);
        s.repeat_mode = s.repeat_mode.min(2);
        self.active_autoeq_profile = s.autoeq_profile.clone();
        self.last_volume_ddb = s.volume_ddb;
        self.last_volume_limit_ddb = s.volume_limit_ddb;
        self.last_balance_pct = s.dsp.balance_pct;
        with_runtime(|rt| {
            rt.repeat_mode = s.repeat_mode;
        });
        s
    }

    fn save_settings(&mut self, settings: &UipodSettings) {
        self.active_autoeq_profile = settings.autoeq_profile.clone();
        self.apply_dsp(settings);
        save_persisted_settings(&self.paths, settings);
    }

    fn media_source(&self) -> MediaSource {
        self.source
    }

    fn set_media_source(&mut self, source: MediaSource) {
        self.source = source;
        save_media_source(&self.paths, source);
    }

    fn offline_mode(&self) -> bool {
        self.offline
    }

    fn set_offline_mode(&mut self, offline: bool) {
        self.offline = offline;
        with_runtime(|rt| {
            rt.offline_mode = offline;
        });
        save_offline_mode(&self.paths, offline);
    }

    // ---- Audio, Queue, DSP & Chiptune / MIDI / Chapters ----

    fn audio_telemetry(&mut self) -> AudioTelemetry {
        let snap = self.audio.audible_state();
        let playing = snap.status == PlaybackStatus::Playing;
        let paused = snap.status == PlaybackStatus::Paused;
        let active = playing || paused;

        let (queue_index, queue_len, mut q_cur, matched_tid, matched_phys) = with_runtime(|rt| {
            let len = rt.order.len();
            if len == 0 {
                return (0, 0, None, 0u64, None);
            }
            let matched_ord = if active && snap.track_id != 0 {
                rt.order
                    .iter()
                    .position(|&phys| rt.track_ids.get(phys).copied() == Some(snap.track_id))
                    .unwrap_or_else(|| snap.queue_index.min(len - 1))
            } else if active {
                snap.queue_index.min(len - 1)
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
                .unwrap_or(snap.track_id);
            (matched_ord, len, trk, tid, phys)
        });

        if let Some(ref mut cur) = q_cur {
            if track_needs_tag_enrichment(cur) {
                enrich_track_item_in_place(cur);
                if let Some(p) = matched_phys {
                    let updated = cur.clone();
                    with_runtime(|rt| {
                        if let Some(slot) = rt.tracks.get_mut(p) {
                            if slot.uri == updated.uri {
                                *slot = updated;
                            }
                        }
                    });
                }
            }
        }

        if active {
            if let Some(ref cur) = q_cur {
                notify_audible_track_transition(matched_tid, cur, snap.audible_elapsed_ms);
            }
        } else {
            notify_audible_track_stopped();
        }

        let current_uri = q_cur.as_ref().map(|t| t.uri.clone()).unwrap_or_default();
        let mut title = q_cur.as_ref().map(|t| t.title.clone()).unwrap_or_default();
        let mut artist = q_cur.as_ref().map(|t| t.artist.clone()).unwrap_or_default();
        let album = q_cur.as_ref().map(|t| t.album.clone()).unwrap_or_default();

        let pos_ms = if active { snap.audible_elapsed_ms } else { 0 };
        let dur_ms = if active && snap.duration_ms > 0 {
            snap.duration_ms
        } else {
            q_cur.as_ref().map(|t| t.duration_ms).unwrap_or(0)
        };
        let sr_hz = if active && snap.sample_rate_hz > 0 {
            snap.sample_rate_hz
        } else {
            48_000
        };
        let bitrate_kbps = if active { snap.bitrate_kbps } else { 0 };
        let mut codec = q_cur
            .as_ref()
            .map(|t| t.codec.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| ext_uppercase_tag(&current_uri));
        if codec.is_empty() {
            codec = ext_uppercase_tag(&current_uri);
        }

        let live_nsf_flags = get_nsf_active_chip_flags();
        let is_nsf = live_nsf_flags.is_some()
            || is_nsf_path(&current_uri)
            || q_cur.as_ref().map(|t| t.is_nsf).unwrap_or(false);
        let nsf_chip_flags = live_nsf_flags
            .map(|f| f.0)
            .or_else(|| q_cur.as_ref().map(|t| t.nsf_chip_flags))
            .unwrap_or(0);
        let nsf_apu = if live_nsf_flags.is_some() {
            Some(get_nsf_apu_telemetry())
        } else {
            None
        };
        let nsf_loop_ms = q_cur.as_ref().and_then(|t| t.nsf_loop_ms);

        self.ensure_chapters_for(&current_uri);
        let active_chapter_idx = find_chapter_in_slice(&self.chapters_cache, pos_ms as u64);
        let chapter_title = active_chapter_idx
            .and_then(|idx| self.chapters_cache.get(idx))
            .map(|ch| ch.title.clone())
            .filter(|s| !s.is_empty());
        if let Some(ref cht) = chapter_title {
            if title.is_empty() || self.chapters_cache.len() > 1 {
                title = cht.clone();
            }
        }
        if let Some(idx) = active_chapter_idx {
            if artist.is_empty() {
                if let Some(ch) = self.chapters_cache.get(idx) {
                    if !ch.performer.is_empty() {
                        artist = ch.performer.clone();
                    }
                }
            }
        }

        let album_art_rgb = self.art_cache.load_arc_256(&current_uri);
        let dj = snap.dj_telemetry;
        let (dj_status_pill, dj_progress, dj_bass_swap_flash) = if active && dj.active != 0 {
            let pill = if dj.mix_kind == 2 && dj.bpm_a > 1.0 && dj.bpm_b > 1.0 {
                format!("DJ SYNC · {:.0}→{:.0} BPM", dj.bpm_a, dj.bpm_b)
            } else if dj.mix_kind == 3 {
                "DJ WASH › NEXT".to_string()
            } else {
                "FADE › NEXT".to_string()
            };
            (Some(pill), dj.progress, dj.bass_swap_flash != 0)
        } else {
            (None, 0.0, false)
        };

        AudioTelemetry {
            playing,
            paused,
            is_buffering: active && snap.is_buffering,
            pos_ms,
            dur_ms,
            seek_gen: self.audio.seek_generation(),
            queue_index,
            queue_len,
            codec,
            bitdepth: q_cur
                .as_ref()
                .map(|t| t.bitdepth.clone())
                .unwrap_or_default(),
            bitrate_kbps,
            sample_rate_hz: sr_hz,
            samplerate_label: format!("{:.1} kHz", sr_hz as f32 / 1000.0),
            current_uri,
            title,
            artist,
            album,
            album_art_rgb,
            is_nsf,
            nsf_chip_flags,
            nsf_loop_ms,
            dj_status_pill,
            dj_progress,
            dj_bass_swap_flash,
            nsf_apu,
            active_chapter_idx,
            chapter_title,
        }
    }

    fn get_current_album_art_rgb(&mut self) -> Option<(u32, u32, &[u8])> {
        let uri = with_runtime(|rt| rt.current_track().map(|t| t.uri.clone()))?;
        self.art_cache.load_rgb24_ref(&uri)
    }

    fn play_queue(&mut self, tracks: &[TrackItem], start_idx: usize, start_ms: u32) {
        if tracks.is_empty() {
            return;
        }
        if self.video.is_active() {
            self.video.stop();
        }
        let seed = shuffle_seed_now();
        let (cur_ord, cur_trk, cur_tid) = with_runtime(|rt| {
            rt.set_queue(tracks.to_vec(), start_idx, seed);
            let trk = rt.current_track().cloned();
            let tid = rt.current_track_id();
            (rt.cursor, trk, tid)
        });
        let eff_start = if start_ms > 0 {
            start_ms
        } else {
            let cur_uri = cur_trk.as_ref().map(|t| t.uri.as_str()).unwrap_or("");
            self.get_resume_bookmark_ms(cur_uri).unwrap_or(0)
        };
        self.sync_engine_queue(false);
        self.audio.play_index(cur_ord, eff_start);
        if let Some(ref trk) = cur_trk {
            notify_audible_track_transition(cur_tid, trk, eff_start);
        }
        self.persist_resume_queue();
    }

    fn play_uri_at(&mut self, uri: &str, start_ms: u32) {
        if uri.is_empty() {
            return;
        }
        if self.video.is_active() {
            self.video.stop();
        }
        let item = build_minimal_track_item(uri);
        let seed = shuffle_seed_now();
        let (cur_ord, cur_trk, cur_tid) = with_runtime(|rt| {
            if let Some(pos) = rt.order.iter().position(|&phys| {
                rt.tracks
                    .get(phys)
                    .map(|t| t.uri == uri)
                    .unwrap_or(false)
            }) {
                rt.cursor = pos;
            } else {
                rt.set_queue(vec![item], 0, seed);
            }
            (rt.cursor, rt.current_track().cloned(), rt.current_track_id())
        });
        self.sync_engine_queue(false);
        self.audio.play_index(cur_ord, start_ms);
        if let Some(ref trk) = cur_trk {
            notify_audible_track_transition(cur_tid, trk, start_ms);
        }
        self.persist_resume_queue();
    }

    fn enqueue_next(&mut self, track: &TrackItem) {
        with_runtime(|rt| rt.enqueue_next(track.clone()));
        let active = self.audio.audible_state().status != PlaybackStatus::Stopped;
        self.sync_engine_queue(active);
        self.persist_resume_queue();
    }

    fn enqueue_tracks(&mut self, tracks: &[TrackItem]) {
        with_runtime(|rt| rt.enqueue_back(tracks));
        let active = self.audio.audible_state().status != PlaybackStatus::Stopped;
        self.sync_engine_queue(active);
        self.persist_resume_queue();
    }

    fn sync_queue_state(
        &mut self,
        tracks: &[TrackItem],
        current_idx: usize,
        context_subtitle: Option<&str>,
        invalidate_lookahead: bool,
    ) {
        with_runtime(|rt| {
            rt.set_ordered_queue(
                tracks.to_vec(),
                current_idx,
                context_subtitle.map(str::to_owned),
            );
        });
        let active = self.audio.audible_state().status != PlaybackStatus::Stopped;
        if active || invalidate_lookahead {
            self.sync_engine_queue(true);
        } else {
            self.sync_engine_queue(false);
        }
        self.persist_resume_queue();
    }

    fn active_queue_snapshot(&self) -> Option<(Vec<TrackItem>, usize, u32, bool, Option<String>)> {
        let snap = self.audio.audible_state();
        let live_elapsed = (snap.status != PlaybackStatus::Stopped).then_some(snap.audible_elapsed_ms);
        let (tracks, cur_idx, shuf, ctx) = with_runtime(|rt| {
            let ordered: Vec<TrackItem> = rt
                .order
                .iter()
                .filter_map(|&phys| rt.tracks.get(phys).cloned())
                .collect();
            let cur = if ordered.is_empty() {
                0
            } else {
                rt.cursor.min(ordered.len() - 1)
            };
            (ordered, cur, rt.shuffle, rt.queue_context.clone())
        });
        if tracks.is_empty() {
            return None;
        }
        let elapsed = live_elapsed
            .or_else(|| load_resume_queue(&self.paths).map(|r| r.elapsed_ms))
            .unwrap_or(0);
        Some((tracks, cur_idx, elapsed, shuf, ctx))
    }

    fn set_playing(&mut self, playing: bool) {
        let st = self.audio.audible_state().status;
        if playing {
            match st {
                PlaybackStatus::Paused => self.audio.resume(),
                PlaybackStatus::Stopped => {
                    let resume_ms = load_resume_queue(&self.paths)
                        .map(|r| r.elapsed_ms)
                        .unwrap_or(0);
                    let cur_ord = with_runtime(|rt| {
                        (!rt.order.is_empty()).then_some(rt.cursor.min(rt.order.len() - 1))
                    });
                    if let Some(ord) = cur_ord {
                        self.sync_engine_queue(false);
                        self.audio.play_index(ord, resume_ms);
                    }
                }
                PlaybackStatus::Playing => {}
            }
        } else if st == PlaybackStatus::Playing {
            self.audio.pause();
            self.persist_resume_queue();
        }
    }

    fn stop(&mut self) {
        self.persist_resume_queue();
        self.audio.stop();
        notify_audible_track_stopped();
    }

    fn next_track(&mut self, _quick_cut: bool) {
        let step_target = with_runtime(|rt| {
            let next_ord = rt.resolve_steps(1, true)?;
            rt.cursor = next_ord;
            Some((next_ord, rt.current_track().cloned(), rt.current_track_id()))
        });
        if let Some((next_ord, trk_opt, tid)) = step_target {
            self.audio.play_index(next_ord, 0);
            if let Some(ref trk) = trk_opt {
                notify_audible_track_transition(tid, trk, 0);
            }
            self.persist_resume_queue();
        } else {
            self.stop();
        }
    }

    fn prev_track(&mut self) {
        let step_target = with_runtime(|rt| {
            let prev_ord = rt.resolve_steps(-1, true).unwrap_or(0);
            if rt.order.is_empty() {
                None
            } else {
                rt.cursor = prev_ord.min(rt.order.len() - 1);
                Some((rt.cursor, rt.current_track().cloned(), rt.current_track_id()))
            }
        });
        if let Some((prev_ord, trk_opt, tid)) = step_target {
            self.audio.play_index(prev_ord, 0);
            if let Some(ref trk) = trk_opt {
                notify_audible_track_transition(tid, trk, 0);
            }
            self.persist_resume_queue();
        }
    }

    fn seek_ms(&mut self, pos_ms: u32) {
        let snap = self.audio.audible_state();
        if snap.status != PlaybackStatus::Stopped && snap.track_id != 0 {
            with_runtime(|rt| {
                if let Some(ord) = rt
                    .order
                    .iter()
                    .position(|&phys| rt.track_ids.get(phys).copied() == Some(snap.track_id))
                {
                    rt.cursor = ord;
                }
            });
        }
        self.audio.seek_ms(pos_ms);
    }

    fn set_seek_motor_dir(&mut self, dir: i8, _active: bool) {
        self.audio.set_scrubbing(dir);
    }

    fn set_volume_ddb(&mut self, ddb: i32) {
        self.last_volume_ddb = ddb;
        let (vl, vr) = compute_stereo_volume_ddb(
            self.last_volume_ddb,
            self.last_volume_limit_ddb,
            self.last_balance_pct,
        );
        self.audio.set_volume_ddb(vl, vr);
    }

    fn apply_dsp(&mut self, settings: &UipodSettings) {
        self.last_volume_ddb = settings.volume_ddb;
        self.last_volume_limit_ddb = settings.volume_limit_ddb;
        self.last_balance_pct = settings.dsp.balance_pct;

        let new_rep = settings.repeat_mode.min(2);
        let rep_changed = with_runtime(|rt| {
            let ch = rt.repeat_mode != new_rep;
            rt.repeat_mode = new_rep;
            ch
        });
        if rep_changed {
            let active = self.audio.audible_state().status != PlaybackStatus::Stopped;
            self.sync_engine_queue(active);
        }

        let (vl, vr) = compute_stereo_volume_ddb(
            self.last_volume_ddb,
            self.last_volume_limit_ddb,
            self.last_balance_pct,
        );
        self.audio.set_volume_ddb(vl, vr);
        self.audio.apply_dsp(settings.dsp, Some(settings.eq_bands));
    }

    fn trigger_menu_click(&mut self) {
        self.audio.trigger_menu_click();
    }

    // ---- `.nsf` Chiptunes ----

    fn get_nsf_mute_mask(&self) -> u16 {
        get_nsf_channel_mute_mask()
    }

    fn set_nsf_mute_mask(&mut self, mask: u16) {
        self.audio.set_nsf_mute_mask(mask);
    }

    fn get_nsf_chip_flags(&self) -> Option<ChipFlags> {
        if let Some(flags) = get_nsf_active_chip_flags() {
            return Some(flags);
        }
        with_runtime(|rt| {
            rt.current_track()
                .filter(|t| t.is_nsf)
                .map(|t| ChipFlags(t.nsf_chip_flags))
        })
    }

    fn get_nsf_endless_loop(&self) -> bool {
        get_nsf_endless_loop()
    }

    fn set_nsf_endless_loop(&mut self, enabled: bool) {
        set_nsf_endless_loop(enabled);
    }

    fn list_nsf_subtracks(&mut self, container_uri: &str) -> Vec<TrackItem> {
        scan_nsf_subtracks_for_ui(container_uri)
    }

    // ---- `.mid` SoundFonts ----

    fn is_midi_uri(&self, uri: &str) -> bool {
        is_midi_path(uri)
    }

    fn list_soundfonts(&mut self) -> Vec<SoundFontEntry> {
        scan_soundfonts(&self.paths, self.active_soundfont.as_deref())
    }

    fn current_soundfont(&self) -> Option<String> {
        self.active_soundfont.clone()
    }

    fn apply_soundfont(&mut self, path: Option<&str>) -> Result<(), String> {
        let norm = path.map(str::trim).filter(|s| !s.is_empty());
        if !Self::apply_midi_soundfont_internal(norm) {
            return Err("Failed to load SoundFont".to_string());
        }
        self.active_soundfont = norm.map(String::from);
        save_active_soundfont(&self.paths, norm);
        Ok(())
    }

    // ---- Chapters & Resume Bookmarks ----

    fn current_chapters(&mut self) -> &[ChapterTrack] {
        let uri = with_runtime(|rt| rt.current_track().map(|t| t.uri.clone())).unwrap_or_default();
        self.ensure_chapters_for(&uri);
        &self.chapters_cache
    }

    fn get_resume_bookmark_ms(&self, uri: &str) -> Option<u32> {
        let low = uri.to_ascii_lowercase();
        let is_book_or_pod = low.ends_with(".m4b")
            || low.contains("/audiobooks/")
            || low.contains("/podcasts/");
        if !is_book_or_pod {
            return None;
        }
        if self.m4b_bookmarks_loaded {
            self.m4b_bookmarks.get(uri).map(|v| v as u32)
        } else {
            BookmarkLru::load_from(&self.paths.data_dir.join("m4b_resume.tsv"))
                .get(uri)
                .map(|v| v as u32)
        }
    }

    fn save_resume_bookmark_ms(&mut self, uri: &str, pos_ms: u32, dur_ms: u32) {
        if uri.is_empty() {
            return;
        }
        self.ensure_m4b_bookmarks_loaded();
        let store_ms = if dur_ms > 15_000 && pos_ms + 5_000 >= dur_ms {
            0
        } else if pos_ms >= 3_000 {
            pos_ms as u64
        } else {
            return;
        };
        self.m4b_bookmarks.insert(uri, store_ms);
        self.m4b_bookmarks
            .save_to(&self.paths.data_dir.join("m4b_resume.tsv"));
    }

    fn audio_sink_kind(&self) -> AudioSinkKind {
        match self.cached_sink_kind {
            1 => AudioSinkKind::Bluetooth,
            2 => AudioSinkKind::UsbDac,
            _ => AudioSinkKind::SpeakerOrJack {
                jack_plugged: self.jack_plugged,
            },
        }
    }

    // ---- Filesystem Browser & File Manager ----

    fn browse_default_root(&self) -> String {
        self.paths.sdcard_root.to_string_lossy().into_owned()
    }

    fn folder_picker_root(&self) -> String {
        if Path::new("/mnt/SDCARD").exists() {
            "/mnt/SDCARD".to_string()
        } else if self.paths.sdcard_root.exists() {
            self.paths.sdcard_root.to_string_lossy().into_owned()
        } else {
            "/".to_string()
        }
    }

    fn load_last_browse_dir(&self) -> Option<(String, String)> {
        load_browse_last_dir(&self.paths)
    }

    fn save_last_browse_dir(&mut self, dir: &str, selected_name: &str) {
        save_browse_last_dir(&self.paths, dir, selected_name);
    }

    fn list_dir(&mut self, path: &str) -> Result<Vec<FsEntry>, String> {
        let coord = with_runtime(|rt| Arc::clone(&rt.lib_coord));
        list_directory(path, &coord)
    }

    fn collect_folder_tracks(&mut self, path: &str) -> Vec<TrackItem> {
        let coord = with_runtime(|rt| Arc::clone(&rt.lib_coord));
        let snap = coord.snapshot();
        if let Some(uris) = snap.folder_music_paths(path, false, 50_000, 1) {
            if !uris.is_empty() {
                return uris
                    .into_iter()
                    .map(|u| {
                        let base = parse_subtrack_uri(u).file_path;
                        let mut ti = crate::storage::track_item_from_local_path(
                            Path::new(base),
                            &coord,
                        );
                        ti.id = u.to_string();
                        ti.uri = u.to_string();
                        ti.nsf_subtrack = parse_subtrack_uri(u).subtrack_index;
                        ti
                    })
                    .collect();
            }
        }
        collect_folder_tracks_recursive(path, &coord)
    }

    fn rename_path(&mut self, path: &str, new_name: &str) -> Result<String, String> {
        let coord = with_runtime(|rt| Arc::clone(&rt.lib_coord));
        self.art_cache.clear();
        rename_fs_path_with_cascade(&self.paths, &coord, path, new_name)
    }

    fn delete_path(&mut self, path: &str) -> Result<(), String> {
        let coord = with_runtime(|rt| Arc::clone(&rt.lib_coord));
        self.art_cache.clear();
        delete_fs_path_with_cascade(&coord, path)
    }

    // ---- Library, Podcasts, Audiobooks & Playlists ----

    fn library_artists(&mut self) -> Vec<String> {
        let merged = ensure_merged_view_lock_free();
        let mut out = Vec::new();
        for (a, _) in merged.artists(CAT_MUSIC) {
            let lbl = if a.is_empty() { "Unknown Artist" } else { a };
            if !out.iter().any(|s: &String| s == lbl) {
                out.push(lbl.to_string());
            }
        }
        out
    }

    fn library_albums(&mut self, artist_filter: Option<&str>) -> Vec<String> {
        let merged = ensure_merged_view_lock_free();
        let eff_artist = match artist_filter {
            Some("Unknown Artist")
                if !merged
                    .artists(CAT_MUSIC)
                    .iter()
                    .any(|(a, _)| *a == "Unknown Artist") =>
            {
                Some("")
            }
            other => other,
        };
        let mut out = Vec::new();
        for (alb, _) in merged.albums(CAT_MUSIC, eff_artist) {
            let lbl = if alb.is_empty() { "Unknown Album" } else { alb };
            if !out.iter().any(|s: &String| s == lbl) {
                out.push(lbl.to_string());
            }
        }
        out
    }

    fn library_artist_albums(&mut self, artist: &str) -> Vec<ArtistAlbumItem> {
        let merged = ensure_merged_view_lock_free();
        let eff_artist = if artist == "Unknown Artist"
            && !merged
                .artists(CAT_MUSIC)
                .iter()
                .any(|(a, _)| *a == "Unknown Artist")
        {
            ""
        } else {
            artist
        };
        let mut out: Vec<ArtistAlbumItem> = Vec::new();
        for (alb, year, track_count) in merged.artist_albums_detailed(CAT_MUSIC, eff_artist) {
            let lbl = if alb.is_empty() { "Unknown Album" } else { alb };
            if let Some(existing) = out.iter_mut().find(|x| x.title == lbl) {
                existing.track_count += track_count;
                if year > existing.year {
                    existing.year = year;
                }
            } else {
                out.push(ArtistAlbumItem {
                    title: lbl.to_string(),
                    year,
                    track_count,
                });
            }
        }
        out
    }

    fn library_genres(&mut self) -> Vec<String> {
        let merged = ensure_merged_view_lock_free();
        let mut out = Vec::new();
        for (g, _) in merged.genres(CAT_MUSIC) {
            let lbl = if g.is_empty() { "Unknown Genre" } else { g };
            if !out.iter().any(|s: &String| s == lbl) {
                out.push(lbl.to_string());
            }
        }
        out
    }

    fn library_songs(&mut self, filter: &LibrarySongFilter) -> Vec<TrackItem> {
        let merged = ensure_merged_view_lock_free();
        let ordered_paths: Vec<&str> = if let Some(ref g) = filter.genre {
            let eff_g = if g == "Unknown Genre"
                && !merged
                    .genres(CAT_MUSIC)
                    .iter()
                    .any(|(gn, _)| *gn == "Unknown Genre")
            {
                ""
            } else {
                g.as_str()
            };
            merged
                .genre_tracks(CAT_MUSIC, eff_g)
                .into_iter()
                .map(|(_, p)| p)
                .collect()
        } else {
            let eff_artist = match filter.artist.as_deref() {
                Some("Unknown Artist")
                    if !merged
                        .artists(CAT_MUSIC)
                        .iter()
                        .any(|(a, _)| *a == "Unknown Artist") =>
                {
                    Some("")
                }
                other => other,
            };
            let eff_album = match filter.album.as_deref() {
                Some("Unknown Album")
                    if !merged
                        .albums(CAT_MUSIC, eff_artist)
                        .iter()
                        .any(|(al, _)| *al == "Unknown Album") =>
                {
                    Some("")
                }
                other => other,
            };
            merged
                .tracks(CAT_MUSIC, eff_artist, eff_album)
                .into_iter()
                .map(|(_, p)| p)
                .collect()
        };

        let by_path: std::collections::HashMap<&str, &MergedTrack> = merged
            .tracks
            .iter()
            .filter(|t| t.category == CAT_MUSIC)
            .map(|t| (t.path.as_str(), t))
            .collect();

        ordered_paths
            .into_iter()
            .filter_map(|p| by_path.get(p).map(|t| Self::merged_track_to_item(t)))
            .collect()
    }

    fn podcasts_list(&mut self) -> Vec<TrackItem> {
        let merged = ensure_merged_view_lock_free();
        merged
            .tracks
            .iter()
            .filter(|t| t.category == CAT_PODCAST)
            .map(Self::merged_track_to_item)
            .collect()
    }

    fn audiobooks_list(&mut self) -> Vec<TrackItem> {
        let merged = ensure_merged_view_lock_free();
        merged
            .tracks
            .iter()
            .filter(|t| t.category == CAT_AUDIOBOOK)
            .map(Self::merged_track_to_item)
            .collect()
    }

    fn list_library_folders(&self, kind: u8) -> Vec<String> {
        load_library_folders(&self.paths, kind)
    }

    fn add_library_folder(&mut self, kind: u8, path: Option<&str>) {
        let Some(raw) = path.map(str::trim).filter(|s| !s.is_empty()) else {
            return;
        };
        let mut list = load_library_folders(&self.paths, kind);
        if !list.iter().any(|p| p == raw) {
            list.push(raw.to_string());
            save_library_folders(&self.paths, kind, &list);
            if kind <= 2 {
                self.start_library_rescan();
            }
        }
    }

    fn remove_library_folder(&mut self, kind: u8, idx: usize) {
        let mut list = load_library_folders(&self.paths, kind);
        if idx < list.len() {
            list.remove(idx);
            save_library_folders(&self.paths, kind, &list);
            if kind <= 2 {
                self.start_library_rescan();
            }
        }
    }

    fn start_library_rescan(&mut self) {
        self.deferred_rescan_usb = false;
        self.trigger_library_scan(true);
    }

    fn poll_background_task(&mut self) -> Option<BackgroundTaskStatus> {
        if let Some(toast) = with_runtime(|rt| {
            if rt.pending_toasts.is_empty() {
                None
            } else {
                Some(rt.pending_toasts.remove(0))
            }
        }) {
            return Some(BackgroundTaskStatus {
                id: "host_toast".to_string(),
                title: String::new(),
                detail: String::new(),
                progress: Some(1.0),
                finished: true,
                completion_toast: Some(toast),
            });
        }

        if let Some(op) = with_runtime(|rt| {
            if rt.pending_hud_ops.is_empty() {
                None
            } else {
                Some(rt.pending_hud_ops.remove(0))
            }
        }) {
            return match op {
                RuntimeHudOp::Begin {
                    handle,
                    title,
                    detail,
                    progress,
                }
                | RuntimeHudOp::Update {
                    handle,
                    title,
                    detail,
                    progress,
                } => Some(BackgroundTaskStatus {
                    id: format!("host_hud_{handle}"),
                    title,
                    detail,
                    progress,
                    finished: false,
                    completion_toast: None,
                }),
                RuntimeHudOp::End { handle } => Some(BackgroundTaskStatus {
                    id: format!("host_hud_{handle}"),
                    title: String::new(),
                    detail: String::new(),
                    progress: Some(1.0),
                    finished: true,
                    completion_toast: None,
                }),
            };
        }

        let (prog, cur_gen) = with_runtime(|rt| (rt.lib_coord.progress(), rt.lib_coord.generation()));
        if prog.is_scanning {
            self.scan_was_running = true;
            let frac = if prog.total_files > 0 {
                Some((prog.scanned_files as f32 / prog.total_files as f32).clamp(0.0, 1.0))
            } else {
                None
            };
            return Some(BackgroundTaskStatus {
                id: "library_rescan".to_string(),
                title: "Scanning Library".to_string(),
                detail: format!("{}/{}", prog.scanned_files, prog.total_files.max(prog.scanned_files)),
                progress: frac,
                finished: false,
                completion_toast: None,
            });
        } else if self.scan_was_running || cur_gen != self.last_observed_lib_gen {
            let was_running = self.scan_was_running;
            self.scan_was_running = false;
            self.last_observed_lib_gen = cur_gen;
            let total = with_runtime(|rt| rt.lib_coord.snapshot().music_count());
            return Some(BackgroundTaskStatus {
                id: "library_rescan".to_string(),
                title: "Scanning Library".to_string(),
                detail: String::new(),
                progress: Some(1.0),
                finished: true,
                completion_toast: if was_running && prog.touched_rows > 0 {
                    Some(format!("Library: {total} tracks"))
                } else {
                    None
                },
            });
        }

        self.services.poll_background_task()
    }

    // ---- Playlists ----

    fn list_playlists(&mut self) -> Vec<PlaylistSummary> {
        list_all_playlists(&self.paths, self.source)
    }

    fn playlist_tracks(&mut self, playlist_id: &str) -> Vec<TrackItem> {
        let coord = with_runtime(|rt| Arc::clone(&rt.lib_coord));
        load_playlist_tracks(playlist_id, &coord)
    }

    fn create_playlist(&mut self, name: &str) -> Result<String, String> {
        create_local_playlist(&self.paths, name)
    }

    fn add_track_to_playlist(
        &mut self,
        playlist_id: &str,
        track: &TrackItem,
    ) -> Result<(), String> {
        let coord = with_runtime(|rt| Arc::clone(&rt.lib_coord));
        add_track_to_local_playlist(playlist_id, track, &coord)
    }

    fn remove_track_from_playlist(
        &mut self,
        playlist_id: &str,
        idx: usize,
    ) -> Result<(), String> {
        let coord = with_runtime(|rt| Arc::clone(&rt.lib_coord));
        remove_track_from_local_playlist(playlist_id, idx, &coord)
    }

    fn rename_playlist(&mut self, playlist_id: &str, new_name: &str) -> Result<(), String> {
        rename_local_playlist(&self.paths, playlist_id, new_name)
    }

    fn delete_playlist(&mut self, playlist_id: &str) -> Result<(), String> {
        delete_local_playlist(&self.paths, playlist_id)
    }

    // ---- EQ Presets & Live AutoEQ ----

    fn list_eq_presets(&mut self) -> Vec<EqPresetItem> {
        list_local_eq_presets(&self.paths)
    }

    fn load_eq_preset(&mut self, id: &str) -> Option<([EqBandSetting; 10], i16)> {
        load_local_eq_preset(&self.paths, id)
    }

    fn save_eq_preset(
        &mut self,
        name: &str,
        bands: &[EqBandSetting; 10],
        preamp_tenths: i16,
    ) -> Result<(), String> {
        save_local_eq_preset(&self.paths, name, bands, preamp_tenths)
    }

    fn search_autoeq(&mut self, query: &str) -> Vec<AutoEqEntry> {
        self.autoeq
            .search(&self.paths, query, &self.active_autoeq_profile)
    }

    fn apply_autoeq_entry(
        &mut self,
        id: &str,
    ) -> Result<([EqBandSetting; 10], i16, String), String> {
        let res = self.autoeq.fetch_and_convert(&self.paths, id)?;
        self.active_autoeq_profile = res.2.clone();
        Ok(res)
    }

    // ---- Streaming Services, Videos/TV, Downloads & Scrobbling ----

    fn get_server_config(&self, is_jellyfin: bool) -> ServerConfig {
        self.services.get_server_config(is_jellyfin)
    }

    fn set_server_config(&mut self, is_jellyfin: bool, cfg: ServerConfig) {
        self.services.set_server_config(is_jellyfin, cfg);
    }

    fn sync_server(&mut self, is_jellyfin: bool) {
        self.services.sync_server(is_jellyfin);
    }

    fn download_item_for_offline(&mut self, id: &str, title: &str) -> Result<(), String> {
        self.services.enqueue_download(id, title)
    }

    fn offline_pin_batch(&mut self, items: &[(String, String)]) -> usize {
        self.services.enqueue_download_batch(items)
    }

    fn remove_offline_copy(&mut self, uri: &str) -> bool {
        self.services.remove_offline_copy(uri)
    }

    fn offline_download_progress(&self) -> Option<(u32, u32)> {
        self.services.offline_download_progress()
    }

    fn cancel_all_downloads(&mut self) -> usize {
        self.services.cancel_all_active_downloads()
    }

    fn list_movies(&mut self) -> Vec<VideoItem> {
        let mut items = Vec::new();
        let folders = load_library_folders(&self.paths, 3);
        for (path, title) in collect_local_videos(&folders) {
            items.push(VideoItem {
                id: path.clone(),
                title,
                uri: path,
                duration_ms: 0,
                is_remote: false,
            });
        }
        for remote in self.services.list_movies() {
            if !items.iter().any(|m| m.uri == remote.uri) {
                items.push(remote);
            }
        }
        items
    }

    fn list_tv_shows(&mut self) -> Vec<TvShowItem> {
        let mut shows = Vec::new();
        for root in load_library_folders(&self.paths, 4) {
            let Ok(rd) = std::fs::read_dir(&root) else {
                continue;
            };
            let mut dirs: Vec<std::path::PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_dir()
                        && p.file_name()
                            .and_then(|s| s.to_str())
                            .is_some_and(|n| !n.starts_with('.'))
                })
                .collect();
            dirs.sort_by(|a, b| {
                a.to_string_lossy()
                    .to_lowercase()
                    .cmp(&b.to_string_lossy().to_lowercase())
            });
            for show_dir in dirs {
                let eps = collect_local_videos(&[show_dir.to_string_lossy().into_owned()]);
                if eps.is_empty() {
                    continue;
                }
                let title = show_dir
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("Show")
                    .to_string();
                let season_count = std::fs::read_dir(&show_dir)
                    .ok()
                    .map(|it| {
                        it.flatten()
                            .filter(|e| {
                                e.path().is_dir()
                                    && !e.file_name().to_string_lossy().starts_with('.')
                            })
                            .count() as u32
                    })
                    .unwrap_or(0)
                    .max(1);
                shows.push(TvShowItem {
                    id: format!("local_tv:{}", show_dir.to_string_lossy()),
                    title,
                    season_count,
                });
            }
        }
        shows.extend(self.services.list_tv_shows());
        shows
    }

    fn list_tv_seasons(&mut self, show_id: &str) -> Vec<TvSeasonItem> {
        if let Some(show_path) = show_id.strip_prefix("local_tv:") {
            let mut seasons = Vec::new();
            let mut subdirs: Vec<std::path::PathBuf> = std::fs::read_dir(show_path)
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_dir()
                        && p.file_name()
                            .and_then(|s| s.to_str())
                            .is_some_and(|n| !n.starts_with('.'))
                })
                .collect();
            subdirs.sort_by(|a, b| {
                a.to_string_lossy()
                    .to_lowercase()
                    .cmp(&b.to_string_lossy().to_lowercase())
            });
            for sdir in subdirs {
                let eps = collect_local_videos(&[sdir.to_string_lossy().into_owned()]);
                if !eps.is_empty() {
                    let title = sdir
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("Season 1")
                        .to_string();
                    seasons.push(TvSeasonItem {
                        id: format!("local_tv_season:{}", sdir.to_string_lossy()),
                        show_id: show_id.to_string(),
                        title,
                        episode_count: eps.len() as u32,
                    });
                }
            }
            if seasons.is_empty() {
                let eps = collect_local_videos(&[show_path.to_string()]);
                if !eps.is_empty() {
                    seasons.push(TvSeasonItem {
                        id: format!("local_tv_season:{show_path}"),
                        show_id: show_id.to_string(),
                        title: "Season 1".to_string(),
                        episode_count: eps.len() as u32,
                    });
                }
            }
            return seasons;
        }
        self.services.list_tv_seasons(show_id)
    }

    fn list_tv_episodes(&mut self, season_id: &str) -> Vec<TvEpisodeItem> {
        if let Some(season_path) = season_id.strip_prefix("local_tv_season:") {
            let mut out = Vec::new();
            let Ok(rd) = std::fs::read_dir(season_path) else {
                return out;
            };
            let mut files: Vec<std::path::PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && p.extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|ext| is_video_ext(&ext.to_ascii_lowercase()))
                })
                .collect();
            files.sort_by(|a, b| {
                a.to_string_lossy()
                    .to_lowercase()
                    .cmp(&b.to_string_lossy().to_lowercase())
            });
            for (idx, p) in files.into_iter().enumerate() {
                let title = p
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("Episode")
                    .to_string();
                let uri = p.to_string_lossy().into_owned();
                out.push(TvEpisodeItem {
                    id: uri.clone(),
                    season_id: season_id.to_string(),
                    episode_number: (idx + 1) as u32,
                    title,
                    uri,
                    duration_ms: 0,
                });
            }
            return out;
        }
        self.services.list_tv_episodes(season_id)
    }

    fn video_start(&mut self, uri: &str, title: &str) -> Result<(), String> {
        self.video.start(uri, title)
    }

    fn video_stop(&mut self) {
        self.video.stop();
    }

    fn video_poll_state(&mut self, dt_sec: f32) -> VideoPlaybackState {
        self.video.poll_state(dt_sec)
    }

    fn video_set_paused(&mut self, paused: bool) {
        self.video.set_paused(paused);
    }

    fn video_seek_ms(&mut self, pos_ms: u32) {
        self.video.seek_ms(pos_ms);
    }

    fn video_set_aspect_stretch(&mut self, stretch: bool) {
        self.video.set_aspect_stretch(stretch);
    }

    fn video_cycle_audio_track(&mut self, dir: i8) {
        self.video.cycle_audio_track(dir);
    }

    fn video_cycle_subtitle_track(&mut self, dir: i8) {
        self.video.cycle_subtitle_track(dir);
    }

    fn video_current_subtitle_line(&self, _uk: bool) -> Option<String> {
        self.video.current_subtitle_line()
    }

    fn list_downloads(&mut self) -> (u32, u32, Vec<DownloadRow>) {
        self.services.list_downloads()
    }

    fn download_header_badge(&self) -> (bool, u32, u32) {
        self.services.download_header_badge()
    }

    fn cancel_download(&mut self, idx: usize) {
        self.services.cancel_download(idx);
    }

    fn clear_finished_downloads(&mut self) {
        self.services.clear_finished_downloads();
    }

    fn lastfm_state(&self) -> LastFmState {
        self.services.lastfm_state()
    }

    fn set_lastfm_enabled(&mut self, enabled: bool) {
        self.services.set_lastfm_enabled(enabled);
    }

    fn set_lastfm_scrobble_streaming(&mut self, enabled: bool) {
        self.services.set_lastfm_scrobble_streaming(enabled);
    }

    fn set_lastfm_api_credentials(&mut self, api_key: &str, api_secret: &str) {
        self.services.set_lastfm_api_credentials(api_key, api_secret);
    }

    fn start_lastfm_qr_auth(&mut self) -> Result<(), String> {
        self.services.start_lastfm_qr_auth()
    }

    fn poll_lastfm_qr_auth(&mut self) -> Option<Result<String, String>> {
        self.services.poll_lastfm_qr_auth()
    }

    fn login_lastfm_password(&mut self, username: &str, password: &str) -> Result<(), String> {
        self.services.login_lastfm_password(username, password)
    }

    fn sync_lastfm_queue(&mut self) {
        self.services.sync_lastfm_queue();
    }

    fn clear_lastfm_queue(&mut self) {
        self.services.clear_lastfm_queue();
    }

    fn sign_out_lastfm(&mut self) {
        self.services.sign_out_lastfm();
    }

    fn listenbrainz_state(&self) -> ListenBrainzState {
        self.services.listenbrainz_state()
    }

    fn set_listenbrainz_enabled(&mut self, enabled: bool) {
        self.services.set_listenbrainz_enabled(enabled);
    }

    fn set_listenbrainz_now_playing(&mut self, enabled: bool) {
        self.services.set_listenbrainz_now_playing(enabled);
    }

    fn set_listenbrainz_scrobble_streaming(&mut self, enabled: bool) {
        self.services.set_listenbrainz_scrobble_streaming(enabled);
    }

    fn set_listenbrainz_token(&mut self, token: &str) {
        self.services.set_listenbrainz_token(token);
    }

    fn set_listenbrainz_url(&mut self, url: &str) {
        self.services.set_listenbrainz_url(url);
    }

    fn sync_listenbrainz_queue(&mut self) {
        self.services.sync_listenbrainz_queue();
    }

    fn clear_listenbrainz_queue(&mut self) {
        self.services.clear_listenbrainz_queue();
    }

    fn sign_out_listenbrainz(&mut self) {
        self.services.sign_out_listenbrainz();
    }

    // ---- Plugins & Hardware / Power ----

    fn list_plugins_by_category(&mut self, cat: u8) -> Vec<PluginListEntry> {
        let pcat = match cat {
            0 => PluginCategory::Game,
            1 => PluginCategory::App,
            2 => PluginCategory::Demo,
            _ => PluginCategory::Viewer,
        };
        list_plugins_in_category(pcat)
            .into_iter()
            .map(|m| PluginListEntry {
                id: m.id.clone(),
                name_en: m.display_name(false).to_string(),
                name_uk: m.display_name(true).to_string(),
                category: cat,
                is_builtin_viz_demo: false,
            })
            .collect()
    }

    fn rescan_plugins(&mut self) -> usize {
        rescan_plugin_registry()
    }

    fn battery_status(&self) -> (u8, bool) {
        self.cached_battery
    }

    fn set_brightness_pct(&mut self, pct: u8) {
        let step = (((pct.clamp(10, 100) as i32 - 10) * 16 + 45) / 90 + 1).clamp(1, 17);
        hw_set_brightness(step);
    }

    fn cpu_freq_khz(&self) -> i32 {
        hw_cpu_get_khz()
    }

    fn set_cpu_freq_khz(&mut self, khz: i32) {
        let valid_khz = if khz <= 0 {
            0
        } else {
            uipod_core::app::CPU_FREQS
                .iter()
                .map(|(_, k)| *k)
                .find(|&k| k > 0 && k >= khz)
                .unwrap_or(2_000_000)
        };
        hw_cpu_set_khz(valid_khz);
    }

    fn charge_limit_pct(&self) -> Option<u8> {
        self.cached_charge_limit
    }

    fn cycle_charge_limit(&mut self, dir: i8) {
        hw_charge_limit_cycle(dir);
        self.cached_charge_limit = hw_charge_limit_pct();
    }

    fn usb_mtp_active(&self) -> bool {
        self.cached_usb_mtp
    }

    fn arm_sleep_timer_min(&mut self, minutes: u16) {
        if minutes == 0 {
            self.sleep_deadline = None;
        } else {
            self.sleep_deadline =
                Some(Instant::now() + Duration::from_secs((minutes as u64) * 60));
        }
    }

    fn remaining_sleep_timer_sec(&self) -> Option<u32> {
        let dl = self.sleep_deadline?;
        let now = Instant::now();
        if dl > now {
            Some(dl.duration_since(now).as_secs() as u32)
        } else {
            Some(0)
        }
    }
}

fn shuffle_seed_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0xA5A5_5A5A_1234_5678)
}
