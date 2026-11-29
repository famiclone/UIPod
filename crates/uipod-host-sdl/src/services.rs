//! Pure-Rust Streaming & Account Services Orchestrator:
//! - Navidrome (`navidrome.cfg` + `navidrome_v1.uipod` + background sync)
//! - Jellyfin (`jellyfin.cfg` + `jellyfin_v1.uipod` + Movies / TV Shows / Seasons / Episodes + sync)
//! - Persistent Offline `Downloads` worker (`downloads.tsv` `#UIPOD_DL_V1`)
//! - `Last.fm` (QR matrix + non-blocking session polling + password login + scrobble worker)
//! - `ListenBrainz` (token validation + scrobble worker)

use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr, CString};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use uipod_core::host::{
    BackgroundTaskStatus, DownloadItemState, DownloadRow, LastFmState, ListenBrainzState,
    ServerConfig, TvEpisodeItem, TvSeasonItem, TvShowItem, VideoItem,
};
use uipod_jellyfin::{
    tp_jellyfin_download_video, tp_jellyfin_ensure_audio_cached, tp_jellyfin_format_config_text,
    tp_jellyfin_get_config, tp_jellyfin_init, tp_jellyfin_is_configured,
    tp_jellyfin_load_config_text, tp_jellyfin_set_config, tp_jellyfin_sync_catalog,
    TpJfAudioSongC, TpJfConfigC, TpJfVideoItemC, TpJfViewC,
};
use uipod_lastfm::{
    tp_lastfm_cached_count, tp_lastfm_clear_cache, tp_lastfm_encode_qr,
    tp_lastfm_format_config_text, tp_lastfm_get_config, tp_lastfm_has_api_credentials,
    tp_lastfm_init, tp_lastfm_is_authenticated, tp_lastfm_load_config_text,
    tp_lastfm_login_password, tp_lastfm_logout, tp_lastfm_on_playback_tick,
    tp_lastfm_poll_auth_session, tp_lastfm_request_auth_token, tp_lastfm_set_config,
    tp_lastfm_sync_now, TpLfmConfigC,
};
use uipod_library::{
    JellyfinCatalog, JfVideoInput, JfViewInput, NavidromeCatalog, RemoteTrackInput, CAT_MUSIC,
};
use uipod_listenbrainz::{
    tp_listenbrainz_cached_count, tp_listenbrainz_clear_cache, tp_listenbrainz_format_config_text,
    tp_listenbrainz_get_config, tp_listenbrainz_has_token, tp_listenbrainz_init,
    tp_listenbrainz_load_config_text, tp_listenbrainz_logout, tp_listenbrainz_on_playback_tick,
    tp_listenbrainz_set_config, tp_listenbrainz_sync_now, tp_listenbrainz_validate_token,
    TpLbConfigC,
};
use uipod_navidrome::{
    tp_navidrome_ensure_track_cached, tp_navidrome_format_config_text, tp_navidrome_get_config,
    tp_navidrome_init, tp_navidrome_is_configured, tp_navidrome_load_config_text,
    tp_navidrome_pin_track, tp_navidrome_set_config, tp_navidrome_sync_catalog, TpNavConfigC,
    TpNavSongC,
};

use crate::runtime_state::{lookup_remote_track_info, with_runtime as with_bridge};
use crate::storage::{
    clear_synced_remote_playlists, collect_local_videos, load_library_folders,
    save_synced_remote_playlist, write_atomic, HostPaths,
};

// ============================================================================
// Downloads Queue Persistence (`downloads.tsv` `#UIPOD_DL_V1`)
// ============================================================================

#[derive(Clone, Debug)]
struct StoredDownloadItem {
    id: String,
    title: String,
    state: DownloadItemState,
    cancelled: Arc<AtomicBool>,
}

struct DownloadsShared {
    items: Vec<StoredDownloadItem>,
    shutting_down: bool,
}

#[derive(Default)]
struct BatchProgressAtomics {
    active: AtomicBool,
    done: AtomicU32,
    total: AtomicU32,
}

impl BatchProgressAtomics {
    #[inline]
    fn clear(&self) {
        self.active.store(false, Ordering::Release);
        self.done.store(0, Ordering::Release);
        self.total.store(0, Ordering::Release);
    }
}

// ============================================================================
// ServicesManager
// ============================================================================

pub struct ServicesManager {
    paths: HostPaths,
    initialized: AtomicBool,
    init_lock: Mutex<()>,
    bg_tasks: Arc<Mutex<Vec<BackgroundTaskStatus>>>,
    sync_running: Arc<AtomicBool>,
    scrobble_running: Arc<AtomicBool>,
    last_scrobble_tick: Instant,
    last_auto_flush: Instant,

    // Last.fm QR auth state
    qr_token: Option<String>,
    qr_url: Option<String>,
    qr_matrix: Option<(usize, Vec<bool>)>,
    qr_poll_busy: Arc<AtomicBool>,
    qr_poll_result: Arc<Mutex<Option<Result<String, String>>>>,
    last_qr_poll: Instant,

    // Downloads worker + lock-free batch progress atomics
    dl_shared: Arc<(Mutex<DownloadsShared>, Condvar)>,
    dl_atomics: Arc<BatchProgressAtomics>,
    dl_worker: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl ServicesManager {
    pub fn new(paths: HostPaths) -> Self {
        let mgr = Self::new_deferred(paths);
        mgr.ensure_initialized();
        mgr
    }

    /// Zero-I/O, zero-thread constructor used during `SdlNativeHost::new` so `[06] -> [07]`
    /// never blocks Frame 1 on remote catalogs, SD cache walks, or worker thread spawns.
    pub fn new_deferred(paths: HostPaths) -> Self {
        let dl_shared = Arc::new((
            Mutex::new(DownloadsShared {
                items: Vec::new(),
                shutting_down: false,
            }),
            Condvar::new(),
        ));
        let dl_atomics = Arc::new(BatchProgressAtomics::default());
        let now = Instant::now();
        Self {
            paths,
            initialized: AtomicBool::new(false),
            init_lock: Mutex::new(()),
            bg_tasks: Arc::new(Mutex::new(Vec::new())),
            sync_running: Arc::new(AtomicBool::new(false)),
            scrobble_running: Arc::new(AtomicBool::new(false)),
            last_scrobble_tick: now,
            last_auto_flush: now,
            qr_token: None,
            qr_url: None,
            qr_matrix: None,
            qr_poll_busy: Arc::new(AtomicBool::new(false)),
            qr_poll_result: Arc::new(Mutex::new(None)),
            last_qr_poll: now,
            dl_shared,
            dl_atomics,
            dl_worker: Mutex::new(None),
        }
    }

    #[inline]
    pub fn is_initialized(&self) -> bool {
        self.initialized.load(Ordering::Acquire)
    }

    pub fn ensure_initialized(&self) {
        if self.initialized.load(Ordering::Acquire) {
            return;
        }
        let _guard = self.init_lock.lock().unwrap_or_else(|e| e.into_inner());
        if self.initialized.load(Ordering::Acquire) {
            return;
        }

        init_remote_and_scrobble_engines(&self.paths);

        let initial_dl = load_downloads_tsv(&self.paths.data_dir.join("downloads.tsv"));
        let queued_cnt = initial_dl
            .iter()
            .filter(|it| matches!(it.state, DownloadItemState::Queued))
            .count() as u32;
        let has_queued = queued_cnt > 0;
        {
            let mut st = self.dl_shared.0.lock().unwrap_or_else(|e| e.into_inner());
            if !st.shutting_down && st.items.is_empty() {
                st.items = initial_dl;
                if has_queued {
                    self.dl_atomics.done.store(0, Ordering::Release);
                    self.dl_atomics.total.store(queued_cnt, Ordering::Release);
                    self.dl_atomics.active.store(true, Ordering::Release);
                }
            }
        }

        let dl_bg = Arc::clone(&self.dl_shared);
        let dl_atomics_bg = Arc::clone(&self.dl_atomics);
        let dl_paths = self.paths.clone();
        let dl_worker = std::thread::Builder::new()
            .name("uipod-dl-worker".to_string())
            .spawn(move || downloads_worker_loop(dl_bg, dl_atomics_bg, dl_paths))
            .ok();
        *self.dl_worker.lock().unwrap_or_else(|e| e.into_inner()) = dl_worker;
        if has_queued {
            self.dl_shared.1.notify_one();
        }

        self.initialized.store(true, Ordering::Release);
    }

    pub fn poll_background_task(&mut self) -> Option<BackgroundTaskStatus> {
        if !self.is_initialized() {
            return None;
        }
        let mut q = self.bg_tasks.lock().unwrap_or_else(|e| e.into_inner());
        if q.is_empty() {
            None
        } else {
            Some(q.remove(0))
        }
    }

    pub fn tick_playback(&mut self, is_playing: bool) {
        if self.last_scrobble_tick.elapsed().as_millis() < 2_000 {
            return;
        }
        self.ensure_initialized();
        self.last_scrobble_tick = Instant::now();
        let mono_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);

        let lfm_committed = tp_lastfm_on_playback_tick(mono_ms, is_playing);
        let lb_committed = tp_listenbrainz_on_playback_tick(mono_ms, is_playing);

        if lfm_committed || lb_committed || self.last_auto_flush.elapsed().as_secs() >= 45 {
            self.last_auto_flush = Instant::now();
            if tp_lastfm_cached_count() > 0 || tp_listenbrainz_cached_count() > 0 {
                self.spawn_quiet_scrobble_flush();
            }
        }
    }

