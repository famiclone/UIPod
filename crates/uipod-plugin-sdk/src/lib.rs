//! Official pure-Rust SDK and versioned C-ABI for UIPod native plugins (`.uipod` / `.so`).
//!
//! Modelled directly on Rockbox's `.rock` + `struct plugin_api*` architecture, upgraded
//! for UIPod's 1024x768 OpenGL ES 3.0 GPU vector canvas, `Geologica` typography,
//! 4-shade iPod Mini theme palette (`bg`, `fg`, `fg1`, `fg2`), and J2ME-style native
//! system menus (`PluginKind::Utility` vs `PluginKind::MenuDriven`).

use std::ffi::{c_char, CStr, CString};
use std::fs;
use std::path::{Path, PathBuf};

pub mod puzzle_kit;
pub mod svg_sprite;
pub mod ui;

/// Magic identifier `"UIPP"` (`0x5549_5050`) stored in [`UIPodPluginDescriptor::magic`].
pub const UIPOD_PLUGIN_MAGIC: u32 = 0x5549_5050;

/// Host/Plugin ABI version checked by the loader before invoking `run`.
pub const UIPOD_PLUGIN_API_VERSION: u32 = 13;

/// Exact byte size of [`PluginTrackAnalysis`] (`512` bytes).
pub const TRACK_ANALYSIS_RECORD_BYTES: usize = 512;

/// Exact byte size of [`PluginLiveTelemetry`] (`608` bytes).
pub const LIVE_TELEMETRY_BYTES: usize = 608;

/// Exact byte size of [`PluginDjDeckTelemetry`] (`264` bytes).
pub const DJ_DECK_TELEMETRY_BYTES: usize = 264;

/// Exact byte size of [`PluginDjTelemetry`] (`548` bytes).
pub const DJ_TELEMETRY_BYTES: usize = 548;

/// Symbol name exported by every `.uipod` shared library.
pub const UIPOD_PLUGIN_ENTRY_SYMBOL: &[u8] = b"uipod_plugin_descriptor\0";

pub const SCREEN_WIDTH: usize = 1024;
pub const SCREEN_HEIGHT: usize = 768;
/// Y coordinate where usable content begins when `show_header == true` (`Header` ends at `y = 116`).
pub const CONTENT_TOP_Y: f32 = 136.0;

/// Plugin category matching Rockbox's `Games` / `Apps` / `Demos` / `Viewers` split.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginCategory {
    Game = 0,
    App = 1,
    Demo = 2,
    Viewer = 3,
}

impl PluginCategory {
    pub const fn from_u32(v: u32) -> Self {
        match v {
            0 => Self::Game,
            1 => Self::App,
            2 => Self::Demo,
            _ => Self::Viewer,
        }
    }
}

/// Plugin lifecycle & exit model:
/// - [`PluginKind::Utility`]: lightweight utility/demo (e.g. Stopwatch, LCD Plasma) closed directly via `B`.
/// - [`PluginKind::MenuDriven`]: J2ME-style full-featured game/viewer where `B` remains an ordinary
///   in-plugin button and `MENU` / `START` opens the native UIPod System Menu (`New Game`, `Save Game`,
///   `Options`, `Exit`).
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginKind {
    Utility = 0,
    MenuDriven = 1,
}

impl PluginKind {
    pub const fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::MenuDriven,
            _ => Self::Utility,
        }
    }
}

/// Hardware button bitmasks on TrimUI Brick.
pub mod btn {
    pub const A: u32 = 0x0000_0001;
    pub const B: u32 = 0x0000_0002;
    pub const X: u32 = 0x0000_0004;
    pub const Y: u32 = 0x0000_0008;
    pub const UP: u32 = 0x0000_0010;
    pub const DOWN: u32 = 0x0000_0020;
    pub const LEFT: u32 = 0x0000_0040;
    pub const RIGHT: u32 = 0x0000_0080;
    pub const START: u32 = 0x0000_0100;
    pub const SELECT: u32 = 0x0000_0200;
    pub const L: u32 = 0x0000_0400;
    pub const R: u32 = 0x0000_0800;
    pub const L2: u32 = 0x0000_1000;
    pub const R2: u32 = 0x0000_2000;
    pub const MENU: u32 = 0x0001_0000;
    /// Host-synthesized idempotent pre-sleep / suspend signal (`POWER` screen sleep, daemon detach, etc.).
    pub const SUSPEND_MENU: u32 = 0x4000_0000;
}

/// Dedicated `UIPodPluginInput` (`PluginInput::pressed`) flag instructing stateful plugins to
/// idempotently open their context menu (if in active gameplay) and atomically flush state to disk.
pub const UIPOD_INPUT_SUSPEND_MENU: u32 = btn::SUSPEND_MENU;

/// Alias matching `TASK_SPEC` `UIPodPluginInput`.
pub type UIPodPluginInput = PluginInput;

/// `Geologica` / `Noto Serif` font weight selector for GPU canvas text rendering.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontWeight {
    Regular = 0,
    Medium = 1,
    SemiBold = 2,
    Bold = 3,
}

/// Optional style bit-flags combined with `FontWeight as u8` in [`HostContext::draw_text_styled`]
/// and [`HostContext::measure_text_styled`].
pub const FONT_STYLE_ITALIC: u8 = 0x04;
pub const FONT_STYLE_SERIF: u8 = 0x08;

/// Horizontal text alignment for [`HostContext::draw_text`].
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlign {
    Left = 0,
    Center = 1,
    Right = 2,
}

/// Active 4-shade iPod Mini theme palette (`0xRRGGBB`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PluginTheme {
    pub bg: u32,
    pub fg: u32,
    pub fg1: u32,
    pub fg2: u32,
}

/// Real-time state of a single hardware APU sound channel (`2A03` + `VRC6`/`MMC5`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PluginChannelState {
    pub active: u8,
    pub muted: u8,
    pub onset_trigger: u8,
    pub duty_or_mode: u8,
    pub volume: f32,
    pub freq_hz: f32,
}

/// Lock-free 60 FPS hardware APU channel telemetry snapshot passed from host to `.uipod` plugins.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PluginApuTelemetry {
    /// `1` when an `.nsf` / `.nsfe` chiptune is actively providing APU telemetry, `0` otherwise.
    pub has_apu_telemetry: u8,
    pub channel_count: u8,
    pub chip_flags: u8,
    pub reserved: u8,
    pub mute_mask: u16,
    pub pad: u16,
    pub channels: [PluginChannelState; 8],
}

impl PluginApuTelemetry {
    #[inline]
    pub const fn is_available(&self) -> bool {
        self.has_apu_telemetry != 0
    }

    #[inline]
    pub fn channel(&self, idx: usize) -> Option<&PluginChannelState> {
        let count = (self.channel_count as usize).min(8);
        if self.is_available() && idx < count {
            Some(&self.channels[idx])
        } else {
            None
        }
    }

    /// Returns audible `[0.0..=1.0]` amplitude of channel `idx` (`0.0` when muted or inactive).
    #[inline]
    pub fn audible_volume(&self, idx: usize) -> f32 {
        match self.channel(idx) {
            Some(c) if c.active != 0 && c.muted == 0 => c.volume.clamp(0.0, 1.0),
            _ => 0.0,
        }
    }

    /// Returns `true` if channel `idx` triggered a fresh note/envelope onset on this frame.
    #[inline]
    pub fn audible_onset(&self, idx: usize) -> bool {
        matches!(
            self.channel(idx),
            Some(c) if c.active != 0 && c.muted == 0 && c.onset_trigger != 0
        )
    }

    /// Combined melodic lead trigger (`2A03 Pulse 1/2` + expansion `Pulse 1/2`) in `[0.0..=1.0]`.
    pub fn lead_trigger(&self) -> f32 {
        if !self.is_available() {
            return 0.0;
        }
        let mut v = 0.0f32;
        for idx in [0usize, 1, 5, 6] {
            let mut ch_v = self.audible_volume(idx);
            if self.audible_onset(idx) {
                ch_v = (ch_v + 0.35).min(1.0);
            }
            v = v.max(ch_v);
        }
        v
    }

    /// Combined bassline trigger (`2A03 Triangle` + `VRC6 Sawtooth`) in `[0.0..=1.0]`.
    pub fn bass_trigger(&self) -> f32 {
        if !self.is_available() {
            return 0.0;
        }
        let mut tri = self.audible_volume(2);
        if self.audible_onset(2) {
            tri = (tri + 0.40).min(1.0);
        }
        // VRC6 Sawtooth sits at index 7 when VRC6 (`bit 0`) is active
        let saw = if (self.chip_flags & 1) != 0 {
            let mut s = self.audible_volume(7);
            if self.audible_onset(7) {
                s = (s + 0.35).min(1.0);
            }
            s
        } else {
            0.0
        };
        tri.max(saw)
    }

