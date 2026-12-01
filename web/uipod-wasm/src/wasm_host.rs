//! Thin WebAssembly `PlatformHost` adapter driving `uipod_core::UIPodApp` on top of
//! Web Audio, `uipod-codecs` (`NSF`/`GSF`/`MIDI`), `uipod-dj`, `uipod-ebook`, and `plugins.rs`.

use std::collections::{HashMap, VecDeque};

use uipod_codecs::midi::{clear_custom_soundfont, set_custom_soundfont_bytes};
use uipod_codecs::{
    get_nsf_active_chip_flags, get_nsf_apu_telemetry, get_nsf_channel_mute_mask,
    get_nsf_endless_loop, set_nsf_channel_mute_mask, set_nsf_endless_loop,
};
use uipod_core::{
    fmt_ms, ArtistAlbumItem, AudioSinkKind, AudioTelemetry, BackgroundTaskStatus, DownloadRow,
    EqBandSetting, EqPresetItem, FsEntry, FsEntryKind, InProcessPluginStep, LastFmState,
    LibrarySongFilter, ListenBrainzState, MediaSource, PlatformHost, PlaylistSummary,
    PluginListEntry, Screen, ServerConfig, SoundFontEntry, TrackItem, TvEpisodeItem, TvSeasonItem,
    TvShowItem, UIPodApp, UipodSettings, VideoItem, VideoPlaybackState,
};
use uipod_nsf::{ChipFlags, SubtrackUri};
use uipod_ui::{HeaderState, PlayMode, ThemeColors, UiEngine};

use crate::library::{built_in_demo_tracks, decode_cover_256, Track};
use crate::plugins::{ActivePlugin, AudioSnapshot, PluginAction, PluginId, WasmQuizTrack};

#[derive(Clone, Debug)]
struct WasmPreQuizSnapshot {
    queue: Vec<TrackItem>,
    queue_idx: usize,
    queue_context: Option<String>,
    current_track: usize,
    pos_ms: u32,
    dur_ms: u32,
    was_playing: bool,
    has_resumable: bool,
    mutated_by_preview: bool,
}

const DEFAULT_LIBRARY_ROOTS: [&str; 6] = [
    "/mnt/SDCARD/Media/Music",
    "/mnt/SDCARD/Media/Podcasts",
    "/mnt/SDCARD/Media/Audiobooks",
    "/mnt/SDCARD/Media/Videos",
    "/mnt/SDCARD/Media/TV",
    "/mnt/SDCARD/SoundFonts",
];

#[derive(Clone)]
pub struct UserBookEntry {
    pub file_name: String,
    pub path: String,
    pub icon_tag: String,
    pub size_bytes: u64,
    pub size_label: String,
    pub key: String,
    pub raw_bytes: Vec<u8>,
    pub cached_bidx: Option<Vec<u8>>,
    pub fallback_error: Option<uipod_ebook::EbookError>,
}

#[derive(Clone)]
struct UserSoundFont {
    name: String,
    path: String,
    bytes: Vec<u8>,
}

#[derive(Clone)]
struct MemPlaylist {
    id: String,
    name: String,
    uris: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SimTaskKind {
    LibraryRescan,
    ServerSync { is_jellyfin: bool },
    ScrobbleSync { is_lb: bool },
}

#[derive(Debug, Clone, Copy)]
struct SimTask {
    kind: SimTaskKind,
    elapsed_sec: f32,
    duration_sec: f32,
}

pub struct WasmHost {
    pub tracks: Vec<Track>,
    pub deleted_track_ids: Vec<usize>,
    pub current_track: usize,
    pub audio_playing: bool,
    pub has_resumable: bool,
    pub pos_ms: u32,
    pub dur_ms: u32,
    pub seek_gen: u32,
    pub dj_telemetry: uipod_dj::DjTelemetry,

    pub outbound_cmds: Vec<String>,
    pub active_plugin: Option<ActivePlugin>,
    pub help_overlay: Option<Box<crate::plugins::TextViewerApp>>,
    pub active_queue: Vec<TrackItem>,
    pub active_queue_idx: usize,
    pub active_queue_context: Option<String>,
    pre_quiz_snapshot: Option<WasmPreQuizSnapshot>,

    pub media_source: MediaSource,
    pub offline_mode: bool,
    pub last_browse_dir: Option<(String, String)>,
    pub library_folders: [Vec<String>; 6],

    playlists: Vec<MemPlaylist>,
    next_playlist_seq: usize,
    eq_presets: Vec<(String, String, [EqBandSetting; 10], i16)>,
    pub autoeq_curves: HashMap<String, ([EqBandSetting; 10], i16)>,
    pub active_autoeq_profile: String,
    soundfonts: Vec<UserSoundFont>,
    active_soundfont_path: Option<String>,
    resume_bookmarks: HashMap<String, u32>,

    navidrome_cfg: ServerConfig,
    jellyfin_cfg: ServerConfig,
    downloads: Vec<DownloadRow>,

    lfm_enabled: bool,
    lfm_streaming: bool,
    lfm_username: String,
    lfm_api_key: String,
    lfm_api_secret: String,
    lfm_cached_scrobbles: u32,

    lb_enabled: bool,
    lb_now_playing: bool,
    lb_streaming: bool,
    lb_user_token: String,
    lb_api_url: String,
    lb_cached_scrobbles: u32,

    video_active: bool,
    video_paused: bool,
    video_pos_ms: u32,
    video_dur_ms: u32,
    video_stretch: bool,
    video_audio_idx: usize,
    video_sub_idx: usize,

    pub charge_limit_pct: u8,
    pub cpu_freq_khz: i32,
    sleep_timer_rem_sec: Option<f32>,

    sim_task: Option<SimTask>,
    bg_events: VecDeque<BackgroundTaskStatus>,

    pub reader_prefs: uipod_ebook::ReaderPrefs,
    pub reader_bookmarks: HashMap<String, usize>,
    pub user_books: Vec<UserBookEntry>,
    pub plugin_saves: HashMap<&'static str, Vec<u8>>,
}

impl Default for WasmHost {
    fn default() -> Self {
        Self::new()
    }
}

impl WasmHost {
    pub fn new() -> Self {
        let tracks = built_in_demo_tracks();
        let dur_ms = tracks.first().map(|t| t.duration_ms).unwrap_or(180_000);
        let all_uris: Vec<String> = tracks.iter().map(Track::canonical_uri).collect();
        let sub_uris: Vec<String> = tracks.iter().take(2).map(Track::canonical_uri).collect();

        let playlists = vec![
            MemPlaylist {
                id: "pl:y2k_mix".to_string(),
                name: "Y2K System Mix".to_string(),
                uris: all_uris,
            },
            MemPlaylist {
                id: "pl:liquid".to_string(),
                name: "Liquid Millennium".to_string(),
                uris: sub_uris,
            },
        ];

        Self {
            tracks,
            deleted_track_ids: Vec::new(),
            current_track: 0,
            audio_playing: false,
            has_resumable: false,
            pos_ms: 0,
            dur_ms,
            seek_gen: 0,
            dj_telemetry: uipod_dj::DjTelemetry::default(),
            outbound_cmds: Vec::new(),
            active_plugin: None,
            help_overlay: None,
            active_queue: Vec::new(),
            active_queue_idx: 0,
            active_queue_context: None,
            pre_quiz_snapshot: None,
            media_source: MediaSource::Local,
            offline_mode: false,
            last_browse_dir: None,
            library_folders: [
                vec![DEFAULT_LIBRARY_ROOTS[0].to_string()],
                vec![DEFAULT_LIBRARY_ROOTS[1].to_string()],
                vec![DEFAULT_LIBRARY_ROOTS[2].to_string()],
                vec![DEFAULT_LIBRARY_ROOTS[3].to_string()],
                vec![DEFAULT_LIBRARY_ROOTS[4].to_string()],
                vec![DEFAULT_LIBRARY_ROOTS[5].to_string()],
            ],
            playlists,
            next_playlist_seq: 1,
            eq_presets: Vec::new(),
            autoeq_curves: HashMap::new(),
            active_autoeq_profile: String::new(),
            soundfonts: Vec::new(),
            active_soundfont_path: None,
            resume_bookmarks: HashMap::new(),
            navidrome_cfg: ServerConfig::default(),
            jellyfin_cfg: ServerConfig::default(),
            downloads: Vec::new(),
            lfm_enabled: true,
            lfm_streaming: true,
            lfm_username: String::new(),
            lfm_api_key: String::new(),
            lfm_api_secret: String::new(),
            lfm_cached_scrobbles: 3,
            lb_enabled: true,
            lb_now_playing: true,
            lb_streaming: true,
            lb_user_token: String::new(),
            lb_api_url: "https://api.listenbrainz.org".to_string(),
            lb_cached_scrobbles: 2,
            video_active: false,
            video_paused: false,
            video_pos_ms: 0,
            video_dur_ms: 94_000,
            video_stretch: false,
            video_audio_idx: 0,
            video_sub_idx: 0,
            charge_limit_pct: 80,
            cpu_freq_khz: 0,
            sleep_timer_rem_sec: None,
            sim_task: None,
            bg_events: VecDeque::new(),
            reader_prefs: uipod_ebook::ReaderPrefs::default(),
            reader_bookmarks: HashMap::new(),
            user_books: Vec::new(),
            plugin_saves: HashMap::new(),
        }
    }

    pub fn sync_audio_state(&mut self, playing: bool, pos_ms: u32, dur_ms: u32) {
        self.audio_playing = playing;
        if playing || pos_ms > 0 {
            self.has_resumable = true;
        }
        if dur_ms > 0 {
            self.dur_ms = dur_ms;
        }
        self.pos_ms = pos_ms;
    }

    fn save_active_puzzle_if_any(&mut self, force: bool) {
        match self.active_plugin {
            Some(ActivePlugin::Solitaire(ref mut g)) if force || g.dirty_save => {
                g.dirty_save = false;
                self.plugin_saves.insert("solitaire", g.inner.serialize());
            }
            Some(ActivePlugin::Chess(ref mut g)) if force || g.dirty_save => {
                g.dirty_save = false;
                self.plugin_saves.insert("chess", g.inner.serialize());
            }
            Some(ActivePlugin::Sudoku(ref mut g)) if force || g.dirty_save => {
                g.dirty_save = false;
                self.plugin_saves.insert("sudoku", g.inner.serialize());
            }
            Some(ActivePlugin::Nonogram(ref mut g)) if force || g.dirty_save => {
                g.dirty_save = false;
                self.plugin_saves.insert("nonogram", g.inner.serialize());
            }
            Some(ActivePlugin::Mahjong(ref mut g)) if force || g.dirty_save => {
                g.dirty_save = false;
                self.plugin_saves.insert("mahjong", g.inner.serialize());
            }
            _ => {}
        }
    }