    // ---- Navidrome & Jellyfin Config & Catalog Sync ----

    pub fn get_server_config(&self, is_jellyfin: bool) -> ServerConfig {
        self.ensure_initialized();
        if is_jellyfin {
            let mut c = TpJfConfigC {
                url: [0; 256],
                username: [0; 128],
                password: [0; 128],
                cache_location: [0; 256],
                video_quality: 1,
                audio_quality: 0,
                allow_self_signed: 0,
                _pad: 0,
                cache_limit_mb: 2048,
            };
            let ok = unsafe { tp_jellyfin_get_config(&mut c) };
            let track_count = with_bridge(|b| {
                b.jf_catalog
                    .lock()
                    .map(|cat| (cat.tracks.len() + cat.videos.len()) as u32)
                    .unwrap_or(0)
            });
            if !ok {
                return ServerConfig::default();
            }
            ServerConfig {
                url: u8_str(&c.url),
                username: u8_str(&c.username),
                password: u8_str(&c.password),
                audio_quality: c.audio_quality,
                video_quality: c.video_quality,
                allow_self_signed: c.allow_self_signed != 0,
                connected: tp_jellyfin_is_configured(),
                track_count,
            }
        } else {
            let mut c = TpNavConfigC {
                url: [0; 256],
                username: [0; 128],
                password: [0; 128],
                cache_location: [0; 256],
                quality: 0,
                allow_self_signed: 0,
                _pad: 0,
                cache_limit_mb: 1024,
            };
            let ok = unsafe { tp_navidrome_get_config(&mut c) };
            let track_count = with_bridge(|b| {
                b.nav_catalog
                    .lock()
                    .map(|cat| cat.tracks.len() as u32)
                    .unwrap_or(0)
            });
            if !ok {
                return ServerConfig::default();
            }
            ServerConfig {
                url: u8_str(&c.url),
                username: u8_str(&c.username),
                password: u8_str(&c.password),
                audio_quality: c.quality,
                video_quality: 0,
                allow_self_signed: c.allow_self_signed != 0,
                connected: tp_navidrome_is_configured(),
                track_count,
            }
        }
    }

    pub fn set_server_config(&mut self, is_jellyfin: bool, cfg: ServerConfig) {
        self.ensure_initialized();
        if is_jellyfin {
            let mut cur = TpJfConfigC {
                url: [0; 256],
                username: [0; 128],
                password: [0; 128],
                cache_location: [0; 256],
                video_quality: 1,
                audio_quality: 0,
                allow_self_signed: 0,
                _pad: 0,
                cache_limit_mb: 2048,
            };
            unsafe {
                let _ = tp_jellyfin_get_config(&mut cur);
            }
            write_u8_buf(&mut cur.url, &cfg.url);
            write_u8_buf(&mut cur.username, &cfg.username);
            write_u8_buf(&mut cur.password, &cfg.password);
            cur.audio_quality = cfg.audio_quality;
            cur.video_quality = cfg.video_quality;
            cur.allow_self_signed = if cfg.allow_self_signed { 1 } else { 0 };
            unsafe {
                let _ = tp_jellyfin_set_config(&cur);
            }
            persist_jellyfin_cfg(&self.paths);
        } else {
            let mut cur = TpNavConfigC {
                url: [0; 256],
                username: [0; 128],
                password: [0; 128],
                cache_location: [0; 256],
                quality: 0,
                allow_self_signed: 0,
                _pad: 0,
                cache_limit_mb: 1024,
            };
            unsafe {
                let _ = tp_navidrome_get_config(&mut cur);
            }
            write_u8_buf(&mut cur.url, &cfg.url);
            write_u8_buf(&mut cur.username, &cfg.username);
            write_u8_buf(&mut cur.password, &cfg.password);
            cur.quality = cfg.audio_quality;
            cur.allow_self_signed = if cfg.allow_self_signed { 1 } else { 0 };
            unsafe {
                let _ = tp_navidrome_set_config(&cur);
            }
            persist_navidrome_cfg(&self.paths);
        }
    }

