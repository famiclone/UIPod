//! Unified cross-platform `UIPodApp` router, input physics, and screen controllers.
//!
//! Drives both `SdlNativeHost` (`Linux` / `TrimUI Brick` / `Android`) and `WasmHost` (`WebAssembly`).

pub mod input;
pub mod keyboard;
pub mod render;

pub use keyboard::{KbdLang, KbdTarget};

use uipod_nsf::ChipFlags;
use uipod_ui::layout::LIST_VISIBLE_ROWS;
use uipod_ui::{
    HeaderState, HudStack, PlayMode, RightAccessory, ThemeColors, UiEngine, VizEngine, VIZ_PRESETS,
};

use crate::chapters::{ChapterTrack, DEFAULT_CHAPTER_SKIP_THRESH_MS};
use crate::config::{DspConfig, UipodSettings};
use crate::host::{
    btn, AudioSinkKind, AudioTelemetry, FsEntry, HostModalRequest, PlatformHost, TrackItem,
};
use crate::i18n::{
    main_menu_label as core_main_menu_label, t, Lang, MainMenuId, StrKey, ALL_MAIN_TOGGLES,
};
use crate::queue::{PlaybackQueue, QueueEntry};
use crate::themes::{derive_4shade_palette, ThemePalette, THEME_PRESETS};

pub const SLEEP_TIMERS: &[(&str, u16)] = &[("Off", 0), ("15m", 15), ("30m", 30), ("60m", 60)];
pub const VIZ_DELAYS: &[(&str, u16)] = &[
    ("Off", 0),
    ("10s", 10),
    ("30s", 30),
    ("1m", 60),
    ("2m", 120),
];
pub const VIZ_TRANSITIONS: &[(&str, u16)] = &[("Off", 0), ("30s", 30), ("60s", 60), ("2m", 120)];
pub const CPU_FREQS: &[(&str, i32)] = &[
    ("Dynamic", 0),
    ("408 MHz", 408_000),
    ("600 MHz", 600_000),
    ("816 MHz", 816_000),
    ("1008 MHz", 1_008_000),
    ("1200 MHz", 1_200_000),
    ("1416 MHz", 1_416_000),
    ("1608 MHz", 1_608_000),
    ("1800 MHz", 1_800_000),
    ("2000 MHz", 2_000_000),
];
pub const DISPLAY_OFF_TIMES: &[(&str, u16)] = &[
    ("Off", 0),
    ("15s", 15),
    ("30s", 30),
    ("1m", 60),
    ("2m", 120),
    ("5m", 300),
];
pub const IDLE_OFF_TIMES: &[(&str, u16)] = &[
    ("Off", 0),
    ("5m", 300),
    ("10m", 600),
    ("15m", 900),
    ("30m", 1800),
];
pub const CHANNEL_MODES: &[&str] = &["Stereo", "Mono", "Custom", "Mono Left", "Mono Right"];
pub const CROSSFEED_MODES: &[&str] = &["Off", "Meier", "Custom"];
pub const RG_TYPES: &[&str] = &["Off", "Track", "Album", "Track (Shuffle)"];

#[inline]
pub const fn palette_to_ui_colors(p: ThemePalette) -> ThemeColors {
    ThemeColors {
        bg_rgb: p.bg_rgb,
        fg_rgb: p.fg_rgb,
        fg1_rgb: p.fg1_rgb,
        fg2_rgb: p.fg2_rgb,
    }
}

#[inline]
pub const fn ui_colors_to_palette(c: ThemeColors) -> ThemePalette {
    ThemePalette {
        bg_rgb: c.bg_rgb,
        fg_rgb: c.fg_rgb,
        fg1_rgb: c.fg1_rgb,
        fg2_rgb: c.fg2_rgb,
    }
}

