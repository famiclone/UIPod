//! Strongly typed `UipodSettings` & `DspConfig` with lossless Rockbox `config.cfg`
//! reader/writer plus flat TOML and JSON serialization.

use crate::i18n::{Lang, MainMenuId, ALL_MAIN_TOGGLES};
use crate::themes::{
    find_theme_index, format_hex_rgb, migrate_legacy_2color, parse_hex_rgb, ThemePalette,
    THEME_PRESETS,
};

/// Exact pre-PR-1.4 UIPod `Sound -> Effects -> Speed` permille steps & classic multiplier/fraction labels.
pub const FX_SPEED_STEPS: &[(u16, &str)] = &[
    (62, "1/16x"),
    (83, "1/12x"),
    (125, "1/8x"),
    (167, "1/6x"),
    (250, "1/4x"),
    (333, "1/3x"),
    (500, "0.5x"),
    (650, "0.65x"),
    (750, "0.75x"),
    (850, "0.85x"),
    (1000, "1.0x"),
    (1150, "1.15x"),
    (1250, "1.25x"),
    (1500, "1.5x"),
];

pub fn format_fx_speed(permille: u16) -> String {
    for &(pm, label) in FX_SPEED_STEPS {
        if pm == permille {
            return label.to_string();
        }
    }
    format!("{}.{:02}x", permille / 1000, (permille % 1000) / 10)
}

pub fn nearest_fx_speed_index(permille: u16) -> usize {
    FX_SPEED_STEPS
        .iter()
        .enumerate()
        .min_by_key(|(_, &(pm, _))| (pm as i32 - permille as i32).abs())
        .map(|(i, _)| i)
        .unwrap_or(10)
}

pub fn step_fx_speed(cur_permille: u16, left: bool, wrap_on_cycle: bool) -> u16 {
    let idx = nearest_fx_speed_index(cur_permille);
    let len = FX_SPEED_STEPS.len();
    let next_idx = if wrap_on_cycle {
        (idx + 1) % len
    } else if left {
        idx.saturating_sub(1)
    } else {
        (idx + 1).min(len - 1)
    };
    FX_SPEED_STEPS[next_idx].0
}

/// Parametric 10-band EQ filter definition matching Rockbox `struct eq_band_setting`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EqBandSetting {
    pub cutoff_hz: i32,
    pub q_tenths: i32,
    pub gain_tenths_db: i16,
}

pub const DEFAULT_EQ_BANDS: [EqBandSetting; 10] = [
    EqBandSetting { cutoff_hz: 31, q_tenths: 7, gain_tenths_db: 0 },
    EqBandSetting { cutoff_hz: 63, q_tenths: 14, gain_tenths_db: 0 },
    EqBandSetting { cutoff_hz: 125, q_tenths: 14, gain_tenths_db: 0 },
    EqBandSetting { cutoff_hz: 250, q_tenths: 14, gain_tenths_db: 0 },
    EqBandSetting { cutoff_hz: 500, q_tenths: 14, gain_tenths_db: 0 },
    EqBandSetting { cutoff_hz: 1000, q_tenths: 14, gain_tenths_db: 0 },
    EqBandSetting { cutoff_hz: 2000, q_tenths: 14, gain_tenths_db: 0 },
    EqBandSetting { cutoff_hz: 4000, q_tenths: 14, gain_tenths_db: 0 },
    EqBandSetting { cutoff_hz: 8000, q_tenths: 14, gain_tenths_db: 0 },
    EqBandSetting { cutoff_hz: 16000, q_tenths: 7, gain_tenths_db: 0 },
];