    pub fn sync_server(&mut self, is_jellyfin: bool) {
        self.ensure_initialized();
        if self.sync_running.swap(true, Ordering::AcqRel) {
            return;
        }
        let flag = Arc::clone(&self.sync_running);
        let tasks = Arc::clone(&self.bg_tasks);
        let paths = self.paths.clone();

        push_bg_task(
            &tasks,
            BackgroundTaskStatus {
                id: "sync_server".to_string(),
                title: if is_jellyfin {
                    "Jellyfin Sync".to_string()
                } else {
                    "Navidrome Sync".to_string()
                },
                detail: "Connecting...".to_string(),
                progress: None,
                finished: false,
                completion_toast: None,
            },
        );

        let _ = std::thread::Builder::new()
            .name("uipod-server-sync".to_string())
            .spawn(move || {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if is_jellyfin {
                        run_jellyfin_sync_thread(&paths, &tasks);
                    } else {
                        run_navidrome_sync_thread(&paths, &tasks);
                    }
                }));
                flag.store(false, Ordering::Release);
            });
    }

    // ---- Movies & Television (Jellyfin + Local Folders) ----

    pub fn list_movies(&self) -> Vec<VideoItem> {
        self.ensure_initialized();
        let mut out = Vec::new();
        let jf_arc = with_bridge(|b| Arc::clone(&b.jf_catalog));
        if let Ok(jf) = jf_arc.lock() {
            for v in &jf.videos {
                // `item_type == 0` is Movie in `uipod-jellyfin`
                if v.item_type == 0 {
                    let id = jf.arena.get(v.id);
                    let title = jf.arena.get(v.name);
                    out.push(VideoItem {
                        id: format!("uipod-jf-video://{id}"),
                        title: if v.year > 0 {
                            format!("{title} ({})", v.year)
                        } else {
                            title.to_string()
                        },
                        uri: format!("uipod-jf-video://{id}"),
                        duration_ms: v.duration_ms,
                        is_remote: true,
                    });
                }
            }
        }

        let movie_dirs = load_library_folders(&self.paths, 3);
        for (full_path, stem) in collect_local_videos(&movie_dirs) {
            out.push(VideoItem {
                id: full_path.clone(),
                title: stem,
                uri: full_path,
                duration_ms: 0,
                is_remote: false,
            });
        }
        out.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
        out
    }

    pub fn list_tv_shows(&self) -> Vec<TvShowItem> {
        self.ensure_initialized();
        let mut out = Vec::new();
        let jf_arc = with_bridge(|b| Arc::clone(&b.jf_catalog));
        if let Ok(jf) = jf_arc.lock() {
            // Group episodes (`item_type == 1` or non-empty `series_id`) by `series_id`
            let mut shows: HashMap<String, (String, std::collections::HashSet<String>)> =
                HashMap::new();
            for v in &jf.videos {
                let sid = jf.arena.get(v.series_id);
                if sid.is_empty() {
                    continue;
                }
                let sname = jf.arena.get(v.series_name);
                let sea_key = {
                    let seid = jf.arena.get(v.season_id);
                    if !seid.is_empty() {
                        seid.to_string()
                    } else {
                        format!("S{:02}", v.season_number.max(1))
                    }
                };
                let entry = shows.entry(sid.to_string()).or_insert_with(|| {
                    (
                        if sname.is_empty() {
                            "Unknown Series".to_string()
                        } else {
                            sname.to_string()
                        },
                        std::collections::HashSet::new(),
                    )
                });
                entry.1.insert(sea_key);
            }
            for (sid, (title, seasons)) in shows {
                out.push(TvShowItem {
                    id: format!("jf-show:{sid}"),
                    title,
                    season_count: seasons.len().max(1) as u32,
                });
            }
        }

        // Local TV show directories (`<tv_root>/<Show Name>/...`)
        for root in load_library_folders(&self.paths, 4) {
            let Ok(rd) = fs::read_dir(&root) else {
                continue;
            };
            for ent in rd.flatten() {
                let p = ent.path();
                if !p.is_dir() {
                    continue;
                }
                let name = ent.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') {
                    continue;
                }
                let subdirs = fs::read_dir(&p)
                    .map(|r| r.flatten().filter(|e| e.path().is_dir()).count())
                    .unwrap_or(0);
                out.push(TvShowItem {
                    id: format!("local-show:{}", p.to_string_lossy()),
                    title: name,
                    season_count: subdirs.max(1) as u32,
                });
            }
        }
        out.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
        out
    }

    pub fn list_tv_seasons(&self, show_id: &str) -> Vec<TvSeasonItem> {
        self.ensure_initialized();
        if let Some(jf_sid) = show_id.strip_prefix("jf-show:") {
            let jf_arc = with_bridge(|b| Arc::clone(&b.jf_catalog));
            let Ok(jf) = jf_arc.lock() else {
                return Vec::new();
            };
            let mut seasons: HashMap<String, (i32, String, u32)> = HashMap::new();
            for v in &jf.videos {
                if jf.arena.get(v.series_id) != jf_sid {
                    continue;
                }
                let snum = v.season_number.max(1);
                let raw_seid = jf.arena.get(v.season_id);
                let key = if !raw_seid.is_empty() {
                    raw_seid.to_string()
                } else {
                    format!("snum:{snum}")
                };
                let sname = jf.arena.get(v.season_name);
                let label = if !sname.is_empty() {
                    sname.to_string()
                } else {
                    format!("Season {snum}")
                };
                let e = seasons.entry(key).or_insert((snum, label, 0));
                e.2 += 1;
            }
            let mut list: Vec<(String, i32, String, u32)> = seasons
                .into_iter()
                .map(|(k, (snum, lbl, cnt))| (k, snum, lbl, cnt))
                .collect();
            list.sort_by_key(|(_, snum, _, _)| *snum);
            return list
                .into_iter()
                .map(|(k, _, title, episode_count)| TvSeasonItem {
                    id: format!("jf-season:{jf_sid}:{k}"),
                    show_id: show_id.to_string(),
                    title,
                    episode_count,
                })
                .collect();
        }

        if let Some(local_dir) = show_id.strip_prefix("local-show:") {
            let p = Path::new(local_dir);
            let mut sub_seasons = Vec::new();
            if let Ok(rd) = fs::read_dir(p) {
                for ent in rd.flatten() {
                    let sp = ent.path();
                    if sp.is_dir() {
                        let name = ent.file_name().to_string_lossy().into_owned();
                        if !name.starts_with('.') {
                            let cnt =
                                collect_local_videos(&[sp.to_string_lossy().into_owned()]).len()
                                    as u32;
                            if cnt > 0 {
                                sub_seasons.push(TvSeasonItem {
                                    id: format!("local-season:{}", sp.to_string_lossy()),
                                    show_id: show_id.to_string(),
                                    title: name,
                                    episode_count: cnt,
                                });
                            }
                        }
                    }
                }
            }
            if sub_seasons.is_empty() {
                let cnt = collect_local_videos(&[local_dir.to_string()]).len() as u32;
                sub_seasons.push(TvSeasonItem {
                    id: format!("local-season:{local_dir}"),
                    show_id: show_id.to_string(),
                    title: "Season 1".to_string(),
                    episode_count: cnt,
                });
            } else {
                sub_seasons.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
            }
            return sub_seasons;
        }

        Vec::new()
    }

    pub fn list_tv_episodes(&self, season_id: &str) -> Vec<TvEpisodeItem> {
        self.ensure_initialized();
        if let Some(rest) = season_id.strip_prefix("jf-season:") {
            let Some((jf_sid, sea_key)) = rest.split_once(':') else {
                return Vec::new();
            };
            let jf_arc = with_bridge(|b| Arc::clone(&b.jf_catalog));
            let Ok(jf) = jf_arc.lock() else {
                return Vec::new();
            };
            let mut eps = Vec::new();
            for v in &jf.videos {
                if jf.arena.get(v.series_id) != jf_sid {
                    continue;
                }
                let raw_seid = jf.arena.get(v.season_id);
                let matches_season = if let Some(snum_str) = sea_key.strip_prefix("snum:") {
                    snum_str.parse::<i32>().ok() == Some(v.season_number.max(1))
                } else {
                    raw_seid == sea_key
                };
                if !matches_season {
                    continue;
                }
                let id = jf.arena.get(v.id);
                let ep_num = v.episode_number.max(1) as u32;
                eps.push(TvEpisodeItem {
                    id: format!("uipod-jf-video://{id}"),
                    season_id: season_id.to_string(),
                    episode_number: ep_num,
                    title: jf.arena.get(v.name).to_string(),
                    uri: format!("uipod-jf-video://{id}"),
                    duration_ms: v.duration_ms,
                });
            }
            eps.sort_by_key(|e| e.episode_number);
            return eps;
        }

        if let Some(local_dir) = season_id.strip_prefix("local-season:") {
            let vids = collect_local_videos(&[local_dir.to_string()]);
            return vids
                .into_iter()
                .enumerate()
                .map(|(i, (full, stem))| TvEpisodeItem {
                    id: full.clone(),
                    season_id: season_id.to_string(),
                    episode_number: (i + 1) as u32,
                    title: stem,
                    uri: full,
                    duration_ms: 0,
                })
                .collect();
        }

        Vec::new()
    }

    // ---- Offline Downloads Queue ----

    pub fn enqueue_download(&mut self, id: &str, title: &str) -> Result<(), String> {
        if id.trim().is_empty() {
            return Err("Empty item ID".to_string());
        }
        let _ = self.enqueue_download_batch(&[(id.to_string(), title.to_string())]);
        Ok(())
    }

    pub fn enqueue_download_batch(&mut self, items: &[(String, String)]) -> usize {
        self.ensure_initialized();
        if items.is_empty() {
            return 0;
        }
        let (lock, cvar) = &*self.dl_shared;
        let Ok(mut guard) = lock.lock() else {
            return 0;
        };
        let was_active = guard.items.iter().any(|it| {
            matches!(
                it.state,
                DownloadItemState::Queued | DownloadItemState::Downloading { .. }
            )
        });
        let mut added = 0u32;
        for (id, title) in items {
            let clean_id = id.trim();
            if clean_id.is_empty() {
                continue;
            }
            if let Some(existing) = guard.items.iter_mut().find(|it| it.id == clean_id) {
                if matches!(existing.state, DownloadItemState::Failed(_)) {
                    existing.state = DownloadItemState::Queued;
                    existing.cancelled.store(false, Ordering::Release);
                    added += 1;
                }
                continue;
            }
            guard.items.push(StoredDownloadItem {
                id: clean_id.to_string(),
                title: if title.trim().is_empty() {
                    clean_id.to_string()
                } else {
                    title.to_string()
                },
                state: DownloadItemState::Queued,
                cancelled: Arc::new(AtomicBool::new(false)),
            });
            added += 1;
        }

        if added > 0 {
            if !was_active {
                self.dl_atomics.done.store(0, Ordering::Release);
                self.dl_atomics.total.store(added, Ordering::Release);
                self.dl_atomics.active.store(true, Ordering::Release);
            } else {
                self.dl_atomics.total.fetch_add(added, Ordering::AcqRel);
                self.dl_atomics.active.store(true, Ordering::Release);
            }
            save_downloads_tsv(&self.paths.data_dir.join("downloads.tsv"), &guard.items);
            cvar.notify_one();
        }
        added as usize
    }

    #[inline]
    pub fn offline_download_progress(&self) -> Option<(u32, u32)> {
        if !self.dl_atomics.active.load(Ordering::Acquire) {
            return None;
        }
        let total = self.dl_atomics.total.load(Ordering::Acquire);
        if total == 0 {
            return None;
        }
        let done = self.dl_atomics.done.load(Ordering::Acquire).min(total);
        Some((done, total))
    }

    pub fn cancel_all_active_downloads(&mut self) -> usize {
        if !self.is_initialized() {
            self.dl_atomics.clear();
            return 0;
        }
        let mut guard = self.dl_shared.0.lock().unwrap_or_else(|e| e.into_inner());
        let before = guard.items.len();
        for it in &guard.items {
            if matches!(
                it.state,
                DownloadItemState::Queued | DownloadItemState::Downloading { .. }
            ) {
                it.cancelled.store(true, Ordering::Release);
            }
        }
        guard.items.retain(|it| {
            !matches!(
                it.state,
                DownloadItemState::Queued | DownloadItemState::Downloading { .. }
            )
        });
        let removed = before.saturating_sub(guard.items.len());
        self.dl_atomics.clear();
        if removed > 0 {
            save_downloads_tsv(&self.paths.data_dir.join("downloads.tsv"), &guard.items);
        }
        removed
    }

    pub fn remove_offline_copy(&mut self, uri_or_id: &str) -> bool {
        self.ensure_initialized();
        let target_path = if let Some(info) = lookup_remote_track_info(uri_or_id) {
            info.local_path
        } else if uri_or_id.starts_with('/') {
            uri_or_id.to_string()
        } else {
            return false;
        };
        if target_path.is_empty() || !Path::new(&target_path).is_file() {
            return false;
        }
        if fs::remove_file(&target_path).is_ok() {
            with_bridge(|rt| {
                rt.remote_gen = rt.remote_gen.wrapping_add(1);
            });
            true
        } else {
            false
        }
    }

    pub fn list_downloads(&self) -> (u32, u32, Vec<DownloadRow>) {
        self.ensure_initialized();
        let guard = self.dl_shared.0.lock().unwrap_or_else(|e| e.into_inner());
        let total = guard.items.len() as u32;
        let done = guard
            .items
            .iter()
            .filter(|it| matches!(it.state, DownloadItemState::Done))
            .count() as u32;
        let rows = guard
            .items
            .iter()
            .map(|it| DownloadRow {
                id: it.id.clone(),
                title: it.title.clone(),
                state: it.state.clone(),
            })
            .collect();
        (done, total, rows)
    }

    pub fn download_header_badge(&self) -> (bool, u32, u32) {
        match self.offline_download_progress() {
            Some((done, total)) => (true, done, total),
            None => (false, 0, 0),
        }
    }

    pub fn cancel_download(&mut self, idx: usize) {
        self.ensure_initialized();
        let mut guard = self.dl_shared.0.lock().unwrap_or_else(|e| e.into_inner());
        if idx < guard.items.len() {
            let was_pending = matches!(
                guard.items[idx].state,
                DownloadItemState::Queued | DownloadItemState::Downloading { .. }
            );
            guard.items[idx].cancelled.store(true, Ordering::Release);
            guard.items.remove(idx);
            let still_active = guard.items.iter().any(|it| {
                matches!(
                    it.state,
                    DownloadItemState::Queued | DownloadItemState::Downloading { .. }
                )
            });
            if !still_active {
                self.dl_atomics.clear();
            } else if was_pending {
                let cur_t = self.dl_atomics.total.load(Ordering::Acquire);
                self.dl_atomics
                    .total
                    .store(cur_t.saturating_sub(1), Ordering::Release);
            }
            save_downloads_tsv(&self.paths.data_dir.join("downloads.tsv"), &guard.items);
        }
    }

    pub fn clear_finished_downloads(&mut self) {
        self.ensure_initialized();
        let mut guard = self.dl_shared.0.lock().unwrap_or_else(|e| e.into_inner());
        guard.items.retain(|it| {
            matches!(
                it.state,
                DownloadItemState::Queued | DownloadItemState::Downloading { .. }
            )
        });
        save_downloads_tsv(&self.paths.data_dir.join("downloads.tsv"), &guard.items);
    }

    // ---- Last.fm ----

    pub fn lastfm_state(&self) -> LastFmState {
        self.ensure_initialized();
        let mut c = empty_lfm_cfg();
        let ok = unsafe { tp_lastfm_get_config(&mut c) };
        if !ok {
            return LastFmState::default();
        }
        let api_key = c_char_arr_str(&c.api_key);
        let api_secret = c_char_arr_str(&c.api_secret);
        let username = if tp_lastfm_is_authenticated() {
            c_char_arr_str(&c.username)
        } else {
            String::new()
        };
        LastFmState {
            enabled: c.enabled != 0,
            now_playing: c.enabled != 0,
            scrobble_streaming: c.scrobble_streaming != 0,
            username,
            api_key_set: !api_key.is_empty() || tp_lastfm_has_api_credentials(),
            api_secret_set: !api_secret.is_empty() || tp_lastfm_has_api_credentials(),
            api_key,
            pending_count: tp_lastfm_cached_count(),
            qr_matrix: self.qr_matrix.clone(),
            qr_url: self.qr_url.clone(),
        }
    }

    pub fn set_lastfm_enabled(&mut self, enabled: bool) {
        self.ensure_initialized();
        let mut c = empty_lfm_cfg();
        unsafe {
            if tp_lastfm_get_config(&mut c) {
                c.enabled = if enabled { 1 } else { 0 };
                let _ = tp_lastfm_set_config(&c);
                persist_lastfm_cfg(&self.paths);
            }
        }
    }

    pub fn set_lastfm_scrobble_streaming(&mut self, enabled: bool) {
        self.ensure_initialized();
        let mut c = empty_lfm_cfg();
        unsafe {
            if tp_lastfm_get_config(&mut c) {
                c.scrobble_streaming = if enabled { 1 } else { 0 };
                let _ = tp_lastfm_set_config(&c);
                persist_lastfm_cfg(&self.paths);
            }
        }
    }

    pub fn set_lastfm_api_credentials(&mut self, api_key: &str, api_secret: &str) {
        self.ensure_initialized();
        let mut c = empty_lfm_cfg();
        unsafe {
            if tp_lastfm_get_config(&mut c) {
                if !api_key.is_empty() {
                    write_c_char_arr(&mut c.api_key, api_key);
                }
                if !api_secret.is_empty() {
                    write_c_char_arr(&mut c.api_secret, api_secret);
                }
                let _ = tp_lastfm_set_config(&c);
                persist_lastfm_cfg(&self.paths);
            }
        }
    }

    pub fn start_lastfm_qr_auth(&mut self) -> Result<(), String> {
        self.ensure_initialized();
        let mut tok_buf = [0 as c_char; 128];
        let mut url_buf = [0 as c_char; 384];
        let mut err_buf = [0 as c_char; 192];
        let rc = unsafe {
            tp_lastfm_request_auth_token(
                tok_buf.as_mut_ptr(),
                tok_buf.len(),
                url_buf.as_mut_ptr(),
                url_buf.len(),
                err_buf.as_mut_ptr(),
                err_buf.len(),
            )
        };
        if rc != 0 {
            let msg = c_char_arr_str(&err_buf);
            return Err(if msg.is_empty() {
                "Last.fm token request failed".to_string()
            } else {
                msg
            });
        }
        let tok = c_char_arr_str(&tok_buf);
        let url = c_char_arr_str(&url_buf);
        let url_c = CString::new(url.as_str()).unwrap_or_default();
        let mut modules = vec![0u8; 64 * 64];
        let sz = unsafe { tp_lastfm_encode_qr(url_c.as_ptr(), modules.as_mut_ptr(), modules.len()) };
        if sz == 0 {
            return Err("Failed to generate QR code".to_string());
        }
        let bools: Vec<bool> = modules[..sz * sz].iter().map(|&b| b != 0).collect();
        self.qr_token = Some(tok);
        self.qr_url = Some(url);
        self.qr_matrix = Some((sz, bools));
        self.last_qr_poll = Instant::now();
        if let Ok(mut g) = self.qr_poll_result.lock() {
            *g = None;
        }
        Ok(())
    }

    pub fn poll_lastfm_qr_auth(&mut self) -> Option<Result<String, String>> {
        if let Ok(mut g) = self.qr_poll_result.lock() {
            if let Some(res) = g.take() {
                if res.is_ok() {
                    persist_lastfm_cfg(&self.paths);
                    self.qr_token = None;
                }
                return Some(res);
            }
        }
        let tok = self.qr_token.as_ref()?.clone();
        if self.last_qr_poll.elapsed().as_millis() < 2_500 {
            return None;
        }
        if self.qr_poll_busy.swap(true, Ordering::AcqRel) {
            return None;
        }
        self.last_qr_poll = Instant::now();
        let busy = Arc::clone(&self.qr_poll_busy);
        let slot = Arc::clone(&self.qr_poll_result);
        let _ = std::thread::Builder::new()
            .name("uipod-lfm-qr".to_string())
            .spawn(move || {
                let c_tok = CString::new(tok).unwrap_or_default();
                let mut err = [0 as c_char; 192];
                let rc = unsafe {
                    tp_lastfm_poll_auth_session(c_tok.as_ptr(), err.as_mut_ptr(), err.len())
                };
                if rc == 1 {
                    let mut cfg = empty_lfm_cfg();
                    let user = unsafe {
                        if tp_lastfm_get_config(&mut cfg) {
                            c_char_arr_str(&cfg.username)
                        } else {
                            "Last.fm".to_string()
                        }
                    };
                    if let Ok(mut g) = slot.lock() {
                        *g = Some(Ok(user));
                    }
                } else if rc < 0 {
                    let msg = c_char_arr_str(&err);
                    if !msg.is_empty() {
                        if let Ok(mut g) = slot.lock() {
                            *g = Some(Err(msg));
                        }
                    }
                }
                busy.store(false, Ordering::Release);
            });
        None
    }

    pub fn login_lastfm_password(&mut self, username: &str, password: &str) -> Result<(), String> {
        self.ensure_initialized();
        let c_u = CString::new(username).unwrap_or_default();
        let c_p = CString::new(password).unwrap_or_default();
        let mut err = [0 as c_char; 192];
        let rc = unsafe {
            tp_lastfm_login_password(c_u.as_ptr(), c_p.as_ptr(), err.as_mut_ptr(), err.len())
        };
        if rc == 0 {
            self.set_lastfm_enabled(true);
            persist_lastfm_cfg(&self.paths);
            Ok(())
        } else {
            let msg = c_char_arr_str(&err);
            Err(if msg.is_empty() {
                "Last.fm login failed".to_string()
            } else {
                msg
            })
        }
    }

    pub fn sync_lastfm_queue(&mut self) {
        self.ensure_initialized();
        let tasks = Arc::clone(&self.bg_tasks);
        let paths = self.paths.clone();
        push_bg_task(
            &tasks,
            BackgroundTaskStatus {
                id: "lfm_sync".to_string(),
                title: "Last.fm".to_string(),
                detail: "Syncing scrobbles...".to_string(),
                progress: None,
                finished: false,
                completion_toast: None,
            },
        );
        let _ = std::thread::Builder::new()
            .name("uipod-lfm-sync".to_string())
            .spawn(move || {
                let now_u = unix_secs_now();
                let mut upd = false;
                let mut err = [0 as c_char; 192];
                let rc = unsafe {
                    tp_lastfm_sync_now(now_u, &mut upd, err.as_mut_ptr(), err.len())
                };
                if upd {
                    persist_lastfm_cfg(&paths);
                }
                let toast = if rc >= 0 {
                    format!("Last.fm: {rc} scrobbled")
                } else {
                    let e = c_char_arr_str(&err);
                    if e.is_empty() {
                        "Last.fm sync failed".to_string()
                    } else {
                        format!("Last.fm: {e}")
                    }
                };
                push_bg_task(
                    &tasks,
                    BackgroundTaskStatus {
                        id: "lfm_sync".to_string(),
                        title: "Last.fm".to_string(),
                        detail: String::new(),
                        progress: Some(1.0),
                        finished: true,
                        completion_toast: Some(toast),
                    },
                );
            });
    }

    pub fn clear_lastfm_queue(&mut self) {
        self.ensure_initialized();
        tp_lastfm_clear_cache();
    }

    pub fn sign_out_lastfm(&mut self) {
        self.ensure_initialized();
        tp_lastfm_logout();
        persist_lastfm_cfg(&self.paths);
    }

    // ---- ListenBrainz ----

    pub fn listenbrainz_state(&self) -> ListenBrainzState {
        self.ensure_initialized();
        let mut c = empty_lb_cfg();
        let ok = unsafe { tp_listenbrainz_get_config(&mut c) };
        if !ok {
            return ListenBrainzState {
                api_url: "https://api.listenbrainz.org".to_string(),
                ..Default::default()
            };
        }
        let tok = c_char_arr_str(&c.user_token);
        let tok_chars: Vec<char> = tok.chars().collect();
        let preview = if tok_chars.len() > 8 {
            let head: String = tok_chars[..4].iter().collect();
            let tail: String = tok_chars[tok_chars.len() - 4..].iter().collect();
            format!("{head}...{tail}")
        } else if !tok_chars.is_empty() {
            "********".to_string()
        } else {
            String::new()
        };
        let url = c_char_arr_str(&c.api_url);
        ListenBrainzState {
            enabled: c.enabled != 0,
            now_playing: c.now_playing != 0,
            scrobble_streaming: c.scrobble_streaming != 0,
            username: c_char_arr_str(&c.username),
            token_preview: preview,
            token_set: !tok.is_empty() || tp_listenbrainz_has_token(),
            api_url: if url.is_empty() {
                "https://api.listenbrainz.org".to_string()
            } else {
                url
            },
            pending_count: tp_listenbrainz_cached_count(),
        }
    }

    pub fn set_listenbrainz_enabled(&mut self, enabled: bool) {
        self.ensure_initialized();
        let mut c = empty_lb_cfg();
        unsafe {
            if tp_listenbrainz_get_config(&mut c) {
                c.enabled = if enabled { 1 } else { 0 };
                let _ = tp_listenbrainz_set_config(&c);
                persist_listenbrainz_cfg(&self.paths);
            }
        }
    }

    pub fn set_listenbrainz_now_playing(&mut self, enabled: bool) {
        self.ensure_initialized();
        let mut c = empty_lb_cfg();
        unsafe {
            if tp_listenbrainz_get_config(&mut c) {
                c.now_playing = if enabled { 1 } else { 0 };
                let _ = tp_listenbrainz_set_config(&c);
                persist_listenbrainz_cfg(&self.paths);
            }
        }
    }

    pub fn set_listenbrainz_scrobble_streaming(&mut self, enabled: bool) {
        self.ensure_initialized();
        let mut c = empty_lb_cfg();
        unsafe {
            if tp_listenbrainz_get_config(&mut c) {
                c.scrobble_streaming = if enabled { 1 } else { 0 };
                let _ = tp_listenbrainz_set_config(&c);
                persist_listenbrainz_cfg(&self.paths);
            }
        }
    }

    pub fn set_listenbrainz_token(&mut self, token: &str) {
        self.ensure_initialized();
        let mut c = empty_lb_cfg();
        unsafe {
            if tp_listenbrainz_get_config(&mut c) {
                write_c_char_arr(&mut c.user_token, token);
                if !token.trim().is_empty() {
                    c.enabled = 1;
                }
                let _ = tp_listenbrainz_set_config(&c);
                persist_listenbrainz_cfg(&self.paths);
            }
        }
        if !token.trim().is_empty() {
            let paths = self.paths.clone();
            let tasks = Arc::clone(&self.bg_tasks);
            let _ = std::thread::Builder::new()
                .name("uipod-lb-val".to_string())
                .spawn(move || {
                    let mut err = [0 as c_char; 192];
                    let rc = unsafe { tp_listenbrainz_validate_token(err.as_mut_ptr(), err.len()) };
                    persist_listenbrainz_cfg(&paths);
                    let toast = if rc == 0 {
                        "ListenBrainz token verified".to_string()
                    } else {
                        let e = c_char_arr_str(&err);
                        if e.is_empty() {
                            "ListenBrainz token check failed".to_string()
                        } else {
                            format!("ListenBrainz: {e}")
                        }
                    };
                    push_bg_task(
                        &tasks,
                        BackgroundTaskStatus {
                            id: "lb_val".to_string(),
                            title: "ListenBrainz".to_string(),
                            detail: String::new(),
                            progress: Some(1.0),
                            finished: true,
                            completion_toast: Some(toast),
                        },
                    );
                });
        }
    }

    pub fn set_listenbrainz_url(&mut self, url: &str) {
        self.ensure_initialized();
        let mut c = empty_lb_cfg();
        unsafe {
            if tp_listenbrainz_get_config(&mut c) {
                write_c_char_arr(&mut c.api_url, url);
                let _ = tp_listenbrainz_set_config(&c);
                persist_listenbrainz_cfg(&self.paths);
            }
        }
    }

    pub fn sync_listenbrainz_queue(&mut self) {
        self.ensure_initialized();
        let tasks = Arc::clone(&self.bg_tasks);
        let paths = self.paths.clone();
        push_bg_task(
            &tasks,
            BackgroundTaskStatus {
                id: "lb_sync".to_string(),
                title: "ListenBrainz".to_string(),
                detail: "Syncing listens...".to_string(),
                progress: None,
                finished: false,
                completion_toast: None,
            },
        );
        let _ = std::thread::Builder::new()
            .name("uipod-lb-sync".to_string())
            .spawn(move || {
                let now_u = unix_secs_now();
                let mut upd = false;
                let mut err = [0 as c_char; 192];
                let rc = unsafe {
                    tp_listenbrainz_sync_now(now_u, &mut upd, err.as_mut_ptr(), err.len())
                };
                if upd {
                    persist_listenbrainz_cfg(&paths);
                }
                let toast = if rc >= 0 {
                    format!("ListenBrainz: {rc} synced")
                } else {
                    let e = c_char_arr_str(&err);
                    if e.is_empty() {
                        "ListenBrainz sync failed".to_string()
                    } else {
                        format!("ListenBrainz: {e}")
                    }
                };
                push_bg_task(
                    &tasks,
                    BackgroundTaskStatus {
                        id: "lb_sync".to_string(),
                        title: "ListenBrainz".to_string(),
                        detail: String::new(),
                        progress: Some(1.0),
                        finished: true,
                        completion_toast: Some(toast),
                    },
                );
            });
    }

    pub fn clear_listenbrainz_queue(&mut self) {
        self.ensure_initialized();
        tp_listenbrainz_clear_cache();
    }

    pub fn sign_out_listenbrainz(&mut self) {
        self.ensure_initialized();
        tp_listenbrainz_logout();
        persist_listenbrainz_cfg(&self.paths);
    }

    fn spawn_quiet_scrobble_flush(&mut self) {
        if self.scrobble_running.swap(true, Ordering::AcqRel) {
            return;
        }
        let flag = Arc::clone(&self.scrobble_running);
        let paths = self.paths.clone();
        let _ = std::thread::Builder::new()
            .name("uipod-scrobble-bg".to_string())
            .spawn(move || {
                let now_u = unix_secs_now();
                let mut err = [0 as c_char; 128];
                if tp_lastfm_cached_count() > 0 {
                    let mut upd = false;
                    let _ = unsafe {
                        tp_lastfm_sync_now(now_u, &mut upd, err.as_mut_ptr(), err.len())
                    };
                    if upd {
                        persist_lastfm_cfg(&paths);
                    }
                }
                if tp_listenbrainz_cached_count() > 0 {
                    let mut upd = false;
                    let _ = unsafe {
                        tp_listenbrainz_sync_now(now_u, &mut upd, err.as_mut_ptr(), err.len())
                    };
                    if upd {
                        persist_listenbrainz_cfg(&paths);
                    }
                }
                flag.store(false, Ordering::Release);
            });
    }
}