    /// Combined percussion trigger (`2A03 Noise` + `2A03 DPCM`) in `[0.0..=1.0]`.
    pub fn percussion_trigger(&self) -> f32 {
        if !self.is_available() {
            return 0.0;
        }
        let mut ns = self.audible_volume(3);
        if self.audible_onset(3) {
            ns = (ns + 0.45).min(1.0);
        }
        let mut dp = self.audible_volume(4);
        if self.audible_onset(4) {
            dp = (dp + 0.50).min(1.0);
        }
        ns.max(dp)
    }
}

/// Bitflags in [`PluginLiveTelemetry::beat_flags`].
pub mod beat_flag {
    pub const FIRE_BEAT: u8 = 1 << 0;
    pub const FIRE_STRONG_BEAT: u8 = 1 << 1;
    pub const FIRE_BAR: u8 = 1 << 2;
    pub const FIRE_HALF_BEAT: u8 = 1 << 3;
}

/// Persistent per-track analysis record (`512` bytes exact, C-ABI compatible with `UTI1` disk format).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PluginTrackAnalysis {
    pub key_hash: u64,
    pub record_crc32: u32,
    pub subtrack_index: u16,
    pub channels: u8,
    pub analysis_flags: u8,
    pub duration_ms: u32,
    pub sample_rate: u32,
    pub bpm: f32,
    pub bpm_confidence: f32,
    pub first_beat_offset_ms: u32,
    pub tag_tbpm: f32,
    /// Normalized 5-band spectral balance: `[sub_bass, bass, mid, high_mid, treble]`.
    pub tonal_balance: [f32; 5],
    pub avg_rms: f32,
    pub crest_factor: f32,
    pub kick_baseline: f32,
    pub snare_baseline: f32,
    pub title: [u8; 64],
    pub artist: [u8; 56],
    pub album: [u8; 40],
    pub genre: [u8; 20],
    /// Quantized (`0..=255`) 256-bucket structural energy contour across `0%..100%` of track duration.
    pub energy_contour: [u8; 256],
}

impl Default for PluginTrackAnalysis {
    fn default() -> Self {
        Self {
            key_hash: 0,
            record_crc32: 0,
            subtrack_index: 0xFFFF,
            channels: 2,
            analysis_flags: 0,
            duration_ms: 0,
            sample_rate: 44_100,
            bpm: 120.0,
            bpm_confidence: 0.0,
            first_beat_offset_ms: 0,
            tag_tbpm: 0.0,
            tonal_balance: [0.2; 5],
            avg_rms: 0.12,
            crest_factor: 4.0,
            kick_baseline: 0.05,
            snare_baseline: 0.05,
            title: [0; 64],
            artist: [0; 56],
            album: [0; 40],
            genre: [0; 20],
            energy_contour: [128; 256],
        }
    }
}

impl PluginTrackAnalysis {
    #[inline]
    pub const fn is_valid(&self) -> bool {
        self.key_hash != 0
    }

    /// Interpolates the normalized `[0.0..=1.0]` structural energy contour at `pos_ms`.
    pub fn contour_at_ms(&self, pos_ms: u32) -> f32 {
        if self.duration_ms == 0 {
            return (self.energy_contour[0] as f32) * (1.0 / 255.0);
        }
        let frac = ((pos_ms as f32) / (self.duration_ms as f32)).clamp(0.0, 1.0) * 255.0;
        let i0 = (frac.floor() as usize).min(255);
        let i1 = (i0 + 1).min(255);
        let t = frac - (i0 as f32);
        let v0 = self.energy_contour[i0] as f32;
        let v1 = self.energy_contour[i1] as f32;
        ((v0 + (v1 - v0) * t) * (1.0 / 255.0)).clamp(0.0, 1.0)
    }
}

/// Lock-free 60+ FPS real-time audio & rhythm telemetry snapshot (`608` bytes exact).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PluginLiveTelemetry {
    pub track_key_hash: u64,
    pub beat_index: u64,
    pub seq_generation: u32,
    /// `0 = Stopped`, `1 = Playing`, `2 = Paused`
    pub status: u8,
    pub has_analysis: u8,
    /// `0..=3` beat within `4/4` bar (`0` & `2` = strong beats).
    pub bar_beat: u8,
    /// Bitmask of [`beat_flag`] edges crossed on this snapshot.
    pub beat_flags: u8,
    pub playhead_ms: u32,
    pub duration_ms: u32,
    pub sample_rate: u32,
    pub output_latency_ms: f32,
    pub bpm: f32,
    pub bpm_confidence: f32,
    pub beat_phase: f32,
    pub bar_phase: f32,
    pub kick_impulse: f32,
    pub snare_impulse: f32,
    pub structural_energy: f32,
    pub vu_l: f32,
    pub vu_r: f32,
    pub vu_peak_l: f32,
    pub vu_peak_r: f32,
    pub bands_5: [f32; 5],
    pub spectrum_64: [u8; 64],
    pub spectrum_peak_64: [u8; 64],
    pub waveform_256: [i8; 256],
    /// Beat-quantized `1/16`-bar (`4` sub-steps per quarter-note beat) amplitude bars (`0..=255`).
    pub beat_substeps_16: [u8; 16],
    pub apu: PluginApuTelemetry,
}

const _: () = assert!(core::mem::size_of::<PluginTrackAnalysis>() == TRACK_ANALYSIS_RECORD_BYTES);
const _: () = assert!(core::mem::size_of::<PluginLiveTelemetry>() == LIVE_TELEMETRY_BYTES);

/// Target deck selector for Manual Dual-Deck DJ APIs (`v11+`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DjDeckId {
    DeckA = 0,
    DeckB = 1,
}

impl DjDeckId {
    #[inline]
    pub const fn from_u8(v: u8) -> Self {
        if v == 0 {
            Self::DeckA
        } else {
            Self::DeckB
        }
    }

    #[inline]
    pub const fn opposite(self) -> Self {
        match self {
            Self::DeckA => Self::DeckB,
            Self::DeckB => Self::DeckA,
        }
    }

    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Cue point transport action (`v11+`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DjCueAction {
    /// Instant `< 5 ms` anti-click cosine jump back to Cue and pause.
    CueReturn = 0,
    /// Instant `< 5 ms` anti-click cosine jump back to Cue and continue playing (Cue Stutter).
    CueStutter = 1,
    /// Stamp a new Cue point at the deck's current playhead.
    SetCueHere = 2,
}

impl DjCueAction {
    #[inline]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::CueStutter,
            2 => Self::SetCueHere,
            _ => Self::CueReturn,
        }
    }
}

/// Time-stretch / pitch mode per deck (`v11+`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DjTempoMode {
    /// Pitch-locked WSOLA time stretcher.
    #[default]
    MasterTempo = 0,
    /// Classic turntable Hermite resampler (pitch shifts with speed).
    Vinyl = 1,
}

impl DjTempoMode {
    #[inline]
    pub const fn from_u8(v: u8) -> Self {
        if v == 1 {
            Self::Vinyl
        } else {
            Self::MasterTempo
        }
    }
}

/// Seamless RAM-buffered beat loop length (`v11+`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DjLoopLength {
    #[default]
    Off = 0,
    Beats4 = 1,
    Beats2 = 2,
    Beat1 = 3,
    HalfBeat = 4,
}

impl DjLoopLength {
    #[inline]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Beats4,
            2 => Self::Beats2,
            3 => Self::Beat1,
            4 => Self::HalfBeat,
            _ => Self::Off,
        }
    }

    #[inline]
    pub const fn next_cycle(self) -> Self {
        match self {
            Self::Off => Self::Beats4,
            Self::Beats4 => Self::Beats2,
            Self::Beats2 => Self::Beat1,
            Self::Beat1 => Self::HalfBeat,
            Self::HalfBeat => Self::Off,
        }
    }

    #[inline]
    pub const fn beats_f32(self) -> Option<f32> {
        match self {
            Self::Off => None,
            Self::Beats4 => Some(4.0),
            Self::Beats2 => Some(2.0),
            Self::Beat1 => Some(1.0),
            Self::HalfBeat => Some(0.5),
        }
    }

    #[inline]
    pub const fn badge_label(self) -> Option<&'static str> {
        match self {
            Self::Off => None,
            Self::Beats4 => Some("LOOP 4"),
            Self::Beats2 => Some("LOOP 2"),
            Self::Beat1 => Some("LOOP 1"),
            Self::HalfBeat => Some("LOOP 1/2"),
        }
    }
}