pub const EQ_BAND_CFG_KEYS: [&str; 10] = [
    "eq low shelf filter",
    "eq peak filter 1",
    "eq peak filter 2",
    "eq peak filter 3",
    "eq peak filter 4",
    "eq peak filter 5",
    "eq peak filter 6",
    "eq peak filter 7",
    "eq peak filter 8",
    "eq high shelf filter",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DspConfig {
    pub fx_enabled: bool,
    pub eq_enabled: bool,
    pub eq_bypass: bool,
    pub eq_preamp_tenths_db: i16,
    pub eq_bands_tenths_db: [i16; 10],
    pub tape_enabled: bool,
    pub tape_wow: u8,
    pub tape_hiss: u8,
    pub tape_crinkle: u8,
    pub tape_sat: u8,
    pub tape_hf_rolloff: u8,
    pub tape_stop_start: bool,
    pub tape_ff_sound: bool,
    pub reverb_enabled: bool,
    pub reverb_size: u8,
    pub reverb_damp: u8,
    pub reverb_predelay_ms: u8,
    pub reverb_width: u8,
    pub reverb_mix: u8,
    pub delay_enabled: bool,
    pub delay_time_ms: u16,
    pub delay_feedback: u8,
    pub delay_tone: u8,
    pub delay_pingpong: bool,
    pub delay_mix: u8,
    pub chorus_enabled: bool,
    pub chorus_rate: u8,
    pub chorus_depth: u8,
    pub chorus_mix: u8,
    pub flanger_enabled: bool,
    pub flanger_rate: u8,
    pub flanger_depth: u8,
    pub flanger_feedback: i8,
    pub flanger_mix: u8,
    pub speed_permille: u16,
    pub speed_pct: u16,
    pub menu_click: bool,
    pub rg_type: usize,
    pub rg_noclip: bool,
    pub rg_preamp_db: i8,
    pub balance_pct: i8,
    pub channels_idx: usize,
    pub crossfeed_idx: usize,
    pub dj_mode: u8,
    pub dj_length: u8,
    pub dj_max_stretch: u8,
    pub dj_keep_gapless: bool,
    pub dj_quick_cut: bool,
    pub hp35_low_shelf: u8,
    pub direct_dac_hw0: bool,
}

impl Default for DspConfig {
    fn default() -> Self {
        Self {
            fx_enabled: true,
            eq_enabled: true,
            eq_bypass: false,
            eq_preamp_tenths_db: 0,
            eq_bands_tenths_db: [0; 10],
            tape_enabled: false,
            tape_wow: 35,
            tape_hiss: 22,
            tape_crinkle: 15,
            tape_sat: 30,
            tape_hf_rolloff: 40,
            tape_stop_start: true,
            tape_ff_sound: true,
            reverb_enabled: false,
            reverb_size: 65,
            reverb_damp: 45,
            reverb_predelay_ms: 20,
            reverb_width: 100,
            reverb_mix: 30,
            delay_enabled: false,
            delay_time_ms: 360,
            delay_feedback: 45,
            delay_tone: 60,
            delay_pingpong: false,
            delay_mix: 35,
            chorus_enabled: false,
            chorus_rate: 35,
            chorus_depth: 50,
            chorus_mix: 40,
            flanger_enabled: false,
            flanger_rate: 25,
            flanger_depth: 60,
            flanger_feedback: 60,
            flanger_mix: 45,
            speed_permille: 1000,
            speed_pct: 100,
            menu_click: true,
            rg_type: 1,
            rg_noclip: true,
            rg_preamp_db: 0,
            balance_pct: 0,
            channels_idx: 0,
            crossfeed_idx: 0,
            dj_mode: 0,
            dj_length: 1,
            dj_max_stretch: 1,
            dj_keep_gapless: true,
            dj_quick_cut: true,
            hp35_low_shelf: 2,
            direct_dac_hw0: true,
        }
    }
}

impl DspConfig {
    #[inline]
    pub fn is_fx_active(&self) -> bool {
        self.fx_enabled
            && (self.speed_permille != 1000
                || self.tape_enabled
                || self.reverb_enabled
                || self.delay_enabled
                || self.chorus_enabled
                || self.flanger_enabled)
    }

    #[inline]
    pub fn set_speed_permille(&mut self, permille: u16) {
        let clamped = permille.clamp(62, 1500);
        self.speed_permille = clamped;
        self.speed_pct = ((clamped + 5) / 10).clamp(6, 150);
    }
}

/// Complete cross-platform UIPod user configuration, backward-compatible with Rockbox `config.cfg`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UipodSettings {
    pub theme: ThemePalette,
    pub theme_idx: Option<usize>,
    pub lang: Lang,
    pub mono_album_art: bool,
    pub alt_now_playing: bool,
    /// `0=Off, 1=Slide, 2=Cover, 3=Fade, 4=Pixels, 5=Blinds`
    pub transition_kind: u8,
    pub dsp: DspConfig,
    pub eq_bands: [EqBandSetting; 10],
    pub autoeq_profile: String,
    pub speed_permille: u16,
    pub crossfade_mode: u8,
    pub crossfade_fade_in_sec: u8,
    pub crossfade_fade_out_sec: u8,
    pub viz_preset: u8,
    pub viz_start_delay_sec: u16,
    pub viz_transition_sec: u16,
    pub invert_visualizer: bool,
    pub brightness: u8,
    pub backlight_timeout_sec: u16,
    pub idle_poweroff_sec: u16,
    pub sleeptimer_duration_min: u16,
    pub repeat_mode: u8,
    pub volume_ddb: i32,
    pub volume_limit_ddb: i32,
    pub cuesheet_enabled: bool,
    pub main_menu_enabled: [bool; 12],
    pub reader_font_serif: bool,
    pub reader_font_size_idx: u8,
    pub reader_line_spacing_idx: u8,
    pub reader_justify: bool,
    /// Unrecognized Rockbox `config.cfg` key-value pairs preserved verbatim on round-trip.
    pub extra_entries: Vec<(String, String)>,
}

impl Default for UipodSettings {
    fn default() -> Self {
        let mut dsp = DspConfig::default();
        dsp.eq_enabled = false;
        dsp.rg_noclip = false;
        Self {
            theme: THEME_PRESETS[0].palette(),
            theme_idx: Some(0),
            lang: Lang::En,
            mono_album_art: true,
            alt_now_playing: false,
            transition_kind: 1, // Slide
            dsp,
            eq_bands: DEFAULT_EQ_BANDS,
            autoeq_profile: String::new(),
            speed_permille: 1000,
            crossfade_mode: 0,
            crossfade_fade_in_sec: 2,
            crossfade_fade_out_sec: 2,
            viz_preset: 9,
            viz_start_delay_sec: 0,
            viz_transition_sec: 20,
            invert_visualizer: false,
            brightness: 2,
            backlight_timeout_sec: 15,
            idle_poweroff_sec: 0,
            sleeptimer_duration_min: 30,
            repeat_mode: 0,
            volume_ddb: -180,
            volume_limit_ddb: 0,
            cuesheet_enabled: false,
            main_menu_enabled: [
                true, true, true, true, true, true, false, false, false, false, false, false,
            ],
            reader_font_serif: false,
            reader_font_size_idx: 1,
            reader_line_spacing_idx: 1,
            reader_justify: false,
            extra_entries: Vec::new(),
        }
    }
}

