//! `PlatformHost` trait and shared domain DTOs for `SdlNativeHost` (`Linux` / `Android`)
//! and `WasmHost` (`WebAssembly` + `Web Audio` + `WebGL2`).
//!
//! Passed as `&mut impl PlatformHost` / `&mut dyn PlatformHost` alongside `&mut UiEngine`
//! and `&mut VizEngine` in `UIPodApp` methods so there are zero self-borrows or `RefCell` hacks.

use std::sync::Arc;
use uipod_nsf::{ApuFrameTelemetry, ChannelDescriptor, ChipFlags};
use uipod_ui::{HeaderSourceIcon, HeaderState, ThemeColors, UiEngine};

use crate::autoeq::{bundled_autoeq_items, percent_decode, search_autoeq_items};
use crate::chapters::ChapterTrack;
use crate::config::{EqBandSetting, UipodSettings, DEFAULT_EQ_BANDS};

/// Canonical hardware button bitmasks shared by `UIPodApp`, `WasmHost` (`0x4000` for `MENU`),
/// and `SdlNativeHost` (`normalize_buttons` transparently folds `0x0001_0000` into `MENU`).
pub mod btn {
    pub const A: u32 = 0x0001;
    pub const B: u32 = 0x0002;
    pub const X: u32 = 0x0004;
    pub const Y: u32 = 0x0008;
    pub const UP: u32 = 0x0010;
    pub const DOWN: u32 = 0x0020;
    pub const LEFT: u32 = 0x0040;
    pub const RIGHT: u32 = 0x0080;
    pub const START: u32 = 0x0100;
    pub const SELECT: u32 = 0x0200;
    pub const L1: u32 = 0x0400;
    pub const R1: u32 = 0x0800;
    pub const L2: u32 = 0x1000;
    pub const R2: u32 = 0x2000;
    /// Canonical `MENU` bitmask used by `web/src/main.ts` and `UIPodApp`.
    pub const MENU: u32 = 0x4000;
    /// Alternate `uipod_plugin_sdk::btn::MENU` bitmask (`0x0001_0000`), automatically folded into `MENU`.
    pub const SDK_MENU: u32 = 0x0001_0000;

    // Aliases matching `uipod_plugin_sdk::btn`
    pub const L: u32 = L1;
    pub const R: u32 = R1;

    #[inline]
    pub const fn normalize_buttons(mask: u32) -> u32 {
        if (mask & SDK_MENU) != 0 {
            (mask & !SDK_MENU) | MENU
        } else {
            mask
        }
    }
}

/// Modal lifecycle action emitted by `UIPodApp` for the outer native/host event loop to execute.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum HostModalRequest {
    #[default]
    None,
    LaunchNativePlugin {
        plugin_id: String,
        open_path: Option<String>,
    },
    OpenFileWithViewer {
        file_path: String,
    },
    MinimizeToBackground,
    QuitApp {
        poweroff: bool,
    },
}

/// Active library/browsing source shown in `Header -> Group 3`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MediaSource {
    #[default]
    Local,
    Navidrome,
    Jellyfin,
}

impl MediaSource {
    #[inline]
    pub const fn header_icon(self) -> HeaderSourceIcon {
        match self {
            Self::Local => HeaderSourceIcon::MicroSd,
            Self::Navidrome => HeaderSourceIcon::Navidrome,
            Self::Jellyfin => HeaderSourceIcon::Jellyfin,
        }
    }
}

/// Active physical audio output sink reported in `Settings -> Sound -> Output`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioSinkKind {
    SpeakerOrJack { jack_plugged: bool },
    Bluetooth,
    UsbDac,
}

impl Default for AudioSinkKind {
    fn default() -> Self {
        Self::SpeakerOrJack { jack_plugged: true }
    }
}