/// Track source selector for Quick Track Loader (`v11+`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DjTrackSource {
    Queue = 0,
    Favourites = 1,
    Library = 2,
}

impl DjTrackSource {
    #[inline]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Queue,
            1 => Self::Favourites,
            _ => Self::Library,
        }
    }
}

/// Per-deck real-time telemetry & zoomed 4-beat (`24-bar`) discrete waveform (`264` bytes exact).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PluginDjDeckTelemetry {
    pub loaded: u8,
    pub playing: u8,
    pub loop_beats: u8,
    pub sync_locked: u8,
    pub elapsed_ms: u32,
    pub remaining_ms: u32,
    pub duration_ms: u32,
    pub cue_ms: u32,
    pub native_bpm: f32,
    pub effective_bpm: f32,
    pub beat_phase: f32,
    pub bar_phase: f32,
    pub filter_val: f32,
    /// `6 sub-steps per beat x 4 beats` (`-2 beats .. +2 beats` centered on playhead), peak `0..=255`.
    pub bars_peak_24: [u8; 24],
    /// Low-frequency (`< 160 Hz`) kick weight (`0..=255`) per bar for kick vs. off-beat shading.
    pub bars_kick_24: [u8; 24],
    pub title: [u8; 96],
    pub artist: [u8; 80],
}

impl Default for PluginDjDeckTelemetry {
    fn default() -> Self {
        Self {
            loaded: 0,
            playing: 0,
            loop_beats: 0,
            sync_locked: 0,
            elapsed_ms: 0,
            remaining_ms: 0,
            duration_ms: 0,
            cue_ms: 0,
            native_bpm: 120.0,
            effective_bpm: 120.0,
            beat_phase: 0.0,
            bar_phase: 0.0,
            filter_val: 0.0,
            bars_peak_24: [0; 24],
            bars_kick_24: [0; 24],
            title: [0; 96],
            artist: [0; 80],
        }
    }
}

impl PluginDjDeckTelemetry {
    #[inline]
    pub fn title_str(&self) -> &str {
        let end = self.title.iter().position(|&b| b == 0).unwrap_or(self.title.len());
        core::str::from_utf8(&self.title[..end]).unwrap_or("")
    }

    #[inline]
    pub fn artist_str(&self) -> &str {
        let end = self.artist.iter().position(|&b| b == 0).unwrap_or(self.artist.len());
        core::str::from_utf8(&self.artist[..end]).unwrap_or("")
    }

    #[inline]
    pub const fn loop_length(&self) -> DjLoopLength {
        DjLoopLength::from_u8(self.loop_beats)
    }
}

/// Lock-free 60 FPS Manual Dual-Deck DJ telemetry snapshot (`548` bytes exact).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct PluginDjTelemetry {
    pub seq_generation: u32,
    pub session_active: u8,
    pub bass_swap_enabled: u8,
    pub tempo_mode: u8,
    pub reserved: u8,
    pub crossfader: f32,
    pub analog_lx: i16,
    pub analog_ly: i16,
    pub analog_rx: i16,
    pub analog_ry: i16,
    pub decks: [PluginDjDeckTelemetry; 2],
}

const _: () = assert!(core::mem::size_of::<PluginDjDeckTelemetry>() == DJ_DECK_TELEMETRY_BYTES);
const _: () = assert!(core::mem::size_of::<PluginDjTelemetry>() == DJ_TELEMETRY_BYTES);

impl Default for PluginLiveTelemetry {
    fn default() -> Self {
        Self {
            track_key_hash: 0,
            beat_index: 0,
            seq_generation: 0,
            status: 0,
            has_analysis: 0,
            bar_beat: 0,
            beat_flags: 0,
            playhead_ms: 0,
            duration_ms: 0,
            sample_rate: 44_100,
            output_latency_ms: 25.0,
            bpm: 120.0,
            bpm_confidence: 0.0,
            beat_phase: 0.0,
            bar_phase: 0.0,
            kick_impulse: 0.0,
            snare_impulse: 0.0,
            structural_energy: 0.5,
            vu_l: 0.0,
            vu_r: 0.0,
            vu_peak_l: 0.0,
            vu_peak_r: 0.0,
            bands_5: [0.0; 5],
            spectrum_64: [0; 64],
            spectrum_peak_64: [0; 64],
            waveform_256: [0; 256],
            beat_substeps_16: [0; 16],
            apu: PluginApuTelemetry::default(),
        }
    }
}

/// Snapshot of button edges, held buttons, and system requests from a single poll step.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct PluginInput {
    /// Bitmask of buttons newly pressed (or key-repeated) during this poll.
    pub pressed: u32,
    /// Real-time bitmask of buttons currently held down (`button_status()`).
    pub held: u32,
    /// `true` if the user held `B` for Home (in `Utility` plugins), connected USB, or triggered poweroff.
    pub should_exit: bool,
    /// `true` if the user pressed `MENU` or `START` requesting the J2ME-style system menu.
    pub menu_requested: bool,
}

impl PluginInput {
    #[inline]
    pub const fn pressed(&self, mask: u32) -> bool {
        (self.pressed & mask) != 0
    }

    #[inline]
    pub const fn held(&self, mask: u32) -> bool {
        (self.held & mask) != 0
    }

    /// Returns `true` when the host is suspending (e.g. `POWER` screen-sleep, `MENU + START`
    /// daemon detach, or `SIGTERM`) and requires the plugin to idempotently open its context menu
    /// and atomically flush current state to disk.
    #[inline]
    pub const fn suspend_to_menu(&self) -> bool {
        (self.pressed & UIPOD_INPUT_SUSPEND_MENU) != 0
    }

    #[inline]
    pub const fn with_suspend_to_menu(mut self) -> Self {
        self.pressed |= UIPOD_INPUT_SUSPEND_MENU;
        self
    }
}

/// C-ABI descriptor for a single row in the native UIPod System Menu (`HostContext::show_menu`).
#[repr(C)]
pub struct UIPodPluginMenuItem {
    pub label: *const c_char,
    pub value: *const c_char,
    pub has_chevron: bool,
}

/// High-level Rust builder for a row in a J2ME-style plugin system menu.
#[derive(Debug, Clone, Copy)]
pub struct MenuItem<'a> {
    pub label: &'a str,
    pub value: Option<&'a str>,
    pub has_chevron: bool,
}

impl<'a> MenuItem<'a> {
    /// Plain command row (e.g. `"Continue"`, `"New Game"`, `"Save Game"`, `"Exit"`).
    #[inline]
    pub const fn action(label: &'a str) -> Self {
        Self {
            label,
            value: None,
            has_chevron: false,
        }
    }

    /// Setting/choice row showing its current value on the right (e.g. `"Ghost Piece"` -> `"On"`).
    #[inline]
    pub const fn option(label: &'a str, value: &'a str) -> Self {
        Self {
            label,
            value: Some(value),
            has_chevron: false,
        }
    }

    /// Submenu row with a right-side chevron `>` (e.g. `"Options"`).
    #[inline]
    pub const fn submenu(label: &'a str) -> Self {
        Self {
            label,
            value: None,
            has_chevron: true,
        }
    }
}

/// Result returned when the native UIPod System Menu closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuOutcome {
    /// User activated row `index` with `A` (or `LEFT` / `RIGHT` on an option row).
    Selected(usize),
    /// User dismissed the menu with `B`, `START`, or `MENU` to return to the plugin.
    Cancelled,
    /// System interrupt (Hold-`B` Home inside menu, USB connected, or poweroff) — save & exit immediately.
    ForceExit,
}

/// Directional result returned by [`HostContext::show_menu_dir`] supporting `< Value >` `Left`/`Right` cycling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuDirOutcome {
    /// User pressed `A` (`dir = 0`), `RIGHT` (`dir = 1`), or `LEFT` (`dir = -1`) on row `index`.
    Activated { index: usize, dir: i32 },
    /// User dismissed the menu with `B`, `START`, or `MENU`.
    Cancelled,
    /// System interrupt (Hold-`B` Home, USB, or poweroff) — save & exit immediately.
    ForceExit,
}

/// Function-pointer table passed from the UIPod host into every running plugin
/// (the direct Rust equivalent of Rockbox's `struct plugin_api`).
#[repr(C)]
pub struct UIPodPluginApi {
    pub api_version: u32,

    /* ---- Timing, Localization & Persistent Storage ---- */
    pub get_ticks_ms: extern "C" fn() -> u64,
    pub sleep_ms: extern "C" fn(ms: u32),
    /// `0 = English`, `1 = Ukrainian`
    pub get_language: extern "C" fn() -> u32,
    pub get_data_dir: unsafe extern "C" fn(out: *mut c_char, cap: usize) -> usize,