    pub fn tick(&mut self, dt_sec: f32, uk: bool) {
        let dt = dt_sec.clamp(0.0, 0.1);
        if let Some(mut rem) = self.sleep_timer_rem_sec {
            rem -= dt;
            if rem <= 0.0 {
                self.sleep_timer_rem_sec = None;
                self.set_playing(false);
            } else {
                self.sleep_timer_rem_sec = Some(rem);
            }
        }

        let Some(mut task) = self.sim_task else {
            return;
        };
        task.elapsed_sec += dt;
        let ratio = (task.elapsed_sec / task.duration_sec).clamp(0.0, 1.0);
        if ratio >= 1.0 {
            self.sim_task = None;
            let (id, title, detail, toast) = match task.kind {
                SimTaskKind::LibraryRescan => (
                    "rescan".to_string(),
                    if uk {
                        "Сканування бібліотеки"
                    } else {
                        "Scanning Library"
                    }
                    .to_string(),
                    "100%".to_string(),
                    None,
                ),
                SimTaskKind::ServerSync { is_jellyfin } => {
                    let n = self.visible_tracks_iter().count();
                    let t_str = if is_jellyfin {
                        format!(
                            "{} 4 + {n}",
                            if uk { "Синхронізовано" } else { "Synced" }
                        )
                    } else {
                        format!(
                            "{}: {n}",
                            if uk {
                                "Синхронізовано треків"
                            } else {
                                "Synced tracks"
                            }
                        )
                    };
                    if is_jellyfin {
                        self.jellyfin_cfg.connected = true;
                        self.jellyfin_cfg.track_count = n as u32;
                    } else {
                        self.navidrome_cfg.connected = true;
                        self.navidrome_cfg.track_count = n as u32;
                    }
                    (
                        "server_sync".to_string(),
                        String::new(),
                        String::new(),
                        Some(t_str),
                    )
                }
                SimTaskKind::ScrobbleSync { is_lb } => {
                    let count = if is_lb {
                        let c = self.lb_cached_scrobbles;
                        self.lb_cached_scrobbles = 0;
                        c
                    } else {
                        let c = self.lfm_cached_scrobbles;
                        self.lfm_cached_scrobbles = 0;
                        c
                    };
                    let msg = format!(
                        "{}: {count}",
                        if uk {
                            "Відправлено скроблів"
                        } else {
                            "Synced scrobbles"
                        }
                    );
                    (
                        "scrobble_sync".to_string(),
                        String::new(),
                        String::new(),
                        Some(msg),
                    )
                }
            };
            self.bg_events.push_back(BackgroundTaskStatus {
                id,
                title,
                detail,
                progress: matches!(task.kind, SimTaskKind::LibraryRescan).then_some(1.0),
                finished: true,
                completion_toast: toast,
            });
            return;
        }

        match task.kind {
            SimTaskKind::LibraryRescan => {
                let pct = (ratio * 100.0).round() as u32;
                self.bg_events.push_back(BackgroundTaskStatus {
                    id: "rescan".to_string(),
                    title: if uk {
                        "Сканування бібліотеки"
                    } else {
                        "Scanning Library"
                    }
                    .to_string(),
                    detail: format!("{pct}%"),
                    progress: Some(ratio),
                    finished: false,
                    completion_toast: None,
                });
            }
            SimTaskKind::ServerSync { is_jellyfin } => {
                let n = ((self.visible_tracks_iter().count() as f32) * ratio).round() as usize;
                let detail = if is_jellyfin {
                    format!("{} + {n}", ((4.0 * ratio).round() as usize))
                } else {
                    format!("{n}")
                };
                let title = if is_jellyfin {
                    if uk {
                        "Синхронізація Jellyfin"
                    } else {
                        "Syncing Jellyfin"
                    }
                } else if uk {
                    "Синхронізація Navidrome"
                } else {
                    "Syncing Navidrome"
                };
                self.bg_events.push_back(BackgroundTaskStatus {
                    id: "server_sync".to_string(),
                    title: title.to_string(),
                    detail,
                    progress: None,
                    finished: false,
                    completion_toast: None,
                });
            }
            SimTaskKind::ScrobbleSync { is_lb } => {
                let title = if is_lb {
                    if uk {
                        "Синхронізація ListenBrainz..."
                    } else {
                        "Syncing ListenBrainz..."
                    }
                } else if uk {
                    "Синхронізація Last.fm..."
                } else {
                    "Syncing Last.fm..."
                };
                self.bg_events.push_back(BackgroundTaskStatus {
                    id: "scrobble_sync".to_string(),
                    title: title.to_string(),
                    detail: String::new(),
                    progress: None,
                    finished: false,
                    completion_toast: None,
                });
            }
        }
        self.sim_task = Some(task);
    }

    fn visible_tracks_iter(&self) -> impl Iterator<Item = (usize, &Track)> {
        self.tracks
            .iter()
            .enumerate()
            .filter(|(i, _)| !self.deleted_track_ids.contains(i))
    }

    fn resolve_track_index(&self, item: &TrackItem) -> Option<usize> {
        if let Some(id_str) = item.id.strip_prefix("wasm:") {
            if let Ok(idx) = id_str.parse::<usize>() {
                if idx < self.tracks.len() && !self.deleted_track_ids.contains(&idx) {
                    return Some(idx);
                }
            }
        }
        self.visible_tracks_iter()
            .find(|(_, t)| t.canonical_uri() == item.uri || t.title == item.title)
            .map(|(i, _)| i)
    }