/// Unified track descriptor across Local SQLite/Filesystem, `.nsf` subtracks, Navidrome, and Jellyfin.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TrackItem {
    pub id: String,
    pub uri: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub genre: String,
    pub codec: String,
    pub bitdepth: String,
    pub samplerate: String,
    pub duration_ms: u32,
    pub track_num: u32,
    pub disc_num: u32,
    pub is_nsf: bool,
    pub nsf_subtrack: Option<u16>,
    pub nsf_is_sfx: bool,
    pub nsf_chip_flags: u8,
    pub nsf_loop_ms: Option<u32>,
    pub is_remote: bool,
    pub is_cached: bool,
}

/// Real-time 60 FPS playback, DSP, Smart DJ, chapter, and NSF APU telemetry snapshot.
#[derive(Debug, Clone, Default)]
pub struct AudioTelemetry {
    pub playing: bool,
    pub paused: bool,
    pub is_buffering: bool,
    pub pos_ms: u32,
    pub dur_ms: u32,
    pub seek_gen: u32,
    pub queue_index: usize,
    pub queue_len: usize,
    pub codec: String,
    pub bitdepth: String,
    pub bitrate_kbps: u32,
    pub sample_rate_hz: u32,
    pub samplerate_label: String,
    pub current_uri: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    /// Optional `256 * 256 * 3` RGB24 cover buffer (host may also provide raw `(w, h, &[u8])` via `get_current_album_art_rgb`).
    pub album_art_rgb: Option<Arc<[u8]>>,
    pub is_nsf: bool,
    pub nsf_chip_flags: u8,
    pub nsf_loop_ms: Option<u32>,
    pub dj_status_pill: Option<String>,
    pub dj_progress: f32,
    pub dj_bass_swap_flash: bool,
    pub nsf_apu: Option<ApuFrameTelemetry>,
    pub active_chapter_idx: Option<usize>,
    pub chapter_title: Option<String>,
}

/// `.sf2` SoundFont option listed in `SoundFontPicker`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoundFontEntry {
    pub name: String,
    /// `None` selects the bundled default `Mobile_0100_base.sf2`; `Some(path)` selects an `.sf2` file.
    pub path: Option<String>,
    pub active: bool,
}

/// Semantic entry classification in `Browse` (`File Manager`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsEntryKind {
    Dir,
    Audio,
    Video,
    NsfContainer,
    Playlist,
    EbookOrText,
    Plugin,
    SoundFont,
    /// Non-playable companion sample/ROM bank (e.g. `.gsflib` referenced by sibling `.minigsf` tracks).
    CompanionBank,
    Other,
}

/// Single directory or file row returned by `PlatformHost::list_dir`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsEntry {
    pub name: String,
    pub path: String,
    pub kind: FsEntryKind,
    pub size_bytes: u64,
    /// Optional file-type badge tag (`"FLAC"`, `"NSF"`, `"EPUB"`, `"PLG"`, etc.).
    pub icon_tag: String,
    /// Optional preformatted right-hand label (`"[12 ♪]"`, `"3:42"`, `"1.4 MB"`).
    pub right_hint: Option<String>,
}

impl FsEntry {
    pub fn format_size_label(&self) -> String {
        if let Some(ref h) = self.right_hint {
            return h.clone();
        }
        if self.kind == FsEntryKind::Dir || self.size_bytes == 0 {
            return String::new();
        }
        if self.size_bytes >= 1024 * 1024 {
            format!("{:.1} MB", (self.size_bytes as f32) / (1024.0 * 1024.0))
        } else {
            format!("{} KB", ((self.size_bytes.max(1024) + 512) / 1024))
        }
    }
}

/// Album entry for a specific artist in `Library -> Artists -> ArtistAlbums`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ArtistAlbumItem {
    pub title: String,
    pub year: i16,
    pub track_count: u32,
}

/// Filter criteria for `PlatformHost::library_songs`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LibrarySongFilter {
    pub artist: Option<String>,
    pub album: Option<String>,
    pub genre: Option<String>,
}