    /* ---- 4-Color Theme & GPU Vector 2D Canvas (`1024x768`) ---- */
    pub get_theme: extern "C" fn() -> PluginTheme,
    pub canvas_begin: unsafe extern "C" fn(bg_rgb: u32, show_header: bool, title: *const c_char),
    pub canvas_fill_rect:
        extern "C" fn(x: f32, y: f32, w: f32, h: f32, radius: f32, rgb: u32),
    pub canvas_stroke_rect:
        extern "C" fn(x: f32, y: f32, w: f32, h: f32, radius: f32, stroke_w: f32, rgb: u32),
    pub canvas_fill_circle: extern "C" fn(cx: f32, cy: f32, r: f32, rgb: u32),
    pub canvas_draw_line:
        extern "C" fn(x0: f32, y0: f32, x1: f32, y1: f32, stroke_w: f32, rgb: u32),
    pub canvas_draw_text: unsafe extern "C" fn(
        x: f32,
        y: f32,
        text: *const c_char,
        font_size: f32,
        weight: u8,
        align: u8,
        rgb: u32,
    ) -> f32,
    pub canvas_measure_text:
        unsafe extern "C" fn(text: *const c_char, font_size: f32, weight: u8) -> f32,
    pub canvas_draw_progress_bar:
        extern "C" fn(x: f32, y: f32, w: f32, h: f32, progress: f32),
    pub canvas_draw_scrollbar: extern "C" fn(
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        total: usize,
        start: usize,
        visible: usize,
    ),
    pub canvas_present: extern "C" fn(),

    /* ---- Direct Raw 24-bit `{B, G, R}` Framebuffer (`1024 * 768 * 3`) ---- */
    pub fb_ptr: extern "C" fn() -> *mut u8,
    pub fb_present: extern "C" fn(),

    /* ---- Input, Native J2ME-Style System Menu, Keyboard & Dialogs ---- */
    pub poll_input: extern "C" fn(timeout_ms: u32) -> PluginInput,
    pub show_menu: unsafe extern "C" fn(
        title: *const c_char,
        items: *const UIPodPluginMenuItem,
        count: usize,
        initial_sel: usize,
    ) -> i32,
    pub keyboard_input:
        unsafe extern "C" fn(buf: *mut c_char, cap: usize, allow_symbols: bool) -> bool,
    pub show_splash: unsafe extern "C" fn(message: *const c_char, duration_ms: u32),

    /* ---- Background Audio Playback & Metadata ---- */
    /// `0 = Stopped`, `1 = Playing`, `2 = Paused`
    pub audio_status: extern "C" fn() -> u32,
    pub audio_toggle_play_pause: extern "C" fn(),
    pub audio_next: extern "C" fn(),
    pub audio_prev: extern "C" fn(),
    pub audio_seek_ms: extern "C" fn(pos_ms: u32),
    pub audio_current_track: unsafe extern "C" fn(
        path_out: *mut c_char,
        path_cap: usize,
        title_out: *mut c_char,
        title_cap: usize,
        artist_out: *mut c_char,
        artist_cap: usize,
        pos_ms_out: *mut u32,
        len_ms_out: *mut u32,
    ) -> bool,
    /// Reads up to `max_frames` interleaved S16 stereo PCM frames (`L, R` = `2 * i16` per frame):
    /// - `ahead_ms == 0`: live pre-volume PCM currently playing at the ALSA sink.
    /// - `ahead_ms > 0`: lookahead PCM `ahead_ms` ahead in Rockbox's decoded `pcmbuf`
    ///   (compensated for hardware ALSA output latency).
    pub audio_read_pcm:
        unsafe extern "C" fn(ahead_ms: u32, out_stereo: *mut i16, max_frames: usize) -> usize,
    pub audio_play_track: unsafe extern "C" fn(path: *const c_char, start_ms: u32) -> bool,
    pub audio_stop: extern "C" fn(),

    /* ---- Unified Music Library Access ---- */
    pub library_track_count: extern "C" fn() -> usize,
    pub library_track_at: unsafe extern "C" fn(
        index: usize,
        path_out: *mut c_char,
        path_cap: usize,
        artist_out: *mut c_char,
        artist_cap: usize,
        title_out: *mut c_char,
        title_cap: usize,
        duration_ms_out: *mut u32,
    ) -> bool,

    /* ---- Responsive Canvas Extension (v6+) ---- */
    pub canvas_begin_responsive: unsafe extern "C" fn(
        bg_rgb: u32,
        show_header: bool,
        title: *const c_char,
        out_w: *mut f32,
        out_h: *mut f32,
    ),
    pub get_responsive_size: unsafe extern "C" fn(out_w: *mut f32, out_h: *mut f32),

    /* ---- Hardware APU Channel Telemetry Extension (v7+) ---- */
    pub audio_get_apu_telemetry: unsafe extern "C" fn(out: *mut PluginApuTelemetry) -> bool,

    /* ---- Unified Track Intelligence Extension (v8+) ---- */
    pub audio_get_track_analysis: unsafe extern "C" fn(out: *mut PluginTrackAnalysis) -> bool,
    pub audio_get_live_telemetry: unsafe extern "C" fn(out: *mut PluginLiveTelemetry) -> bool,

    /* ---- GPU Nearest-Neighbor RGBA Image Blitter Extension (v9+) ---- */
    pub canvas_draw_rgba_image: unsafe extern "C" fn(
        tex_key: u64,
        src_w: u32,
        src_h: u32,
        rgba_ptr: *const u8,
        rgba_len: usize,
        dst_x: f32,
        dst_y: f32,
        dst_w: f32,
        dst_h: f32,
        radius: f32,
    ),

    /* ---- Manual Dual-Deck DJ Extension (v11+) ---- */
    pub dj_session_acquire: extern "C" fn() -> bool,
    pub dj_session_release: extern "C" fn(),
    pub dj_deck_load: unsafe extern "C" fn(deck: u8, path: *const c_char, start_paused: bool) -> bool,
    pub dj_deck_set_playing: extern "C" fn(deck: u8, playing: bool, quantize: bool),
    pub dj_deck_cue: extern "C" fn(deck: u8, cue_action: u8),
    pub dj_deck_seek_beats: extern "C" fn(deck: u8, delta_beats: i32),
    pub dj_set_crossfader: extern "C" fn(position: f32, bass_swap_enabled: bool),
    pub dj_deck_set_tempo:
        extern "C" fn(deck: u8, target_bpm_ratio: f32, tempo_mode: u8, momentary_bend: f32),
    pub dj_deck_set_sync: extern "C" fn(deck: u8, enabled: bool),
    pub dj_deck_set_loop: extern "C" fn(deck: u8, loop_beats: u8),
    pub dj_deck_set_filter: extern "C" fn(deck: u8, filter_value: f32),
    pub dj_get_telemetry: unsafe extern "C" fn(out: *mut PluginDjTelemetry) -> bool,
    pub dj_source_track_count: extern "C" fn(source_kind: u8) -> usize,
    pub dj_source_track_at: unsafe extern "C" fn(
        source_kind: u8,
        index: usize,
        path_out: *mut c_char,
        path_cap: usize,
        artist_out: *mut c_char,
        artist_cap: usize,
        title_out: *mut c_char,
        title_cap: usize,
        duration_ms_out: *mut u32,
    ) -> bool,
    // ---- Frozen Pre-Plugin Playback Queue (`ABI v12+`, `Music Quiz` Queue Mode) ----
    pub queue_music_count: extern "C" fn() -> usize,
    pub queue_music_at: unsafe extern "C" fn(
        index: usize,
        path_out: *mut c_char,
        path_cap: usize,
        artist_out: *mut c_char,
        artist_cap: usize,
        title_out: *mut c_char,
        title_cap: usize,
        out_duration_ms: *mut u32,
    ) -> bool,
    // ---- Universal In-Memory `Text Viewer` Help (`ABI v13+`) ----
    /// Opens an in-memory document inside UIPod's `Text Viewer` (with inline `{KEY}` button badges).
    /// Returns `true` ONLY if a system `should_exit` interrupt occurred while inside `Text Viewer`;
    /// returns `false` when the user presses `B` or `Exit` to return cleanly to the paused plugin.
    pub open_text_viewer:
        unsafe extern "C" fn(title_utf8: *const c_char, body_utf8: *const c_char) -> bool,
}