    fn emit_play_index_at(&mut self, idx: usize, pos_ms: u32) {
        if idx >= self.tracks.len() {
            return;
        }
        self.dj_telemetry = uipod_dj::DjTelemetry::default();
        self.current_track = idx;
        self.dur_ms = self.tracks[idx].duration_ms;
        self.pos_ms = pos_ms.min(self.dur_ms);
        self.audio_playing = true;
        self.has_resumable = true;
        if pos_ms == 0 {
            self.outbound_cmds
                .push(format!(r#"{{"type":"playTrack","index":{idx}}}"#));
        } else {
            self.outbound_cmds.push(format!(
                r#"{{"type":"playTrackAt","index":{idx},"posMs":{pos_ms}}}"#
            ));
        }
    }

    fn step_playable_track(&self, from: usize, dir: isize) -> usize {
        let all_vis: Vec<usize> = self.visible_tracks_iter().map(|(i, _)| i).collect();
        if all_vis.is_empty() {
            return 0;
        }
        if self.tracks.get(from).is_some_and(|t| t.is_sfx) {
            let pos = all_vis.iter().position(|&i| i == from).unwrap_or(0) as isize;
            let n = all_vis.len() as isize;
            return all_vis[(((pos + dir) % n + n) % n) as usize];
        }
        let music: Vec<usize> = self
            .visible_tracks_iter()
            .filter(|(_, t)| !t.is_sfx)
            .map(|(i, _)| i)
            .collect();
        if music.is_empty() {
            return all_vis[0];
        }
        let pos = music.iter().position(|&i| i == from).unwrap_or(0) as isize;
        let n = music.len() as isize;
        music[(((pos + dir) % n + n) % n) as usize]
    }

    fn nsf_container_name_for_track(t: &Track) -> Option<String> {
        if !t.codec.eq_ignore_ascii_case("NSF") {
            return None;
        }
        let uri = t.uri.as_deref()?;
        let parsed = SubtrackUri::parse(uri);
        if parsed.file_path.is_empty() {
            None
        } else {
            Some(parsed.file_path.to_string())
        }
    }

    fn track_quiz_pool(&self) -> Vec<(String, u32)> {
        self.visible_tracks_iter()
            .filter(|(_, t)| !t.is_sfx)
            .map(|(_, t)| (format!("{} - {}", t.artist, t.title), t.duration_ms))
            .collect()
    }

    fn wasm_quiz_sources(&self) -> (Vec<WasmQuizTrack>, Vec<WasmQuizTrack>) {
        let library_pool: Vec<WasmQuizTrack> = self
            .visible_tracks_iter()
            .filter(|(_, t)| !t.is_sfx)
            .map(|(idx, t)| WasmQuizTrack {
                label: format!("{} - {}", t.artist, t.title),
                duration_ms: t.duration_ms,
                host_track_idx: idx,
            })
            .collect();

        let queue_pool: Vec<WasmQuizTrack> = self
            .active_queue
            .iter()
            .filter_map(|qt| {
                let idx = self.resolve_track_index(qt)?;
                let trk = self.tracks.get(idx)?;
                if trk.is_sfx {
                    return None;
                }
                let art = if !qt.artist.trim().is_empty() {
                    qt.artist.as_str()
                } else {
                    trk.artist.as_str()
                };
                let tit = if !qt.title.trim().is_empty() {
                    qt.title.as_str()
                } else {
                    trk.title.as_str()
                };
                let dur = if qt.duration_ms > 0 {
                    qt.duration_ms
                } else {
                    trk.duration_ms
                };
                Some(WasmQuizTrack {
                    label: format!("{art} - {tit}"),
                    duration_ms: dur,
                    host_track_idx: idx,
                })
            })
            .collect();

        (queue_pool, library_pool)
    }

    fn restore_pre_quiz_snapshot_if_any(&mut self) {
        let Some(snap) = self.pre_quiz_snapshot.take() else {
            return;
        };
        self.active_queue = snap.queue;
        self.active_queue_idx = snap.queue_idx;
        self.active_queue_context = snap.queue_context;
        if snap.mutated_by_preview {
            self.current_track = snap.current_track.min(self.tracks.len().saturating_sub(1));
            self.pos_ms = snap.pos_ms;
            self.dur_ms = snap.dur_ms;
            self.has_resumable = snap.has_resumable;
            if snap.was_playing {
                self.emit_play_index_at(self.current_track, snap.pos_ms);
            } else {
                self.set_playing(false);
                if snap.has_resumable && snap.pos_ms > 0 {
                    self.seek_ms(snap.pos_ms);
                }
            }
        }
    }

    pub fn sync_reader_persistence(&mut self) {
        if let Some(ref mut help_tv) = self.help_overlay {
            let (prefs, _, _) = help_tv.persistence_snapshot();
            self.reader_prefs = prefs;
            if let Some(ActivePlugin::TextViewer(ref mut tv)) = self.active_plugin {
                tv.sync_external_prefs(prefs);
            }
            return;
        }
        if let Some(ActivePlugin::TextViewer(ref mut tv)) = self.active_plugin {
            let (prefs, key_opt, off) = tv.persistence_snapshot();
            self.reader_prefs = prefs;
            if let Some(ref k) = key_opt {
                self.reader_bookmarks.insert(k.clone(), off);
                if let Some(bidx) = tv.export_bidx_bytes() {
                    if let Some(entry) = self.user_books.iter_mut().find(|e| &e.key == k) {
                        entry.cached_bidx = Some(bidx);
                    }
                }
            }
        }
    }

    fn launch_user_book_by_idx(&mut self, book_idx: usize, uk: bool) -> Option<ActivePlugin> {
        let prefs = self.reader_prefs;
        let entry = self.user_books.get_mut(book_idx)?;
        let saved = self.reader_bookmarks.get(&entry.key).copied().unwrap_or(0);
        let sess = if let Some(ref err) = entry.fallback_error {
            uipod_ebook::BookSession::from_single_doc(
                uipod_ebook::error_document(&entry.file_name, err, uk),
                0,
            )
        } else {
            let hint = if saved > 0 {
                uipod_ebook::BookmarkHint::LegacyGlobal(saved)
            } else {
                uipod_ebook::BookmarkHint::None
            };
            match uipod_ebook::BookSession::open_bytes(
                &entry.file_name,
                entry.raw_bytes.clone(),
                entry.cached_bidx.as_deref(),
                hint,
            ) {
                Ok(mut s) => {
                    if entry.cached_bidx.is_none() {
                        entry.cached_bidx = s.export_bidx_bytes(&prefs);
                    }
                    s
                }
                Err(err) => uipod_ebook::BookSession::from_single_doc(
                    uipod_ebook::error_document(&entry.file_name, &err, uk),
                    0,
                ),
            }
        };
        Some(ActivePlugin::TextViewer(
            crate::plugins::TextViewerApp::from_session(
                sess,
                Some(entry.key.clone()),
                false,
                prefs,
            ),
        ))
    }

    pub fn register_ebook_file(
        &mut self,
        file_name: &str,
        bytes: &[u8],
        open_now: bool,
        app: &mut UIPodApp,
        ui: &mut UiEngine,
    ) -> usize {
        self.sync_reader_persistence();
        let uk = app.is_uk();
        let clean_name = file_name
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(file_name)
            .trim()
            .to_string();
        let lower = clean_name.to_ascii_lowercase();
        let icon_tag = if lower.ends_with(".fb2.zip") || lower.ends_with(".fb2") {
            "FB2".to_string()
        } else if let Some((_, ext)) = lower.rsplit_once('.') {
            ext.to_ascii_uppercase()
        } else {
            "TXT".to_string()
        };
        let size_label = if bytes.len() >= 1024 * 1024 {
            format!("{:.1} MB", (bytes.len() as f32) / (1024.0 * 1024.0))
        } else {
            format!("{} KB", (bytes.len().max(1024) + 512) / 1024)
        };
        let path = format!("/mnt/SDCARD/Media/{clean_name}");
        let key = uipod_ebook::fnv1a_book_key(&path);
        let raw_vec = bytes.to_vec();
        let (cached_bidx, fallback_error) = match uipod_ebook::BookSession::open_bytes(
            &clean_name,
            raw_vec.clone(),
            None,
            uipod_ebook::BookmarkHint::None,
        ) {
            Ok(mut s) => (s.export_bidx_bytes(&self.reader_prefs), None),
            Err(err) => {
                let msg = err.localized_message(uk);
                let now_ms = ui.hud_clock_ms();
                ui.hud_toast("ebook_err", &msg, 2000, now_ms);
                (None, Some(err))
            }
        };

        let entry = UserBookEntry {
            file_name: clean_name.clone(),
            path,
            icon_tag,
            size_bytes: bytes.len() as u64,
            size_label,
            key,
            raw_bytes: raw_vec,
            cached_bidx,
            fallback_error,
        };
        let idx = if let Some(pos) = self
            .user_books
            .iter()
            .position(|b| b.file_name.eq_ignore_ascii_case(&clean_name))
        {
            self.user_books[pos] = entry;
            pos
        } else {
            self.user_books.push(entry);
            self.user_books.len() - 1
        };

        if open_now {
            if let Some(pl) = self.launch_user_book_by_idx(idx, uk) {
                self.active_plugin = Some(pl);
                if !matches!(app.stack.last(), Some(Screen::PluginActive)) {
                    ui.snapshot_fbo_for_transition();
                    app.stack.push(Screen::PluginActive);
                    if app.settings.transition_kind == 0 {
                        app.trans_t = 1.0;
                    } else {
                        app.trans_t = 0.0;
                        app.trans_dir = 1;
                    }
                }
            }
        }
        app.state_dirty = true;
        idx
    }

    pub fn register_custom_soundfont(&mut self, filename: &str, bytes: &[u8]) -> bool {
        if set_custom_soundfont_bytes(filename, bytes).is_err() {
            return false;
        }
        let clean = filename
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(filename)
            .trim()
            .to_string();
        let path = format!("/mnt/SDCARD/SoundFonts/{clean}");
        let sf = UserSoundFont {
            name: clean.clone(),
            path: path.clone(),
            bytes: bytes.to_vec(),
        };
        if let Some(existing) = self
            .soundfonts
            .iter_mut()
            .find(|s| s.name.eq_ignore_ascii_case(&clean))
        {
            *existing = sf;
        } else {
            self.soundfonts.push(sf);
        }
        self.active_soundfont_path = Some(path);
        true
    }

    pub fn reset_custom_soundfont(&mut self) {
        clear_custom_soundfont();
        self.active_soundfont_path = None;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add_user_track(
        &mut self,
        title: String,
        artist: String,
        album: String,
        codec: String,
        bitdepth: String,
        samplerate: String,
        duration_ms: u32,
        art_bytes: Option<&[u8]>,
    ) -> usize {
        let id = self.tracks.len();
        let art_rgb24 = art_bytes.and_then(decode_cover_256);
        let uri = format!(
            "/mnt/SDCARD/Media/Music/{}.{}",
            title,
            codec.to_ascii_lowercase()
        );
        self.tracks.push(Track {
            id,
            uri: Some(uri),
            subtrack_index: None,
            is_sfx: false,
            chip_flags: 0,
            loop_point_ms: None,
            title,
            artist,
            album,
            genre: "Local Upload".to_string(),
            codec,
            bitdepth,
            samplerate,
            duration_ms: duration_ms.max(1000),
            is_user_file: true,
            art_rgb24,
        });
        id
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add_nsf_subtrack(
        &mut self,
        uri: String,
        subtrack_index: u16,
        is_sfx: bool,
        chip_flags: u8,
        loop_point_ms: Option<u32>,
        title: String,
        artist: String,
        album: String,
        duration_ms: u32,
        art_bytes: Option<&[u8]>,
    ) -> usize {
        let id = self.tracks.len();
        let art_rgb24 = art_bytes.and_then(decode_cover_256);
        self.tracks.push(Track {
            id,
            uri: Some(uri),
            subtrack_index: Some(subtrack_index),
            is_sfx,
            chip_flags,
            loop_point_ms,
            title,
            artist,
            album,
            genre: "Chiptune".to_string(),
            codec: "NSF".to_string(),
            bitdepth: "16bit".to_string(),
            samplerate: "44.1kHz".to_string(),
            duration_ms: duration_ms.max(400),
            is_user_file: true,
            art_rgb24,
        });
        id
    }

    pub fn select_and_play_track(&mut self, idx: usize, app: &mut UIPodApp) {
        if idx < self.tracks.len() {
            self.current_track = idx;
            self.pos_ms = 0;
            self.dur_ms = self.tracks[idx].duration_ms;
            self.audio_playing = true;
            self.has_resumable = true;
            app.pos_ms = 0;
            app.dur_ms = self.dur_ms;
            app.audio_playing = true;
            app.has_resumable = true;
            app.play_mode = PlayMode::Play;
            app.state_dirty = true;
        }
    }
}

impl PlatformHost for WasmHost {
    fn uses_in_process_plugins(&self) -> bool {
        true
    }

    fn load_settings(&mut self) -> UipodSettings {
        UipodSettings {
            dsp: uipod_core::DspConfig::default(),
            brightness: 80,
            volume_ddb: -120,
            ..UipodSettings::default()
        }
    }

    fn media_source(&self) -> MediaSource {
        self.media_source
    }

    fn set_media_source(&mut self, source: MediaSource) {
        self.media_source = source;
    }

    fn offline_mode(&self) -> bool {
        self.offline_mode
    }

    fn set_offline_mode(&mut self, offline: bool) {
        self.offline_mode = offline;
    }

    fn audio_telemetry(&mut self) -> AudioTelemetry {
        let trk = self
            .tracks
            .get(self.current_track)
            .or_else(|| self.tracks.first());
        let Some(t) = trk else {
            return AudioTelemetry::default();
        };

        let music_indices: Vec<usize> = self
            .visible_tracks_iter()
            .filter(|(_, tr)| !tr.is_sfx)
            .map(|(i, _)| i)
            .collect();
        let (q_idx, q_len) = if !self.active_queue.is_empty() && self.active_plugin.is_none() {
            (
                self.active_queue_idx.min(self.active_queue.len() - 1),
                self.active_queue.len(),
            )
        } else if t.is_sfx || music_indices.is_empty() {
            (self.current_track, self.tracks.len())
        } else {
            let p = music_indices
                .iter()
                .position(|&i| i == self.current_track)
                .unwrap_or(0);
            (p, music_indices.len())
        };

        let is_nsf =
            t.codec.eq_ignore_ascii_case("NSF") || get_nsf_active_chip_flags().is_some();
        let nsf_apu = is_nsf.then(get_nsf_apu_telemetry);

        let dj_pill = if self.dj_telemetry.active != 0 {
            Some(
                if self.dj_telemetry.mix_kind == 2
                    && self.dj_telemetry.bpm_a > 1.0
                    && self.dj_telemetry.bpm_b > 1.0
                {
                    format!(
                        "DJ SYNC · {:.0}→{:.0} BPM",
                        self.dj_telemetry.bpm_a, self.dj_telemetry.bpm_b
                    )
                } else if self.dj_telemetry.mix_kind == 3 {
                    "DJ WASH › NEXT".to_string()
                } else {
                    "FADE › NEXT".to_string()
                },
            )
        } else {
            None
        };

        AudioTelemetry {
            playing: self.audio_playing,
            paused: !self.audio_playing && self.has_resumable,
            is_buffering: false,
            pos_ms: self.pos_ms,
            dur_ms: self.dur_ms.max(t.duration_ms),
            seek_gen: self.seek_gen,
            queue_index: q_idx,
            queue_len: q_len,
            codec: t.codec.clone(),
            bitdepth: t.bitdepth.clone(),
            bitrate_kbps: 0,
            sample_rate_hz: 44_100,
            samplerate_label: t.samplerate.clone(),
            current_uri: t.canonical_uri(),
            title: t.title.clone(),
            artist: t.artist.clone(),
            album: t.album.clone(),
            album_art_rgb: t.art_rgb24.clone(),
            is_nsf,
            nsf_chip_flags: t.chip_flags,
            nsf_loop_ms: t.loop_point_ms,
            dj_status_pill: dj_pill,
            dj_progress: self.dj_telemetry.progress,
            dj_bass_swap_flash: self.dj_telemetry.bass_swap_flash != 0,
            nsf_apu,
            active_chapter_idx: None,
            chapter_title: None,
        }
    }

    fn play_queue(&mut self, tracks: &[TrackItem], start_idx: usize, start_ms: u32) {
        self.active_queue = tracks.to_vec();
        self.active_queue_idx = if tracks.is_empty() {
            0
        } else {
            start_idx.min(tracks.len() - 1)
        };
        if let Some(target) = tracks.get(start_idx) {
            if let Some(idx) = self.resolve_track_index(target) {
                self.emit_play_index_at(idx, start_ms);
            }
        }
    }

    fn sync_queue_state(
        &mut self,
        tracks: &[TrackItem],
        current_idx: usize,
        context_subtitle: Option<&str>,
        _invalidate_lookahead: bool,
    ) {
        self.active_queue = tracks.to_vec();
        self.active_queue_idx = if tracks.is_empty() {
            0
        } else {
            current_idx.min(tracks.len() - 1)
        };
        self.active_queue_context = context_subtitle.map(str::to_owned);
        if tracks.is_empty() {
            self.has_resumable = false;
        }
    }

    fn active_queue_snapshot(&self) -> Option<(Vec<TrackItem>, usize, u32, bool, Option<String>)> {
        if self.active_queue.is_empty() {
            return None;
        }
        Some((
            self.active_queue.clone(),
            self.active_queue_idx.min(self.active_queue.len() - 1),
            self.pos_ms,
            false,
            self.active_queue_context.clone(),
        ))
    }

    fn play_uri_at(&mut self, uri: &str, start_ms: u32) {
        let found = self
            .visible_tracks_iter()
            .find(|(_, t)| t.canonical_uri().eq_ignore_ascii_case(uri))
            .map(|(idx, _)| idx);
        if let Some(idx) = found {
            self.emit_play_index_at(idx, start_ms);
        }
    }

    fn set_playing(&mut self, playing: bool) {
        if !playing {
            self.dj_telemetry = uipod_dj::DjTelemetry::default();
        } else if !self.tracks.is_empty() {
            self.has_resumable = true;
        }
        self.audio_playing = playing;
        self.outbound_cmds.push(format!(
            r#"{{"type":"setPlaying","playing":{},"trackIndex":{}}}"#,
            playing, self.current_track
        ));
    }

    fn stop(&mut self) {
        self.set_playing(false);
        self.pos_ms = 0;
    }

    fn next_track(&mut self, quick_cut: bool) {
        if self.tracks.is_empty() {
            return;
        }
        if !self.active_queue.is_empty() && self.active_plugin.is_none() {
            let next_q = (self.active_queue_idx + 1) % self.active_queue.len();
            self.active_queue_idx = next_q;
            if let Some(target) = self.active_queue.get(next_q).cloned() {
                if let Some(next_idx) = self.resolve_track_index(&target) {
                    if quick_cut && next_idx != self.current_track {
                        self.current_track = next_idx;
                        self.dur_ms = self.tracks[next_idx].duration_ms;
                        self.pos_ms = 0;
                        self.outbound_cmds
                            .push(format!(r#"{{"type":"quickCutNext","index":{next_idx}}}"#));
                    } else {
                        self.emit_play_index_at(next_idx, 0);
                    }
                    return;
                }
            }
        }
        let next = self.step_playable_track(self.current_track, 1);
        if quick_cut && next != self.current_track {
            self.outbound_cmds
                .push(format!(r#"{{"type":"quickCutNext","index":{next}}}"#));
        } else {
            self.emit_play_index_at(next, 0);
        }
    }

    fn prev_track(&mut self) {
        if self.tracks.is_empty() {
            return;
        }
        if !self.active_queue.is_empty() && self.active_plugin.is_none() {
            let n = self.active_queue.len();
            let prev_q = (self.active_queue_idx + n - 1) % n;
            self.active_queue_idx = prev_q;
            if let Some(target) = self.active_queue.get(prev_q).cloned() {
                if let Some(prev_idx) = self.resolve_track_index(&target) {
                    self.emit_play_index_at(prev_idx, 0);
                    return;
                }
            }
        }
        let prev = self.step_playable_track(self.current_track, -1);
        self.emit_play_index_at(prev, 0);
    }

    fn seek_ms(&mut self, pos_ms: u32) {
        self.dj_telemetry = uipod_dj::DjTelemetry::default();
        let clamped = pos_ms.min(self.dur_ms);
        self.pos_ms = clamped;
        self.seek_gen = self.seek_gen.wrapping_add(1).max(1);
        self.outbound_cmds
            .push(format!(r#"{{"type":"seek","posMs":{clamped}}}"#));
    }

    fn set_seek_motor_dir(&mut self, dir: i8, active: bool) {
        let enabled = dir != 0 && active;
        self.outbound_cmds.push(format!(
            r#"{{"type":"seekMotor","dir":{dir},"enabled":{enabled}}}"#
        ));
    }

    fn set_volume_ddb(&mut self, ddb: i32) {
        let db = (ddb as f32 / 10.0).round() as i32;
        let step = (((ddb as f32 / 15.0) + 40.0).round()).clamp(0.0, 40.0);
        let norm = step / 40.0;
        self.outbound_cmds
            .push(format!(r#"{{"type":"volume","norm":{norm:.3},"db":{db}}}"#));
    }

    fn apply_dsp(&mut self, settings: &UipodSettings) {
        let d = &settings.dsp;
        let bands_json = format!(
            "[{},{},{},{},{},{},{},{},{},{}]",
            d.eq_bands_tenths_db[0],
            d.eq_bands_tenths_db[1],
            d.eq_bands_tenths_db[2],
            d.eq_bands_tenths_db[3],
            d.eq_bands_tenths_db[4],
            d.eq_bands_tenths_db[5],
            d.eq_bands_tenths_db[6],
            d.eq_bands_tenths_db[7],
            d.eq_bands_tenths_db[8],
            d.eq_bands_tenths_db[9],
        );
        self.active_autoeq_profile = settings.autoeq_profile.clone();
        self.outbound_cmds.push(format!(
            concat!(
                r#"{{"type":"dsp","fxEnabled":{},"eq":{},"eqBypass":{},"autoeq":{},"eqPreamp":{},"eqBands":{},"#,
                r#""tape":{},"wow":{},"hiss":{},"sat":{},"hf":{},"stopStart":{},"speed":{},"speedPermille":{},"#,
                r#""reverb":{},"reverbSize":{},"reverbDamp":{},"reverbPredelay":{},"reverbMix":{},"#,
                r#""delay":{},"delayTime":{},"delayFeedback":{},"delayTone":{},"delayMix":{},"#,
                r#""chorus":{},"chorusRate":{},"chorusDepth":{},"chorusMix":{},"#,
                r#""flanger":{},"flangerRate":{},"flangerDepth":{},"flangerFeedback":{},"flangerMix":{},"#,
                r#""djMode":{},"djLength":{},"djMaxStretch":{},"djKeepGapless":{},"djQuickCut":{}}}"#
            ),
            d.fx_enabled,
            d.eq_enabled,
            d.eq_bypass,
            usize::from(!settings.autoeq_profile.is_empty()),
            d.eq_preamp_tenths_db,
            bands_json,
            d.tape_enabled,
            d.tape_wow,
            d.tape_hiss,
            d.tape_sat,
            d.tape_hf_rolloff,
            d.tape_stop_start,
            d.speed_pct,
            d.speed_permille,
            d.reverb_enabled,
            d.reverb_size,
            d.reverb_damp,
            d.reverb_predelay_ms,
            d.reverb_mix,
            d.delay_enabled,
            d.delay_time_ms,
            d.delay_feedback,
            d.delay_tone,
            d.delay_mix,
            d.chorus_enabled,
            d.chorus_rate,
            d.chorus_depth,
            d.chorus_mix,
            d.flanger_enabled,
            d.flanger_rate,
            d.flanger_depth,
            d.flanger_feedback,
            d.flanger_mix,
            d.dj_mode,
            d.dj_length,
            d.dj_max_stretch,
            d.dj_keep_gapless,
            d.dj_quick_cut
        ));
    }

    fn trigger_menu_click(&mut self) {
        self.outbound_cmds.push(r#"{"type":"click"}"#.to_string());
    }

    fn get_nsf_mute_mask(&self) -> u16 {
        get_nsf_channel_mute_mask()
    }

    fn set_nsf_mute_mask(&mut self, mask: u16) {
        set_nsf_channel_mute_mask(mask);
    }

    fn get_nsf_chip_flags(&self) -> Option<ChipFlags> {
        get_nsf_active_chip_flags()
    }

    fn get_nsf_endless_loop(&self) -> bool {
        get_nsf_endless_loop()
    }

    fn set_nsf_endless_loop(&mut self, enabled: bool) {
        set_nsf_endless_loop(enabled);
    }

    fn list_nsf_subtracks(&mut self, container_uri: &str) -> Vec<TrackItem> {
        self.visible_tracks_iter()
            .filter(|(_, t)| {
                Self::nsf_container_name_for_track(t)
                    .is_some_and(|cf| cf.eq_ignore_ascii_case(container_uri))
            })
            .map(|(_, t)| t.to_track_item())
            .collect()
    }

    fn list_soundfonts(&mut self) -> Vec<SoundFontEntry> {
        let mut out = vec![SoundFontEntry {
            name: "Default (Mobile_0100_base.sf2)".to_string(),
            path: None,
            active: self.active_soundfont_path.is_none(),
        }];
        for sf in &self.soundfonts {
            out.push(SoundFontEntry {
                name: sf.name.clone(),
                path: Some(sf.path.clone()),
                active: self.active_soundfont_path.as_deref() == Some(sf.path.as_str()),
            });
        }
        out
    }

    fn current_soundfont(&self) -> Option<String> {
        self.active_soundfont_path.clone()
    }

    fn apply_soundfont(&mut self, path: Option<&str>) -> Result<(), String> {
        match path {
            None => {
                clear_custom_soundfont();
                self.active_soundfont_path = None;
                Ok(())
            }
            Some(p) => {
                let sf = self
                    .soundfonts
                    .iter()
                    .find(|s| s.path == p)
                    .ok_or_else(|| "SoundFont not found".to_string())?;
                set_custom_soundfont_bytes(&sf.name, &sf.bytes)
                    .map_err(|_| "Invalid .sf2 file".to_string())?;
                self.active_soundfont_path = Some(sf.path.clone());
                Ok(())
            }
        }
    }

    fn get_resume_bookmark_ms(&self, uri: &str) -> Option<u32> {
        self.resume_bookmarks.get(uri).copied()
    }

    fn save_resume_bookmark_ms(&mut self, uri: &str, pos_ms: u32, _dur_ms: u32) {
        if !uri.is_empty() {
            self.resume_bookmarks.insert(uri.to_string(), pos_ms);
        }
    }

    fn audio_sink_kind(&self) -> AudioSinkKind {
        AudioSinkKind::SpeakerOrJack { jack_plugged: true }
    }

    fn load_last_browse_dir(&self) -> Option<(String, String)> {
        self.last_browse_dir.clone()
    }

    fn save_last_browse_dir(&mut self, dir: &str, selected_name: &str) {
        self.last_browse_dir = Some((dir.to_string(), selected_name.to_string()));
    }

    fn list_dir(&mut self, path: &str) -> Result<Vec<FsEntry>, String> {
        let norm = path.trim_end_matches('/');
        match norm {
            "/mnt/SDCARD" | "" => {
                let mut rows = vec![
                    FsEntry {
                        name: "Media".to_string(),
                        path: "/mnt/SDCARD/Media".to_string(),
                        kind: FsEntryKind::Dir,
                        size_bytes: 0,
                        icon_tag: "DIR".to_string(),
                        right_hint: None,
                    },
                    FsEntry {
                        name: "Playlists".to_string(),
                        path: "/mnt/SDCARD/Playlists".to_string(),
                        kind: FsEntryKind::Dir,
                        size_bytes: 0,
                        icon_tag: "DIR".to_string(),
                        right_hint: None,
                    },
                    FsEntry {
                        name: "Plugins".to_string(),
                        path: "@plugins_hub".to_string(),
                        kind: FsEntryKind::Dir,
                        size_bytes: 0,
                        icon_tag: "DIR".to_string(),
                        right_hint: None,
                    },
                ];
                if !self.soundfonts.is_empty() {
                    rows.push(FsEntry {
                        name: "SoundFonts".to_string(),
                        path: "/mnt/SDCARD/SoundFonts".to_string(),
                        kind: FsEntryKind::Dir,
                        size_bytes: 0,
                        icon_tag: "DIR".to_string(),
                        right_hint: None,
                    });
                }
                for b in &self.user_books {
                    rows.push(FsEntry {
                        name: b.file_name.clone(),
                        path: b.path.clone(),
                        kind: FsEntryKind::EbookOrText,
                        size_bytes: b.size_bytes,
                        icon_tag: b.icon_tag.clone(),
                        right_hint: Some(b.size_label.clone()),
                    });
                }
                rows.push(FsEntry {
                    name: "about.txt".to_string(),
                    path: "/tmp/uipod/about.txt".to_string(),
                    kind: FsEntryKind::EbookOrText,
                    size_bytes: 6144,
                    icon_tag: "TXT".to_string(),
                    right_hint: Some("6 KB".to_string()),
                });
                Ok(rows)
            }
            "/mnt/SDCARD/Media" => {
                let mut rows = vec![
                    FsEntry {
                        name: "Music".to_string(),
                        path: "/mnt/SDCARD/Media/Music".to_string(),
                        kind: FsEntryKind::Dir,
                        size_bytes: 0,
                        icon_tag: "DIR".to_string(),
                        right_hint: None,
                    },
                    FsEntry {
                        name: "Podcasts".to_string(),
                        path: "/mnt/SDCARD/Media/Podcasts".to_string(),
                        kind: FsEntryKind::Dir,
                        size_bytes: 0,
                        icon_tag: "DIR".to_string(),
                        right_hint: None,
                    },
                    FsEntry {
                        name: "Audiobooks".to_string(),
                        path: "/mnt/SDCARD/Media/Audiobooks".to_string(),
                        kind: FsEntryKind::Dir,
                        size_bytes: 0,
                        icon_tag: "DIR".to_string(),
                        right_hint: None,
                    },
                    FsEntry {
                        name: "Videos".to_string(),
                        path: "/mnt/SDCARD/Media/Videos".to_string(),
                        kind: FsEntryKind::Dir,
                        size_bytes: 0,
                        icon_tag: "DIR".to_string(),
                        right_hint: None,
                    },
                    FsEntry {
                        name: "TV".to_string(),
                        path: "/mnt/SDCARD/Media/TV".to_string(),
                        kind: FsEntryKind::Dir,
                        size_bytes: 0,
                        icon_tag: "DIR".to_string(),
                        right_hint: None,
                    },
                ];
                for b in &self.user_books {
                    rows.push(FsEntry {
                        name: b.file_name.clone(),
                        path: b.path.clone(),
                        kind: FsEntryKind::EbookOrText,
                        size_bytes: b.size_bytes,
                        icon_tag: b.icon_tag.clone(),
                        right_hint: Some(b.size_label.clone()),
                    });
                }
                rows.push(FsEntry {
                    name: "about.txt".to_string(),
                    path: "/tmp/uipod/about.txt".to_string(),
                    kind: FsEntryKind::EbookOrText,
                    size_bytes: 6144,
                    icon_tag: "TXT".to_string(),
                    right_hint: Some("6 KB".to_string()),
                });
                Ok(rows)
            }
            "/mnt/SDCARD/Playlists" => Ok(self
                .playlists
                .iter()
                .map(|pl| FsEntry {
                    name: format!("{}.m3u8", pl.name),
                    path: pl.id.clone(),
                    kind: FsEntryKind::Playlist,
                    size_bytes: 1024,
                    icon_tag: "M3U8".to_string(),
                    right_hint: Some(format!("{}", pl.uris.len())),
                })
                .collect()),
            "/mnt/SDCARD/SoundFonts" => Ok(self
                .soundfonts
                .iter()
                .map(|sf| FsEntry {
                    name: sf.name.clone(),
                    path: sf.path.clone(),
                    kind: FsEntryKind::SoundFont,
                    size_bytes: sf.bytes.len() as u64,
                    icon_tag: "SF2".to_string(),
                    right_hint: None,
                })
                .collect()),
            _ => {
                let mut out = Vec::new();
                let mut seen_nsf: Vec<String> = Vec::new();
                let visible: Vec<(usize, Track)> = self
                    .visible_tracks_iter()
                    .map(|(i, t)| (i, t.clone()))
                    .collect();
                for (_, t) in &visible {
                    if let Some(fname) = Self::nsf_container_name_for_track(t) {
                        if !seen_nsf.iter().any(|s| s.eq_ignore_ascii_case(&fname)) {
                            let music_count = visible
                                .iter()
                                .filter(|(_, cand)| {
                                    !cand.is_sfx
                                        && Self::nsf_container_name_for_track(cand)
                                            .is_some_and(|cf| cf.eq_ignore_ascii_case(&fname))
                                })
                                .count();
                            let disp_name = fname
                                .rsplit(['/', '\\'])
                                .next()
                                .unwrap_or(&fname)
                                .to_string();
                            seen_nsf.push(fname.clone());
                            out.push(FsEntry {
                                name: disp_name,
                                path: fname,
                                kind: FsEntryKind::NsfContainer,
                                size_bytes: 0,
                                icon_tag: "NSF".to_string(),
                                right_hint: Some(format!("[{music_count} ♪]")),
                            });
                        }
                    } else if !t.is_sfx {
                        out.push(FsEntry {
                            name: format!("{}.{}", t.title, t.codec.to_ascii_lowercase()),
                            path: t.canonical_uri(),
                            kind: FsEntryKind::Audio,
                            size_bytes: 0,
                            icon_tag: t.codec.clone(),
                            right_hint: Some(fmt_ms(t.duration_ms)),
                        });
                    }
                }
                for b in &self.user_books {
                    out.push(FsEntry {
                        name: b.file_name.clone(),
                        path: b.path.clone(),
                        kind: FsEntryKind::EbookOrText,
                        size_bytes: b.size_bytes,
                        icon_tag: b.icon_tag.clone(),
                        right_hint: Some(b.size_label.clone()),
                    });
                }
                out.push(FsEntry {
                    name: "about.txt".to_string(),
                    path: "/tmp/uipod/about.txt".to_string(),
                    kind: FsEntryKind::EbookOrText,
                    size_bytes: 6144,
                    icon_tag: "TXT".to_string(),
                    right_hint: Some("6 KB".to_string()),
                });
                Ok(out)
            }
        }
    }

    fn collect_folder_tracks(&mut self, _path: &str) -> Vec<TrackItem> {
        self.visible_tracks_iter()
            .filter(|(_, t)| !t.is_sfx)
            .map(|(_, t)| t.to_track_item())
            .collect()
    }

    fn rename_path(&mut self, path: &str, new_name: &str) -> Result<String, String> {
        if let Some(book) = self.user_books.iter_mut().find(|b| b.path == path) {
            book.file_name = new_name.to_string();
            book.path = format!("/mnt/SDCARD/Media/{new_name}");
            return Ok(book.path.clone());
        }
        for (i, t) in self.tracks.iter_mut().enumerate() {
            if !self.deleted_track_ids.contains(&i) && t.canonical_uri() == path {
                let clean = new_name
                    .rsplit_once('.')
                    .map(|(stem, _)| stem)
                    .unwrap_or(new_name);
                t.title = clean.to_string();
                let new_uri = format!(
                    "/mnt/SDCARD/Media/Music/{}.{}",
                    t.title,
                    t.codec.to_ascii_lowercase()
                );
                t.uri = Some(new_uri.clone());
                return Ok(new_uri);
            }
        }
        Err("Item is read-only in Web Simulator".to_string())
    }

    fn delete_path(&mut self, path: &str) -> Result<(), String> {
        if let Some(pos) = self.user_books.iter().position(|b| b.path == path) {
            self.user_books.remove(pos);
            return Ok(());
        }
        let matching_ids: Vec<usize> = self
            .visible_tracks_iter()
            .filter(|(_, t)| {
                t.canonical_uri() == path
                    || Self::nsf_container_name_for_track(t)
                        .is_some_and(|cf| cf.eq_ignore_ascii_case(path))
            })
            .map(|(i, _)| i)
            .collect();
        if !matching_ids.is_empty() {
            self.deleted_track_ids.extend(matching_ids);
            return Ok(());
        }
        Err("Item is read-only in Web Simulator".to_string())
    }

    fn library_artists(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        for (_, t) in self.visible_tracks_iter().filter(|(_, t)| !t.is_sfx) {
            if !out.contains(&t.artist) {
                out.push(t.artist.clone());
            }
        }
        out
    }

    fn library_albums(&mut self, artist_filter: Option<&str>) -> Vec<String> {
        let mut out = Vec::new();
        for (_, t) in self.visible_tracks_iter().filter(|(_, t)| !t.is_sfx) {
            if artist_filter.is_none_or(|a| t.artist == a) && !out.contains(&t.album) {
                out.push(t.album.clone());
            }
        }
        out
    }

    fn library_artist_albums(&mut self, artist: &str) -> Vec<ArtistAlbumItem> {
        let mut out: Vec<ArtistAlbumItem> = Vec::new();
        for (_, t) in self.visible_tracks_iter().filter(|(_, t)| !t.is_sfx && t.artist == artist) {
            if let Some(existing) = out.iter_mut().find(|a| a.title == t.album) {
                existing.track_count += 1;
            } else {
                out.push(ArtistAlbumItem {
                    title: t.album.clone(),
                    year: 0,
                    track_count: 1,
                });
            }
        }
        out
    }

    fn library_genres(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        for (_, t) in self.visible_tracks_iter().filter(|(_, t)| !t.is_sfx) {
            if !out.contains(&t.genre) {
                out.push(t.genre.clone());
            }
        }
        out
    }

    fn library_songs(&mut self, filter: &LibrarySongFilter) -> Vec<TrackItem> {
        self.visible_tracks_iter()
            .filter(|(_, t)| {
                !t.is_sfx
                    && filter.artist.as_ref().is_none_or(|a| &t.artist == a)
                    && filter.album.as_ref().is_none_or(|al| &t.album == al)
                    && filter.genre.as_ref().is_none_or(|g| &t.genre == g)
            })
            .map(|(_, t)| t.to_track_item())
            .collect()
    }

    fn list_library_folders(&self, kind: u8) -> Vec<String> {
        self.library_folders[(kind as usize).min(5)].clone()
    }

    fn add_library_folder(&mut self, kind: u8, path: Option<&str>) {
        let k = (kind as usize).min(5);
        let cand = match path {
            Some(p) => p.to_string(),
            None => {
                let base = DEFAULT_LIBRARY_ROOTS[k];
                if !self.library_folders[k].iter().any(|p| p == base) {
                    base.to_string()
                } else {
                    format!("{base}_{}", self.library_folders[k].len() + 1)
                }
            }
        };
        if !self.library_folders[k].iter().any(|p| p == &cand) {
            self.library_folders[k].push(cand);
            if k <= 2 {
                self.start_library_rescan();
            }
        }
    }

    fn remove_library_folder(&mut self, kind: u8, idx: usize) {
        let k = (kind as usize).min(5);
        if idx < self.library_folders[k].len() {
            self.library_folders[k].remove(idx);
        }
    }

    fn start_library_rescan(&mut self) {
        self.sim_task = Some(SimTask {
            kind: SimTaskKind::LibraryRescan,
            elapsed_sec: 0.0,
            duration_sec: 0.95,
        });
    }

    fn poll_background_task(&mut self) -> Option<BackgroundTaskStatus> {
        self.bg_events.pop_front()
    }

    fn list_playlists(&mut self) -> Vec<PlaylistSummary> {
        self.playlists
            .iter()
            .map(|pl| PlaylistSummary {
                id: pl.id.clone(),
                name: pl.name.clone(),
                track_count: pl.uris.len(),
                is_remote: false,
            })
            .collect()
    }

    fn playlist_tracks(&mut self, playlist_id: &str) -> Vec<TrackItem> {
        let Some(pl) = self.playlists.iter().find(|p| p.id == playlist_id) else {
            return Vec::new();
        };
        let uris = pl.uris.clone();
        let mut out = Vec::with_capacity(uris.len());
        for uri in uris {
            if let Some((_, t)) = self
                .visible_tracks_iter()
                .find(|(_, t)| t.canonical_uri() == uri)
            {
                out.push(t.to_track_item());
            }
        }
        out
    }

    fn create_playlist(&mut self, name: &str) -> Result<String, String> {
        let id = format!("pl:user_{}", self.next_playlist_seq);
        self.next_playlist_seq += 1;
        self.playlists.push(MemPlaylist {
            id: id.clone(),
            name: name.to_string(),
            uris: Vec::new(),
        });
        Ok(id)
    }

    fn add_track_to_playlist(
        &mut self,
        playlist_id: &str,
        track: &TrackItem,
    ) -> Result<(), String> {
        let pl = self
            .playlists
            .iter_mut()
            .find(|p| p.id == playlist_id)
            .ok_or_else(|| "Playlist not found".to_string())?;
        if !pl.uris.contains(&track.uri) {
            pl.uris.push(track.uri.clone());
        }
        Ok(())
    }

    fn remove_track_from_playlist(
        &mut self,
        playlist_id: &str,
        idx: usize,
    ) -> Result<(), String> {
        let pl = self
            .playlists
            .iter_mut()
            .find(|p| p.id == playlist_id)
            .ok_or_else(|| "Playlist not found".to_string())?;
        if idx < pl.uris.len() {
            pl.uris.remove(idx);
        }
        Ok(())
    }

    fn rename_playlist(&mut self, playlist_id: &str, new_name: &str) -> Result<(), String> {
        let pl = self
            .playlists
            .iter_mut()
            .find(|p| p.id == playlist_id)
            .ok_or_else(|| "Cannot rename playlist".to_string())?;
        pl.name = new_name.to_string();
        Ok(())
    }

    fn delete_playlist(&mut self, playlist_id: &str) -> Result<(), String> {
        let pos = self
            .playlists
            .iter()
            .position(|p| p.id == playlist_id)
            .ok_or_else(|| "Playlist not found".to_string())?;
        self.playlists.remove(pos);
        Ok(())
    }

    fn list_eq_presets(&mut self) -> Vec<EqPresetItem> {
        let mut out: Vec<EqPresetItem> = self
            .eq_presets
            .iter()
            .map(|(id, name, _, _)| EqPresetItem {
                id: id.clone(),
                name: name.clone(),
            })
            .collect();
        out.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
        out
    }

    fn load_eq_preset(&mut self, id: &str) -> Option<([EqBandSetting; 10], i16)> {
        self.eq_presets
            .iter()
            .find(|(pid, _, _, _)| pid == id)
            .map(|(_, _, bands, pre)| (*bands, *pre))
    }

    fn save_eq_preset(
        &mut self,
        name: &str,
        bands: &[EqBandSetting; 10],
        preamp_tenths: i16,
    ) -> Result<(), String> {
        let cleaned = uipod_core::sanitize_preset_stem(name);
        if cleaned.is_empty() {
            return Err("Preset name cannot be empty".to_string());
        }
        let id = format!("eq:{}", cleaned.to_ascii_lowercase());
        if let Some(existing) = self.eq_presets.iter_mut().find(|(pid, _, _, _)| pid == &id) {
            existing.1 = cleaned;
            existing.2 = *bands;
            existing.3 = preamp_tenths;
        } else {
            self.eq_presets
                .push((id, cleaned, *bands, preamp_tenths));
        }
        Ok(())
    }

    fn search_autoeq(&mut self, query: &str) -> Vec<uipod_core::AutoEqEntry> {
        uipod_core::search_autoeq_items(
            uipod_core::bundled_autoeq_items(),
            query,
            &self.active_autoeq_profile,
        )
    }

    fn apply_autoeq_entry(
        &mut self,
        id: &str,
    ) -> Result<([EqBandSetting; 10], i16, String), String> {
        let rel_dir = id.strip_prefix("remote:").unwrap_or(id).trim_matches('/');
        let (display_name, leaf_name) = uipod_core::bundled_autoeq_items()
            .iter()
            .find(|it| it.rel_encoded_dir == rel_dir)
            .map(|it| (it.display_name.clone(), it.leaf_name.clone()))
            .unwrap_or_else(|| {
                let raw_leaf = rel_dir.rsplit('/').next().unwrap_or(rel_dir);
                let dec = uipod_core::percent_decode(raw_leaf);
                (dec.clone(), dec)
            });
        if display_name.is_empty() {
            return Err("AutoEQ profile not found".to_string());
        }

        let (bands, preamp) = if let Some(&cached) = self.autoeq_curves.get(&display_name) {
            cached
        } else {
            let encoded_leaf = uipod_core::percent_encode_path_segment(&leaf_name);
            let esc_name = display_name.replace('\\', "\\\\").replace('"', "\\\"");
            self.outbound_cmds.push(format!(
                r#"{{"type":"fetchAutoeq","relDir":"{}","leaf":"{}","name":"{}"}}"#,
                rel_dir, encoded_leaf, esc_name
            ));
            let mut h: u32 = 2166136261;
            for &b in rel_dir.as_bytes() {
                h ^= b as u32;
                h = h.wrapping_mul(16777619);
            }
            let mut b_arr = uipod_core::DEFAULT_EQ_BANDS;
            let mut max_boost: i16 = 0;
            for (i, band) in b_arr.iter_mut().enumerate() {
                let mix = h.rotate_left((i as u32) * 3) ^ ((i as u32).wrapping_mul(0x9E37_79B9));
                let gain = ((mix % 91) as i16) - 45;
                band.gain_tenths_db = gain;
                if gain > max_boost {
                    max_boost = gain;
                }
            }
            (b_arr, (-max_boost - 5).clamp(-120, 0))
        };

        self.active_autoeq_profile = display_name.clone();
        self.save_eq_preset(&display_name, &bands, preamp)?;
        Ok((bands, preamp, display_name))
    }

    fn get_server_config(&self, is_jellyfin: bool) -> ServerConfig {
        if is_jellyfin {
            self.jellyfin_cfg.clone()
        } else {
            self.navidrome_cfg.clone()
        }
    }

    fn set_server_config(&mut self, is_jellyfin: bool, cfg: ServerConfig) {
        if is_jellyfin {
            self.jellyfin_cfg = cfg;
        } else {
            self.navidrome_cfg = cfg;
        }
    }

    fn sync_server(&mut self, is_jellyfin: bool) {
        self.sim_task = Some(SimTask {
            kind: SimTaskKind::ServerSync { is_jellyfin },
            elapsed_sec: 0.0,
            duration_sec: 0.9,
        });
    }

    fn list_movies(&mut self) -> Vec<VideoItem> {
        vec![VideoItem {
            id: "demo_video".to_string(),
            title: "Cyberia_2000_Reel_4x3.mp4".to_string(),
            uri: "/mnt/SDCARD/Media/Videos/Cyberia_2000_Reel_4x3.mp4".to_string(),
            duration_ms: 94_000,
            is_remote: false,
        }]
    }

    fn list_tv_shows(&mut self) -> Vec<TvShowItem> {
        if self.jellyfin_cfg.connected {
            vec![TvShowItem {
                id: "tv:cyberia".to_string(),
                title: "Cyberia Carrier".to_string(),
                season_count: 1,
            }]
        } else {
            Vec::new()
        }
    }

    fn list_tv_seasons(&mut self, _show_id: &str) -> Vec<TvSeasonItem> {
        vec![TvSeasonItem {
            id: "tv:cyberia:s1".to_string(),
            show_id: "tv:cyberia".to_string(),
            title: "Season 1".to_string(),
            episode_count: 1,
        }]
    }

    fn list_tv_episodes(&mut self, _season_id: &str) -> Vec<TvEpisodeItem> {
        vec![TvEpisodeItem {
            id: "tv:cyberia:s1e1".to_string(),
            season_id: "tv:cyberia:s1".to_string(),
            episode_number: 1,
            title: "Carrier Signal".to_string(),
            uri: "/mnt/SDCARD/Media/TV/Carrier_Signal.mp4".to_string(),
            duration_ms: 94_000,
        }]
    }

    fn video_start(&mut self, _uri: &str, _title: &str) -> Result<(), String> {
        self.video_active = true;
        self.video_paused = false;
        self.video_pos_ms = 0;
        self.video_dur_ms = 94_000;
        Ok(())
    }

    fn video_stop(&mut self) {
        self.video_active = false;
    }

    fn video_poll_state(&mut self, dt_sec: f32) -> VideoPlaybackState {
        if self.video_active && !self.video_paused && dt_sec > 0.0 {
            let step = ((dt_sec * 1000.0).round() as u32).max(1);
            self.video_pos_ms = (self.video_pos_ms + step) % self.video_dur_ms.max(1000);
        }
        let audio_track_label = match self.video_audio_idx {
            1 => "Track 2 (UK, FLAC)".to_string(),
            _ => "Track 1 (EN, AAC)".to_string(),
        };
        let subtitle_track_label = match self.video_sub_idx {
            1 => "SRT (en)".to_string(),
            2 => "SRT (uk)".to_string(),
            _ => String::new(),
        };
        VideoPlaybackState {
            active: self.video_active,
            paused: self.video_paused,
            finished: false,
            pos_ms: self.video_pos_ms,
            dur_ms: self.video_dur_ms,
            aspect_stretch: self.video_stretch,
            audio_track_label,
            subtitle_track_label,
            uses_hw_underlay: false,
        }
    }

    fn video_set_paused(&mut self, paused: bool) {
        self.video_paused = paused;
    }

    fn video_seek_ms(&mut self, pos_ms: u32) {
        self.video_pos_ms = pos_ms.min(self.video_dur_ms);
    }

    fn video_set_aspect_stretch(&mut self, stretch: bool) {
        self.video_stretch = stretch;
    }

    fn video_cycle_audio_track(&mut self, _dir: i8) {
        self.video_audio_idx = (self.video_audio_idx + 1) % 2;
    }

    fn video_cycle_subtitle_track(&mut self, dir: i8) {
        self.video_sub_idx = if dir < 0 {
            (self.video_sub_idx + 2) % 3
        } else {
            (self.video_sub_idx + 1) % 3
        };
    }

    fn video_current_subtitle_line(&self, _uk: bool) -> Option<String> {
        match self.video_sub_idx {
            1 => Some("Signal acquired on the Cyberia carrier.".to_string()),
            2 => Some("Сигнал із мережі Cyberia прийнято.".to_string()),
            _ => None,
        }
    }

    fn list_downloads(&mut self) -> (u32, u32, Vec<DownloadRow>) {
        let total = self.downloads.len() as u32;
        let done = self
            .downloads
            .iter()
            .filter(|d| matches!(d.state, uipod_core::DownloadItemState::Done))
            .count() as u32;
        (done, total, self.downloads.clone())
    }

    fn cancel_download(&mut self, idx: usize) {
        if idx < self.downloads.len() {
            self.downloads.remove(idx);
        }
    }

    fn clear_finished_downloads(&mut self) {
        self.downloads
            .retain(|d| !matches!(d.state, uipod_core::DownloadItemState::Done));
    }

    fn offline_pin_batch(&mut self, items: &[(String, String)]) -> usize {
        let mut added = 0usize;
        for (uri, title) in items {
            if self.downloads.iter().any(|d| d.id == *uri) {
                continue;
            }
            let state = if self
                .downloads
                .iter()
                .any(|d| matches!(d.state, uipod_core::DownloadItemState::Downloading { .. }))
            {
                uipod_core::DownloadItemState::Queued
            } else {
                uipod_core::DownloadItemState::Downloading { pct: 25 }
            };
            self.downloads.push(DownloadRow {
                id: uri.clone(),
                title: title.clone(),
                state,
            });
            added += 1;
        }
        added
    }

    fn offline_download_progress(&self) -> Option<(u32, u32)> {
        let active_or_queued = self.downloads.iter().any(|d| {
            matches!(
                d.state,
                uipod_core::DownloadItemState::Downloading { .. }
                    | uipod_core::DownloadItemState::Queued
            )
        });
        if !active_or_queued {
            return None;
        }
        let total = self.downloads.len() as u32;
        let done = self
            .downloads
            .iter()
            .filter(|d| matches!(d.state, uipod_core::DownloadItemState::Done))
            .count() as u32;
        Some((done, total))
    }

    fn cancel_all_downloads(&mut self) -> usize {
        let before = self.downloads.len();
        self.downloads.retain(|d| {
            !matches!(
                d.state,
                uipod_core::DownloadItemState::Downloading { .. }
                    | uipod_core::DownloadItemState::Queued
            )
        });
        before.saturating_sub(self.downloads.len())
    }

    fn remove_offline_copy(&mut self, uri: &str) -> bool {
        let before = self.downloads.len();
        self.downloads.retain(|d| d.id != uri);
        self.downloads.len() < before
    }

    fn lastfm_state(&self) -> LastFmState {
        LastFmState {
            enabled: self.lfm_enabled,
            now_playing: true,
            scrobble_streaming: self.lfm_streaming,
            username: self.lfm_username.clone(),
            api_key: self.lfm_api_key.clone(),
            api_key_set: !self.lfm_api_key.is_empty(),
            api_secret_set: !self.lfm_api_secret.is_empty(),
            pending_count: self.lfm_cached_scrobbles,
            qr_matrix: None,
            qr_url: Some("last.fm/api/auth".to_string()),
        }
    }

    fn set_lastfm_enabled(&mut self, enabled: bool) {
        self.lfm_enabled = enabled;
    }

    fn set_lastfm_scrobble_streaming(&mut self, enabled: bool) {
        self.lfm_streaming = enabled;
    }

    fn set_lastfm_api_credentials(&mut self, api_key: &str, api_secret: &str) {
        self.lfm_api_key = api_key.to_string();
        if !api_secret.is_empty() {
            self.lfm_api_secret = api_secret.to_string();
        }
    }

    fn login_lastfm_password(&mut self, username: &str, _password: &str) -> Result<(), String> {
        self.lfm_username = username.to_string();
        Ok(())
    }

    fn sync_lastfm_queue(&mut self) {
        self.sim_task = Some(SimTask {
            kind: SimTaskKind::ScrobbleSync { is_lb: false },
            elapsed_sec: 0.0,
            duration_sec: 0.75,
        });
    }

    fn clear_lastfm_queue(&mut self) {
        self.lfm_cached_scrobbles = 0;
    }

    fn sign_out_lastfm(&mut self) {
        self.lfm_username.clear();
        self.lfm_api_key.clear();
        self.lfm_api_secret.clear();
    }

    fn listenbrainz_state(&self) -> ListenBrainzState {
        let tok = self.lb_user_token.trim();
        let chars: Vec<char> = tok.chars().collect();
        let preview = if chars.is_empty() {
            String::new()
        } else if chars.len() <= 8 {
            "••••••••".to_string()
        } else {
            let head: String = chars[..4].iter().collect();
            let tail: String = chars[chars.len() - 4..].iter().collect();
            format!("{head}…{tail}")
        };
        ListenBrainzState {
            enabled: self.lb_enabled,
            now_playing: self.lb_now_playing,
            scrobble_streaming: self.lb_streaming,
            username: String::new(),
            token_preview: preview,
            token_set: !tok.is_empty(),
            api_url: self.lb_api_url.clone(),
            pending_count: self.lb_cached_scrobbles,
        }
    }

    fn set_listenbrainz_enabled(&mut self, enabled: bool) {
        self.lb_enabled = enabled;
    }

    fn set_listenbrainz_now_playing(&mut self, enabled: bool) {
        self.lb_now_playing = enabled;
    }

    fn set_listenbrainz_scrobble_streaming(&mut self, enabled: bool) {
        self.lb_streaming = enabled;
    }

    fn set_listenbrainz_token(&mut self, token: &str) {
        self.lb_user_token = token.to_string();
    }

    fn set_listenbrainz_url(&mut self, url: &str) {
        self.lb_api_url = url.to_string();
    }

    fn sync_listenbrainz_queue(&mut self) {
        self.sim_task = Some(SimTask {
            kind: SimTaskKind::ScrobbleSync { is_lb: true },
            elapsed_sec: 0.0,
            duration_sec: 0.75,
        });
    }

    fn clear_listenbrainz_queue(&mut self) {
        self.lb_cached_scrobbles = 0;
    }

    fn sign_out_listenbrainz(&mut self) {
        self.lb_user_token.clear();
    }

    fn list_plugins_by_category(&mut self, cat: u8) -> Vec<PluginListEntry> {
        match cat {
            0 => vec![
                PluginListEntry {
                    id: "beat_stack".into(),
                    name_en: "Beat Stack".into(),
                    name_uk: "Біт Стек".into(),
                    category: 0,
                    is_builtin_viz_demo: false,
                },
                PluginListEntry {
                    id: "music_quiz".into(),
                    name_en: "Music Quiz".into(),
                    name_uk: "Вгадай мелодію".into(),
                    category: 0,
                    is_builtin_viz_demo: false,
                },
                PluginListEntry {
                    id: "sound_racer".into(),
                    name_en: "Sound Racer".into(),
                    name_uk: "Sound Racer".into(),
                    category: 0,
                    is_builtin_viz_demo: false,
                },
                PluginListEntry {
                    id: "tetris".into(),
                    name_en: "Tetris".into(),
                    name_uk: "Тетріс".into(),
                    category: 0,
                    is_builtin_viz_demo: false,
                },
                PluginListEntry {
                    id: "snake".into(),
                    name_en: "Snake".into(),
                    name_uk: "Змійка".into(),
                    category: 0,
                    is_builtin_viz_demo: false,
                },
                PluginListEntry {
                    id: "2048".into(),
                    name_en: "2048".into(),
                    name_uk: "2048".into(),
                    category: 0,
                    is_builtin_viz_demo: false,
                },
                PluginListEntry {
                    id: "brick_breaker".into(),
                    name_en: "Brick Breaker".into(),
                    name_uk: "Арканоїд".into(),
                    category: 0,
                    is_builtin_viz_demo: false,
                },
                PluginListEntry {
                    id: "solitaire".into(),
                    name_en: "Solitaire".into(),
                    name_uk: "Пасьянс".into(),
                    category: 0,
                    is_builtin_viz_demo: false,
                },
                PluginListEntry {
                    id: "chess".into(),
                    name_en: "Chess".into(),
                    name_uk: "Шахи".into(),
                    category: 0,
                    is_builtin_viz_demo: false,
                },
                PluginListEntry {
                    id: "sudoku".into(),
                    name_en: "Sudoku".into(),
                    name_uk: "Судоку".into(),
                    category: 0,
                    is_builtin_viz_demo: false,
                },
                PluginListEntry {
                    id: "nonogram".into(),
                    name_en: "Nonograms".into(),
                    name_uk: "Нонограми".into(),
                    category: 0,
                    is_builtin_viz_demo: false,
                },
                PluginListEntry {
                    id: "mahjong".into(),
                    name_en: "Mahjong".into(),
                    name_uk: "Маджонг".into(),
                    category: 0,
                    is_builtin_viz_demo: false,
                },
            ],
            1 => vec![
                PluginListEntry {
                    id: "dj_mixer".into(),
                    name_en: "DJ Mixer".into(),
                    name_uk: "DJ Мікшер".into(),
                    category: 1,
                    is_builtin_viz_demo: false,
                },
                PluginListEntry {
                    id: "stopwatch".into(),
                    name_en: "Stopwatch".into(),
                    name_uk: "Секундомір".into(),
                    category: 1,
                    is_builtin_viz_demo: false,
                },
            ],
            2 => vec![PluginListEntry {
                id: "lcd_plasma".into(),
                name_en: "LCD Plasma".into(),
                name_uk: "LCD Плазма".into(),
                category: 2,
                is_builtin_viz_demo: true,
            }],
            _ => vec![PluginListEntry {
                id: "text_viewer".into(),
                name_en: "Text Viewer".into(),
                name_uk: "Переглядач тексту".into(),
                category: 3,
                is_builtin_viz_demo: false,
            }],
        }
    }

    fn rescan_plugins(&mut self) -> usize {
        17
    }

    fn wasm_plugin_launch(
        &mut self,
        plugin_id: &str,
        open_path: Option<&str>,
        uk: bool,
    ) -> bool {
        self.sync_reader_persistence();
        self.help_overlay = None;
        if let Some(p) = open_path {
            if let Some(book_idx) = self.user_books.iter().position(|b| b.path == p) {
                if let Some(pl) = self.launch_user_book_by_idx(book_idx, uk) {
                    self.active_plugin = Some(pl);
                    return true;
                }
            }
            return self.wasm_plugin_launch_about(uk);
        }

        let pid = match plugin_id {
            "beat_stack" => PluginId::BeatStack,
            "music_quiz" => PluginId::MusicQuiz,
            "sound_racer" => PluginId::SoundRacer,
            "tetris" => PluginId::Tetris,
            "snake" => PluginId::Snake,
            "2048" => PluginId::Game2048,
            "brick_breaker" => PluginId::BrickBreaker,
            "solitaire" => PluginId::Solitaire,
            "chess" => PluginId::Chess,
            "sudoku" => PluginId::Sudoku,
            "nonogram" => PluginId::Nonogram,
            "mahjong" => PluginId::Mahjong,
            "stopwatch" => PluginId::Stopwatch,
            "dj_mixer" => PluginId::DjMixer,
            "text_viewer" | "about" => return self.wasm_plugin_launch_about(uk),
            _ => return false,
        };
        if let Some((save_key, p_id)) = match pid {
            PluginId::Solitaire => Some(("solitaire", pid)),
            PluginId::Chess => Some(("chess", pid)),
            PluginId::Sudoku => Some(("sudoku", pid)),
            PluginId::Nonogram => Some(("nonogram", pid)),
            PluginId::Mahjong => Some(("mahjong", pid)),
            _ => None,
        } {
            let seed = (self.pos_ms as u64).wrapping_mul(0x9E37_79B9) ^ 0xCAFE_1234;
            let saved = self.plugin_saves.get(save_key).map(Vec::as_slice);
            if let Some(pl) = ActivePlugin::launch_puzzle(p_id, saved, seed) {
                self.active_plugin = Some(pl);
                return true;
            }
        }
        if pid == PluginId::MusicQuiz {
            self.pre_quiz_snapshot = Some(WasmPreQuizSnapshot {
                queue: self.active_queue.clone(),
                queue_idx: self.active_queue_idx,
                queue_context: self.active_queue_context.clone(),
                current_track: self.current_track,
                pos_ms: self.pos_ms,
                dur_ms: self.dur_ms,
                was_playing: self.audio_playing,
                has_resumable: self.has_resumable,
                mutated_by_preview: false,
            });
            let (q_pool, lib_pool) = self.wasm_quiz_sources();
            self.active_plugin = Some(ActivePlugin::launch_music_quiz(&q_pool, &lib_pool));
            return true;
        }
        let pool = self.track_quiz_pool();
        self.active_plugin = Some(ActivePlugin::launch(pid, &pool, self.pos_ms));
        true
    }

    fn wasm_plugin_launch_about(&mut self, uk: bool) -> bool {
        self.sync_reader_persistence();
        self.help_overlay = None;
        let key = uipod_ebook::fnv1a_book_key("/tmp/uipod/about.txt");
        let saved = self.reader_bookmarks.get(&key).copied().unwrap_or(0);
        self.active_plugin = Some(ActivePlugin::TextViewer(
            crate::plugins::TextViewerApp::new_about(self.reader_prefs, saved, uk),
        ));
        true
    }

    fn wasm_plugin_is_active(&self) -> bool {
        self.active_plugin.is_some()
    }

    fn wasm_plugin_is_music_quiz(&self) -> bool {
        matches!(self.active_plugin, Some(ActivePlugin::MusicQuiz(_)))
    }

    fn wasm_plugin_captures_b_button(&self) -> bool {
        self.help_overlay.is_some()
            || self
                .active_plugin
                .as_ref()
                .is_some_and(ActivePlugin::captures_b_button)
    }

    fn wasm_plugin_open_context_menu(&mut self) -> bool {
        if let Some(ref mut help_tv) = self.help_overlay {
            if help_tv.is_reading_body() {
                return help_tv.open_options_menu();
            }
            return false;
        }
        if let Some(ActivePlugin::TextViewer(ref mut tv)) = self.active_plugin {
            if tv.is_reading_body() {
                return tv.open_options_menu();
            }
        }
        false
    }

    fn wasm_plugin_title(&self, uk: bool) -> String {
        if let Some(ref help_tv) = self.help_overlay {
            return help_tv.title(uk);
        }
        self.active_plugin
            .as_ref()
            .map(|pl| pl.title(uk))
            .unwrap_or_default()
    }

    fn wasm_plugin_update(
        &mut self,
        dt_sec: f32,
        pressed: u32,
        held: u32,
        pcm_interleaved: &[i16],
        sample_rate: u32,
        uk: bool,
    ) -> InProcessPluginStep {
        if let Some(ref mut help_tv) = self.help_overlay {
            let help_act = help_tv.update_help_overlay(dt_sec, pressed, held, uk);
            self.sync_reader_persistence();
            return match help_act {
                PluginAction::Exit => {
                    self.help_overlay = None;
                    InProcessPluginStep::Click
                }
                PluginAction::Click => InProcessPluginStep::Click,
                PluginAction::TogglePlayPause => {
                    let next = !self.audio_playing;
                    self.set_playing(next);
                    InProcessPluginStep::Click
                }
                PluginAction::NextTrack => {
                    let next = (self.current_track + 1) % self.tracks.len().max(1);
                    self.emit_play_index_at(next, 0);
                    if let Some(t) = self.tracks.get(next) {
                        InProcessPluginStep::Toast(format!("» {} — {}", t.artist, t.title))
                    } else {
                        InProcessPluginStep::Continue
                    }
                }
                PluginAction::PrevTrack => {
                    let prev = (self.current_track + self.tracks.len().saturating_sub(1))
                        % self.tracks.len().max(1);
                    self.emit_play_index_at(prev, 0);
                    if let Some(t) = self.tracks.get(prev) {
                        InProcessPluginStep::Toast(format!("« {} — {}", t.artist, t.title))
                    } else {
                        InProcessPluginStep::Continue
                    }
                }
                _ => InProcessPluginStep::Continue,
            };
        }

        let cur_title = self
            .tracks
            .get(self.current_track)
            .map(|t| format!("{} — {}", t.artist, t.title))
            .unwrap_or_default();
        let audio_snap = AudioSnapshot {
            playing: self.audio_playing,
            track_title: &cur_title,
            pos_ms: self.pos_ms,
            dur_ms: self.dur_ms,
            sample_rate,
        };
        let act = if let Some(ref mut pl) = self.active_plugin {
            pl.update(dt_sec, pressed, held, pcm_interleaved, audio_snap, uk)
        } else {
            return InProcessPluginStep::Exit;
        };
        self.sync_reader_persistence();

        match act {
            PluginAction::Exit => {
                self.save_active_puzzle_if_any(true);
                self.help_overlay = None;
                self.active_plugin = None;
                self.restore_pre_quiz_snapshot_if_any();
                InProcessPluginStep::Exit
            }
            PluginAction::OpenHelp { title, body } => {
                self.help_overlay = Some(Box::new(
                    crate::plugins::TextViewerApp::new_help_markdown(
                        title,
                        body,
                        self.reader_prefs,
                        uk,
                    ),
                ));
                InProcessPluginStep::Click
            }
            PluginAction::Click => {
                self.save_active_puzzle_if_any(false);
                InProcessPluginStep::Click
            }
            PluginAction::PlayTrackAt(idx, pos_ms) => {
                if let Some(ref mut snap) = self.pre_quiz_snapshot {
                    snap.mutated_by_preview = true;
                }
                self.emit_play_index_at(idx, pos_ms);
                InProcessPluginStep::Continue
            }
            PluginAction::SeekMs(pos_ms) => {
                self.set_playing(true);
                self.seek_ms(pos_ms);
                InProcessPluginStep::Continue
            }
            PluginAction::EnsurePlaying => {
                if !self.audio_playing {
                    self.set_playing(true);
                }
                InProcessPluginStep::Continue
            }
            PluginAction::TogglePlayPause => {
                let next = !self.audio_playing;
                self.set_playing(next);
                InProcessPluginStep::Click
            }
            PluginAction::SetPlaying(play) => {
                self.set_playing(play);
                InProcessPluginStep::Continue
            }
            PluginAction::NextTrack => {
                let next = (self.current_track + 1) % self.tracks.len().max(1);
                self.emit_play_index_at(next, 0);
                if let Some(t) = self.tracks.get(next) {
                    InProcessPluginStep::Toast(format!("» {} — {}", t.artist, t.title))
                } else {
                    InProcessPluginStep::Continue
                }
            }
            PluginAction::PrevTrack => {
                let prev = (self.current_track + self.tracks.len().saturating_sub(1))
                    % self.tracks.len().max(1);
                self.emit_play_index_at(prev, 0);
                if let Some(t) = self.tracks.get(prev) {
                    InProcessPluginStep::Toast(format!("« {} — {}", t.artist, t.title))
                } else {
                    InProcessPluginStep::Continue
                }
            }
            PluginAction::ManualDjAcquire => {
                let cur = self.current_track.min(self.tracks.len().saturating_sub(1));
                let nxt = if self.tracks.len() > 1 {
                    (cur + 1) % self.tracks.len()
                } else {
                    cur
                };
                if let Some(ActivePlugin::DjMixer(ref mut d)) = self.active_plugin {
                    d.deck_track_indices = [cur, nxt];
                }
                self.outbound_cmds.push(format!(
                    r#"{{"type":"manualDjAcquire","trackA":{},"posAMs":{},"playingA":{},"trackB":{}}}"#,
                    cur, self.pos_ms, self.audio_playing, nxt
                ));
                InProcessPluginStep::Continue
            }
            PluginAction::ManualDjLoadDeck(deck, idx) => {
                self.outbound_cmds.push(format!(
                    r#"{{"type":"manualDjLoadDeck","deck":{},"trackIndex":{}}}"#,
                    deck, idx
                ));
                InProcessPluginStep::Continue
            }
            PluginAction::ManualDjWake => {
                self.outbound_cmds
                    .push(r#"{"type":"manualDjWake"}"#.to_string());
                InProcessPluginStep::Continue
            }
            PluginAction::ManualDjExit {
                track_idx,
                pos_ms,
                playing,
            } => {
                self.current_track = track_idx.min(self.tracks.len().saturating_sub(1));
                self.pos_ms = pos_ms;
                self.dur_ms = self
                    .tracks
                    .get(self.current_track)
                    .map(|t| t.duration_ms)
                    .unwrap_or(self.dur_ms);
                self.audio_playing = playing;
                self.has_resumable = true;
                self.outbound_cmds.push(format!(
                    r#"{{"type":"manualDjRelease","trackIndex":{},"posMs":{},"playing":{}}}"#,
                    self.current_track, pos_ms, playing
                ));
                self.help_overlay = None;
                self.active_plugin = None;
                InProcessPluginStep::Exit
            }
            PluginAction::Continue => InProcessPluginStep::Continue,
        }
    }

    fn wasm_plugin_render(
        &mut self,
        ui: &mut UiEngine,
        theme: ThemeColors,
        header: &HeaderState<'_>,
        uk: bool,
        win_w: u32,
        win_h: u32,
    ) {
        if let Some(ref mut help_tv) = self.help_overlay {
            help_tv.render_with_splash(ui, theme, header, uk, win_w, win_h);
            return;
        }
        if let Some(ref mut pl) = self.active_plugin {
            pl.render(ui, theme, header, uk, win_w, win_h);
        }
    }

    fn wasm_plugin_force_close(&mut self) {
        self.help_overlay = None;
        self.sync_reader_persistence();
        self.save_active_puzzle_if_any(true);
        if let Some(ActivePlugin::DjMixer(ref d)) = self.active_plugin {
            let (t_idx, p_ms, play) = d.promoted_exit_state();
            crate::plugins::with_wasm_manual_dj(|c| c.reset_session());
            self.current_track = t_idx.min(self.tracks.len().saturating_sub(1));
            self.pos_ms = p_ms;
            self.audio_playing = play;
            self.has_resumable = true;
            self.outbound_cmds.push(format!(
                r#"{{"type":"manualDjRelease","trackIndex":{},"posMs":{},"playing":{}}}"#,
                self.current_track, p_ms, play
            ));
        }
        self.active_plugin = None;
        self.restore_pre_quiz_snapshot_if_any();
    }

    fn cpu_freq_khz(&self) -> i32 {
        self.cpu_freq_khz
    }

    fn set_cpu_freq_khz(&mut self, khz: i32) {
        self.cpu_freq_khz = khz;
    }

    fn charge_limit_pct(&self) -> Option<u8> {
        Some(self.charge_limit_pct)
    }

    fn cycle_charge_limit(&mut self, dir: i8) {
        let d = if dir < 0 { -5i32 } else { 5i32 };
        self.charge_limit_pct = (self.charge_limit_pct as i32 + d).clamp(75, 100) as u8;
    }

    fn arm_sleep_timer_min(&mut self, minutes: u16) {
        self.sleep_timer_rem_sec = (minutes > 0).then(|| (minutes as f32) * 60.0);
    }

    fn remaining_sleep_timer_sec(&self) -> Option<u32> {
        self.sleep_timer_rem_sec.map(|s| s.ceil().max(1.0) as u32)
    }
}