impl Drop for ServicesManager {
    fn drop(&mut self) {
        {
            let mut guard = self.dl_shared.0.lock().unwrap_or_else(|e| e.into_inner());
            guard.shutting_down = true;
            for it in &guard.items {
                it.cancelled.store(true, Ordering::Release);
            }
        }
        self.dl_shared.1.notify_all();
        let worker_opt = self.dl_worker.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(h) = worker_opt {
            let _ = h.join();
        }
    }
}

// ============================================================================
// Engine Init, Config Persistence & Sync Workers
// ============================================================================

fn init_remote_and_scrobble_engines(paths: &HostPaths) {
    let nav_cache = paths.remote_cache_dir.join("navidrome");
    let jf_vcache = paths.remote_cache_dir.join("jellyfin_video");
    let jf_acache = paths.remote_cache_dir.join("jellyfin_audio");
    let _ = fs::create_dir_all(&nav_cache);
    let _ = fs::create_dir_all(&jf_vcache);
    let _ = fs::create_dir_all(&jf_acache);

    if let Ok(c) = CString::new(nav_cache.to_string_lossy().as_bytes()) {
        unsafe {
            let _ = tp_navidrome_init(c.as_ptr());
        }
    }
    if let (Ok(vc), Ok(ac)) = (
        CString::new(jf_vcache.to_string_lossy().as_bytes()),
        CString::new(jf_acache.to_string_lossy().as_bytes()),
    ) {
        unsafe {
            let _ = tp_jellyfin_init(vc.as_ptr(), ac.as_ptr());
        }
    }

    let lfm_q = paths.data_dir.join("lastfm_queue.tsv");
    let lb_q = paths.data_dir.join("listenbrainz_queue.tsv");
    if let Ok(c) = CString::new(lfm_q.to_string_lossy().as_bytes()) {
        unsafe {
            let _ = tp_lastfm_init(c.as_ptr());
        }
    }
    if let Ok(c) = CString::new(lb_q.to_string_lossy().as_bytes()) {
        unsafe {
            let _ = tp_listenbrainz_init(c.as_ptr());
        }
    }

    // Load persisted `.cfg` files
    for (fname, loader) in [
        (
            "navidrome.cfg",
            tp_navidrome_load_config_text as unsafe extern "C" fn(*const c_char) -> bool,
        ),
        ("jellyfin.cfg", tp_jellyfin_load_config_text),
        ("lastfm.cfg", tp_lastfm_load_config_text),
        ("listenbrainz.cfg", tp_listenbrainz_load_config_text),
    ] {
        let p = paths.data_dir.join(fname);
        let fb = paths.rb_dir.join(fname);
        if let Ok(txt) = fs::read_to_string(&p).or_else(|_| fs::read_to_string(&fb)) {
            if let Ok(cs) = CString::new(txt) {
                unsafe {
                    let _ = loader(cs.as_ptr());
                }
            }
        }
    }

    // Load persisted binary remote catalogs (`navidrome_v1.uipod`, `jellyfin_v1.uipod`)
    let nav_db = paths.navidrome_db_path();
    NavidromeCatalog::cleanup_legacy_sqlite(&nav_db);
    if let Ok(cat) = NavidromeCatalog::load_from_file(&nav_db) {
        with_bridge(|b| {
            if let Ok(mut g) = b.nav_catalog.lock() {
                *g = cat;
            }
            b.remote_gen = b.remote_gen.wrapping_add(1);
        });
    }

    let jf_db = paths.jellyfin_db_path();
    JellyfinCatalog::cleanup_legacy_sqlite(&jf_db);
    if let Ok(cat) = JellyfinCatalog::load_from_file(&jf_db) {
        with_bridge(|b| {
            if let Ok(mut g) = b.jf_catalog.lock() {
                *g = cat;
            }
            b.remote_gen = b.remote_gen.wrapping_add(1);
        });
    }
}