/// Static plugin metadata & entry-point descriptor exported by every `.uipod` library.
#[repr(C)]
pub struct UIPodPluginDescriptor {
    pub magic: u32,
    pub api_version: u32,
    pub id: *const c_char,
    pub name: *const c_char,
    pub name_uk: *const c_char,
    pub author: *const c_char,
    pub version: *const c_char,
    pub category: u32,
    pub kind: u32,
    /// Comma-separated file extensions handled by a `Viewer` plugin (e.g. `"txt,lrc,md"`).
    pub extensions: *const c_char,
    pub run: unsafe extern "C" fn(api: *const UIPodPluginApi, file_path: *const c_char) -> i32,
}

unsafe impl Sync for UIPodPluginDescriptor {}

/// Metadata about the currently playing background track.
#[derive(Debug, Clone, Default)]
pub struct AudioTrackInfo {
    pub status: u32,
    pub path: String,
    pub title: String,
    pub artist: String,
    pub position_ms: u32,
    pub duration_ms: u32,
}

/// Entry from UIPod's unified Music library (`Local` + `Navidrome` + `Jellyfin`).
#[derive(Debug, Clone, Default)]
pub struct LibraryTrack {
    pub path: String,
    pub artist: String,
    pub title: String,
    pub duration_ms: u32,
}

/// Safe, zero-boilerplate Rust wrapper over [`UIPodPluginApi`] provided to plugin entry functions.
pub struct HostContext<'a> {
    api: &'a UIPodPluginApi,
}

impl<'a> HostContext<'a> {
    /// Wraps a validated host API table pointer.
    ///
    /// # Safety
    /// `api` must point to a valid `UIPodPluginApi` matching `UIPOD_PLUGIN_API_VERSION`.
    pub unsafe fn from_raw(api: &'a UIPodPluginApi) -> Self {
        Self { api }
    }