fn parse_bool(val: &str) -> Option<bool> {
    match val.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "yes" | "1" => Some(true),
        "off" | "false" | "no" | "0" => Some(false),
        _ => None,
    }
}

fn fmt_on_off(b: bool) -> &'static str {
    if b { "on" } else { "off" }
}

fn parse_choice(val: &str, choices: &[&str]) -> Option<usize> {
    let v = val.trim();
    choices
        .iter()
        .position(|c| c.eq_ignore_ascii_case(v))
        .or_else(|| v.parse::<usize>().ok().filter(|&i| i < choices.len()))
}

const CHANNELS_CFG: &[&str] = &[
    "stereo",
    "mono",
    "custom",
    "mono left",
    "mono right",
    "karaoke",
    "swap",
];
const CROSSFEED_CFG: &[&str] = &["off", "meier"];
const REPEAT_CFG: &[&str] = &["off", "all", "one", "ab"];
const RG_TYPE_CFG: &[&str] = &["track", "album", "track shuffle", "off"];
const CROSSFADE_CFG: &[&str] = &[
    "off",
    "auto track change",
    "man track skip",
    "shuffle",
    "shuffle or man track skip",
    "always",
];
const TRANSITION_CFG: &[&str] = &["slide", "cover", "fade", "pixels", "blinds", "off"];
const DJ_MODE_CFG: &[&str] = &["off", "classic", "vinyl", "master"];
const DJ_LEN_CFG: &[&str] = &["4bars", "8bars", "12s"];
const DJ_STRETCH_CFG: &[&str] = &["6pct", "10pct", "12pct"];
const HP35_CFG: &[&str] = &["off", "subtle", "warm", "deep"];

impl UipodSettings {
    /// Parses a Rockbox `config.cfg` text document losslessly.
    pub fn parse_rockbox_cfg(text: &str) -> Self {
        let mut s = Self::default();
        let mut saw_fg1_or_fg2 = false;
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);

        for raw_line in text.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((raw_key, raw_val)) = line.split_once(':') else {
                continue;
            };
            let key = raw_key.trim();
            let val = raw_val.trim();
            let key_lc = key.to_ascii_lowercase();

            if let Some(band_idx) = EQ_BAND_CFG_KEYS
                .iter()
                .position(|k| k.eq_ignore_ascii_case(key))
            {
                let mut parts = val.split(',').map(|p| p.trim().parse::<i32>().ok());
                if let (Some(Some(c)), Some(Some(q)), Some(Some(g))) =
                    (parts.next(), parts.next(), parts.next())
                {
                    let gain = g.clamp(-240, 240) as i16;
                    s.eq_bands[band_idx] = EqBandSetting {
                        cutoff_hz: c,
                        q_tenths: q,
                        gain_tenths_db: gain,
                    };
                    s.dsp.eq_bands_tenths_db[band_idx] = gain;
                }
                continue;
            }