#[inline]
pub const fn derive_4shade_ui(bg: u32, fg: u32) -> ThemeColors {
    palette_to_ui_colors(derive_4shade_palette(bg, fg))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MainRowAction {
    Toggleable(MainMenuId),
    Settings,
    NowPlaying,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NpCtxAction {
    Queue,
    AddToPlaylist,
    NsfChannels,
    NsfEndlessLoop,
    SoundFont,
    Effects,
    Shuffle,
    Repeat,
    SleepTimer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueCtxAction {
    PlayNow,
    PlayNext,
    RemoveFromQueue,
    ClearUpcoming,
    ClearQueue,
    SaveAsPlaylist,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BrowseCtxAction {
    Open,
    Play,
    Shuffle,
    PlayNext,
    AddToQueue,
    AddToPlaylist,
    Rename,
    Delete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrackCtxAction {
    Play,
    Shuffle,
    PlayNext,
    AddToQueue,
    AddToPlaylist,
    DownloadOffline,
    RemoveOfflineCopy,
    NowPlaying,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlaylistCtxAction {
    Play,
    Shuffle,
    PlayNext,
    AddToQueue,
    DownloadOffline,
    RemoveOfflineCopy,
    Rename,
    Delete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlaylistTrackCtxAction {
    Play,
    PlayNext,
    AddToQueue,
    AddToPlaylist,
    DownloadOffline,
    RemoveOfflineCopy,
    RemoveFromPlaylist,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SourcesRowAction {
    OfflineMode,
    DownloadingProgress { done: u32, total: u32 },
    Navidrome,
    Jellyfin,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SoundRowAction {
    Equalizer,
    Effects,
    DjCrossfade,
    ReplayGain,
    SoundFont,
    HeadphoneWarmth,
    DirectDac,
    Balance,
    MenuClick,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PowerRowAction {
    IdlePoweroff,
    SleepTimer,
    CpuFrequency,
    ChargeLimit,
    UsbMtp,
}

#[derive(Debug, Clone)]
pub enum Screen {
    MainMenu {
        sel: usize,
    },
    Browse {
        path: String,
        sel: usize,
    },
    BrowseContextMenu {
        dir_path: String,
        entry: FsEntry,
        sel: usize,
    },
    ExtrasMenu {
        sel: usize,
    },
    PluginsHub {
        sel: usize,
    },
    PluginCategory {
        cat: u8,
        sel: usize,
    },
    PluginActive,
    Downloads {
        sel: usize,
    },
    DownloadContextMenu {
        idx: usize,
        title: String,
        sel: usize,
    },
    Artists {
        sel: usize,
    },
    ArtistAlbums {
        artist: String,
        sel: usize,
    },
    ArtistSongs {
        artist: String,
        sel: usize,
    },
    Albums {
        sel: usize,
    },
    AlbumSongs {
        artist: Option<String>,
        album: String,
        sel: usize,
    },
    Genres {
        sel: usize,
    },
    GenreSongs {
        genre: String,
        sel: usize,
    },
    AllSongs {
        sel: usize,
    },
    Podcasts {
        sel: usize,
    },
    Audiobooks {
        sel: usize,
    },
    Playlists {
        sel: usize,
    },
    Queue {
        sel: usize,
    },
    QueueContextMenu {
        target_idx: usize,
        sel: usize,
    },
    PlaylistTracks {
        playlist_id: String,
        title: String,
        is_remote: bool,
        sel: usize,
    },
    PlaylistContextMenu {
        playlist_id: String,
        title: String,
        is_remote: bool,
        sel: usize,
    },
    PlaylistTrackContextMenu {
        playlist_id: String,
        playlist_title: String,
        is_remote: bool,
        track_idx: usize,
        track: TrackItem,
        sel: usize,
    },
    AddToPlaylistPicker {
        tracks: Vec<TrackItem>,
        sel: usize,
    },
    VideosList {
        sel: usize,
    },
    TvShows {
        sel: usize,
    },
    TvSeasons {
        show_id: String,
        show_title: String,
        sel: usize,
    },
    TvEpisodes {
        season_id: String,
        season_title: String,
        sel: usize,
    },
    VideoPlayer {
        title: String,
        uri: String,
    },
    VideoContextMenu {
        sel: usize,
    },
    TrackContextMenu {
        title: String,
        tracks: Vec<TrackItem>,
        start_idx: usize,
        is_container: bool,
        context_subtitle: Option<String>,
        sel: usize,
    },
    EmptySection {
        title_en: &'static str,
        title_uk: &'static str,
        hint_en: &'static str,
        hint_uk: &'static str,
    },
    NowPlaying,
    NowPlayingContext {
        sel: usize,
    },
    ChaptersList {
        sel: usize,
    },
    SoundFontPicker {
        sel: usize,
    },
    NsfChannels {
        sel: usize,
    },
    NsfContainer {
        container_uri: String,
        sel: usize,
    },
    NsfSfx {
        container_uri: String,
        sel: usize,
    },
    SettingsMenu {
        sel: usize,
    },
    DisplayMenu {
        sel: usize,
    },
    ThemeList {
        sel: usize,
    },
    CustomizeThemeMenu {
        sel: usize,
    },
    MainMenuSettings {
        sel: usize,
    },
    Keyboard {
        target: KbdTarget,
        text: String,
        row: usize,
        col: usize,
        caps: bool,
        sym_mode: bool,
        allow_symbols: bool,
        kbd_lang: KbdLang,
    },
    SoundMenu {
        sel: usize,
    },
    DjCrossfadeMenu {
        sel: usize,
    },
    EqualizerMenu {
        sel: usize,
    },
    GraphicEq {
        sel: usize,
    },
    EqPresetsList {
        sel: usize,
    },
    AutoEqList {
        query: String,
        sel: usize,
    },
    EffectsMenu {
        sel: usize,
    },
    TapeModeMenu {
        sel: usize,
    },
    ReverbMenu {
        sel: usize,
    },
    DelayMenu {
        sel: usize,
    },
    ChorusMenu {
        sel: usize,
    },
    FlangerMenu {
        sel: usize,
    },
    ReplayGainMenu {
        sel: usize,
    },
    SourcesMenu {
        sel: usize,
    },
    SourceServerInfo {
        is_jellyfin: bool,
        sel: usize,
    },
    AccountsMenu {
        sel: usize,
    },
    LastFmMenu {
        sel: usize,
    },
    LastFmQrAuth,
    ListenBrainzMenu {
        sel: usize,
    },
    LibraryMenu {
        sel: usize,
    },
    LibraryFolderList {
        kind: u8,
        sel: usize,
    },
    FolderPicker {
        kind: u8,
        path: String,
        sel: usize,
    },
    VisualizersMenu {
        sel: usize,
    },
    VisualizerPresets {
        sel: usize,
    },
    VisualizerActive,
    VisualizerContextMenu {
        sel: usize,
    },
    PowerMenu {
        sel: usize,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingConfirm {
    RemoveLibraryFolder { kind: u8, idx: usize },
    DeleteFsPath { path: String },
    DeletePlaylist { playlist_id: String },
    ClearLastFmCache,
    SignOutLastFm,
    ClearListenBrainzCache,
    SignOutListenBrainz,
}

pub(crate) enum OwnedRight {
    None,
    Chevron,
    Toggle(bool),
    CycleValue(String),
    Value(String),
    ValueChevron(String),
}

impl OwnedRight {
    pub(crate) fn as_ref(&self) -> RightAccessory<'_> {
        match self {
            Self::None => RightAccessory::None,
            Self::Chevron => RightAccessory::Chevron,
            Self::Toggle(v) => RightAccessory::Toggle(*v),
            Self::CycleValue(s) => RightAccessory::CycleValue(s.as_str()),
            Self::Value(s) => RightAccessory::Value(s.as_str()),
            Self::ValueChevron(s) => RightAccessory::ValueChevron(s.as_str()),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ScrubCommitGuard {
    pub target_ms: u32,
    pub prev_seek_gen: u32,
    pub remaining_sec: f32,
    pub uri: String,
}

pub struct UIPodApp {
    pub settings: UipodSettings,
    pub theme: ThemeColors,
    pub play_mode: PlayMode,
    pub audio_playing: bool,
    pub has_resumable: bool,
    pub pos_ms: u32,
    pub dur_ms: u32,
    pub last_telemetry: AudioTelemetry,
    pub queue: PlaybackQueue,

    pub brightness_pct: u8,
    pub sleep_idx: usize,
    pub viz_delay_idx: usize,
    pub viz_trans_idx: usize,
    pub disp_off_idx: usize,
    pub idle_off_idx: usize,
    pub cpu_idx: usize,

    pub volume_step: i32,
    pub clock_ms: u64,
    pub hold_locked: bool,

    pub stack: Vec<Screen>,
    pub trans_t: f32,
    pub trans_dir: i8,

    pub viz_preset: usize,
    pub viz_fade: f32,
    pub viz_custom: bool,
    pub bounce_viz: uipod_ui::BounceVisualizer,

    pub(crate) pending_pressed: u32,
    pub(crate) held_buttons: u32,
    pub(crate) repeat_timer: f32,
    pub(crate) repeat_btn: u32,

    // Firmware `tp_hold` (`650 ms`) & smooth Now Playing seek physics (`apps/action.c`)
    pub(crate) b_deferred: bool,
    pub(crate) b_hold_sec: f32,
    pub(crate) b_hold_fired: bool,
    pub(crate) a_deferred: bool,
    pub(crate) a_hold_sec: f32,
    pub(crate) a_hold_fired: bool,
    pub(crate) select_solo: bool,
    pub(crate) seek_dir: i8,
    pub(crate) seek_hold_sec: f64,
    pub(crate) seek_active: bool,
    pub(crate) scrub_pos_ms: f64,
    pub(crate) seek_settle_sec: f32,
    pub(crate) scrub_commit_guard: Option<ScrubCommitGuard>,
    pub(crate) pending_np_skip: i8,
    pub(crate) last_np_skip_ms: u64,

    pub pending_confirms: Vec<(u32, PendingConfirm)>,
    pub(crate) bg_hud_task: Option<(String, u32)>,
    pub(crate) headless_hud: HudStack,
    pub(crate) pending_modal: HostModalRequest,
    pub(crate) autoeq_cache: Option<(String, String, Vec<crate::host::AutoEqEntry>)>,
    pub state_dirty: bool,
}

impl Default for UIPodApp {
    fn default() -> Self {
        Self::new()
    }
}

impl UIPodApp {
    pub fn new() -> Self {
        let mut settings = UipodSettings::default();
        // Match previous live defaults (`eq_enabled = true`, `rg_noclip = true`, `brightness = 80%`, `volume_step = 32`)
        settings.dsp = DspConfig::default();
        let theme = palette_to_ui_colors(settings.theme);
        Self {
            theme,
            viz_preset: (settings.viz_preset as usize) % VIZ_PRESETS.len(),
            settings,
            play_mode: PlayMode::Stop,
            audio_playing: false,
            has_resumable: false,
            pos_ms: 0,
            dur_ms: 180_000,
            last_telemetry: AudioTelemetry::default(),
            queue: PlaybackQueue::new(),
            brightness_pct: 80,
            sleep_idx: 0,
            viz_delay_idx: 0,
            viz_trans_idx: 2,
            disp_off_idx: 2,
            idle_off_idx: 2,
            cpu_idx: 0,
            volume_step: 32,
            clock_ms: 1000,
            hold_locked: false,
            stack: vec![Screen::MainMenu { sel: 0 }],
            trans_t: 1.0,
            trans_dir: 1,
            viz_fade: 0.0,
            viz_custom: false,
            bounce_viz: uipod_ui::BounceVisualizer::default(),
            pending_pressed: 0,
            held_buttons: 0,
            repeat_timer: 0.0,
            repeat_btn: 0,
            b_deferred: false,
            b_hold_sec: 0.0,
            b_hold_fired: false,
            a_deferred: false,
            a_hold_sec: 0.0,
            a_hold_fired: false,
            select_solo: false,
            seek_dir: 0,
            seek_hold_sec: 0.0,
            seek_active: false,
            scrub_pos_ms: 0.0,
            seek_settle_sec: 0.0,
            scrub_commit_guard: None,
            pending_np_skip: 0,
            last_np_skip_ms: 0,
            pending_confirms: Vec::new(),
            bg_hud_task: None,
            headless_hud: HudStack::default(),
            pending_modal: HostModalRequest::None,
            autoeq_cache: None,
            state_dirty: true,
        }
    }

    /// Initializes `UIPodApp` from persisted `host.load_settings()` and hardware state.
    pub fn from_host(host: &mut dyn PlatformHost) -> Self {
        let mut app = Self::new();
        let loaded = host.load_settings();
        app.apply_loaded_settings(loaded, host);
        app.sync_queue_from_host(host);
        app
    }

    /// Synchronizes `self.queue` and transport state from `host.active_queue_snapshot()` +
    /// `host.audio_telemetry()` (called on startup after `.resume.cfg` load and after native
    /// plugin exit).
    pub fn sync_queue_from_host(&mut self, host: &mut dyn PlatformHost) {
        if let Some((tracks, cur_idx, pos_ms, shuffled, saved_ctx)) = host.active_queue_snapshot() {
            self.queue
                .restore_snapshot(tracks, cur_idx, shuffled, saved_ctx);
            self.pos_ms = pos_ms;
            self.has_resumable = !self.queue.is_empty();
        }
        let tel = host.audio_telemetry();
        self.sync_from_telemetry(tel);
    }

    pub fn apply_loaded_settings(&mut self, loaded: UipodSettings, host: &mut dyn PlatformHost) {
        self.theme = palette_to_ui_colors(loaded.theme);
        self.viz_preset = (loaded.viz_preset as usize) % VIZ_PRESETS.len();
        self.brightness_pct = if loaded.brightness <= 10 {
            ((loaded.brightness as u16) * 10 + 40).clamp(10, 100) as u8
        } else {
            loaded.brightness.clamp(10, 100)
        };
        self.disp_off_idx = DISPLAY_OFF_TIMES
            .iter()
            .position(|(_, s)| *s == loaded.backlight_timeout_sec)
            .unwrap_or(2);
        self.idle_off_idx = IDLE_OFF_TIMES
            .iter()
            .position(|(_, s)| *s == loaded.idle_poweroff_sec)
            .unwrap_or(0);
        self.viz_delay_idx = VIZ_DELAYS
            .iter()
            .position(|(_, s)| *s == loaded.viz_start_delay_sec)
            .unwrap_or(0);
        self.viz_trans_idx = VIZ_TRANSITIONS
            .iter()
            .position(|(_, s)| *s == loaded.viz_transition_sec)
            .unwrap_or(2);
        let khz = host.cpu_freq_khz();
        self.cpu_idx = CPU_FREQS
            .iter()
            .position(|(_, k)| *k == khz)
            .unwrap_or(0);
        self.volume_step = (((loaded.volume_ddb as f32 / 15.0) + 40.0).round() as i32).clamp(0, 40);
        self.settings = loaded;
        self.state_dirty = true;
    }

    #[inline]
    pub fn lang(&self) -> Lang {
        self.settings.lang
    }

    #[inline]
    pub fn is_uk(&self) -> bool {
        self.settings.lang.is_uk()
    }

    #[inline]
    pub(crate) fn tr<'a>(&self, en: &'a str, uk: &'a str) -> &'a str {
        self.settings.lang.tr(en, uk)
    }

    #[inline]
    pub(crate) fn ts(&self, key: StrKey) -> &'static str {
        t(self.settings.lang, key)
    }

    #[inline]
    pub(crate) fn main_menu_label(&self, id: MainMenuId) -> &'static str {
        core_main_menu_label(self.settings.lang, id)
    }

    #[inline]
    pub fn is_fx_active(&self) -> bool {
        self.settings.dsp.is_fx_active()
    }

    #[inline]
    pub fn take_modal_request(&mut self) -> HostModalRequest {
        std::mem::take(&mut self.pending_modal)
    }

    #[inline]
    pub fn peek_modal_request(&self) -> &HostModalRequest {
        &self.pending_modal
    }

    pub(crate) fn emit_modal(&mut self, req: HostModalRequest, host: &mut dyn PlatformHost) {
        host.on_modal_request(&req);
        self.pending_modal = req;
        self.state_dirty = true;
    }

    pub(crate) fn emit_click(&mut self, host: &mut dyn PlatformHost) {
        if self.settings.dsp.menu_click {
            host.trigger_menu_click();
        }
    }

    pub fn reset_eq(&mut self) {
        self.settings.dsp.eq_preamp_tenths_db = 0;
        self.settings.dsp.eq_bands_tenths_db = [0; 10];
        self.settings.eq_bands = crate::config::DEFAULT_EQ_BANDS;
        self.settings.autoeq_profile.clear();
        self.autoeq_cache = None;
    }

    pub(crate) fn ensure_autoeq_cache(
        &mut self,
        query: &str,
        host: &mut dyn PlatformHost,
    ) -> &[crate::host::AutoEqEntry] {
        let profile = self.settings.autoeq_profile.as_str();
        let needs_refresh = match &self.autoeq_cache {
            Some((q, p, _)) => q != query || p != profile,
            None => true,
        };
        if needs_refresh {
            let entries = host.search_autoeq(query);
            self.autoeq_cache = Some((query.to_string(), profile.to_string(), entries));
        }
        &self.autoeq_cache.as_ref().unwrap().2
    }

    pub(crate) fn sync_and_apply_dsp(&mut self, host: &mut dyn PlatformHost) {
        for (b, &g) in self
            .settings
            .eq_bands
            .iter_mut()
            .zip(self.settings.dsp.eq_bands_tenths_db.iter())
        {
            b.gain_tenths_db = g;
        }
        host.apply_dsp(&self.settings);
        host.save_settings(&self.settings);
        self.state_dirty = true;
    }

    pub(crate) fn persist_settings(&mut self, host: &mut dyn PlatformHost) {
        self.settings.theme = ui_colors_to_palette(self.theme);
        self.settings.viz_preset = self.viz_preset as u8;
        self.settings.volume_ddb = self.volume_db() * 10;
        host.save_settings(&self.settings);
        self.state_dirty = true;
    }

    pub fn volume_db(&self) -> i32 {
        ((self.volume_step - 40) as f32 * 1.5).round() as i32
    }

    pub fn set_theme_preset(&mut self, idx: usize, host: &mut dyn PlatformHost) {
        if let Some(preset) = THEME_PRESETS.get(idx) {
            self.theme = palette_to_ui_colors(preset.palette());
            self.settings.theme = preset.palette();
            self.settings.theme_idx = Some(idx);
            self.persist_settings(host);
        }
    }

    pub fn set_custom_theme(
        &mut self,
        bg: u32,
        fg: u32,
        fg1: u32,
        fg2: u32,
        auto_derive: bool,
        host: &mut dyn PlatformHost,
    ) {
        self.theme = if auto_derive {
            derive_4shade_ui(bg & 0xFFFFFF, fg & 0xFFFFFF)
        } else {
            ThemeColors {
                bg_rgb: bg & 0xFFFFFF,
                fg_rgb: fg & 0xFFFFFF,
                fg1_rgb: fg1 & 0xFFFFFF,
                fg2_rgb: fg2 & 0xFFFFFF,
            }
        };
        self.settings.theme = ui_colors_to_palette(self.theme);
        self.settings.theme_idx = None;
        self.persist_settings(host);
    }

    pub fn set_language(&mut self, uk: bool, host: &mut dyn PlatformHost) {
        self.settings.lang = Lang::from_is_uk(uk);
        self.persist_settings(host);
    }

    pub fn set_mono_art(&mut self, mono: bool, host: &mut dyn PlatformHost) {
        self.settings.mono_album_art = mono;
        self.persist_settings(host);
    }

    pub fn set_alt_layout(&mut self, alt: bool, host: &mut dyn PlatformHost) {
        self.settings.alt_now_playing = alt;
        self.persist_settings(host);
    }

    pub fn set_transition(&mut self, kind: u8, host: &mut dyn PlatformHost) {
        self.settings.transition_kind = kind % 6;
        self.persist_settings(host);
    }

    pub fn set_viz_preset(
        &mut self,
        idx: usize,
        viz: Option<&mut VizEngine>,
        host: &mut dyn PlatformHost,
    ) {
        let clamped = idx % VIZ_PRESETS.len();
        self.viz_preset = clamped;
        self.settings.viz_preset = clamped as u8;
        self.viz_custom = false;
        if let Some(v) = viz {
            v.set_preset(clamped);
        }
        self.persist_settings(host);
    }

    pub fn set_viz_invert(
        &mut self,
        invert: bool,
        viz: Option<&mut VizEngine>,
        host: &mut dyn PlatformHost,
    ) {
        self.settings.invert_visualizer = invert;
        if let Some(v) = viz {
            v.set_invert(invert);
        }
        self.persist_settings(host);
    }

    pub fn adjust_volume(
        &mut self,
        delta: i32,
        host: &mut dyn PlatformHost,
        mut ui: Option<&mut UiEngine>,
    ) {
        // `SELECT + VOL ±` adjusts display brightness globally without triggering solo `SELECT`!
        if (self.held_buttons & btn::SELECT) != 0 {
            self.select_solo = false;
            let step = if delta > 0 { 5 } else { -5 };
            self.brightness_pct = (self.brightness_pct as i32 + step).clamp(10, 100) as u8;
            self.settings.brightness = self.brightness_pct;
            host.set_brightness_pct(self.brightness_pct);
            host.save_settings(&self.settings);
            let msg = format!("{}: {}%", self.ts(StrKey::Brightness), self.brightness_pct);
            self.hud_toast("brightness", &msg, 1200, ui.as_deref_mut());
            self.state_dirty = true;
            return;
        }
        self.volume_step = (self.volume_step + delta).clamp(0, 40);
        let norm = self.volume_step as f32 / 40.0;
        if let Some(u) = ui.as_deref_mut() {
            u.hud_volume(norm, self.clock_ms);
        } else {
            self.headless_hud.trigger_volume(norm, self.clock_ms);
        }
        let ddb = self.volume_db() * 10;
        self.settings.volume_ddb = ddb;
        host.set_volume_ddb(ddb);
        self.state_dirty = true;
    }

    pub fn set_hold(&mut self, held: bool, host: &mut dyn PlatformHost) {
        self.hold_locked = held;
        if held {
            self.clear_transient_inputs(host);
        }
        self.state_dirty = true;
    }

    pub fn clear_transient_inputs(&mut self, host: &mut dyn PlatformHost) {
        self.cancel_seek_if_active(host);
        self.held_buttons = 0;
        self.pending_pressed = 0;
        self.pending_np_skip = 0;
        self.b_deferred = false;
        self.a_deferred = false;
        self.select_solo = false;
        self.repeat_btn = 0;
    }

    pub fn sync_from_telemetry(&mut self, tel: AudioTelemetry) {
        self.audio_playing = tel.playing && !tel.paused;
        if tel.playing || tel.paused || tel.pos_ms > 0 {
            self.has_resumable = true;
        }
        if tel.dur_ms > 0 {
            self.dur_ms = tel.dur_ms;
        }
        if !self.seek_active {
            self.play_mode = if tel.playing && !tel.paused {
                PlayMode::Play
            } else if self.has_resumable || tel.paused {
                PlayMode::Pause
            } else {
                PlayMode::Stop
            };
            let mut hold_pos = None;
            if let Some(ref guard) = self.scrub_commit_guard {
                let uri_changed = !guard.uri.is_empty()
                    && !tel.current_uri.is_empty()
                    && tel.current_uri != guard.uri;
                let acked_at_target = tel.seek_gen != guard.prev_seek_gen
                    && tel.pos_ms >= guard.target_ms.saturating_sub(250);
                if uri_changed || acked_at_target || guard.remaining_sec <= 0.0 {
                    self.scrub_commit_guard = None;
                } else {
                    hold_pos = Some(guard.target_ms);
                }
            }
            if let Some(locked_ms) = hold_pos {
                self.pos_ms = locked_ms;
            } else if self.seek_settle_sec <= 0.0 {
                self.pos_ms = tel.pos_ms;
            }
        }
        if !self.queue.is_empty()
            && tel.queue_len == self.queue.len()
            && tel.queue_index < self.queue.len()
        {
            self.queue.set_current_index(tel.queue_index);
            if !tel.current_uri.is_empty() {
                if let Some(ent) = self.queue.entries_mut().get_mut(tel.queue_index) {
                    if ent.uri == tel.current_uri {
                        ent.refresh_missing_tags(&tel.title, &tel.artist, &tel.album, tel.dur_ms);
                    }
                }
            }
        } else if self.queue.is_empty()
            && (tel.playing || tel.paused)
            && !tel.current_uri.is_empty()
            && tel.queue_len == 1
        {
            self.queue.set_from_source(
                vec![QueueEntry::from_track(TrackItem {
                    id: tel.current_uri.clone(),
                    uri: tel.current_uri.clone(),
                    title: tel.title.clone(),
                    artist: tel.artist.clone(),
                    album: tel.album.clone(),
                    codec: tel.codec.clone(),
                    bitdepth: tel.bitdepth.clone(),
                    samplerate: tel.samplerate_label.clone(),
                    duration_ms: tel.dur_ms,
                    is_nsf: tel.is_nsf,
                    nsf_chip_flags: tel.nsf_chip_flags,
                    nsf_loop_ms: tel.nsf_loop_ms,
                    is_cached: true,
                    ..Default::default()
                })],
                0,
                false,
            );
        }
        self.last_telemetry = tel;
    }

    pub(crate) fn finish_seek_state(&mut self, host: &mut dyn PlatformHost) {
        if self.seek_active {
            self.seek_active = false;
            host.set_seek_motor_dir(0, false);
            self.play_mode = if self.audio_playing {
                PlayMode::Play
            } else if self.has_resumable {
                PlayMode::Pause
            } else {
                PlayMode::Stop
            };
        }
        self.seek_dir = 0;
        self.seek_hold_sec = 0.0;
    }

    pub(crate) fn commit_seek_ms(&mut self, target_ms: u32, host: &mut dyn PlatformHost) {
        let prev_seek_gen = self.last_telemetry.seek_gen;
        self.pos_ms = target_ms;
        self.seek_settle_sec = 0.25;
        self.scrub_commit_guard = Some(ScrubCommitGuard {
            target_ms,
            prev_seek_gen,
            remaining_sec: 0.25,
            uri: self.last_telemetry.current_uri.clone(),
        });
        host.seek_ms(target_ms);
    }

    pub(crate) fn cancel_seek_if_active(&mut self, host: &mut dyn PlatformHost) {
        let was_active = self.seek_active;
        self.finish_seek_state(host);
        if was_active && self.audio_playing {
            self.commit_seek_ms(self.last_telemetry.pos_ms, host);
        }
    }

    pub(crate) fn start_transition(&mut self, dir: i8) {
        if self.settings.transition_kind == 0 {
            self.trans_t = 1.0;
        } else {
            self.trans_t = 0.0;
            self.trans_dir = dir;
        }
    }

    pub(crate) fn push_screen(
        &mut self,
        screen: Screen,
        host: &mut dyn PlatformHost,
        ui: Option<&mut UiEngine>,
    ) {
        self.cancel_seek_if_active(host);
        if let Some(u) = ui {
            u.snapshot_fbo_for_transition();
        }
        self.stack.push(screen);
        self.start_transition(1);
        self.state_dirty = true;
    }

    pub(crate) fn pop_screen(&mut self, host: &mut dyn PlatformHost, ui: Option<&mut UiEngine>) {
        self.cancel_seek_if_active(host);
        if self.stack.len() > 1 {
            if let Some(u) = ui {
                u.snapshot_fbo_for_transition();
            }
            self.stack.pop();
            self.start_transition(-1);
            self.state_dirty = true;
        }
    }

    pub(crate) fn hud_toast(
        &mut self,
        key: &str,
        msg: &str,
        hold_ms: u64,
        ui: Option<&mut UiEngine>,
    ) {
        if let Some(u) = ui {
            u.hud_toast(key, msg, hold_ms, self.clock_ms);
        } else {
            self.headless_hud
                .trigger_toast(key, msg, hold_ms, self.clock_ms);
        }
    }

    pub(crate) fn hud_has_active_confirm(&self, ui: Option<&UiEngine>) -> bool {
        match ui {
            Some(u) => u.hud_has_active_confirm(),
            None => self.headless_hud.has_active_confirm(),
        }
    }

    pub(crate) fn hud_top_confirm_id(&self, ui: Option<&UiEngine>) -> Option<u32> {
        match ui {
            Some(u) => u.hud_top_confirm_id(),
            None => self.headless_hud.top_confirm_id(),
        }
    }

    pub(crate) fn hud_confirm_resolve(&mut self, id: u32, ui: Option<&mut UiEngine>) {
        if let Some(u) = ui {
            u.hud_confirm_resolve(id, self.clock_ms);
        } else {
            let _ = self.headless_hud.confirm_resolve(id, self.clock_ms);
        }
    }

    pub(crate) fn spawn_confirm(
        &mut self,
        question: &str,
        detail: &str,
        action: PendingConfirm,
        ui: Option<&mut UiEngine>,
    ) {
        let ok_lbl = self.ts(StrKey::Confirm);
        let cancel_lbl = self.ts(StrKey::Cancel);
        let id = if let Some(u) = ui {
            u.hud_confirm_push(question, detail, ok_lbl, cancel_lbl, self.clock_ms)
        } else {
            self.headless_hud
                .confirm_push(question, detail, ok_lbl, cancel_lbl, self.clock_ms)
        };
        if id != 0 {
            self.pending_confirms.push((id, action));
        }
    }

    pub(crate) fn poll_host_background_tasks(
        &mut self,
        host: &mut dyn PlatformHost,
        mut ui: Option<&mut UiEngine>,
    ) {
        while let Some(st) = host.poll_background_task() {
            if st.finished {
                if let Some((_, handle)) = self.bg_hud_task.take() {
                    if let Some(u) = ui.as_deref_mut() {
                        if st.progress.is_some() {
                            u.hud_progress_update(
                                handle,
                                &st.title,
                                &st.detail,
                                Some(1.0),
                                self.clock_ms,
                            );
                        }
                        u.hud_progress_end(handle, self.clock_ms);
                    }
                }
                if let Some(ref toast) = st.completion_toast {
                    self.hud_toast("bg_done", toast, 2000, ui.as_deref_mut());
                }
                if let Some(Screen::EmptySection { title_en, .. }) = self.stack.last().cloned() {
                    let replacement = match title_en {
                        "Podcasts" if !host.podcasts_list().is_empty() => {
                            Some(Screen::Podcasts { sel: 0 })
                        }
                        "Audiobooks" if !host.audiobooks_list().is_empty() => {
                            Some(Screen::Audiobooks { sel: 0 })
                        }
                        "Videos" if !host.list_movies().is_empty() => {
                            Some(Screen::VideosList { sel: 0 })
                        }
                        "TV Shows" | "Television" if !host.list_tv_shows().is_empty() => {
                            Some(Screen::TvShows { sel: 0 })
                        }
                        "Artists" if !host.library_artists().is_empty() => {
                            Some(Screen::Artists { sel: 0 })
                        }
                        "Albums" if !host.library_albums(None).is_empty() => {
                            Some(Screen::Albums { sel: 0 })
                        }
                        "Genres" if !host.library_genres().is_empty() => {
                            Some(Screen::Genres { sel: 0 })
                        }
                        "Songs"
                            if !host
                                .library_songs(&crate::host::LibrarySongFilter::default())
                                .is_empty() =>
                        {
                            Some(Screen::AllSongs { sel: 0 })
                        }
                        _ => None,
                    };
                    if let Some(next_scr) = replacement {
                        if let Some(top) = self.stack.last_mut() {
                            *top = next_scr;
                        }
                    }
                }
                self.state_dirty = true;
            } else {
                if matches!(
                    st.id.as_str(),
                    "rescan" | "library_rescan" | "server_sync" | "sync_server"
                ) {
                    self.state_dirty = true;
                }
                let existing = self
                    .bg_hud_task
                    .as_ref()
                    .filter(|(tid, _)| tid == &st.id)
                    .map(|(_, h)| *h);
                if let Some(handle) = existing {
                    if let Some(u) = ui.as_deref_mut() {
                        u.hud_progress_update(
                            handle,
                            &st.title,
                            &st.detail,
                            st.progress,
                            self.clock_ms,
                        );
                    }
                } else {
                    if let Some((_, prev_h)) = self.bg_hud_task.take() {
                        if let Some(u) = ui.as_deref_mut() {
                            u.hud_progress_end(prev_h, self.clock_ms);
                        }
                    }
                    let handle = if let Some(u) = ui.as_deref_mut() {
                        u.hud_progress_begin(&st.title, &st.detail, st.progress, self.clock_ms)
                    } else {
                        1
                    };
                    if handle != 0 {
                        self.bg_hud_task = Some((st.id, handle));
                    }
                }
            }
        }
    }

    pub(crate) fn visible_main_rows(&self) -> Vec<MainRowAction> {
        let mut out = Vec::with_capacity(15);
        for id in ALL_MAIN_TOGGLES {
            if self.settings.main_menu_enabled[id as usize] {
                out.push(MainRowAction::Toggleable(id));
            }
        }
        out.push(MainRowAction::Settings);
        out.push(MainRowAction::NowPlaying);
        out
    }

    pub(crate) fn sound_menu_rows(&self) -> [SoundRowAction; 9] {
        [
            SoundRowAction::Equalizer,
            SoundRowAction::Effects,
            SoundRowAction::DjCrossfade,
            SoundRowAction::ReplayGain,
            SoundRowAction::SoundFont,
            SoundRowAction::HeadphoneWarmth,
            SoundRowAction::DirectDac,
            SoundRowAction::Balance,
            SoundRowAction::MenuClick,
        ]
    }

    pub(crate) fn power_menu_rows(&self, host: &dyn PlatformHost) -> Vec<PowerRowAction> {
        let mut out = vec![PowerRowAction::IdlePoweroff, PowerRowAction::SleepTimer];
        if host.is_linux_brick() || !host.is_native_device() {
            out.push(PowerRowAction::CpuFrequency);
        }
        if host.charge_limit_pct().is_some() {
            out.push(PowerRowAction::ChargeLimit);
        }
        if host.is_linux_brick() {
            out.push(PowerRowAction::UsbMtp);
        }
        out
    }

    pub(crate) fn sources_menu_rows(&self, host: &dyn PlatformHost) -> Vec<SourcesRowAction> {
        let mut out = Vec::with_capacity(4);
        out.push(SourcesRowAction::OfflineMode);
        if let Some((done, total)) = host.offline_download_progress() {
            if total > 0 {
                out.push(SourcesRowAction::DownloadingProgress { done, total });
            }
        }
        out.push(SourcesRowAction::Navidrome);
        out.push(SourcesRowAction::Jellyfin);
        out
    }

    pub fn active_nsf_chip_flags_for_ui(&self, host: &dyn PlatformHost) -> Option<ChipFlags> {
        if let Some(flags) = host.get_nsf_chip_flags() {
            return Some(flags);
        }
        let active_uri = self
            .queue
            .current_entry()
            .map(|e| e.uri.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(self.last_telemetry.current_uri.as_str());
        let base_uri = active_uri.split('#').next().unwrap_or(active_uri);
        let uri_is_nsf = crate::filetypes::is_nsf_container_extension(
            crate::filetypes::path_extension_str(base_uri),
        );
        if self.last_telemetry.is_nsf
            || self.last_telemetry.codec.eq_ignore_ascii_case("NSF")
            || uri_is_nsf
        {
            Some(ChipFlags(self.last_telemetry.nsf_chip_flags))
        } else {
            None
        }
    }

    pub fn solo_or_restore_nsf_channel(
        host: &mut dyn PlatformHost,
        chip_flags: ChipFlags,
        row: usize,
    ) {
        let descs = chip_flags.channel_descriptors();
        let Some(target) = descs.get(row) else {
            return;
        };
        let mut valid_mask = 0u16;
        for d in descs {
            valid_mask |= 1u16 << d.bit_index;
        }
        let bit = 1u16 << target.bit_index;
        let solo_mask = valid_mask & !bit;
        let cur = host.get_nsf_mute_mask() & valid_mask;
        if cur == solo_mask {
            host.set_nsf_mute_mask(0);
        } else {
            host.set_nsf_mute_mask(solo_mask);
        }
    }

    pub fn toggle_nsf_channel_row(
        host: &mut dyn PlatformHost,
        chip_flags: ChipFlags,
        row: usize,
    ) {
        let descs = chip_flags.channel_descriptors();
        if row == descs.len() {
            host.set_nsf_mute_mask(0);
        } else if let Some(d) = descs.get(row) {
            let bit = 1u16 << d.bit_index;
            host.set_nsf_mute_mask(host.get_nsf_mute_mask() ^ bit);
        }
    }

    pub fn now_playing_context_actions(&self, host: &mut dyn PlatformHost) -> Vec<NpCtxAction> {
        let active_uri = self
            .queue
            .current_entry()
            .map(|e| e.uri.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(self.last_telemetry.current_uri.as_str());
        let is_nsf = self.active_nsf_chip_flags_for_ui(host).is_some();
        let is_midi = host.is_midi_uri(active_uri)
            || self.last_telemetry.codec.eq_ignore_ascii_case("MIDI")
            || self.last_telemetry.codec.eq_ignore_ascii_case("MID");
        let mut out = Vec::with_capacity(9);
        out.push(NpCtxAction::Queue);
        out.push(NpCtxAction::AddToPlaylist);
        if is_nsf {
            out.push(NpCtxAction::NsfChannels);
            out.push(NpCtxAction::NsfEndlessLoop);
        }
        if is_midi {
            out.push(NpCtxAction::SoundFont);
        }
        out.extend([
            NpCtxAction::Effects,
            NpCtxAction::Shuffle,
            NpCtxAction::Repeat,
            NpCtxAction::SleepTimer,
        ]);
        out
    }

    pub fn queue_context_actions(&self, target_idx: usize) -> Vec<QueueCtxAction> {
        if self.queue.is_empty() || target_idx >= self.queue.len() {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(6);
        out.push(QueueCtxAction::PlayNow);
        if self.queue.can_move_to_play_next(target_idx) {
            out.push(QueueCtxAction::PlayNext);
        }
        out.extend([
            QueueCtxAction::RemoveFromQueue,
            QueueCtxAction::ClearUpcoming,
            QueueCtxAction::ClearQueue,
            QueueCtxAction::SaveAsPlaylist,
        ]);
        out
    }

    pub(crate) fn browse_context_actions(entry: &FsEntry) -> Vec<BrowseCtxAction> {
        if entry.path == "@plugins_hub" {
            return vec![BrowseCtxAction::Open];
        }
        match crate::filetypes::resolve_fs_entry_kind(entry) {
            crate::host::FsEntryKind::Audio => vec![
                BrowseCtxAction::Play,
                BrowseCtxAction::PlayNext,
                BrowseCtxAction::AddToQueue,
                BrowseCtxAction::AddToPlaylist,
                BrowseCtxAction::Rename,
                BrowseCtxAction::Delete,
            ],
            crate::host::FsEntryKind::Dir | crate::host::FsEntryKind::NsfContainer => vec![
                BrowseCtxAction::Play,
                BrowseCtxAction::Shuffle,
                BrowseCtxAction::PlayNext,
                BrowseCtxAction::AddToQueue,
                BrowseCtxAction::AddToPlaylist,
                BrowseCtxAction::Rename,
                BrowseCtxAction::Delete,
            ],
            crate::host::FsEntryKind::Playlist => vec![
                BrowseCtxAction::Play,
                BrowseCtxAction::Shuffle,
                BrowseCtxAction::PlayNext,
                BrowseCtxAction::AddToQueue,
                BrowseCtxAction::Rename,
                BrowseCtxAction::Delete,
            ],
            _ => vec![
                BrowseCtxAction::Open,
                BrowseCtxAction::Rename,
                BrowseCtxAction::Delete,
            ],
        }
    }

    pub(crate) fn track_context_actions(
        tracks: &[TrackItem],
        start_idx: usize,
        is_container: bool,
    ) -> Vec<TrackCtxAction> {
        if is_container {
            let remote_cnt = tracks.iter().filter(|t| t.is_remote).count();
            let uncached_cnt = tracks
                .iter()
                .filter(|t| t.is_remote && !t.is_cached)
                .count();
            let mut out = vec![TrackCtxAction::Play];
            if tracks.len() > 1 {
                out.push(TrackCtxAction::Shuffle);
            }
            out.extend([
                TrackCtxAction::PlayNext,
                TrackCtxAction::AddToQueue,
                TrackCtxAction::AddToPlaylist,
            ]);
            if uncached_cnt > 0 {
                out.push(TrackCtxAction::DownloadOffline);
            } else if remote_cnt > 0 {
                out.push(TrackCtxAction::RemoveOfflineCopy);
            }
            out.push(TrackCtxAction::NowPlaying);
            out
        } else {
            let (has_offline_dl, has_offline_remove) = tracks
                .get(start_idx)
                .map(|t| (t.is_remote && !t.is_cached, t.is_remote && t.is_cached))
                .unwrap_or((false, false));
            let mut out = vec![
                TrackCtxAction::Play,
                TrackCtxAction::PlayNext,
                TrackCtxAction::AddToQueue,
                TrackCtxAction::AddToPlaylist,
            ];
            if tracks.len() > 1 {
                out.push(TrackCtxAction::Shuffle);
            }
            if has_offline_dl {
                out.push(TrackCtxAction::DownloadOffline);
            } else if has_offline_remove {
                out.push(TrackCtxAction::RemoveOfflineCopy);
            }
            out.push(TrackCtxAction::NowPlaying);
            out
        }
    }

    pub(crate) fn playlist_context_actions(
        tracks: &[TrackItem],
        is_remote: bool,
    ) -> Vec<PlaylistCtxAction> {
        let remote_cnt = tracks.iter().filter(|t| t.is_remote).count();
        let uncached_cnt = tracks
            .iter()
            .filter(|t| t.is_remote && !t.is_cached)
            .count();
        let mut out = vec![
            PlaylistCtxAction::Play,
            PlaylistCtxAction::Shuffle,
            PlaylistCtxAction::PlayNext,
            PlaylistCtxAction::AddToQueue,
        ];
        if uncached_cnt > 0 {
            out.push(PlaylistCtxAction::DownloadOffline);
        } else if remote_cnt > 0 {
            out.push(PlaylistCtxAction::RemoveOfflineCopy);
        }
        if !is_remote {
            out.push(PlaylistCtxAction::Rename);
            out.push(PlaylistCtxAction::Delete);
        }
        out
    }

    pub(crate) fn playlist_track_context_actions(
        track: &TrackItem,
        is_remote: bool,
    ) -> Vec<PlaylistTrackCtxAction> {
        let mut out = vec![
            PlaylistTrackCtxAction::Play,
            PlaylistTrackCtxAction::PlayNext,
            PlaylistTrackCtxAction::AddToQueue,
            PlaylistTrackCtxAction::AddToPlaylist,
        ];
        if track.is_remote && !track.is_cached {
            out.push(PlaylistTrackCtxAction::DownloadOffline);
        } else if track.is_remote && track.is_cached {
            out.push(PlaylistTrackCtxAction::RemoveOfflineCopy);
        }
        if !is_remote {
            out.push(PlaylistTrackCtxAction::RemoveFromPlaylist);
        }
        out
    }

    pub(crate) fn enqueue_offline_batch_with_toast(
        &mut self,
        tracks: &[TrackItem],
        host: &mut dyn PlatformHost,
        ui: Option<&mut UiEngine>,
    ) {
        let batch: Vec<(String, String)> = tracks
            .iter()
            .filter(|t| t.is_remote && !t.is_cached)
            .map(|t| {
                let key = if !t.id.is_empty() {
                    t.id.clone()
                } else {
                    t.uri.clone()
                };
                (key, t.title.clone())
            })
            .collect();
        if batch.is_empty() {
            return;
        }
        let enqueued = host.offline_pin_batch(&batch);
        let count = if enqueued > 0 { enqueued } else { batch.len() };
        let msg = if self.is_uk() {
            format!("Завантаження {count} треків")
        } else if count == 1 {
            "Downloading 1 track".to_string()
        } else {
            format!("Downloading {count} tracks")
        };
        self.hud_toast("dl_queued", &msg, 1800, ui);
        self.state_dirty = true;
    }

    pub(crate) fn remove_offline_copies_with_toast(
        &mut self,
        tracks: &[TrackItem],
        host: &mut dyn PlatformHost,
        ui: Option<&mut UiEngine>,
    ) {
        let mut removed = 0usize;
        for t in tracks {
            if t.is_remote && t.is_cached {
                let key = if !t.uri.is_empty() { &t.uri } else { &t.id };
                if host.remove_offline_copy(key) || (!t.id.is_empty() && host.remove_offline_copy(&t.id)) {
                    removed += 1;
                }
            }
        }
        if removed > 0 {
            let msg = self.ts(StrKey::OfflineCopyRemoved);
            self.hud_toast("dl_removed", msg, 1800, ui);
            self.state_dirty = true;
        }
    }

    pub(crate) fn header_state_with_legend<'a>(
        &self,
        title: &'a str,
        legend: &'a str,
        host: &dyn PlatformHost,
    ) -> HeaderState<'a> {
        let (battery_percent, is_charging) = host.battery_status();
        let (is_downloading, download_done, download_total) = host.download_header_badge();
        HeaderState {
            title,
            legend,
            play_mode: self.play_mode,
            battery_percent,
            is_charging,
            is_hold: self.hold_locked,
            is_fx: self.is_fx_active(),
            is_downloading,
            download_done,
            download_total,
            source_icon: host.media_source().header_icon(),
        }
    }

    pub(crate) fn header_state<'a>(
        &self,
        title: &'a str,
        host: &dyn PlatformHost,
    ) -> HeaderState<'a> {
        let (battery_percent, is_charging) = host.battery_status();
        let (is_downloading, download_done, download_total) = host.download_header_badge();
        HeaderState {
            title,
            legend: "",
            play_mode: self.play_mode,
            battery_percent,
            is_charging,
            is_hold: self.hold_locked,
            is_fx: self.is_fx_active(),
            is_downloading,
            download_done,
            download_total,
            source_icon: host.media_source().header_icon(),
        }
    }

    pub fn jump_to_screen(
        &mut self,
        screen_id: &str,
        host: &mut dyn PlatformHost,
        mut ui: Option<&mut UiEngine>,
        mut viz: Option<&mut VizEngine>,
    ) {
        self.cancel_seek_if_active(host);
        if host.uses_in_process_plugins() {
            host.wasm_plugin_force_close();
        }
        if let Some(u) = ui.as_deref_mut() {
            u.snapshot_fbo_for_transition();
        }
        let tel = host.audio_telemetry();
        self.sync_from_telemetry(tel);

        match screen_id {
            "main" => {
                self.stack = vec![Screen::MainMenu { sel: 0 }];
            }
            "now_playing" => {
                if self.last_telemetry.queue_len > 0 || !self.queue.is_empty() {
                    self.has_resumable = true;
                    if self.play_mode == PlayMode::Stop {
                        self.play_mode = PlayMode::Pause;
                    }
                    self.stack = vec![Screen::MainMenu { sel: 0 }, Screen::NowPlaying];
                } else {
                    self.stack = vec![Screen::MainMenu { sel: 0 }];
                    self.hud_toast(
                        "",
                        self.ts(StrKey::NothingToResume),
                        2000,
                        ui.as_deref_mut(),
                    );
                }
            }
            "queue" => {
                let sel = self.queue.current_index();
                self.stack = vec![
                    Screen::MainMenu { sel: 0 },
                    Screen::Playlists { sel: 0 },
                    Screen::Queue { sel },
                ];
            }
            "visualizer" => {
                if let Some(v) = viz.as_deref_mut() {
                    v.set_preset(self.viz_preset);
                }
                self.viz_fade = 0.0;
                self.stack = vec![
                    Screen::MainMenu { sel: 0 },
                    Screen::SettingsMenu { sel: 5 },
                    Screen::VisualizersMenu { sel: 0 },
                    Screen::VisualizerPresets {
                        sel: self.viz_preset,
                    },
                    Screen::VisualizerActive,
                ];
            }
            "themes" => {
                self.stack = vec![
                    Screen::MainMenu { sel: 0 },
                    Screen::SettingsMenu { sel: 0 },
                    Screen::DisplayMenu { sel: 0 },
                    Screen::ThemeList {
                        sel: self.settings.theme_idx.unwrap_or(0),
                    },
                ];
            }
            "keyboard" => {
                let hex = format!("{:06X}", self.theme.bg_rgb);
                self.stack = vec![
                    Screen::MainMenu { sel: 0 },
                    Screen::SettingsMenu { sel: 0 },
                    Screen::DisplayMenu { sel: 1 },
                    Screen::CustomizeThemeMenu { sel: 0 },
                    Screen::Keyboard {
                        target: KbdTarget::HexBackground,
                        text: hex,
                        row: 0,
                        col: 0,
                        caps: true,
                        sym_mode: false,
                        allow_symbols: false,
                        kbd_lang: KbdLang::En,
                    },
                ];
            }
            "sound" => {
                self.stack = vec![
                    Screen::MainMenu { sel: 0 },
                    Screen::SettingsMenu { sel: 1 },
                    Screen::SoundMenu { sel: 0 },
                ];
            }
            "dj_crossfade" => {
                self.stack = vec![
                    Screen::MainMenu { sel: 0 },
                    Screen::SettingsMenu { sel: 1 },
                    Screen::SoundMenu { sel: 3 },
                    Screen::DjCrossfadeMenu { sel: 0 },
                ];
            }
            other if other.starts_with("plugin:") => {
                let pid = &other[7..];
                if host.uses_in_process_plugins() {
                    let launched = if pid == "text_viewer" || pid == "about" {
                        host.wasm_plugin_launch_about(self.is_uk())
                    } else {
                        host.wasm_plugin_launch(pid, None, self.is_uk())
                    };
                    if launched {
                        self.stack = vec![
                            Screen::MainMenu { sel: 1 },
                            Screen::ExtrasMenu { sel: 0 },
                            Screen::PluginsHub { sel: 0 },
                            Screen::PluginActive,
                        ];
                    }
                } else {
                    self.emit_modal(
                        HostModalRequest::LaunchNativePlugin {
                            plugin_id: pid.to_string(),
                            open_path: None,
                        },
                        host,
                    );
                }
            }
            _ => {}
        }
        self.start_transition(1);
        self.state_dirty = true;
    }

    /// Steps input/router/background tasks without requiring an OpenGL context (ideal for unit tests).
    pub fn step_headless(&mut self, dt: f32, host: &mut dyn PlatformHost) {
        let dt = dt.clamp(1.0 / 240.0, 0.1);
        self.clock_ms = self
            .clock_ms
            .saturating_add(((dt * 1000.0).round() as u64).max(1));
        let tel = host.audio_telemetry();
        self.sync_from_telemetry(tel);
        self.poll_host_background_tasks(host, None);
        if self.trans_t < 1.0 {
            self.trans_t = (self.trans_t + dt * 4.6).min(1.0);
        }
        self.handle_input(dt, &[], 48_000, host, None, None);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn tick_and_render(
        &mut self,
        dt: f32,
        pcm_interleaved: &[i16],
        sample_rate: u32,
        win_w: u32,
        win_h: u32,
        host: &mut dyn PlatformHost,
        ui: &mut UiEngine,
        viz: &mut VizEngine,
    ) {
        let dt = dt.clamp(1.0 / 240.0, 0.1);
        self.clock_ms = self
            .clock_ms
            .saturating_add(((dt * 1000.0).round() as u64).max(1));
        ui.hud_set_clock(self.clock_ms);

        let tel = host.audio_telemetry();
        self.sync_from_telemetry(tel);
        self.poll_host_background_tasks(host, Some(ui));

        if self.trans_t < 1.0 {
            self.trans_t = (self.trans_t + dt * 4.6).min(1.0);
        }

        self.handle_input(
            dt,
            pcm_interleaved,
            sample_rate,
            host,
            Some(ui),
            Some(viz),
        );

        let after_tel = host.audio_telemetry();
        let live_anim = after_tel.is_buffering
            || (matches!(self.stack.last(), Some(Screen::SourcesMenu { .. }))
                && host.offline_download_progress().is_some());
        self.sync_from_telemetry(after_tel);
        if live_anim {
            self.state_dirty = true;
        }

        self.render_frame(pcm_interleaved, sample_rate, dt, win_w, win_h, host, ui, viz);
    }

    pub fn state_json(&self, host: &dyn PlatformHost, viz_fine_grain: bool) -> String {
        let screen_tag = match self.stack.last() {
            Some(Screen::MainMenu { .. }) => "main",
            Some(Screen::NowPlaying) => "now_playing",
            Some(Screen::VisualizerActive) => "visualizer",
            Some(Screen::ThemeList { .. } | Screen::CustomizeThemeMenu { .. }) => "themes",
            Some(Screen::Keyboard { .. }) => "keyboard",
            Some(Screen::PluginActive) => {
                if host.wasm_plugin_is_music_quiz() {
                    "music_quiz"
                } else {
                    "plugin"
                }
            }
            Some(
                Screen::SoundMenu { .. }
                | Screen::DjCrossfadeMenu { .. }
                | Screen::TapeModeMenu { .. },
            ) => "sound",
            _ => "menu",
        };
        let title = escape_json(&self.last_telemetry.title);
        let artist = escape_json(&self.last_telemetry.artist);
        let theme_name = self
            .settings
            .theme_idx
            .and_then(|i| THEME_PRESETS.get(i))
            .map(|p| p.name)
            .unwrap_or("Custom");
        let viz_name = if self.viz_custom {
            "Custom Shader"
        } else {
            let p = &VIZ_PRESETS[self.viz_preset % VIZ_PRESETS.len()];
            if self.is_uk() {
                p.name_uk
            } else {
                p.name_en
            }
        };
        let d = &self.settings.dsp;
        format!(
            concat!(
                r##"{{"screen":"{}","playing":{},"trackIndex":{},"trackCount":{},"title":"{}","artist":"{}","##,
                r##""themeIndex":{},"themeName":"{}","bg":"#{:06X}","fg":"#{:06X}","fg1":"#{:06X}","fg2":"#{:06X}","##,
                r##""monoArt":{},"altLayout":{},"transition":{},"uk":{},"hold":{},"volumeStep":{},"volumeDb":{},"##,
                r##""vizPreset":{},"vizName":"{}","vizFine":{},"vizInvert":{},"vizCustom":{},"##,
                r##""eq":{},"autoeq":{},"tape":{},"wow":{},"hiss":{},"sat":{},"hf":{},"stopStart":{},"speed":{},"speedPermille":{},"menuClick":{},"##,
                r##""djMode":{},"djLength":{},"djMaxStretch":{},"djKeepGapless":{},"djQuickCut":{}}}"##
            ),
            screen_tag,
            self.play_mode == PlayMode::Play,
            self.last_telemetry.queue_index,
            self.last_telemetry.queue_len,
            title,
            artist,
            self.settings.theme_idx.map(|i| i as i32).unwrap_or(-1),
            escape_json(theme_name),
            self.theme.bg_rgb,
            self.theme.fg_rgb,
            self.theme.fg1_rgb,
            self.theme.fg2_rgb,
            self.settings.mono_album_art,
            self.settings.alt_now_playing,
            self.settings.transition_kind,
            self.is_uk(),
            self.hold_locked,
            self.volume_step,
            self.volume_db(),
            self.viz_preset,
            escape_json(viz_name),
            viz_fine_grain,
            self.settings.invert_visualizer,
            self.viz_custom,
            d.eq_enabled,
            usize::from(!self.settings.autoeq_profile.is_empty()),
            d.tape_enabled,
            d.tape_wow,
            d.tape_hiss,
            d.tape_sat,
            d.tape_hf_rolloff,
            d.tape_stop_start,
            d.speed_pct,
            d.speed_permille,
            d.menu_click,
            d.dj_mode,
            d.dj_length,
            d.dj_max_stretch,
            d.dj_keep_gapless,
            d.dj_quick_cut,
        )
    }

    pub(crate) fn nav_list(
        &mut self,
        pressed: u32,
        sel: &mut usize,
        count: usize,
        host: &mut dyn PlatformHost,
        ui: Option<&mut UiEngine>,
    ) -> bool {
        let count = count.max(1);
        if (pressed & btn::B) != 0 {
            self.emit_click(host);
            self.pop_screen(host, ui);
            return false;
        }
        if (pressed & btn::UP) != 0 {
            *sel = (*sel + count - 1) % count;
            self.emit_click(host);
            return true;
        }
        if (pressed & btn::DOWN) != 0 {
            *sel = (*sel + 1) % count;
            self.emit_click(host);
            return true;
        }
        if (pressed & btn::L1) != 0 {
            *sel = sel.saturating_sub(LIST_VISIBLE_ROWS);
            self.emit_click(host);
            return true;
        }
        if (pressed & btn::R1) != 0 {
            *sel = (*sel + LIST_VISIBLE_ROWS).min(count.saturating_sub(1));
            self.emit_click(host);
            return true;
        }
        false
    }

    pub(crate) fn set_top_sel(&mut self, new_sel: usize) {
        if let Some(top) = self.stack.last_mut() {
            match top {
                Screen::MainMenu { sel }
                | Screen::Browse { sel, .. }
                | Screen::BrowseContextMenu { sel, .. }
                | Screen::ExtrasMenu { sel }
                | Screen::PluginsHub { sel }
                | Screen::PluginCategory { sel, .. }
                | Screen::Downloads { sel }
                | Screen::DownloadContextMenu { sel, .. }
                | Screen::VideosList { sel }
                | Screen::TvShows { sel }
                | Screen::TvSeasons { sel, .. }
                | Screen::TvEpisodes { sel, .. }
                | Screen::VideoContextMenu { sel }
                | Screen::TrackContextMenu { sel, .. }
                | Screen::Artists { sel }
                | Screen::ArtistAlbums { sel, .. }
                | Screen::ArtistSongs { sel, .. }
                | Screen::Albums { sel }
                | Screen::AlbumSongs { sel, .. }
                | Screen::Genres { sel }
                | Screen::GenreSongs { sel, .. }
                | Screen::AllSongs { sel }
                | Screen::Podcasts { sel }
                | Screen::Audiobooks { sel }
                | Screen::Playlists { sel }
                | Screen::Queue { sel }
                | Screen::QueueContextMenu { sel, .. }
                | Screen::PlaylistTracks { sel, .. }
                | Screen::PlaylistContextMenu { sel, .. }
                | Screen::PlaylistTrackContextMenu { sel, .. }
                | Screen::AddToPlaylistPicker { sel, .. }
                | Screen::NowPlayingContext { sel }
                | Screen::ChaptersList { sel }
                | Screen::SoundFontPicker { sel }
                | Screen::NsfChannels { sel }
                | Screen::NsfContainer { sel, .. }
                | Screen::NsfSfx { sel, .. }
                | Screen::SettingsMenu { sel }
                | Screen::DisplayMenu { sel }
                | Screen::ThemeList { sel }
                | Screen::CustomizeThemeMenu { sel }
                | Screen::MainMenuSettings { sel }
                | Screen::SoundMenu { sel }
                | Screen::DjCrossfadeMenu { sel }
                | Screen::EqualizerMenu { sel }
                | Screen::GraphicEq { sel }
                | Screen::EqPresetsList { sel }
                | Screen::AutoEqList { sel, .. }
                | Screen::EffectsMenu { sel }
                | Screen::TapeModeMenu { sel }
                | Screen::ReverbMenu { sel }
                | Screen::DelayMenu { sel }
                | Screen::ChorusMenu { sel }
                | Screen::FlangerMenu { sel }
                | Screen::ReplayGainMenu { sel }
                | Screen::SourcesMenu { sel }
                | Screen::SourceServerInfo { sel, .. }
                | Screen::AccountsMenu { sel }
                | Screen::LastFmMenu { sel }
                | Screen::ListenBrainzMenu { sel }
                | Screen::LibraryMenu { sel }
                | Screen::LibraryFolderList { sel, .. }
                | Screen::FolderPicker { sel, .. }
                | Screen::VisualizersMenu { sel }
                | Screen::VisualizerPresets { sel }
                | Screen::VisualizerContextMenu { sel }
                | Screen::PowerMenu { sel } => *sel = new_sel,
                _ => {}
            }
        }
    }
}

pub fn find_chapter_in_slice(chapters: &[ChapterTrack], pos_ms: u64) -> Option<usize> {
    if chapters.is_empty() {
        return None;
    }
    let mut idx = 0usize;
    while idx + 1 < chapters.len() && chapters[idx + 1].start_ms <= pos_ms {
        idx += 1;
    }
    Some(idx)
}

pub fn skip_chapter_in_slice(
    chapters: &[ChapterTrack],
    curr_pos_ms: u64,
    dir: i8,
) -> Option<u64> {
    let mut idx = find_chapter_in_slice(chapters, curr_pos_ms)?;
    if dir > 0 {
        if idx + 1 >= chapters.len() {
            return None;
        }
        idx += 1;
    } else if idx > 0
        && curr_pos_ms.saturating_sub(chapters[idx].start_ms) < DEFAULT_CHAPTER_SKIP_THRESH_MS
    {
        idx -= 1;
    }
    Some(chapters[idx].start_ms)
}

pub fn output_sink_label(lang: Lang, sink: AudioSinkKind) -> &'static str {
    match sink {
        AudioSinkKind::SpeakerOrJack {
            jack_plugged: false,
        } => t(lang, StrKey::OutputSpeaker),
        AudioSinkKind::SpeakerOrJack { jack_plugged: true } => t(lang, StrKey::OutputHeadphones),
        AudioSinkKind::Bluetooth => t(lang, StrKey::OutputBluetooth),
        AudioSinkKind::UsbDac => t(lang, StrKey::OutputUsbDac),
    }
}

pub(crate) fn parent_dir_of(path: &str, root: &str) -> Option<(String, String)> {
    let clean = path.trim_end_matches('/');
    let clean_root = root.trim_end_matches('/');
    if clean.is_empty() || clean == clean_root || clean == "/" {
        return None;
    }
    let (parent, child) = clean.rsplit_once('/')?;
    let parent_norm = if parent.is_empty() { "/" } else { parent };
    if !parent_norm.starts_with(clean_root) && clean_root != "/" {
        return None;
    }
    Some((parent_norm.to_string(), child.to_string()))
}

pub(crate) fn has_leading_track_num(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    i > 0
        && i + 1 < bytes.len()
        && matches!(bytes[i], b'.' | b')' | b'-')
        && bytes[i + 1] == b' '
}

/// Progressive 60 FPS hold-to-seek inertia curve (`ms` of track time per `1.0s` of active scrub):
/// - `t = 0.0s .. 0.8s`: `3_000 ms/s` (`3x` fine nudge) -> smooth quadratic ramp to `8_000 ms/s` (`8x`)
/// - `t = 0.8s .. 2.2s`: smooth quadratic ramp from `8_000 ms/s` -> `25_000 ms/s` (`25x`)
/// - `t = 2.2s .. 4.5s+`: smooth ramp from `25_000 ms/s` -> `max(60_000 ms/s, dur_ms * 0.12 / s)`
///   so a 4-minute song crosses end-to-end in ~3.5s and multi-hour `.m4b` audiobooks accelerate
///   up to `~14 min/sec` (2h) / `~72 min/sec` (10h) without feeling flat or sluggish.
pub fn compute_scrub_rate_ms_per_sec(hold_over_sec: f32, dur_ms: u32) -> f32 {
    let t = (hold_over_sec as f64).max(0.0);
    if t < 0.8 {
        let u = t / 0.8;
        (3_000.0 + 5_000.0 * u * u) as f32
    } else if t < 2.2 {
        let u = (t - 0.8) / 1.4;
        (8_000.0 + 17_000.0 * u * u) as f32
    } else {
        let peak = (dur_ms as f64 * 0.12).max(60_000.0);
        let u = ((t - 2.2) / 2.3).clamp(0.0, 1.0);
        (25_000.0 + (peak - 25_000.0) * u) as f32
    }
}

pub fn fmt_ms(ms: u32) -> String {
    let total_s = ms / 1000;
    let h = total_s / 3600;
    let m = (total_s % 3600) / 60;
    let s = total_s % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

pub(crate) fn escape_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            c => out.push(c),
        }
    }
    out
}