    #[inline]
    pub fn raw_api(&self) -> &'a UIPodPluginApi {
        self.api
    }

    /// Opens an in-memory document or `Help` view inside `Text Viewer` (supporting `{KEY}` badges).
    /// Returns `true` ONLY if a system `should_exit` interrupt occurred while inside `Text Viewer`.
    pub fn open_text_viewer(&self, title: &str, body: &str) -> bool {
        if self.api.api_version < 13 {
            return false;
        }
        let c_title = sanitize_cstring(title);
        let c_body = sanitize_cstring(body);
        unsafe { (self.api.open_text_viewer)(c_title.as_ptr(), c_body.as_ptr()) }
    }

    #[inline]
    pub fn api_version(&self) -> u32 {
        self.api.api_version
    }

    #[inline]
    pub fn ticks_ms(&self) -> u64 {
        (self.api.get_ticks_ms)()
    }

    #[inline]
    pub fn sleep_ms(&self, ms: u32) {
        (self.api.sleep_ms)(ms);
    }

    #[inline]
    pub fn is_ukrainian(&self) -> bool {
        (self.api.get_language)() == 1
    }

    #[inline]
    pub fn tr<'s>(&self, en: &'s str, uk: &'s str) -> &'s str {
        if self.is_ukrainian() {
            uk
        } else {
            en
        }
    }

    #[inline]
    pub fn theme(&self) -> PluginTheme {
        (self.api.get_theme)()
    }

    pub fn data_dir(&self) -> PathBuf {
        let mut buf = vec![0u8; 512];
        let n = unsafe { (self.api.get_data_dir)(buf.as_mut_ptr() as *mut c_char, buf.len()) };
        if n == 0 {
            return PathBuf::from("/tmp");
        }
        let s = String::from_utf8_lossy(&buf[..n.min(buf.len())]).into_owned();
        PathBuf::from(s)
    }

    pub fn save_plugin_data(&self, plugin_id: &str, key: &str, data: &[u8]) -> bool {
        let dir = self.data_dir().join(plugin_id);
        write_atomic_synced(&dir.join(key), data)
    }

    pub fn load_plugin_data(&self, plugin_id: &str, key: &str) -> Option<Vec<u8>> {
        let path = self.data_dir().join(plugin_id).join(key);
        fs::read(path).ok()
    }

    /* ---- GPU Vector Canvas ---- */

    pub fn begin_frame(&self, bg_rgb: u32, show_header: bool, title: &str) {
        let c_title = sanitize_cstring(title);
        unsafe { (self.api.canvas_begin)(bg_rgb, show_header, c_title.as_ptr()) };
    }

    /// Starts a responsive full-screen vector frame adapting to the display's aspect ratio
    /// and returns `(logical_width, logical_height)`.
    pub fn begin_responsive_frame(
        &self,
        bg_rgb: u32,
        show_header: bool,
        title: &str,
    ) -> (f32, f32) {
        let c_title = sanitize_cstring(title);
        if self.api.api_version >= 6 {
            let mut w = SCREEN_WIDTH as f32;
            let mut h = SCREEN_HEIGHT as f32;
            unsafe {
                (self.api.canvas_begin_responsive)(
                    bg_rgb,
                    show_header,
                    c_title.as_ptr(),
                    &mut w,
                    &mut h,
                );
            }
            (w.max(320.0), h.max(240.0))
        } else {
            unsafe { (self.api.canvas_begin)(bg_rgb, show_header, c_title.as_ptr()) };
            (SCREEN_WIDTH as f32, SCREEN_HEIGHT as f32)
        }
    }

    /// Queries the current responsive `(logical_width, logical_height)` without starting a frame.
    pub fn responsive_size(&self) -> (f32, f32) {
        if self.api.api_version >= 6 {
            let mut w = SCREEN_WIDTH as f32;
            let mut h = SCREEN_HEIGHT as f32;
            unsafe {
                (self.api.get_responsive_size)(&mut w, &mut h);
            }
            (w.max(320.0), h.max(240.0))
        } else {
            (SCREEN_WIDTH as f32, SCREEN_HEIGHT as f32)
        }
    }

    #[inline]
    pub fn fill_rect(&self, x: f32, y: f32, w: f32, h: f32, radius: f32, rgb: u32) {
        (self.api.canvas_fill_rect)(x, y, w, h, radius, rgb);
    }

    #[inline]
    pub fn stroke_rect(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        stroke_w: f32,
        rgb: u32,
    ) {
        (self.api.canvas_stroke_rect)(x, y, w, h, radius, stroke_w, rgb);
    }

    #[inline]
    pub fn fill_circle(&self, cx: f32, cy: f32, r: f32, rgb: u32) {
        (self.api.canvas_fill_circle)(cx, cy, r, rgb);
    }

    #[inline]
    pub fn draw_line(&self, x0: f32, y0: f32, x1: f32, y1: f32, stroke_w: f32, rgb: u32) {
        (self.api.canvas_draw_line)(x0, y0, x1, y1, stroke_w, rgb);
    }

    pub fn draw_text(
        &self,
        x: f32,
        y: f32,
        text: &str,
        font_size: f32,
        weight: FontWeight,
        align: TextAlign,
        rgb: u32,
    ) -> f32 {
        self.draw_text_styled(x, y, text, font_size, weight as u8, align, rgb)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_text_styled(
        &self,
        x: f32,
        y: f32,
        text: &str,
        font_size: f32,
        style_code: u8,
        align: TextAlign,
        rgb: u32,
    ) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let c = sanitize_cstring(text);
        unsafe {
            (self.api.canvas_draw_text)(
                x,
                y,
                c.as_ptr(),
                font_size,
                style_code,
                align as u8,
                rgb,
            )
        }
    }

    pub fn measure_text(&self, text: &str, font_size: f32, weight: FontWeight) -> f32 {
        self.measure_text_styled(text, font_size, weight as u8)
    }

    pub fn measure_text_styled(&self, text: &str, font_size: f32, style_code: u8) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let c = sanitize_cstring(text);
        unsafe { (self.api.canvas_measure_text)(c.as_ptr(), font_size, style_code) }
    }

    #[inline]
    pub fn draw_progress_bar(&self, x: f32, y: f32, w: f32, h: f32, progress: f32) {
        (self.api.canvas_draw_progress_bar)(x, y, w, h, progress);
    }

    #[inline]
    pub fn draw_scrollbar(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        total: usize,
        start: usize,
        visible: usize,
    ) {
        (self.api.canvas_draw_scrollbar)(x, y, w, h, total, start, visible);
    }

    /// Draws an `RGBA8` bitmap (`src_w * src_h * 4` bytes) with `NEAREST` texel filtering
    /// onto the GPU vector canvas using a host-side LRU texture cache keyed by `tex_key`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_rgba_image(
        &self,
        tex_key: u64,
        src_w: u32,
        src_h: u32,
        rgba: &[u8],
        dst_x: f32,
        dst_y: f32,
        dst_w: f32,
        dst_h: f32,
        radius: f32,
    ) {
        if self.api.api_version >= 9 && !rgba.is_empty() {
            unsafe {
                (self.api.canvas_draw_rgba_image)(
                    tex_key,
                    src_w,
                    src_h,
                    rgba.as_ptr(),
                    rgba.len(),
                    dst_x,
                    dst_y,
                    dst_w,
                    dst_h,
                    radius,
                );
            }
        }
    }

    #[inline]
    pub fn present(&self) {
        (self.api.canvas_present)();
    }

    /* ---- Direct Framebuffer (`1024 * 768 * 3` `{B, G, R}`) ---- */

    pub fn framebuffer_mut(&mut self) -> Option<&mut [u8]> {
        let ptr = (self.api.fb_ptr)();
        if ptr.is_null() {
            None
        } else {
            Some(unsafe { std::slice::from_raw_parts_mut(ptr, SCREEN_WIDTH * SCREEN_HEIGHT * 3) })
        }
    }

    #[inline]
    pub fn present_framebuffer(&self) {
        (self.api.fb_present)();
    }

    /* ---- Input, Native System Menu & Dialogs ---- */

    #[inline]
    pub fn poll_input(&self, timeout_ms: u32) -> PluginInput {
        (self.api.poll_input)(timeout_ms)
    }

    /// Opens UIPod's native J2ME-style full-screen menu (`gui_synclist` + screen transitions)
    /// populated with `items`, initially highlighting `initial_sel`.
    pub fn show_menu(&self, title: &str, items: &[MenuItem<'_>], initial_sel: usize) -> MenuOutcome {
        match self.show_menu_dir(title, items, initial_sel) {
            MenuDirOutcome::Activated { index, .. } => MenuOutcome::Selected(index),
            MenuDirOutcome::Cancelled => MenuOutcome::Cancelled,
            MenuDirOutcome::ForceExit => MenuOutcome::ForceExit,
        }
    }

    /// Opens UIPod's native full-screen system list menu supporting `< Value >` `Left` / `Right` cycling.
    pub fn show_menu_dir(
        &self,
        title: &str,
        items: &[MenuItem<'_>],
        initial_sel: usize,
    ) -> MenuDirOutcome {
        if items.is_empty() {
            return MenuDirOutcome::Cancelled;
        }
        let c_title = sanitize_cstring(title);
        let c_labels: Vec<CString> = items.iter().map(|it| sanitize_cstring(it.label)).collect();
        let c_vals: Vec<Option<CString>> = items
            .iter()
            .map(|it| it.value.map(sanitize_cstring))
            .collect();
        let raw_items: Vec<UIPodPluginMenuItem> = items
            .iter()
            .enumerate()
            .map(|(i, it)| UIPodPluginMenuItem {
                label: c_labels[i].as_ptr(),
                value: c_vals[i]
                    .as_ref()
                    .map_or(std::ptr::null(), |v| v.as_ptr()),
                has_chevron: it.has_chevron,
            })
            .collect();

        let sel = initial_sel.min(raw_items.len() - 1);
        let rc = unsafe {
            (self.api.show_menu)(c_title.as_ptr(), raw_items.as_ptr(), raw_items.len(), sel)
        };
        if rc >= 1000 {
            MenuDirOutcome::Activated {
                index: (rc - 1000) as usize,
                dir: 1,
            }
        } else if rc >= 0 {
            MenuDirOutcome::Activated {
                index: rc as usize,
                dir: 0,
            }
        } else if rc <= -1000 {
            MenuDirOutcome::Activated {
                index: (-1000 - rc) as usize,
                dir: -1,
            }
        } else if rc == -1 {
            MenuDirOutcome::Cancelled
        } else {
            MenuDirOutcome::ForceExit
        }
    }

    pub fn prompt_keyboard(&self, initial: &str, allow_symbols: bool) -> Option<String> {
        let mut buf = vec![0u8; 256];
        let bytes = initial.as_bytes();
        let mut copy_len = bytes.len().min(buf.len() - 1);
        while copy_len > 0 && !initial.is_char_boundary(copy_len) {
            copy_len -= 1;
        }
        buf[..copy_len].copy_from_slice(&bytes[..copy_len]);
        buf[copy_len] = 0;

        let ok = unsafe {
            (self.api.keyboard_input)(buf.as_mut_ptr() as *mut c_char, buf.len(), allow_symbols)
        };
        if !ok {
            return None;
        }
        let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        Some(String::from_utf8_lossy(&buf[..nul]).into_owned())
    }

    pub fn show_splash(&self, message: &str, duration_ms: u32) {
        let c = sanitize_cstring(message);
        unsafe { (self.api.show_splash)(c.as_ptr(), duration_ms) };
    }

    /* ---- Audio Playback ---- */

    #[inline]
    pub fn audio_status(&self) -> u32 {
        (self.api.audio_status)()
    }

    #[inline]
    pub fn audio_toggle_play_pause(&self) {
        (self.api.audio_toggle_play_pause)();
    }

    #[inline]
    pub fn audio_next(&self) {
        (self.api.audio_next)();
    }

    #[inline]
    pub fn audio_prev(&self) {
        (self.api.audio_prev)();
    }

    #[inline]
    pub fn audio_seek_ms(&self, pos_ms: u32) {
        (self.api.audio_seek_ms)(pos_ms);
    }

    pub fn audio_track_info(&self) -> Option<AudioTrackInfo> {
        let status = (self.api.audio_status)();
        if status == 0 {
            return None;
        }
        let mut p_buf = vec![0u8; 512];
        let mut t_buf = vec![0u8; 256];
        let mut a_buf = vec![0u8; 256];
        let mut pos_ms = 0u32;
        let mut len_ms = 0u32;
        let ok = unsafe {
            (self.api.audio_current_track)(
                p_buf.as_mut_ptr() as *mut c_char,
                p_buf.len(),
                t_buf.as_mut_ptr() as *mut c_char,
                t_buf.len(),
                a_buf.as_mut_ptr() as *mut c_char,
                a_buf.len(),
                &mut pos_ms,
                &mut len_ms,
            )
        };
        if !ok {
            return None;
        }
        let p_end = p_buf.iter().position(|&b| b == 0).unwrap_or(p_buf.len());
        let t_end = t_buf.iter().position(|&b| b == 0).unwrap_or(t_buf.len());
        let a_end = a_buf.iter().position(|&b| b == 0).unwrap_or(a_buf.len());
        Some(AudioTrackInfo {
            status,
            path: String::from_utf8_lossy(&p_buf[..p_end]).into_owned(),
            title: String::from_utf8_lossy(&t_buf[..t_end]).into_owned(),
            artist: String::from_utf8_lossy(&a_buf[..a_end]).into_owned(),
            position_ms: pos_ms,
            duration_ms: len_ms,
        })
    }

    /// Reads interleaved stereo S16 samples (`[L0, R0, L1, R1, ...]`) into `out_stereo`.
    /// `out_stereo.len()` should be `2 * frames`. Returns the number of stereo frames read.
    /// - `ahead_ms == 0`: live waveform playing right now.
    /// - `ahead_ms > 0`: lookahead waveform `ahead_ms` in the future from `pcmbuf`.
    #[inline]
    pub fn audio_read_pcm(&self, ahead_ms: u32, out_stereo: &mut [i16]) -> usize {
        let max_frames = out_stereo.len() / 2;
        if max_frames == 0 {
            return 0;
        }
        unsafe { (self.api.audio_read_pcm)(ahead_ms, out_stereo.as_mut_ptr(), max_frames) }
    }

    /// Starts playing `path` at `start_ms` as a non-prompting single-track snippet.
    #[inline]
    pub fn audio_play_track(&self, path: &str, start_ms: u32) -> bool {
        let c = sanitize_cstring(path);
        unsafe { (self.api.audio_play_track)(c.as_ptr(), start_ms) }
    }

    /// Stops playback cleanly.
    #[inline]
    pub fn audio_stop(&self) {
        (self.api.audio_stop)();
    }

    /// Reads the latest 60 FPS hardware APU channel telemetry (`has_apu_telemetry == 1` when an
    /// `.nsf` / `.nsfe` chiptune is active; `has_apu_telemetry == 0` for FLAC/MP3/etc. or older hosts).
    #[inline]
    pub fn audio_apu_telemetry(&self) -> PluginApuTelemetry {
        if self.api.api_version < 7 {
            return PluginApuTelemetry::default();
        }
        let mut out = PluginApuTelemetry::default();
        let ok = unsafe { (self.api.audio_get_apu_telemetry)(&mut out) };
        if !ok {
            out.has_apu_telemetry = 0;
        }
        out
    }

    /// Reads the cached `512-byte` [`PluginTrackAnalysis`] for the active track (`None` when stopped
    /// or on older `< v8` hosts).
    #[inline]
    pub fn audio_track_analysis(&self) -> Option<PluginTrackAnalysis> {
        if self.api.api_version < 8 {
            return None;
        }
        let mut out = PluginTrackAnalysis::default();
        let ok = unsafe { (self.api.audio_get_track_analysis)(&mut out) };
        if ok && out.is_valid() {
            Some(out)
        } else {
            None
        }
    }

    /// Reads the lock-free 60+ FPS [`PluginLiveTelemetry`] snapshot (`None` on older `< v8` hosts).
    #[inline]
    pub fn audio_live_telemetry(&self) -> Option<PluginLiveTelemetry> {
        if self.api.api_version < 8 {
            return None;
        }
        let mut out = PluginLiveTelemetry::default();
        let ok = unsafe { (self.api.audio_get_live_telemetry)(&mut out) };
        if ok {
            Some(out)
        } else {
            None
        }
    }

    /// Total number of deduplicated Music tracks available in UIPod's library.
    #[inline]
    pub fn library_track_count(&self) -> usize {
        (self.api.library_track_count)()
    }

    /// Reads the `index`-th Music track from UIPod's unified library.
    pub fn library_track_at(&self, index: usize) -> Option<LibraryTrack> {
        let mut p_buf = [0u8; 512];
        let mut a_buf = [0u8; 256];
        let mut t_buf = [0u8; 256];
        let mut dur_ms = 0u32;
        let ok = unsafe {
            (self.api.library_track_at)(
                index,
                p_buf.as_mut_ptr() as *mut c_char,
                p_buf.len(),
                a_buf.as_mut_ptr() as *mut c_char,
                a_buf.len(),
                t_buf.as_mut_ptr() as *mut c_char,
                t_buf.len(),
                &mut dur_ms,
            )
        };
        if !ok {
            return None;
        }
        let p_end = p_buf.iter().position(|&b| b == 0).unwrap_or(p_buf.len());
        let a_end = a_buf.iter().position(|&b| b == 0).unwrap_or(a_buf.len());
        let t_end = t_buf.iter().position(|&b| b == 0).unwrap_or(t_buf.len());
        Some(LibraryTrack {
            path: String::from_utf8_lossy(&p_buf[..p_end]).into_owned(),
            artist: String::from_utf8_lossy(&a_buf[..a_end]).into_owned(),
            title: String::from_utf8_lossy(&t_buf[..t_end]).into_owned(),
            duration_ms: dur_ms,
        })
    }

    /* ---- Manual Dual-Deck DJ API (`v11+`) ---- */

    #[inline]
    pub fn dj_session_acquire(&self) -> bool {
        if self.api.api_version < 11 {
            return false;
        }
        (self.api.dj_session_acquire)()
    }

    #[inline]
    pub fn dj_session_release(&self) {
        if self.api.api_version >= 11 {
            (self.api.dj_session_release)();
        }
    }

    #[inline]
    pub fn dj_deck_load(&self, deck: DjDeckId, path: &str, start_paused: bool) -> bool {
        if self.api.api_version < 11 {
            return false;
        }
        let c = sanitize_cstring(path);
        unsafe { (self.api.dj_deck_load)(deck as u8, c.as_ptr(), start_paused) }
    }

    #[inline]
    pub fn dj_deck_set_playing(&self, deck: DjDeckId, playing: bool, quantize: bool) {
        if self.api.api_version >= 11 {
            (self.api.dj_deck_set_playing)(deck as u8, playing, quantize);
        }
    }

    #[inline]
    pub fn dj_deck_cue(&self, deck: DjDeckId, action: DjCueAction) {
        if self.api.api_version >= 11 {
            (self.api.dj_deck_cue)(deck as u8, action as u8);
        }
    }

    #[inline]
    pub fn dj_deck_seek_beats(&self, deck: DjDeckId, delta_beats: i32) {
        if self.api.api_version >= 11 {
            (self.api.dj_deck_seek_beats)(deck as u8, delta_beats);
        }
    }

    #[inline]
    pub fn dj_set_crossfader(&self, position: f32, bass_swap_enabled: bool) {
        if self.api.api_version >= 11 {
            (self.api.dj_set_crossfader)(position.clamp(0.0, 1.0), bass_swap_enabled);
        }
    }

    #[inline]
    pub fn dj_deck_set_tempo(
        &self,
        deck: DjDeckId,
        target_bpm_ratio: f32,
        mode: DjTempoMode,
        momentary_bend: f32,
    ) {
        if self.api.api_version >= 11 {
            (self.api.dj_deck_set_tempo)(
                deck as u8,
                target_bpm_ratio.clamp(0.75, 1.25),
                mode as u8,
                momentary_bend.clamp(-0.04, 0.04),
            );
        }
    }

    #[inline]
    pub fn dj_deck_set_sync(&self, deck: DjDeckId, enabled: bool) {
        if self.api.api_version >= 11 {
            (self.api.dj_deck_set_sync)(deck as u8, enabled);
        }
    }

    #[inline]
    pub fn dj_deck_set_loop(&self, deck: DjDeckId, loop_beats: DjLoopLength) {
        if self.api.api_version >= 11 {
            (self.api.dj_deck_set_loop)(deck as u8, loop_beats as u8);
        }
    }

    #[inline]
    pub fn dj_deck_set_filter(&self, deck: DjDeckId, value: f32) {
        if self.api.api_version >= 11 {
            (self.api.dj_deck_set_filter)(deck as u8, value.clamp(-1.0, 1.0));
        }
    }

    #[inline]
    pub fn dj_telemetry(&self) -> Option<PluginDjTelemetry> {
        if self.api.api_version < 11 {
            return None;
        }
        let mut out = PluginDjTelemetry::default();
        let ok = unsafe { (self.api.dj_get_telemetry)(&mut out) };
        if ok {
            Some(out)
        } else {
            None
        }
    }

    #[inline]
    pub fn dj_source_track_count(&self, source: DjTrackSource) -> usize {
        if self.api.api_version < 11 {
            return match source {
                DjTrackSource::Library => self.library_track_count(),
                _ => 0,
            };
        }
        (self.api.dj_source_track_count)(source as u8)
    }

    pub fn dj_source_track_at(&self, source: DjTrackSource, index: usize) -> Option<LibraryTrack> {
        if self.api.api_version < 11 {
            return match source {
                DjTrackSource::Library => self.library_track_at(index),
                _ => None,
            };
        }
        let mut p_buf = [0u8; 512];
        let mut a_buf = [0u8; 256];
        let mut t_buf = [0u8; 256];
        let mut dur_ms = 0u32;
        let ok = unsafe {
            (self.api.dj_source_track_at)(
                source as u8,
                index,
                p_buf.as_mut_ptr() as *mut c_char,
                p_buf.len(),
                a_buf.as_mut_ptr() as *mut c_char,
                a_buf.len(),
                t_buf.as_mut_ptr() as *mut c_char,
                t_buf.len(),
                &mut dur_ms,
            )
        };
        if !ok {
            return None;
        }
        let p_end = p_buf.iter().position(|&b| b == 0).unwrap_or(p_buf.len());
        let a_end = a_buf.iter().position(|&b| b == 0).unwrap_or(a_buf.len());
        let t_end = t_buf.iter().position(|&b| b == 0).unwrap_or(t_buf.len());
        Some(LibraryTrack {
            path: String::from_utf8_lossy(&p_buf[..p_end]).into_owned(),
            artist: String::from_utf8_lossy(&a_buf[..a_end]).into_owned(),
            title: String::from_utf8_lossy(&t_buf[..t_end]).into_owned(),
            duration_ms: dur_ms,
        })
    }

    // ---- Frozen Pre-Plugin Playback Queue (`ABI v12+`, `Music Quiz` Queue Mode) ----

    /// Returns the number of quiz-eligible tracks in the user's frozen pre-plugin `PlaybackQueue`.
    #[inline]
    pub fn queue_music_count(&self) -> usize {
        if self.api.api_version < 12 {
            return 0;
        }
        (self.api.queue_music_count)()
    }

    /// Fetches track `index` (`0 .. queue_music_count()`) from the frozen pre-plugin `PlaybackQueue`.
    pub fn queue_music_at(&self, index: usize) -> Option<LibraryTrack> {
        if self.api.api_version < 12 {
            return None;
        }
        let mut p_buf = [0u8; 512];
        let mut a_buf = [0u8; 256];
        let mut t_buf = [0u8; 256];
        let mut dur_ms = 0u32;
        let ok = unsafe {
            (self.api.queue_music_at)(
                index,
                p_buf.as_mut_ptr() as *mut c_char,
                p_buf.len(),
                a_buf.as_mut_ptr() as *mut c_char,
                a_buf.len(),
                t_buf.as_mut_ptr() as *mut c_char,
                t_buf.len(),
                &mut dur_ms,
            )
        };
        if !ok {
            return None;
        }
        let p_end = p_buf.iter().position(|&b| b == 0).unwrap_or(p_buf.len());
        let a_end = a_buf.iter().position(|&b| b == 0).unwrap_or(a_buf.len());
        let t_end = t_buf.iter().position(|&b| b == 0).unwrap_or(t_buf.len());
        Some(LibraryTrack {
            path: String::from_utf8_lossy(&p_buf[..p_end]).into_owned(),
            artist: String::from_utf8_lossy(&a_buf[..a_end]).into_owned(),
            title: String::from_utf8_lossy(&t_buf[..t_end]).into_owned(),
            duration_ms: dur_ms,
        })
    }
}

/// Crash-safe atomic file writer: writes `<path>.tmp`, flushes via `sync_all()` (`fsync`),
/// atomically renames `<path>.tmp` -> `<path>`, and syncs the parent directory on POSIX so
/// SD-card corruption on sudden battery loss or `POWER` long-press shutdown is impossible.
pub fn write_atomic_synced(path: &Path, data: &[u8]) -> bool {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() && fs::create_dir_all(parent).is_err() {
            return false;
        }
    }
    let Some(file_name) = path.file_name().and_then(|n| n.to_str()).filter(|s| !s.is_empty())
    else {
        return false;
    };
    let tmp_path = path.with_file_name(format!("{file_name}.tmp"));
    let write_ok = (|| -> std::io::Result<()> {
        let mut f = fs::File::create(&tmp_path)?;
        f.write_all(data)?;
        f.sync_all()?;
        Ok(())
    })();
    if write_ok.is_err() {
        let _ = fs::remove_file(&tmp_path);
        return false;
    }
    if fs::rename(&tmp_path, path).is_err() {
        let _ = fs::remove_file(&tmp_path);
        return false;
    }
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        if let Ok(dir_f) = fs::File::open(parent) {
            let _ = dir_f.sync_all();
        }
    }
    true
}