            match key_lc.as_str() {
                "background color" => {
                    if let Some(rgb) = parse_hex_rgb(val) {
                        s.theme.bg_rgb = rgb;
                    }
                }
                "foreground color" => {
                    if let Some(rgb) = parse_hex_rgb(val) {
                        s.theme.fg_rgb = rgb;
                    }
                }
                "foreground color 1" => {
                    if let Some(rgb) = parse_hex_rgb(val) {
                        s.theme.fg1_rgb = rgb;
                        saw_fg1_or_fg2 = true;
                    }
                }
                "foreground color 2" => {
                    if let Some(rgb) = parse_hex_rgb(val) {
                        s.theme.fg2_rgb = rgb;
                        saw_fg1_or_fg2 = true;
                    }
                }
                "lang" => {
                    s.lang = Lang::from_rockbox_lang_file(val);
                }
                "mono album art" => {
                    if let Some(b) = parse_bool(val) {
                        s.mono_album_art = b;
                    }
                }
                "alt now playing" => {
                    if let Some(b) = parse_bool(val) {
                        s.alt_now_playing = b;
                    }
                }
                "menu click" => {
                    if let Some(b) = parse_bool(val) {
                        s.dsp.menu_click = b;
                    }
                }
                "screen transition" => {
                    // Rockbox table: 0=slide,1=cover,2=fade,3=pixels,4=blinds,5=off
                    // Unified UIPod `transition_kind`: 0=Off, 1=Slide, 2=Cover, 3=Fade, 4=Pixels, 5=Blinds
                    if let Some(idx) = parse_choice(val, TRANSITION_CFG) {
                        s.transition_kind = if idx == 5 { 0 } else { (idx + 1) as u8 };
                    }
                }
                "eq enabled" => {
                    if let Some(b) = parse_bool(val) {
                        s.dsp.eq_enabled = b;
                    }
                }
                "eq precut" => {
                    if let Ok(v) = val.parse::<i16>() {
                        // Rockbox `eq precut` is positive cut in tenths dB; `eq_preamp_tenths_db` is signed gain
                        s.dsp.eq_preamp_tenths_db = -v;
                    }
                }
                "autoeq profile" => {
                    s.autoeq_profile = val.to_string();
                }
                "fx enabled" => {
                    if let Some(b) = parse_bool(val) {
                        s.dsp.fx_enabled = b;
                    }
                }
                "fx speed" => {
                    if let Ok(pm) = val.parse::<u16>() {
                        s.speed_permille = pm.clamp(62, 1500);
                        s.dsp.set_speed_permille(s.speed_permille);
                    }
                }
                "tape mode" => {
                    if let Some(b) = parse_bool(val) {
                        s.dsp.tape_enabled = b;
                    }
                }
                "tape wow" => {
                    if let Ok(v) = val.parse::<u8>() {
                        s.dsp.tape_wow = v.min(100);
                    }
                }
                "tape hiss" => {
                    if let Ok(v) = val.parse::<u8>() {
                        s.dsp.tape_hiss = v.min(100);
                    }
                }
                "tape crinkle" => {
                    if let Ok(v) = val.parse::<u8>() {
                        s.dsp.tape_crinkle = v.min(100);
                    }
                }
                "tape saturation" => {
                    if let Ok(v) = val.parse::<u8>() {
                        s.dsp.tape_sat = v.min(100);
                    }
                }
                "tape tone" => {
                    if let Ok(v) = val.parse::<u8>() {
                        s.dsp.tape_hf_rolloff = v.min(100);
                    }
                }
                "tape pause fx" => {
                    if let Some(b) = parse_bool(val) {
                        s.dsp.tape_stop_start = b;
                    }
                }
                "tape ff sound" => {
                    if let Some(b) = parse_bool(val) {
                        s.dsp.tape_ff_sound = b;
                    }
                }
                "fx reverb" => {
                    if let Some(b) = parse_bool(val) {
                        s.dsp.reverb_enabled = b;
                    }
                }
                "fx reverb size" => {
                    if let Ok(v) = val.parse::<u8>() {
                        s.dsp.reverb_size = v.min(100);
                    }
                }
                "fx reverb damp" => {
                    if let Ok(v) = val.parse::<u8>() {
                        s.dsp.reverb_damp = v.min(100);
                    }
                }
                "fx reverb predelay" => {
                    if let Ok(v) = val.parse::<u8>() {
                        s.dsp.reverb_predelay_ms = v.min(120);
                    }
                }
                "fx reverb width" => {
                    if let Ok(v) = val.parse::<u8>() {
                        s.dsp.reverb_width = v.min(100);
                    }
                }
                "fx reverb mix" => {
                    if let Ok(v) = val.parse::<u8>() {
                        s.dsp.reverb_mix = v.min(100);
                    }
                }
                "fx delay" => {
                    if let Some(b) = parse_bool(val) {
                        s.dsp.delay_enabled = b;
                    }
                }
                "fx delay time" => {
                    if let Ok(v) = val.parse::<u16>() {
                        s.dsp.delay_time_ms = v.clamp(40, 1000);
                    }
                }
                "fx delay feedback" => {
                    if let Ok(v) = val.parse::<u8>() {
                        s.dsp.delay_feedback = v.min(90);
                    }
                }
                "fx delay tone" => {
                    if let Ok(v) = val.parse::<u8>() {
                        s.dsp.delay_tone = v.min(100);
                    }
                }
                "fx delay pingpong" => {
                    if let Some(b) = parse_bool(val) {
                        s.dsp.delay_pingpong = b;
                    }
                }
                "fx delay mix" => {
                    if let Ok(v) = val.parse::<u8>() {
                        s.dsp.delay_mix = v.min(100);
                    }
                }
                "fx chorus" => {
                    if let Some(b) = parse_bool(val) {
                        s.dsp.chorus_enabled = b;
                    }
                }
                "fx chorus rate" => {
                    if let Ok(v) = val.parse::<u8>() {
                        s.dsp.chorus_rate = v.min(100);
                    }
                }
                "fx chorus depth" => {
                    if let Ok(v) = val.parse::<u8>() {
                        s.dsp.chorus_depth = v.min(100);
                    }
                }
                "fx chorus mix" => {
                    if let Ok(v) = val.parse::<u8>() {
                        s.dsp.chorus_mix = v.min(100);
                    }
                }
                "fx flanger" => {
                    if let Some(b) = parse_bool(val) {
                        s.dsp.flanger_enabled = b;
                    }
                }
                "fx flanger rate" => {
                    if let Ok(v) = val.parse::<u8>() {
                        s.dsp.flanger_rate = v.min(100);
                    }
                }
                "fx flanger depth" => {
                    if let Ok(v) = val.parse::<u8>() {
                        s.dsp.flanger_depth = v.min(100);
                    }
                }
                "fx flanger feedback" => {
                    if let Ok(v) = val.parse::<i8>() {
                        s.dsp.flanger_feedback = v.clamp(-90, 90);
                    }
                }
                "fx flanger mix" => {
                    if let Ok(v) = val.parse::<u8>() {
                        s.dsp.flanger_mix = v.min(100);
                    }
                }
                "dj crossfade mode" => {
                    if let Some(i) = parse_choice(val, DJ_MODE_CFG) {
                        s.dsp.dj_mode = i as u8;
                    }
                }
                "dj transition len" => {
                    if let Some(i) = parse_choice(val, DJ_LEN_CFG) {
                        s.dsp.dj_length = i as u8;
                    }
                }
                "dj max stretch" => {
                    if let Some(i) = parse_choice(val, DJ_STRETCH_CFG) {
                        s.dsp.dj_max_stretch = i as u8;
                    }
                }
                "dj keep album gapless" => {
                    if let Some(b) = parse_bool(val) {
                        s.dsp.dj_keep_gapless = b;
                    }
                }
                "dj quick cut next" => {
                    if let Some(b) = parse_bool(val) {
                        s.dsp.dj_quick_cut = b;
                    }
                }
                "direct dac hw0" => {
                    if let Some(b) = parse_bool(val) {
                        s.dsp.direct_dac_hw0 = b;
                    }
                }
                "hp35 low shelf" => {
                    if let Some(i) = parse_choice(val, HP35_CFG) {
                        s.dsp.hp35_low_shelf = i as u8;
                    }
                }
                "replaygain type" => {
                    // Rockbox order: 0=track,1=album,2=track shuffle,3=off
                    // UIPod DSP order: 0=Off, 1=Track, 2=Album, 3=Track (Shuffle)
                    if let Some(i) = parse_choice(val, RG_TYPE_CFG) {
                        s.dsp.rg_type = match i {
                            0 => 1,
                            1 => 2,
                            2 => 3,
                            _ => 0,
                        };
                    }
                }
                "replaygain noclip" => {
                    if let Some(b) = parse_bool(val) {
                        s.dsp.rg_noclip = b;
                    }
                }
                "replaygain preamp" => {
                    if let Ok(tenths) = val.parse::<i16>() {
                        s.dsp.rg_preamp_db = (tenths / 10).clamp(-12, 12) as i8;
                    }
                }
                "balance" => {
                    if let Ok(v) = val.parse::<i8>() {
                        s.dsp.balance_pct = v.clamp(-100, 100);
                    }
                }
                "channels" => {
                    if let Some(i) = parse_choice(val, CHANNELS_CFG) {
                        s.dsp.channels_idx = i;
                    }
                }
                "crossfeed" => {
                    if let Some(i) = parse_choice(val, CROSSFEED_CFG) {
                        s.dsp.crossfeed_idx = i;
                    }
                }
                "crossfade" => {
                    if let Some(i) = parse_choice(val, CROSSFADE_CFG) {
                        s.crossfade_mode = i as u8;
                    }
                }
                "crossfade fade in duration" => {
                    if let Ok(v) = val.parse::<u8>() {
                        s.crossfade_fade_in_sec = v.min(15);
                    }
                }
                "crossfade fade out duration" => {
                    if let Ok(v) = val.parse::<u8>() {
                        s.crossfade_fade_out_sec = v.min(15);
                    }
                }
                "viz last preset" => {
                    if let Ok(v) = val.parse::<u8>() {
                        s.viz_preset = v.min(31);
                    }
                }
                "viz start delay" => {
                    if let Ok(v) = val.parse::<u16>() {
                        s.viz_start_delay_sec = v;
                    } else if val.eq_ignore_ascii_case("off") {
                        s.viz_start_delay_sec = 0;
                    }
                }
                "viz transition" => {
                    if let Ok(v) = val.parse::<u16>() {
                        s.viz_transition_sec = v;
                    } else if val.eq_ignore_ascii_case("off") {
                        s.viz_transition_sec = 0;
                    }
                }
                "invert visualizer" => {
                    if let Some(b) = parse_bool(val) {
                        s.invert_visualizer = b;
                    }
                }
                "brightness" => {
                    if let Ok(v) = val.parse::<u8>() {
                        s.brightness = v;
                    }
                }
                "backlight timeout" => {
                    if let Ok(v) = val.parse::<u16>() {
                        s.backlight_timeout_sec = v;
                    } else if val.eq_ignore_ascii_case("off") {
                        s.backlight_timeout_sec = 0;
                    }
                }
                "idle poweroff" => {
                    if let Ok(v) = val.parse::<u16>() {
                        // Legacy Rockbox `config.cfg` stored `idle poweroff` in minutes (`1..=60`).
                        s.idle_poweroff_sec = if v > 0 && v <= 60 {
                            v.saturating_mul(60)
                        } else {
                            v
                        };
                    } else if val.eq_ignore_ascii_case("off") {
                        s.idle_poweroff_sec = 0;
                    }
                }
                "sleeptimer duration" => {
                    if let Ok(v) = val.parse::<u16>() {
                        s.sleeptimer_duration_min = v;
                    }
                }
                "repeat" => {
                    if let Some(i) = parse_choice(val, REPEAT_CFG) {
                        s.repeat_mode = i as u8;
                    }
                }
                "volume_ddb" => {
                    if let Ok(v) = val.parse::<i32>() {
                        s.volume_ddb = v;
                    }
                }
                "volume_limit_ddb" => {
                    if let Ok(v) = val.parse::<i32>() {
                        s.volume_limit_ddb = v;
                    }
                }
                "cuesheet support" => {
                    if let Some(b) = parse_bool(val) {
                        s.cuesheet_enabled = b;
                    }
                }
                "reader font serif" => {
                    if let Some(b) = parse_bool(val) {
                        s.reader_font_serif = b;
                    }
                }
                "reader font size" => {
                    if let Ok(v) = val.parse::<u8>() {
                        s.reader_font_size_idx = v.min(4);
                    }
                }
                "reader line spacing" => {
                    if let Ok(v) = val.parse::<u8>() {
                        s.reader_line_spacing_idx = v.min(3);
                    }
                }
                "reader justify" => {
                    if let Some(b) = parse_bool(val) {
                        s.reader_justify = b;
                    }
                }
                _ => {
                    s.extra_entries.push((key.to_string(), val.to_string()));
                }
            }
        }

        if !saw_fg1_or_fg2 {
            s.theme = migrate_legacy_2color(s.theme);
        }
        s.theme_idx = find_theme_index(s.theme);
        s
    }

    /// Formats `UipodSettings` as a Rockbox-compatible `config.cfg` text document,
    /// preserving any extra keys loaded earlier.
    pub fn to_rockbox_cfg(&self) -> String {
        let mut out = String::with_capacity(2048);
        out.push_str("# UIPod configuration (config.cfg)\n");
        out.push_str(&format!("background color: {}\n", format_hex_rgb(self.theme.bg_rgb)));
        out.push_str(&format!("foreground color: {}\n", format_hex_rgb(self.theme.fg_rgb)));
        out.push_str(&format!(
            "foreground color 1: {}\n",
            format_hex_rgb(self.theme.fg1_rgb)
        ));
        out.push_str(&format!(
            "foreground color 2: {}\n",
            format_hex_rgb(self.theme.fg2_rgb)
        ));
        out.push_str(&format!("lang: {}\n", self.lang.to_rockbox_lang_file()));
        out.push_str(&format!("mono album art: {}\n", fmt_on_off(self.mono_album_art)));
        out.push_str(&format!("alt now playing: {}\n", fmt_on_off(self.alt_now_playing)));
        out.push_str(&format!("menu click: {}\n", fmt_on_off(self.dsp.menu_click)));

        let trans_rb = match self.transition_kind {
            0 => "off",
            1 => "slide",
            2 => "cover",
            3 => "fade",
            4 => "pixels",
            _ => "blinds",
        };
        out.push_str(&format!("screen transition: {trans_rb}\n"));

        out.push_str(&format!("eq enabled: {}\n", fmt_on_off(self.dsp.eq_enabled)));
        out.push_str(&format!("eq precut: {}\n", -self.dsp.eq_preamp_tenths_db));
        if !self.autoeq_profile.is_empty() {
            out.push_str(&format!("autoeq profile: {}\n", self.autoeq_profile));
        }
        for i in 0..10 {
            let mut b = self.eq_bands[i];
            b.gain_tenths_db = self.dsp.eq_bands_tenths_db[i];
            out.push_str(&format!(
                "{}: {}, {}, {}\n",
                EQ_BAND_CFG_KEYS[i], b.cutoff_hz, b.q_tenths, b.gain_tenths_db
            ));
        }

        out.push_str(&format!("fx enabled: {}\n", fmt_on_off(self.dsp.fx_enabled)));
        let eff_permille = if self.dsp.speed_permille != 1000 {
            self.dsp.speed_permille
        } else {
            self.speed_permille
        };
        out.push_str(&format!("fx speed: {eff_permille}\n"));
        out.push_str(&format!("tape mode: {}\n", fmt_on_off(self.dsp.tape_enabled)));
        out.push_str(&format!("tape wow: {}\n", self.dsp.tape_wow));
        out.push_str(&format!("tape hiss: {}\n", self.dsp.tape_hiss));
        out.push_str(&format!("tape crinkle: {}\n", self.dsp.tape_crinkle));
        out.push_str(&format!("tape saturation: {}\n", self.dsp.tape_sat));
        out.push_str(&format!("tape tone: {}\n", self.dsp.tape_hf_rolloff));
        out.push_str(&format!(
            "tape pause fx: {}\n",
            fmt_on_off(self.dsp.tape_stop_start)
        ));
        out.push_str(&format!(
            "tape ff sound: {}\n",
            fmt_on_off(self.dsp.tape_ff_sound)
        ));

        out.push_str(&format!("fx reverb: {}\n", fmt_on_off(self.dsp.reverb_enabled)));
        out.push_str(&format!("fx reverb size: {}\n", self.dsp.reverb_size));
        out.push_str(&format!("fx reverb damp: {}\n", self.dsp.reverb_damp));
        out.push_str(&format!("fx reverb predelay: {}\n", self.dsp.reverb_predelay_ms));
        out.push_str(&format!("fx reverb width: {}\n", self.dsp.reverb_width));
        out.push_str(&format!("fx reverb mix: {}\n", self.dsp.reverb_mix));

        out.push_str(&format!("fx delay: {}\n", fmt_on_off(self.dsp.delay_enabled)));
        out.push_str(&format!("fx delay time: {}\n", self.dsp.delay_time_ms));
        out.push_str(&format!("fx delay feedback: {}\n", self.dsp.delay_feedback));
        out.push_str(&format!("fx delay tone: {}\n", self.dsp.delay_tone));
        out.push_str(&format!(
            "fx delay pingpong: {}\n",
            fmt_on_off(self.dsp.delay_pingpong)
        ));
        out.push_str(&format!("fx delay mix: {}\n", self.dsp.delay_mix));

        out.push_str(&format!("fx chorus: {}\n", fmt_on_off(self.dsp.chorus_enabled)));
        out.push_str(&format!("fx chorus rate: {}\n", self.dsp.chorus_rate));
        out.push_str(&format!("fx chorus depth: {}\n", self.dsp.chorus_depth));
        out.push_str(&format!("fx chorus mix: {}\n", self.dsp.chorus_mix));

        out.push_str(&format!("fx flanger: {}\n", fmt_on_off(self.dsp.flanger_enabled)));
        out.push_str(&format!("fx flanger rate: {}\n", self.dsp.flanger_rate));
        out.push_str(&format!("fx flanger depth: {}\n", self.dsp.flanger_depth));
        out.push_str(&format!("fx flanger feedback: {}\n", self.dsp.flanger_feedback));
        out.push_str(&format!("fx flanger mix: {}\n", self.dsp.flanger_mix));

        let dj_m = DJ_MODE_CFG
            .get(self.dsp.dj_mode as usize)
            .copied()
            .unwrap_or("off");
        let dj_l = DJ_LEN_CFG
            .get(self.dsp.dj_length as usize)
            .copied()
            .unwrap_or("8bars");
        let dj_s = DJ_STRETCH_CFG
            .get(self.dsp.dj_max_stretch as usize)
            .copied()
            .unwrap_or("10pct");
        out.push_str(&format!("dj crossfade mode: {dj_m}\n"));
        out.push_str(&format!("dj transition len: {dj_l}\n"));
        out.push_str(&format!("dj max stretch: {dj_s}\n"));
        out.push_str(&format!(
            "dj keep album gapless: {}\n",
            fmt_on_off(self.dsp.dj_keep_gapless)
        ));
        out.push_str(&format!(
            "dj quick cut next: {}\n",
            fmt_on_off(self.dsp.dj_quick_cut)
        ));

        out.push_str(&format!(
            "direct dac hw0: {}\n",
            fmt_on_off(self.dsp.direct_dac_hw0)
        ));
        let hp35 = HP35_CFG
            .get(self.dsp.hp35_low_shelf as usize)
            .copied()
            .unwrap_or("warm");
        out.push_str(&format!("hp35 low shelf: {hp35}\n"));

        let rg_rb = match self.dsp.rg_type {
            1 => "track",
            2 => "album",
            3 => "track shuffle",
            _ => "off",
        };
        out.push_str(&format!("replaygain type: {rg_rb}\n"));
        out.push_str(&format!(
            "replaygain noclip: {}\n",
            fmt_on_off(self.dsp.rg_noclip)
        ));
        out.push_str(&format!(
            "replaygain preamp: {}\n",
            (self.dsp.rg_preamp_db as i16) * 10
        ));
        out.push_str(&format!("balance: {}\n", self.dsp.balance_pct));
        let ch_rb = CHANNELS_CFG
            .get(self.dsp.channels_idx)
            .copied()
            .unwrap_or("stereo");
        out.push_str(&format!("channels: {ch_rb}\n"));
        let cf_rb = CROSSFEED_CFG
            .get(self.dsp.crossfeed_idx)
            .copied()
            .unwrap_or("off");
        out.push_str(&format!("crossfeed: {cf_rb}\n"));

        let xfade_rb = CROSSFADE_CFG
            .get(self.crossfade_mode as usize)
            .copied()
            .unwrap_or("off");
        out.push_str(&format!("crossfade: {xfade_rb}\n"));
        out.push_str(&format!(
            "crossfade fade in duration: {}\n",
            self.crossfade_fade_in_sec
        ));
        out.push_str(&format!(
            "crossfade fade out duration: {}\n",
            self.crossfade_fade_out_sec
        ));

        out.push_str(&format!("viz last preset: {}\n", self.viz_preset));
        out.push_str(&format!("viz start delay: {}\n", self.viz_start_delay_sec));
        out.push_str(&format!("viz transition: {}\n", self.viz_transition_sec));
        out.push_str(&format!(
            "invert visualizer: {}\n",
            fmt_on_off(self.invert_visualizer)
        ));

        out.push_str(&format!("brightness: {}\n", self.brightness));
        out.push_str(&format!(
            "backlight timeout: {}\n",
            self.backlight_timeout_sec
        ));
        out.push_str(&format!("idle poweroff: {}\n", self.idle_poweroff_sec));
        out.push_str(&format!(
            "sleeptimer duration: {}\n",
            self.sleeptimer_duration_min
        ));
        let rep_rb = REPEAT_CFG
            .get(self.repeat_mode as usize)
            .copied()
            .unwrap_or("off");
        out.push_str(&format!("repeat: {rep_rb}\n"));
        out.push_str(&format!("volume_ddb: {}\n", self.volume_ddb));
        out.push_str(&format!("volume_limit_ddb: {}\n", self.volume_limit_ddb));
        out.push_str(&format!(
            "cuesheet support: {}\n",
            fmt_on_off(self.cuesheet_enabled)
        ));
        out.push_str(&format!(
            "reader font serif: {}\n",
            fmt_on_off(self.reader_font_serif)
        ));
        out.push_str(&format!("reader font size: {}\n", self.reader_font_size_idx));
        out.push_str(&format!(
            "reader line spacing: {}\n",
            self.reader_line_spacing_idx
        ));
        out.push_str(&format!(
            "reader justify: {}\n",
            fmt_on_off(self.reader_justify)
        ));

        for (k, v) in &self.extra_entries {
            out.push_str(&format!("{k}: {v}\n"));
        }
        out
    }

    /// Exports settings as a clean flat TOML document.
    pub fn to_toml_string(&self) -> String {
        format!(
            concat!(
                "bg_rgb = \"{}\"\n",
                "fg_rgb = \"{}\"\n",
                "fg1_rgb = \"{}\"\n",
                "fg2_rgb = \"{}\"\n",
                "lang = \"{}\"\n",
                "mono_album_art = {}\n",
                "alt_now_playing = {}\n",
                "transition_kind = {}\n",
                "viz_preset = {}\n",
                "invert_visualizer = {}\n",
                "eq_enabled = {}\n",
                "eq_preamp_tenths_db = {}\n",
                "tape_enabled = {}\n",
                "dj_mode = {}\n",
                "direct_dac_hw0 = {}\n",
                "reader_font_serif = {}\n",
                "reader_font_size_idx = {}\n"
            ),
            format_hex_rgb(self.theme.bg_rgb),
            format_hex_rgb(self.theme.fg_rgb),
            format_hex_rgb(self.theme.fg1_rgb),
            format_hex_rgb(self.theme.fg2_rgb),
            if self.lang.is_uk() { "uk" } else { "en" },
            self.mono_album_art,
            self.alt_now_playing,
            self.transition_kind,
            self.viz_preset,
            self.invert_visualizer,
            self.dsp.eq_enabled,
            self.dsp.eq_preamp_tenths_db,
            self.dsp.tape_enabled,
            self.dsp.dj_mode,
            self.dsp.direct_dac_hw0,
            self.reader_font_serif,
            self.reader_font_size_idx,
        )
    }

    /// Parses settings from a flat `key = value` TOML document.
    pub fn from_toml_str(toml_text: &str) -> Self {
        let mut s = Self::default();
        for line in toml_text.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let key = k.trim();
            let val = v.trim().trim_matches('"');
            match key {
                "bg_rgb" => {
                    if let Some(rgb) = parse_hex_rgb(val) {
                        s.theme.bg_rgb = rgb;
                    }
                }
                "fg_rgb" => {
                    if let Some(rgb) = parse_hex_rgb(val) {
                        s.theme.fg_rgb = rgb;
                    }
                }
                "fg1_rgb" => {
                    if let Some(rgb) = parse_hex_rgb(val) {
                        s.theme.fg1_rgb = rgb;
                    }
                }
                "fg2_rgb" => {
                    if let Some(rgb) = parse_hex_rgb(val) {
                        s.theme.fg2_rgb = rgb;
                    }
                }
                "lang" => s.lang = Lang::from_rockbox_lang_file(val),
                "mono_album_art" => {
                    if let Some(b) = parse_bool(val) {
                        s.mono_album_art = b;
                    }
                }
                "alt_now_playing" => {
                    if let Some(b) = parse_bool(val) {
                        s.alt_now_playing = b;
                    }
                }
                "transition_kind" => {
                    if let Ok(n) = val.parse::<u8>() {
                        s.transition_kind = n % 6;
                    }
                }
                "viz_preset" => {
                    if let Ok(n) = val.parse::<u8>() {
                        s.viz_preset = n.min(31);
                    }
                }
                "invert_visualizer" => {
                    if let Some(b) = parse_bool(val) {
                        s.invert_visualizer = b;
                    }
                }
                "eq_enabled" => {
                    if let Some(b) = parse_bool(val) {
                        s.dsp.eq_enabled = b;
                    }
                }
                "eq_preamp_tenths_db" => {
                    if let Ok(n) = val.parse::<i16>() {
                        s.dsp.eq_preamp_tenths_db = n;
                    }
                }
                "tape_enabled" => {
                    if let Some(b) = parse_bool(val) {
                        s.dsp.tape_enabled = b;
                    }
                }
                "dj_mode" => {
                    if let Ok(n) = val.parse::<u8>() {
                        s.dsp.dj_mode = n.min(3);
                    }
                }
                "direct_dac_hw0" => {
                    if let Some(b) = parse_bool(val) {
                        s.dsp.direct_dac_hw0 = b;
                    }
                }
                "reader_font_serif" => {
                    if let Some(b) = parse_bool(val) {
                        s.reader_font_serif = b;
                    }
                }
                "reader_font_size_idx" => {
                    if let Ok(n) = val.parse::<u8>() {
                        s.reader_font_size_idx = n.min(4);
                    }
                }
                _ => {}
            }
        }
        s.theme_idx = find_theme_index(s.theme);
        s
    }

    /// Exports settings as a compact JSON object string.
    pub fn to_json_string(&self) -> String {
        format!(
            concat!(
                r#"{{"bgRgb":"{}","fgRgb":"{}","fg1Rgb":"{}","fg2Rgb":"{}","#,
                r#""lang":"{}","monoAlbumArt":{},"altNowPlaying":{},"transitionKind":{},"#,
                r#""vizPreset":{},"invertVisualizer":{},"eqEnabled":{},"eqPreampTenthsDb":{},"#,
                r#""tapeEnabled":{},"djMode":{},"directDacHw0":{},"readerFontSerif":{},"readerFontSizeIdx":{}}}"#
            ),
            format_hex_rgb(self.theme.bg_rgb),
            format_hex_rgb(self.theme.fg_rgb),
            format_hex_rgb(self.theme.fg1_rgb),
            format_hex_rgb(self.theme.fg2_rgb),
            if self.lang.is_uk() { "uk" } else { "en" },
            self.mono_album_art,
            self.alt_now_playing,
            self.transition_kind,
            self.viz_preset,
            self.invert_visualizer,
            self.dsp.eq_enabled,
            self.dsp.eq_preamp_tenths_db,
            self.dsp.tape_enabled,
            self.dsp.dj_mode,
            self.dsp.direct_dac_hw0,
            self.reader_font_serif,
            self.reader_font_size_idx,
        )
    }

    #[inline]
    pub fn visible_main_menu_ids(&self) -> Vec<MainMenuId> {
        ALL_MAIN_TOGGLES
            .iter()
            .copied()
            .filter(|id| self.main_menu_enabled[*id as usize])
            .collect()
    }
}