fn persist_navidrome_cfg(paths: &HostPaths) {
    let mut buf = vec![0u8; 4096];
    let n = unsafe { tp_navidrome_format_config_text(buf.as_mut_ptr() as *mut c_char, buf.len()) };
    if n > 0 {
        let _ = write_atomic(&paths.data_dir.join("navidrome.cfg"), &buf[..n]);
    }
}

fn persist_jellyfin_cfg(paths: &HostPaths) {
    let mut buf = vec![0u8; 4096];
    let n = unsafe { tp_jellyfin_format_config_text(buf.as_mut_ptr() as *mut c_char, buf.len()) };
    if n > 0 {
        let _ = write_atomic(&paths.data_dir.join("jellyfin.cfg"), &buf[..n]);
    }
}

fn persist_lastfm_cfg(paths: &HostPaths) {
    let mut buf = vec![0u8; 4096];
    let n = unsafe { tp_lastfm_format_config_text(buf.as_mut_ptr() as *mut c_char, buf.len()) };
    if n > 0 {
        let _ = write_atomic(&paths.data_dir.join("lastfm.cfg"), &buf[..n]);
    }
}

fn persist_listenbrainz_cfg(paths: &HostPaths) {
    let mut buf = vec![0u8; 4096];
    let n =
        unsafe { tp_listenbrainz_format_config_text(buf.as_mut_ptr() as *mut c_char, buf.len()) };
    if n > 0 {
        let _ = write_atomic(&paths.data_dir.join("listenbrainz.cfg"), &buf[..n]);
    }
}