#[inline]
fn sanitize_cstring(s: &str) -> CString {
    match CString::new(s) {
        Ok(c) => c,
        Err(_) => {
            let cleaned: Vec<u8> = s.bytes().filter(|&b| b != 0).collect();
            CString::new(cleaned).unwrap_or_default()
        }
    }
}

#[doc(hidden)]
pub unsafe fn invoke_plugin_entry<F>(
    api: *const UIPodPluginApi,
    file_path: *const c_char,
    entry: F,
) -> i32
where
    F: FnOnce(&mut HostContext, Option<&Path>) -> i32,
{
    if api.is_null() {
        return -1;
    }
    let api_ref = &*api;
    if api_ref.api_version < 6 || api_ref.api_version > UIPOD_PLUGIN_API_VERSION {
        return -2;
    }
    let mut ctx = HostContext::from_raw(api_ref);
    let opt_str = if file_path.is_null() {
        None
    } else {
        let s = CStr::from_ptr(file_path).to_string_lossy();
        if s.trim().is_empty() {
            None
        } else {
            Some(s.into_owned())
        }
    };
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        entry(&mut ctx, opt_str.as_deref().map(Path::new))
    }));
    res.unwrap_or(-3)
}

/// Declares and exports a `.uipod` native plugin with zero `unsafe` boilerplate.
#[macro_export]
macro_rules! uipod_declare_plugin {
    (
        id: $id:literal,
        name: $name:literal,
        name_uk: $name_uk:literal,
        author: $author:literal,
        version: $version:literal,
        category: $cat:expr,
        kind: $kind:expr,
        extensions: $exts:literal,
        entry: $entry_fn:path $(,)?
    ) => {
        unsafe extern "C" fn __uipod_plugin_trampoline(
            api: *const $crate::UIPodPluginApi,
            file_path: *const ::std::ffi::c_char,
        ) -> i32 {
            $crate::invoke_plugin_entry(api, file_path, $entry_fn)
        }

        static __UIPOD_PLUGIN_DESC: $crate::UIPodPluginDescriptor =
            $crate::UIPodPluginDescriptor {
                magic: $crate::UIPOD_PLUGIN_MAGIC,
                api_version: $crate::UIPOD_PLUGIN_API_VERSION,
                id: concat!($id, "\0").as_ptr() as *const ::std::ffi::c_char,
                name: concat!($name, "\0").as_ptr() as *const ::std::ffi::c_char,
                name_uk: concat!($name_uk, "\0").as_ptr() as *const ::std::ffi::c_char,
                author: concat!($author, "\0").as_ptr() as *const ::std::ffi::c_char,
                version: concat!($version, "\0").as_ptr() as *const ::std::ffi::c_char,
                category: ($cat) as u32,
                kind: ($kind) as u32,
                extensions: concat!($exts, "\0").as_ptr() as *const ::std::ffi::c_char,
                run: __uipod_plugin_trampoline,
            };

        #[no_mangle]
        pub extern "C" fn uipod_plugin_descriptor() -> *const $crate::UIPodPluginDescriptor {
            &__UIPOD_PLUGIN_DESC
        }
    };
    (
        id: $id:literal,
        name: $name:literal,
        name_uk: $name_uk:literal,
        author: $author:literal,
        version: $version:literal,
        category: $cat:expr,
        extensions: $exts:literal,
        entry: $entry_fn:path $(,)?
    ) => {
        $crate::uipod_declare_plugin! {
            id: $id,
            name: $name,
            name_uk: $name_uk,
            author: $author,
            version: $version,
            category: $cat,
            kind: $crate::PluginKind::Utility,
            extensions: $exts,
            entry: $entry_fn,
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{align_of, size_of};

    #[test]
    fn verify_plugin_apu_telemetry_c_abi_and_triggers() {
        assert_eq!(UIPOD_PLUGIN_API_VERSION, 13);
        assert_eq!(size_of::<PluginChannelState>(), 12);
        assert_eq!(align_of::<PluginChannelState>(), 4);
        assert_eq!(size_of::<PluginApuTelemetry>(), 8 + 8 * 12);
        assert_eq!(size_of::<PluginTrackAnalysis>(), TRACK_ANALYSIS_RECORD_BYTES);
        assert_eq!(align_of::<PluginTrackAnalysis>(), 8);
        assert_eq!(size_of::<PluginLiveTelemetry>(), LIVE_TELEMETRY_BYTES);
        assert_eq!(align_of::<PluginLiveTelemetry>(), 8);
        assert_eq!(size_of::<PluginDjDeckTelemetry>(), DJ_DECK_TELEMETRY_BYTES);
        assert_eq!(align_of::<PluginDjDeckTelemetry>(), 4);
        assert_eq!(size_of::<PluginDjTelemetry>(), DJ_TELEMETRY_BYTES);
        assert_eq!(align_of::<PluginDjTelemetry>(), 4);

        let mut tel = PluginApuTelemetry::default();
        assert!(!tel.is_available());
        assert_eq!(tel.lead_trigger(), 0.0);
        assert_eq!(tel.bass_trigger(), 0.0);
        assert_eq!(tel.percussion_trigger(), 0.0);

        tel.has_apu_telemetry = 1;
        tel.channel_count = 8;
        tel.channels[0] = PluginChannelState {
            active: 1,
            muted: 0,
            onset_trigger: 1,
            duty_or_mode: 2,
            volume: 0.75,
            freq_hz: 440.0,
        };
        tel.channels[2] = PluginChannelState {
            active: 1,
            muted: 0,
            onset_trigger: 1,
            duty_or_mode: 0,
            volume: 0.9,
            freq_hz: 110.0,
        };
        tel.channels[3] = PluginChannelState {
            active: 1,
            muted: 0,
            onset_trigger: 1,
            duty_or_mode: 0,
            volume: 0.6,
            freq_hz: 0.0,
        };

        assert!(tel.is_available());
        assert!((tel.audible_volume(0) - 0.75).abs() < 1e-6);
        assert!(tel.lead_trigger() > 0.7);
        assert!(tel.bass_trigger() > 0.8);
        assert!(tel.percussion_trigger() > 0.5);

        // Muted channels must suppress audible volume and rhythm triggers
        tel.channels[0].muted = 1;
        tel.channels[2].muted = 1;
        tel.channels[3].muted = 1;
        assert_eq!(tel.audible_volume(0), 0.0);
        assert_eq!(tel.lead_trigger(), 0.0);
        assert_eq!(tel.bass_trigger(), 0.0);
        assert_eq!(tel.percussion_trigger(), 0.0);
    }
}