/// Progress/completion update polled from background tasks (`library_rescan`, `sync_server`, `scrobble_sync`, `autoeq`).
#[derive(Debug, Clone)]
pub struct BackgroundTaskStatus {
    pub id: String,
    pub title: String,
    pub detail: String,
    /// `Some(0.0..=1.0)` for determinate progress bar; `None` for indeterminate task card.
    pub progress: Option<f32>,
    pub finished: bool,
    pub completion_toast: Option<String>,
}

/// Summary row in `Main -> Playlists` (`.m3u8` + server playlists).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistSummary {
    pub id: String,
    pub name: String,
    pub track_count: usize,
    pub is_remote: bool,
}

/// Local `eqs/*.cfg` preset entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EqPresetItem {
    pub id: String,
    pub name: String,
}

/// Bundled, downloaded, or live GitHub AutoEQ headphone entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoEqEntry {
    pub id: String,
    pub name: String,
    pub source: String,
    pub active: bool,
}

/// Navidrome or Jellyfin server configuration & connection status.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ServerConfig {
    pub url: String,
    pub username: String,
    pub password: String,
    /// `0 = Original, 1 = 320 kbps, 2 = 192 kbps, 3 = 128 kbps`
    pub audio_quality: u8,
    /// `0 = Original, 1 = 720p, 2 = 480p`
    pub video_quality: u8,
    pub allow_self_signed: bool,
    pub connected: bool,
    pub track_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoItem {
    pub id: String,
    pub title: String,
    pub uri: String,
    pub duration_ms: u32,
    pub is_remote: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TvShowItem {
    pub id: String,
    pub title: String,
    pub season_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TvSeasonItem {
    pub id: String,
    pub show_id: String,
    pub title: String,
    pub episode_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TvEpisodeItem {
    pub id: String,
    pub season_id: String,
    pub episode_number: u32,
    pub title: String,
    pub uri: String,
    pub duration_ms: u32,
}

/// Live state of hardware (`FFmpeg` / `MediaCodec`) or simulated (`WASM`) video playback.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VideoPlaybackState {
    pub active: bool,
    pub paused: bool,
    pub finished: bool,
    pub pos_ms: u32,
    pub dur_ms: u32,
    pub aspect_stretch: bool,
    pub audio_track_label: String,
    pub subtitle_track_label: String,
    pub uses_hw_underlay: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadItemState {
    Queued,
    Downloading { pct: u8 },
    Done,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadRow {
    pub id: String,
    pub title: String,
    pub state: DownloadItemState,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LastFmState {
    pub enabled: bool,
    pub now_playing: bool,
    pub scrobble_streaming: bool,
    pub username: String,
    pub api_key: String,
    pub api_key_set: bool,
    pub api_secret_set: bool,
    pub pending_count: u32,
    pub qr_matrix: Option<(usize, Vec<bool>)>,
    pub qr_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ListenBrainzState {
    pub enabled: bool,
    pub now_playing: bool,
    pub scrobble_streaming: bool,
    pub username: String,
    pub token_preview: String,
    pub token_set: bool,
    pub api_url: String,
    pub pending_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginListEntry {
    pub id: String,
    pub name_en: String,
    pub name_uk: String,
    /// `0 = Games, 1 = Apps, 2 = Demos, 3 = Viewers`
    pub category: u8,
    pub is_builtin_viz_demo: bool,
}

/// Step outcome returned by an in-process browser plugin (`WasmHost`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum InProcessPluginStep {
    #[default]
    Continue,
    Exit,
    Click,
    Toast(String),
}

/// Cross-platform contract implemented by `SdlNativeHost` (Linux / TrimUI Brick / Android)
/// and `WasmHost` (Browser Simulator).
pub trait PlatformHost {
    // ---- Capabilities & Lifecycle Flags ----
    fn is_native_device(&self) -> bool {
        false
    }
    fn is_linux_brick(&self) -> bool {
        false
    }
    fn is_android(&self) -> bool {
        false
    }
    fn uses_in_process_plugins(&self) -> bool {
        false
    }
    /// Returns `true` when the native audio engine (`playback.c` / `uipod_dj`) owns gapless
    /// EOF queue transitions, `Repeat Off/All/One`, and Smart DJ Crossfade, so `UIPodApp`
    /// never runs a competing client-side timer auto-advance.
    fn handles_native_auto_advance(&self) -> bool {
        false
    }
    fn on_modal_request(&mut self, _req: &HostModalRequest) {}

    // ---- Settings & Persistence ----
    fn load_settings(&mut self) -> UipodSettings {
        UipodSettings::default()
    }
    fn save_settings(&mut self, _settings: &UipodSettings) {}
    fn media_source(&self) -> MediaSource {
        MediaSource::Local
    }
    fn set_media_source(&mut self, _source: MediaSource) {}
    fn offline_mode(&self) -> bool {
        false
    }
    fn set_offline_mode(&mut self, _offline: bool) {}

    // ---- Audio, Queue, DSP & Chiptune / MIDI / Chapters ----
    fn audio_telemetry(&mut self) -> AudioTelemetry;
    fn get_current_album_art_rgb(&mut self) -> Option<(u32, u32, &[u8])> {
        None
    }
    fn play_queue(&mut self, tracks: &[TrackItem], start_idx: usize, start_ms: u32);
    fn play_uri_at(&mut self, uri: &str, start_ms: u32);
    fn enqueue_next(&mut self, _track: &TrackItem) {}
    fn enqueue_tracks(&mut self, _tracks: &[TrackItem]) {}
    /// Synchronizes an edited [`crate::queue::PlaybackQueue`] to the host without interrupting
    /// the currently playing track, optionally invalidating any prefetched `peek(+1)` buffer.
    fn sync_queue_state(
        &mut self,
        _tracks: &[TrackItem],
        _current_idx: usize,
        _context_subtitle: Option<&str>,
        _invalidate_lookahead: bool,
    ) {
    }
    /// Returns `(tracks, current_index, elapsed_ms, shuffled, saved_context)` if the host already
    /// holds an active/restored playback queue (e.g. from `.resume.cfg` or post-plugin restore).
    fn active_queue_snapshot(&self) -> Option<(Vec<TrackItem>, usize, u32, bool, Option<String>)> {
        None
    }
    fn set_playing(&mut self, playing: bool);
    fn stop(&mut self);
    fn next_track(&mut self, quick_cut: bool);
    fn prev_track(&mut self);
    fn seek_ms(&mut self, pos_ms: u32);
    fn set_seek_motor(&mut self, active: bool) {
        let _ = active;
    }
    fn set_seek_motor_dir(&mut self, dir: i8, active: bool) {
        let _ = dir;
        self.set_seek_motor(active);
    }
    fn set_volume_ddb(&mut self, ddb: i32);
    fn apply_dsp(&mut self, settings: &UipodSettings);
    fn trigger_menu_click(&mut self);

    // `.nsf` Chiptunes
    fn get_nsf_mute_mask(&self) -> u16 {
        0
    }
    fn set_nsf_mute_mask(&mut self, _mask: u16) {}
    fn get_nsf_chip_flags(&self) -> Option<ChipFlags> {
        None
    }
    fn get_nsf_channels(&self) -> &'static [ChannelDescriptor] {
        match self.get_nsf_chip_flags() {
            Some(flags) => flags.channel_descriptors(),
            None => &[],
        }
    }
    fn get_nsf_endless_loop(&self) -> bool {
        false
    }
    fn set_nsf_endless_loop(&mut self, _enabled: bool) {}
    fn list_nsf_subtracks(&mut self, _container_uri: &str) -> Vec<TrackItem> {
        Vec::new()
    }

    // `.mid` SoundFonts
    fn is_midi_uri(&self, uri: &str) -> bool {
        let low = uri.trim().to_ascii_lowercase();
        low.ends_with(".mid")
            || low.ends_with(".midi")
            || low.ends_with(".kar")
            || low.ends_with(".rmi")
    }
    fn list_soundfonts(&mut self) -> Vec<SoundFontEntry> {
        vec![SoundFontEntry {
            name: "Default (Mobile_0100_base.sf2)".to_string(),
            path: None,
            active: self.current_soundfont().is_none(),
        }]
    }
    fn current_soundfont(&self) -> Option<String> {
        None
    }
    fn apply_soundfont(&mut self, _path: Option<&str>) -> Result<(), String> {
        Ok(())
    }

    // `.cue` & `.m4b` Chapters & Resume Bookmarks
    fn current_chapters(&mut self) -> &[ChapterTrack] {
        &[]
    }
    fn get_resume_bookmark_ms(&self, _uri: &str) -> Option<u32> {
        None
    }
    fn save_resume_bookmark_ms(&mut self, _uri: &str, _pos_ms: u32, _dur_ms: u32) {}

    // Output Sink
    fn audio_sink_kind(&self) -> AudioSinkKind {
        AudioSinkKind::default()
    }

    // ---- Filesystem Browser & File Manager ----
    fn browse_default_root(&self) -> String {
        "/mnt/SDCARD".to_string()
    }
    fn folder_picker_root(&self) -> String {
        self.browse_default_root()
    }
    fn load_last_browse_dir(&self) -> Option<(String, String)> {
        None
    }
    fn save_last_browse_dir(&mut self, _dir: &str, _selected_name: &str) {}
    fn list_dir(&mut self, _path: &str) -> Result<Vec<FsEntry>, String> {
        Ok(Vec::new())
    }
    fn collect_folder_tracks(&mut self, path: &str) -> Vec<TrackItem> {
        let Ok(entries) = self.list_dir(path) else {
            return Vec::new();
        };
        let mut playable: Vec<FsEntry> = entries
            .into_iter()
            .filter(|e| {
                if crate::filetypes::is_companion_audio_bank_path(&e.path)
                    || crate::filetypes::is_soundfont_path(&e.path)
                {
                    return false;
                }
                matches!(
                    crate::filetypes::resolve_fs_entry_kind(e),
                    FsEntryKind::Audio | FsEntryKind::NsfContainer
                )
            })
            .collect();
        playable.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        playable
            .into_iter()
            .map(|e| {
                let ext = crate::filetypes::path_extension_str(&e.path);
                let stem = e
                    .name
                    .rsplit_once('.')
                    .map(|(s, _)| s)
                    .unwrap_or(&e.name)
                    .to_string();
                let folder = path
                    .trim_end_matches(['/', '\\'])
                    .rsplit(['/', '\\'])
                    .next()
                    .unwrap_or("")
                    .to_string();
                TrackItem {
                    id: e.path.clone(),
                    uri: e.path.clone(),
                    title: stem,
                    album: folder,
                    codec: if !e.icon_tag.is_empty() {
                        e.icon_tag
                    } else {
                        ext.to_ascii_uppercase()
                    },
                    is_nsf: crate::filetypes::is_nsf_container_extension(ext),
                    is_remote: false,
                    is_cached: true,
                    ..Default::default()
                }
            })
            .collect()
    }
    fn rename_path(&mut self, _path: &str, _new_name: &str) -> Result<String, String> {
        Err("Rename unsupported".to_string())
    }
    fn delete_path(&mut self, _path: &str) -> Result<(), String> {
        Err("Delete unsupported".to_string())
    }

    // ---- Library, Podcasts, Audiobooks & Playlists ----
    fn library_artists(&mut self) -> Vec<String> {
        Vec::new()
    }
    fn library_albums(&mut self, _artist_filter: Option<&str>) -> Vec<String> {
        Vec::new()
    }
    fn library_artist_albums(&mut self, artist: &str) -> Vec<ArtistAlbumItem> {
        let albums = self.library_albums(Some(artist));
        let songs = self.library_songs(&LibrarySongFilter {
            artist: Some(artist.to_string()),
            ..Default::default()
        });
        if !albums.is_empty() {
            albums
                .into_iter()
                .map(|alb| {
                    let cnt = songs.iter().filter(|s| s.album == alb).count() as u32;
                    ArtistAlbumItem {
                        title: alb,
                        year: 0,
                        track_count: cnt,
                    }
                })
                .collect()
        } else {
            let mut seen: Vec<String> = Vec::new();
            for s in &songs {
                if !seen.iter().any(|x| x == &s.album) {
                    seen.push(s.album.clone());
                }
            }
            seen.into_iter()
                .map(|alb| {
                    let cnt = songs.iter().filter(|s| s.album == alb).count() as u32;
                    ArtistAlbumItem {
                        title: alb,
                        year: 0,
                        track_count: cnt,
                    }
                })
                .collect()
        }
    }
    fn library_genres(&mut self) -> Vec<String> {
        Vec::new()
    }
    fn library_songs(&mut self, _filter: &LibrarySongFilter) -> Vec<TrackItem> {
        Vec::new()
    }
    fn podcasts_list(&mut self) -> Vec<TrackItem> {
        Vec::new()
    }
    fn audiobooks_list(&mut self) -> Vec<TrackItem> {
        Vec::new()
    }

    /// `kind`: `0=Music, 1=Podcast, 2=Audiobook, 3=Movie, 4=Television, 5=SoundFont`
    fn list_library_folders(&self, _kind: u8) -> Vec<String> {
        Vec::new()
    }
    fn add_library_folder(&mut self, _kind: u8, _path: Option<&str>) {}
    fn remove_library_folder(&mut self, _kind: u8, _idx: usize) {}

    fn start_library_rescan(&mut self) {}
    fn poll_background_task(&mut self) -> Option<BackgroundTaskStatus> {
        None
    }

    // `.m3u8` Playlists
    fn list_playlists(&mut self) -> Vec<PlaylistSummary> {
        Vec::new()
    }
    fn playlist_tracks(&mut self, _playlist_id: &str) -> Vec<TrackItem> {
        Vec::new()
    }
    fn create_playlist(&mut self, name: &str) -> Result<String, String> {
        Ok(name.to_string())
    }
    fn add_track_to_playlist(
        &mut self,
        _playlist_id: &str,
        _track: &TrackItem,
    ) -> Result<(), String> {
        Ok(())
    }
    fn remove_track_from_playlist(
        &mut self,
        _playlist_id: &str,
        _idx: usize,
    ) -> Result<(), String> {
        Ok(())
    }
    fn rename_playlist(&mut self, _playlist_id: &str, _new_name: &str) -> Result<(), String> {
        Ok(())
    }
    fn delete_playlist(&mut self, _playlist_id: &str) -> Result<(), String> {
        Ok(())
    }

    // ---- EQ Presets & Live AutoEQ ----
    fn list_eq_presets(&mut self) -> Vec<EqPresetItem> {
        Vec::new()
    }
    fn load_eq_preset(&mut self, _id: &str) -> Option<([EqBandSetting; 10], i16)> {
        None
    }
    fn save_eq_preset(
        &mut self,
        _name: &str,
        _bands: &[EqBandSetting; 10],
        _preamp_tenths: i16,
    ) -> Result<(), String> {
        Ok(())
    }
    fn search_autoeq(&mut self, query: &str) -> Vec<AutoEqEntry> {
        search_autoeq_items(bundled_autoeq_items(), query, "")
    }
    fn apply_autoeq_entry(
        &mut self,
        id: &str,
    ) -> Result<([EqBandSetting; 10], i16, String), String> {
        let rel_dir = id.strip_prefix("remote:").unwrap_or(id).trim_matches('/');
        let items = bundled_autoeq_items();
        let name = items
            .iter()
            .find(|it| it.rel_encoded_dir == rel_dir)
            .map(|it| it.display_name.clone())
            .unwrap_or_else(|| {
                let raw_leaf = rel_dir.rsplit('/').next().unwrap_or(rel_dir);
                percent_decode(raw_leaf)
            });
        if name.is_empty() {
            return Err("AutoEQ profile not found".to_string());
        }
        // Deterministic realistic 10-band EQ curve fallback when offline/mocked without HTTP
        let mut h: u32 = 2166136261;
        for &b in rel_dir.as_bytes() {
            h ^= b as u32;
            h = h.wrapping_mul(16777619);
        }
        let mut bands = DEFAULT_EQ_BANDS;
        let mut max_boost: i16 = 0;
        for (i, band) in bands.iter_mut().enumerate() {
            let mix = h.rotate_left((i as u32) * 3) ^ ((i as u32).wrapping_mul(0x9E37_79B9));
            let gain = ((mix % 91) as i16) - 45; // -4.5 dB .. +4.5 dB
            band.gain_tenths_db = gain;
            if gain > max_boost {
                max_boost = gain;
            }
        }
        let preamp = (-max_boost - 5).clamp(-120, 0);
        let _ = self.save_eq_preset(&name, &bands, preamp);
        Ok((bands, preamp, name))
    }

    // ---- Streaming Services, Videos/TV, Downloads & Scrobbling ----
    fn get_server_config(&self, _is_jellyfin: bool) -> ServerConfig {
        ServerConfig::default()
    }
    fn set_server_config(&mut self, _is_jellyfin: bool, _cfg: ServerConfig) {}
    fn sync_server(&mut self, _is_jellyfin: bool) {}
    fn download_item_for_offline(&mut self, _id: &str, _title: &str) -> Result<(), String> {
        Ok(())
    }
    fn offline_pin_batch(&mut self, items: &[(String, String)]) -> usize {
        let mut count = 0usize;
        for (id, title) in items {
            if self.download_item_for_offline(id, title).is_ok() {
                count += 1;
            }
        }
        count
    }
    fn remove_offline_copy(&mut self, _uri: &str) -> bool {
        false
    }
    /// Lock-free live `(completed, total)` progress of the active offline download batch, or `None` when idle.
    fn offline_download_progress(&self) -> Option<(u32, u32)> {
        None
    }
    fn cancel_all_downloads(&mut self) -> usize {
        0
    }

    // Videos & Television
    fn list_movies(&mut self) -> Vec<VideoItem> {
        Vec::new()
    }
    fn list_tv_shows(&mut self) -> Vec<TvShowItem> {
        Vec::new()
    }
    fn list_tv_seasons(&mut self, _show_id: &str) -> Vec<TvSeasonItem> {
        Vec::new()
    }
    fn list_tv_episodes(&mut self, _season_id: &str) -> Vec<TvEpisodeItem> {
        Vec::new()
    }
    fn video_start(&mut self, _uri: &str, _title: &str) -> Result<(), String> {
        Ok(())
    }
    fn video_stop(&mut self) {}
    fn video_poll_state(&mut self, _dt_sec: f32) -> VideoPlaybackState {
        VideoPlaybackState::default()
    }
    fn video_set_paused(&mut self, _paused: bool) {}
    fn video_seek_ms(&mut self, _pos_ms: u32) {}
    fn video_set_aspect_stretch(&mut self, _stretch: bool) {}
    fn video_cycle_audio_track(&mut self, _dir: i8) {}
    fn video_cycle_subtitle_track(&mut self, _dir: i8) {}
    fn video_current_subtitle_line(&self, _uk: bool) -> Option<String> {
        None
    }

    // Downloads Queue
    fn list_downloads(&mut self) -> (u32, u32, Vec<DownloadRow>) {
        (0, 0, Vec::new())
    }
    fn download_header_badge(&self) -> (bool, u32, u32) {
        (false, 0, 0)
    }
    fn cancel_download(&mut self, _idx: usize) {}
    fn clear_finished_downloads(&mut self) {}

    // Last.fm
    fn lastfm_state(&self) -> LastFmState {
        LastFmState::default()
    }
    fn set_lastfm_enabled(&mut self, _enabled: bool) {}
    fn set_lastfm_scrobble_streaming(&mut self, _enabled: bool) {}
    fn set_lastfm_api_credentials(&mut self, _api_key: &str, _api_secret: &str) {}
    fn start_lastfm_qr_auth(&mut self) -> Result<(), String> {
        Ok(())
    }
    /// Returns `Some(Ok(username))` when QR auth completes, `Some(Err(msg))` on failure, `None` while pending.
    fn poll_lastfm_qr_auth(&mut self) -> Option<Result<String, String>> {
        None
    }
    fn login_lastfm_password(&mut self, _username: &str, _password: &str) -> Result<(), String> {
        Ok(())
    }
    fn sync_lastfm_queue(&mut self) {}
    fn clear_lastfm_queue(&mut self) {}
    fn sign_out_lastfm(&mut self) {}

    // ListenBrainz
    fn listenbrainz_state(&self) -> ListenBrainzState {
        ListenBrainzState {
            api_url: "https://api.listenbrainz.org".to_string(),
            ..Default::default()
        }
    }
    fn set_listenbrainz_enabled(&mut self, _enabled: bool) {}
    fn set_listenbrainz_now_playing(&mut self, _enabled: bool) {}
    fn set_listenbrainz_scrobble_streaming(&mut self, _enabled: bool) {}
    fn set_listenbrainz_token(&mut self, _token: &str) {}
    fn set_listenbrainz_url(&mut self, _url: &str) {}
    fn sync_listenbrainz_queue(&mut self) {}
    fn clear_listenbrainz_queue(&mut self) {}
    fn sign_out_listenbrainz(&mut self) {}

    // ---- Plugins & Hardware / Power ----
    fn list_plugins_by_category(&mut self, _cat: u8) -> Vec<PluginListEntry> {
        Vec::new()
    }
    fn rescan_plugins(&mut self) -> usize {
        0
    }

    // In-process WASM plugin delegation (`uses_in_process_plugins() == true`)
    fn wasm_plugin_launch(
        &mut self,
        _plugin_id: &str,
        _open_path: Option<&str>,
        _uk: bool,
    ) -> bool {
        false
    }
    fn wasm_plugin_launch_about(&mut self, _uk: bool) -> bool {
        false
    }
    fn wasm_plugin_is_active(&self) -> bool {
        false
    }
    fn wasm_plugin_is_music_quiz(&self) -> bool {
        false
    }
    fn wasm_plugin_captures_b_button(&self) -> bool {
        false
    }
    fn wasm_plugin_open_context_menu(&mut self) -> bool {
        false
    }
    fn wasm_plugin_title(&self, _uk: bool) -> String {
        String::new()
    }
    #[allow(clippy::too_many_arguments)]
    fn wasm_plugin_update(
        &mut self,
        _dt_sec: f32,
        _pressed: u32,
        _held: u32,
        _pcm_interleaved: &[i16],
        _sample_rate: u32,
        _uk: bool,
    ) -> InProcessPluginStep {
        InProcessPluginStep::Exit
    }
    fn wasm_plugin_render(
        &mut self,
        _ui: &mut UiEngine,
        _theme: ThemeColors,
        _header: &HeaderState<'_>,
        _uk: bool,
        _win_w: u32,
        _win_h: u32,
    ) {
    }
    fn wasm_plugin_force_close(&mut self) {}

    // Power / Device
    fn battery_status(&self) -> (u8, bool) {
        (87, false)
    }
    fn set_brightness_pct(&mut self, _pct: u8) {}
    fn cpu_freq_khz(&self) -> i32 {
        0
    }
    fn set_cpu_freq_khz(&mut self, _khz: i32) {}
    fn charge_limit_pct(&self) -> Option<u8> {
        None
    }
    fn cycle_charge_limit(&mut self, _dir: i8) {}
    fn usb_mtp_active(&self) -> bool {
        false
    }
    fn arm_sleep_timer_min(&mut self, _minutes: u16) {}
    fn remaining_sleep_timer_sec(&self) -> Option<u32> {
        None
    }
}