struct NavSyncCtx<'a> {
    staged: Vec<RemoteTrackInput>,
    paths: &'a HostPaths,
    tasks: &'a Arc<Mutex<Vec<BackgroundTaskStatus>>>,
}

unsafe extern "C" fn on_nav_song(ctx: *mut c_void, song: *const TpNavSongC) {
    if ctx.is_null() || song.is_null() {
        return;
    }
    let sctx = unsafe { &mut *(ctx as *mut NavSyncCtx<'_>) };
    let s = unsafe { &*song };
    sctx.staged.push(RemoteTrackInput {
        song_id: unsafe { opt_ptr_str(s.id) },
        path: unsafe { opt_ptr_str(s.local_track_path) },
        cover_id: unsafe { opt_ptr_str(s.cover_id) },
        server_path: unsafe { opt_ptr_str(s.server_path) },
        suffix: unsafe { opt_ptr_str(s.suffix) },
        bit_depth: s.bit_depth.min(255) as u8,
        category: CAT_MUSIC,
        size: s.size,
        title: unsafe { opt_ptr_str(s.title) },
        artist: unsafe { opt_ptr_str(s.artist) },
        album_artist: unsafe { opt_ptr_str(s.album_artist) },
        album: unsafe { opt_ptr_str(s.album) },
        genre: unsafe { opt_ptr_str(s.genre) },
        year: s.year.clamp(0, i16::MAX as i32) as i16,
        track_num: s.track.clamp(0, u16::MAX as i32) as u16,
        disc_num: s.disc_number.clamp(1, u16::MAX as i32) as u16,
        duration_ms: s.duration_secs.saturating_mul(1000),
        bitrate_kbps: s.bit_rate.min(u16::MAX as u32) as u16,
        sample_rate: s.sampling_rate,
    });
}

unsafe extern "C" fn on_nav_playlist(
    ctx: *mut c_void,
    pl_name: *const c_char,
    m3u8_content: *const c_char,
) {
    if ctx.is_null() {
        return;
    }
    let sctx = unsafe { &mut *(ctx as *mut NavSyncCtx<'_>) };
    let name = unsafe { opt_ptr_str(pl_name) };
    let body = unsafe { opt_ptr_str(m3u8_content) };
    if !name.is_empty() && !body.is_empty() {
        save_synced_remote_playlist(sctx.paths, false, &name, &body);
    }
}

unsafe extern "C" fn on_nav_progress(ctx: *mut c_void, synced_tracks: u32) {
    if ctx.is_null() {
        return;
    }
    let sctx = unsafe { &mut *(ctx as *mut NavSyncCtx<'_>) };
    push_bg_task(
        sctx.tasks,
        BackgroundTaskStatus {
            id: "sync_server".to_string(),
            title: "Navidrome Sync".to_string(),
            detail: format!("{synced_tracks} tracks"),
            progress: None,
            finished: false,
            completion_toast: None,
        },
    );
}

fn run_navidrome_sync_thread(
    paths: &HostPaths,
    tasks: &Arc<Mutex<Vec<BackgroundTaskStatus>>>,
) {
    clear_synced_remote_playlists(paths, false);
    let mut ctx = NavSyncCtx {
        staged: Vec::new(),
        paths,
        tasks,
    };
    let mut err = [0 as c_char; 192];
    let rc = unsafe {
        tp_navidrome_sync_catalog(
            Some(on_nav_song),
            Some(on_nav_playlist),
            Some(on_nav_progress),
            None,
            (&mut ctx as *mut NavSyncCtx<'_>) as *mut c_void,
            err.as_mut_ptr(),
            err.len(),
        )
    };

    if rc >= 0 {
        let count = ctx.staged.len();
        let built = NavidromeCatalog::from_inputs(ctx.staged);
        let _ = built.save_atomic(&paths.navidrome_db_path());
        with_bridge(|b| {
            if let Ok(mut g) = b.nav_catalog.lock() {
                *g = built;
            }
            b.remote_gen = b.remote_gen.wrapping_add(1);
        });
        push_bg_task(
            tasks,
            BackgroundTaskStatus {
                id: "sync_server".to_string(),
                title: "Navidrome Sync".to_string(),
                detail: String::new(),
                progress: Some(1.0),
                finished: true,
                completion_toast: Some(format!("Navidrome: {count} tracks synced")),
            },
        );
    } else {
        let e = c_char_arr_str(&err);
        push_bg_task(
            tasks,
            BackgroundTaskStatus {
                id: "sync_server".to_string(),
                title: "Navidrome Sync".to_string(),
                detail: String::new(),
                progress: Some(1.0),
                finished: true,
                completion_toast: Some(if e.is_empty() {
                    "Navidrome sync failed".to_string()
                } else {
                    format!("Navidrome: {e}")
                }),
            },
        );
    }
}

struct JfSyncCtx<'a> {
    views: Vec<JfViewInput>,
    videos: Vec<JfVideoInput>,
    tracks: Vec<RemoteTrackInput>,
    paths: &'a HostPaths,
    tasks: &'a Arc<Mutex<Vec<BackgroundTaskStatus>>>,
}

unsafe extern "C" fn on_jf_view(ctx: *mut c_void, view: *const TpJfViewC) {
    if ctx.is_null() || view.is_null() {
        return;
    }
    let sctx = unsafe { &mut *(ctx as *mut JfSyncCtx<'_>) };
    let v = unsafe { &*view };
    sctx.views.push(JfViewInput {
        id: unsafe { opt_ptr_str(v.id) },
        name: unsafe { opt_ptr_str(v.name) },
        collection_type: unsafe { opt_ptr_str(v.collection_type) },
        view_kind: v.view_kind,
    });
}

unsafe extern "C" fn on_jf_video(ctx: *mut c_void, item: *const TpJfVideoItemC) {
    if ctx.is_null() || item.is_null() {
        return;
    }
    let sctx = unsafe { &mut *(ctx as *mut JfSyncCtx<'_>) };
    let it = unsafe { &*item };
    sctx.videos.push(JfVideoInput {
        id: unsafe { opt_ptr_str(it.id) },
        view_id: unsafe { opt_ptr_str(it.view_id) },
        item_type: it.item_type,
        played: it.played,
        name: unsafe { opt_ptr_str(it.name) },
        series_id: unsafe { opt_ptr_str(it.series_id) },
        series_name: unsafe { opt_ptr_str(it.series_name) },
        season_id: unsafe { opt_ptr_str(it.season_id) },
        season_name: unsafe { opt_ptr_str(it.season_name) },
        season_number: it.season_number,
        episode_number: it.episode_number,
        year: it.year.clamp(0, i16::MAX as i32) as i16,
        duration_ms: it.duration_ms,
        resume_ms: it.resume_ms,
        media_source_id: unsafe { opt_ptr_str(it.media_source_id) },
        container: unsafe { opt_ptr_str(it.container) },
        video_codec: unsafe { opt_ptr_str(it.video_codec) },
        audio_codec: unsafe { opt_ptr_str(it.audio_codec) },
        width: it.width.min(u16::MAX as u32) as u16,
        height: it.height.min(u16::MAX as u32) as u16,
        ratio_num: it.ratio_num.min(u16::MAX as u32) as u16,
        ratio_den: it.ratio_den.min(u16::MAX as u32) as u16,
        bit_depth: it.bit_depth.min(255) as u8,
        bitrate: it.bitrate,
        chapters_csv: unsafe { opt_ptr_str(it.chapters_csv) },
        local_path: unsafe { opt_ptr_str(it.local_path) },
    });
}

unsafe extern "C" fn on_jf_song(ctx: *mut c_void, song: *const TpJfAudioSongC) {
    if ctx.is_null() || song.is_null() {
        return;
    }
    let sctx = unsafe { &mut *(ctx as *mut JfSyncCtx<'_>) };
    let s = unsafe { &*song };
    sctx.tracks.push(RemoteTrackInput {
        song_id: unsafe { opt_ptr_str(s.id) },
        path: unsafe { opt_ptr_str(s.local_track_path) },
        cover_id: unsafe { opt_ptr_str(s.cover_id) },
        server_path: unsafe { opt_ptr_str(s.server_path) },
        suffix: unsafe { opt_ptr_str(s.suffix) },
        bit_depth: s.bit_depth.min(255) as u8,
        category: CAT_MUSIC,
        size: s.size,
        title: unsafe { opt_ptr_str(s.title) },
        artist: unsafe { opt_ptr_str(s.artist) },
        album_artist: unsafe { opt_ptr_str(s.album_artist) },
        album: unsafe { opt_ptr_str(s.album) },
        genre: unsafe { opt_ptr_str(s.genre) },
        year: s.year.clamp(0, i16::MAX as i32) as i16,
        track_num: s.track.clamp(0, u16::MAX as i32) as u16,
        disc_num: s.disc_number.clamp(1, u16::MAX as i32) as u16,
        duration_ms: s.duration_secs.saturating_mul(1000),
        bitrate_kbps: s.bit_rate.min(u16::MAX as u32) as u16,
        sample_rate: s.sampling_rate,
    });
}

unsafe extern "C" fn on_jf_playlist(
    ctx: *mut c_void,
    pl_name: *const c_char,
    m3u8_content: *const c_char,
) {
    if ctx.is_null() {
        return;
    }
    let sctx = unsafe { &mut *(ctx as *mut JfSyncCtx<'_>) };
    let name = unsafe { opt_ptr_str(pl_name) };
    let body = unsafe { opt_ptr_str(m3u8_content) };
    if !name.is_empty() && !body.is_empty() {
        save_synced_remote_playlist(sctx.paths, true, &name, &body);
    }
}

unsafe extern "C" fn on_jf_progress(ctx: *mut c_void, vids: u32, trks: u32) {
    if ctx.is_null() {
        return;
    }
    let sctx = unsafe { &mut *(ctx as *mut JfSyncCtx<'_>) };
    push_bg_task(
        sctx.tasks,
        BackgroundTaskStatus {
            id: "sync_server".to_string(),
            title: "Jellyfin Sync".to_string(),
            detail: format!("{trks} tracks, {vids} videos"),
            progress: None,
            finished: false,
            completion_toast: None,
        },
    );
}

fn run_jellyfin_sync_thread(
    paths: &HostPaths,
    tasks: &Arc<Mutex<Vec<BackgroundTaskStatus>>>,
) {
    clear_synced_remote_playlists(paths, true);
    let mut ctx = JfSyncCtx {
        views: Vec::new(),
        videos: Vec::new(),
        tracks: Vec::new(),
        paths,
        tasks,
    };
    let mut out_v: u32 = 0;
    let mut out_t: u32 = 0;
    let mut err = [0 as c_char; 192];
    let rc = unsafe {
        tp_jellyfin_sync_catalog(
            Some(on_jf_view),
            Some(on_jf_video),
            Some(on_jf_song),
            Some(on_jf_playlist),
            Some(on_jf_progress),
            (&mut ctx as *mut JfSyncCtx<'_>) as *mut c_void,
            None,
            std::ptr::null_mut(),
            &mut out_v,
            &mut out_t,
            err.as_mut_ptr(),
            err.len(),
        )
    };

    if rc >= 0 {
        // Persist updated auth token written into `JfCacheManager` during sync
        persist_jellyfin_cfg(paths);
        let tcnt = ctx.tracks.len();
        let vcnt = ctx.videos.len();
        let built = JellyfinCatalog::from_parts(ctx.views, ctx.videos, ctx.tracks);
        let _ = built.save_atomic(&paths.jellyfin_db_path());
        with_bridge(|b| {
            if let Ok(mut g) = b.jf_catalog.lock() {
                *g = built;
            }
            b.remote_gen = b.remote_gen.wrapping_add(1);
        });
        push_bg_task(
            tasks,
            BackgroundTaskStatus {
                id: "sync_server".to_string(),
                title: "Jellyfin Sync".to_string(),
                detail: String::new(),
                progress: Some(1.0),
                finished: true,
                completion_toast: Some(format!("Jellyfin: {tcnt} tracks, {vcnt} videos")),
            },
        );
    } else {
        let e = c_char_arr_str(&err);
        push_bg_task(
            tasks,
            BackgroundTaskStatus {
                id: "sync_server".to_string(),
                title: "Jellyfin Sync".to_string(),
                detail: String::new(),
                progress: Some(1.0),
                finished: true,
                completion_toast: Some(if e.is_empty() {
                    "Jellyfin sync failed".to_string()
                } else {
                    format!("Jellyfin: {e}")
                }),
            },
        );
    }
}

// ============================================================================
// Background Offline Downloads Worker (`#UIPOD_DL_V1`)
// ============================================================================

unsafe extern "C" fn dl_cancel_trampoline(ctx: *mut c_void) -> u8 {
    if ctx.is_null() {
        return 0;
    }
    let flag = unsafe { &*(ctx as *const AtomicBool) };
    if flag.load(Ordering::Acquire) { 1 } else { 0 }
}

fn downloads_worker_loop(
    shared: Arc<(Mutex<DownloadsShared>, Condvar)>,
    atomics: Arc<BatchProgressAtomics>,
    paths: HostPaths,
) {
    let tsv_path = paths.data_dir.join("downloads.tsv");
    loop {
        let next_job = {
            let (lock, cvar) = &*shared;
            let Ok(mut guard) = lock.lock() else {
                return;
            };
            loop {
                if guard.shutting_down {
                    return;
                }
                if let Some(pos) = guard
                    .items
                    .iter()
                    .position(|it| matches!(it.state, DownloadItemState::Queued))
                {
                    guard.items[pos].state = DownloadItemState::Downloading { pct: 10 };
                    let id = guard.items[pos].id.clone();
                    let cancel = Arc::clone(&guard.items[pos].cancelled);
                    break Some((id, cancel));
                }
                atomics.clear();
                match cvar.wait(guard) {
                    Ok(g) => guard = g,
                    Err(_) => return,
                }
            }
        };

        let Some((item_id, cancel_flag)) = next_job else {
            continue;
        };
        let res = execute_single_download(&item_id, &cancel_flag);
        if res.is_ok() {
            with_bridge(|rt| {
                rt.remote_gen = rt.remote_gen.wrapping_add(1);
            });
        }
        if let Ok(mut guard) = shared.0.lock() {
            if let Some(slot) = guard.items.iter_mut().find(|it| it.id == item_id) {
                slot.state = match res {
                    Ok(()) => DownloadItemState::Done,
                    Err(e) => DownloadItemState::Failed(e),
                };
            }
            let still_active = guard.items.iter().any(|it| {
                matches!(
                    it.state,
                    DownloadItemState::Queued | DownloadItemState::Downloading { .. }
                )
            });
            if still_active {
                atomics.done.fetch_add(1, Ordering::AcqRel);
            } else {
                atomics.clear();
            }
            save_downloads_tsv(&tsv_path, &guard.items);
        }
    }
}

fn execute_single_download(item_id: &str, cancel: &Arc<AtomicBool>) -> Result<(), String> {
    let cancel_ptr = Arc::as_ptr(cancel) as *mut c_void;
    let mut err = [0 as c_char; 192];

    if let Some(jf_vid_id) = item_id.strip_prefix("uipod-jf-video://") {
        let jf_arc = with_bridge(|b| Arc::clone(&b.jf_catalog));
        let meta = {
            let jf = jf_arc.lock().map_err(|_| "Catalog lock error".to_string())?;
            let v = jf
                .lookup_video_by_id(jf_vid_id)
                .ok_or_else(|| "Video not found in Jellyfin catalog".to_string())?;
            (
                jf.arena.get(v.local_path).to_string(),
                jf.arena.get(v.media_source_id).to_string(),
                jf.arena.get(v.container).to_string(),
                jf.arena.get(v.video_codec).to_string(),
                jf.arena.get(v.audio_codec).to_string(),
                v.width as u32,
                v.height as u32,
                v.bit_depth as u32,
                v.bitrate,
            )
        };
        let c_lp = CString::new(meta.0).unwrap_or_default();
        let c_id = CString::new(jf_vid_id).unwrap_or_default();
        let c_msid = CString::new(meta.1).unwrap_or_default();
        let c_cont = CString::new(meta.2).unwrap_or_default();
        let c_vcod = CString::new(meta.3).unwrap_or_default();
        let c_acod = CString::new(meta.4).unwrap_or_default();
        let rc = unsafe {
            tp_jellyfin_download_video(
                c_lp.as_ptr(),
                c_id.as_ptr(),
                c_msid.as_ptr(),
                c_cont.as_ptr(),
                c_vcod.as_ptr(),
                c_acod.as_ptr(),
                meta.5,
                meta.6,
                meta.7,
                meta.8,
                Some(dl_cancel_trampoline),
                cancel_ptr,
                err.as_mut_ptr(),
                err.len(),
            )
        };
        return if rc == 0 {
            Ok(())
        } else {
            let e = c_char_arr_str(&err);
            Err(if e.is_empty() {
                "Video download failed".to_string()
            } else {
                e
            })
        };
    }

    // Check Navidrome & Jellyfin audio tracks (`O(1)` lookup)
    if let Some(info) = lookup_remote_track_info(item_id) {
        if info.is_jellyfin {
            let c_lp = CString::new(info.local_path).unwrap_or_default();
            let c_sid = CString::new(info.song_id).unwrap_or_default();
            let c_suf = CString::new(info.suffix).unwrap_or_default();
            let c_cov = CString::new(info.cover_id).unwrap_or_default();
            let rc = unsafe {
                tp_jellyfin_ensure_audio_cached(
                    c_lp.as_ptr(),
                    c_sid.as_ptr(),
                    c_suf.as_ptr(),
                    c_cov.as_ptr(),
                    1,
                    Some(dl_cancel_trampoline),
                    cancel_ptr,
                    err.as_mut_ptr(),
                    err.len(),
                )
            };
            return if rc == 0 {
                Ok(())
            } else {
                let e = c_char_arr_str(&err);
                Err(if e.is_empty() {
                    "Download failed".to_string()
                } else {
                    e
                })
            };
        } else {
            let c_lp = CString::new(info.local_path).unwrap_or_default();
            let c_sid = CString::new(info.song_id).unwrap_or_default();
            let c_cov = CString::new(info.cover_id).unwrap_or_default();
            let rc = unsafe {
                tp_navidrome_ensure_track_cached(
                    c_lp.as_ptr(),
                    c_sid.as_ptr(),
                    c_cov.as_ptr(),
                    Some(dl_cancel_trampoline),
                    cancel_ptr,
                    err.as_mut_ptr(),
                    err.len(),
                )
            };
            if rc == 0 {
                unsafe {
                    let _ = tp_navidrome_pin_track(c_lp.as_ptr());
                }
                return Ok(());
            }
            let e = c_char_arr_str(&err);
            return Err(if e.is_empty() {
                "Download failed".to_string()
            } else {
                e
            });
        }
    }

    Err("Item not found in remote catalog".to_string())
}

fn load_downloads_tsv(path: &Path) -> Vec<StoredDownloadItem> {
    let Ok(txt) = fs::read_to_string(path) else {
        return Vec::new();
    };
    if !txt.starts_with("#UIPOD_DL_V1") {
        return Vec::new();
    }
    let mut out = Vec::new();
    for line in txt.lines().skip(1) {
        let parts: Vec<&str> = line.splitn(4, '\t').collect();
        if parts.len() < 3 || parts[0].is_empty() {
            continue;
        }
        let state = match parts[2] {
            "done" => DownloadItemState::Done,
            "failed" => DownloadItemState::Failed(
                parts.get(3).copied().unwrap_or("Failed").to_string(),
            ),
            _ => DownloadItemState::Queued,
        };
        out.push(StoredDownloadItem {
            id: parts[0].to_string(),
            title: parts[1].to_string(),
            state,
            cancelled: Arc::new(AtomicBool::new(false)),
        });
    }
    out
}

fn save_downloads_tsv(path: &Path, items: &[StoredDownloadItem]) {
    let mut out = String::from("#UIPOD_DL_V1\n");
    let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
    for it in items {
        let (st_code, detail) = match &it.state {
            DownloadItemState::Queued | DownloadItemState::Downloading { .. } => ("queued", ""),
            DownloadItemState::Done => ("done", ""),
            DownloadItemState::Failed(msg) => ("failed", msg.as_str()),
        };
        out.push_str(&format!(
            "{}\t{}\t{st_code}\t{}\n",
            clean(&it.id),
            clean(&it.title),
            clean(detail)
        ));
    }
    let _ = write_atomic(path, out.as_bytes());
}

// ============================================================================
// Tiny C Buffer Helpers
// ============================================================================

fn push_bg_task(q: &Arc<Mutex<Vec<BackgroundTaskStatus>>>, status: BackgroundTaskStatus) {
    if let Ok(mut g) = q.lock() {
        // Coalesce intermediate progress updates for the same task ID so the UI sees the freshest state
        if !status.finished {
            g.retain(|item| item.id != status.id || item.finished);
        }
        g.push(status);
    }
}

fn empty_lfm_cfg() -> TpLfmConfigC {
    TpLfmConfigC {
        enabled: 0,
        scrobble_streaming: 0,
        _pad: [0; 2],
        api_key: [0; 96],
        api_secret: [0; 96],
        username: [0; 96],
        password: [0; 96],
        session_key: [0; 96],
    }
}

fn empty_lb_cfg() -> TpLbConfigC {
    TpLbConfigC {
        enabled: 0,
        now_playing: 1,
        scrobble_streaming: 0,
        allow_self_signed: 0,
        api_url: [0; 192],
        user_token: [0; 128],
        username: [0; 96],
    }
}

unsafe fn opt_ptr_str(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(p).to_string_lossy().into_owned() }
    }
}

fn u8_str(buf: &[u8]) -> String {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).trim().to_string()
}

fn write_u8_buf(dst: &mut [u8], val: &str) {
    dst.fill(0);
    if dst.is_empty() || val.is_empty() {
        return;
    }
    let bytes = val.as_bytes();
    let mut n = bytes.len().min(dst.len().saturating_sub(1));
    while n > 0 && !val.is_char_boundary(n) {
        n -= 1;
    }
    dst[..n].copy_from_slice(&bytes[..n]);
}

fn c_char_arr_str(buf: &[c_char]) -> String {
    let bytes: &[u8] =
        unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, buf.len()) };
    u8_str(bytes)
}

fn write_c_char_arr(dst: &mut [c_char], val: &str) {
    let slice: &mut [u8] =
        unsafe { std::slice::from_raw_parts_mut(dst.as_mut_ptr() as *mut u8, dst.len()) };
    write_u8_buf(slice, val);
}

fn unix_secs_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
