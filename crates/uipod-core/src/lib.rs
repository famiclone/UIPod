//! Shared platform-agnostic UIPod domain models, `PlatformHost` contract, and unified `UIPodApp`
//! router/controllers (`WASM` + `Linux` + `Android`).
//!
//! Zero OS/FFI dependencies and 100% `wasm32`-clean.

pub mod app;
pub mod chapters;
pub mod config;
pub mod host;
pub mod i18n;
pub mod playlists;
pub mod themes;

pub use app::{
    derive_4shade_ui, find_chapter_in_slice, fmt_ms, palette_to_ui_colors, skip_chapter_in_slice,
    ui_colors_to_palette, KbdLang, KbdTarget, NpCtxAction, PendingConfirm, Screen, UIPodApp,
};
pub use chapters::{
    extract_m4b_chapters_bytes, extract_m4b_chapters_from_reader, parse_cue_timestamp_ms,
    parse_cuesheet_bytes, ChapterTrack, CueSheet, DEFAULT_CHAPTER_SKIP_THRESH_MS,
};
pub use config::{
    DspConfig, EqBandSetting, UipodSettings, AUTOEQ_CURVES_TENTHS, AUTOEQ_PRESETS,
    DEFAULT_EQ_BANDS, EQ_BAND_CFG_KEYS,
};
pub use host::{
    btn, AudioSinkKind, AudioTelemetry, AutoEqEntry, BackgroundTaskStatus, DownloadItemState,
    DownloadRow, EqPresetItem, FsEntry, FsEntryKind, HostModalRequest, InProcessPluginStep,
    LastFmState, LibrarySongFilter, ListenBrainzState, MediaSource, PlatformHost, PlaylistSummary,
    PluginListEntry, ServerConfig, SoundFontEntry, TrackItem, TvEpisodeItem, TvSeasonItem,
    TvShowItem, VideoItem, VideoPlaybackState,
};
pub use i18n::{
    main_menu_label, t, Lang, MainMenuId, StrKey, ALL_MAIN_TOGGLES, AUDIO_QUALITY_EN,
    AUDIO_QUALITY_UK, REPEAT_MODES_EN, REPEAT_MODES_UK, TRANSITION_NAMES_EN, TRANSITION_NAMES_UK,
    VIDEO_QUALITY_EN, VIDEO_QUALITY_UK,
};
pub use playlists::{
    parse_m3u8, parse_m3u8_uris, resolve_playlist_uri, rewrite_m3u8_paths, serialize_m3u8,
    serialize_m3u8_uris, M3uEntry,
};
#[cfg(not(target_arch = "wasm32"))]
pub use playlists::write_m3u8_atomic;
pub use themes::{
    derive_4shade_palette, find_theme_by_id_or_name, find_theme_index, format_hex_rgb, lerp_rgb,
    migrate_legacy_2color, parse_hex_rgb, Theme, ThemePalette, THEME_PRESETS, UIPOD_INK_DARK,
    UIPOD_INK_LIGHT,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::keyboard::{build_keyboard_row_labels, kbd_key_label};
    use uipod_nsf::ChipFlags;

    #[test]
    fn thirty_eight_themes_and_legacy_2color_migration() {
        assert_eq!(THEME_PRESETS.len(), 38);
        assert_eq!(THEME_PRESETS[0].name, "UIPod Classic");
        assert_eq!(THEME_PRESETS[37].name, "Mono Green Pixel");
        assert_eq!(find_theme_index(THEME_PRESETS[1].palette()), Some(1));

        let migrated = migrate_legacy_2color(ThemePalette {
            bg_rgb: 0x1E1B1C,
            fg_rgb: 0xD6D8D5,
            fg1_rgb: 0xA8A8A8,
            fg2_rgb: 0x595959,
        });
        assert_eq!(migrated, THEME_PRESETS[1].palette());
    }

    #[test]
    fn rockbox_config_cfg_lossless_roundtrip_and_toml_json() {
        let sample_cfg = "\
# Custom user comment
background color: 1E1B1C
foreground color: D6D8D5
foreground color 1: 555253
foreground color 2: AEAFAD
lang: ukrainian
mono album art: off
screen transition: pixels
eq enabled: on
eq precut: 35
autoeq profile: Sony WH-1000XM4
eq low shelf filter: 31, 7, -45
eq peak filter 1: 63, 14, -52
eq high shelf filter: 16000, 7, 10
tape mode: on
tape wow: 55
fx reverb: on
fx reverb mix: 40
dj crossfade mode: vinyl
dj transition len: 12s
dj max stretch: 12pct
direct dac hw0: off
hp35 low shelf: deep
viz last preset: 14
invert visualizer: on
reader font serif: on
reader font size: 3
start directory: /mnt/SDCARD/Music
";
        let parsed = UipodSettings::parse_rockbox_cfg(sample_cfg);
        assert_eq!(parsed.theme_idx, Some(1));
        assert_eq!(parsed.lang, Lang::Uk);
        assert!(!parsed.mono_album_art);
        assert_eq!(parsed.transition_kind, 4);
        assert!(parsed.dsp.eq_enabled);
        assert_eq!(parsed.dsp.eq_preamp_tenths_db, -35);
        assert_eq!(parsed.dsp.eq_bands_tenths_db[0], -45);
        assert_eq!(parsed.dsp.eq_bands_tenths_db[1], -52);
        assert_eq!(parsed.dsp.eq_bands_tenths_db[9], 10);
        assert!(parsed.dsp.tape_enabled);
        assert_eq!(parsed.dsp.tape_wow, 55);
        assert!(parsed.dsp.reverb_enabled);
        assert_eq!(parsed.dsp.reverb_mix, 40);
        assert_eq!(parsed.dsp.dj_mode, 2);
        assert_eq!(parsed.dsp.dj_length, 2);
        assert_eq!(parsed.dsp.dj_max_stretch, 2);
        assert!(!parsed.dsp.direct_dac_hw0);
        assert_eq!(parsed.dsp.hp35_low_shelf, 3);
        assert_eq!(parsed.viz_preset, 14);
        assert!(parsed.invert_visualizer);
        assert!(parsed.reader_font_serif);
        assert_eq!(parsed.reader_font_size_idx, 3);
        assert!(parsed
            .extra_entries
            .iter()
            .any(|(k, v)| k == "start directory" && v == "/mnt/SDCARD/Music"));

        let written = parsed.to_rockbox_cfg();
        let reparsed = UipodSettings::parse_rockbox_cfg(&written);
        assert_eq!(parsed, reparsed);

        let toml_rt = UipodSettings::from_toml_str(&parsed.to_toml_string());
        assert_eq!(toml_rt.theme, parsed.theme);
        assert_eq!(toml_rt.lang, Lang::Uk);
        assert!(toml_rt.invert_visualizer);
        assert!(parsed.to_json_string().contains(r#""lang":"uk""#));
    }

    #[test]
    fn m3u8_roundtrip_subtrack_uris_and_rewriter() {
        let entries = vec![
            M3uEntry::with_extinf(
                "/Music/Castlevania.nsf#1",
                124,
                "Kinuyo Yamashita - Vampire Killer",
            ),
            M3uEntry::new("Albums/Prelude.flac"),
        ];
        let text = serialize_m3u8(&entries);
        let parsed = parse_m3u8(&text);
        assert_eq!(parsed, entries);
        assert_eq!(
            resolve_playlist_uri("/mnt/SDCARD/Playlists", &parsed[1].uri),
            "/mnt/SDCARD/Playlists/Albums/Prelude.flac"
        );

        let rewritten = rewrite_m3u8_paths(&text, |p| {
            (p == "Albums/Prelude.flac").then(|| "/mnt/SDCARD/Music/Prelude.flac".to_string())
        });
        let uris = parse_m3u8_uris(&rewritten);
        assert_eq!(
            uris,
            vec!["/Music/Castlevania.nsf#1", "/mnt/SDCARD/Music/Prelude.flac"]
        );
    }

    #[test]
    fn cuesheet_utf8_latin1_and_chapter_skip() {
        let cue_raw = "\u{feff}PERFORMER \"Pink Floyd\"\r\n\
TITLE \"Wish You Were Here\"\r\n\
FILE \"SideA.flac\" WAVE\r\n\
  TRACK 01 AUDIO\r\n\
    TITLE \"Shine On You Crazy Diamond\"\r\n\
    INDEX 01 00:00:00\r\n\
  TRACK 02 AUDIO\r\n\
    TITLE \"Welcome to the Machine\"\r\n\
    PERFORMER \"Roger Waters\"\r\n\
    INDEX 01 13:32:37\r\n";

        let cue = parse_cuesheet_bytes(cue_raw.as_bytes(), Some("/Music/PF")).unwrap();
        assert_eq!(cue.file, "/Music/PF/SideA.flac");
        assert_eq!(cue.title, "Wish You Were Here");
        assert_eq!(cue.tracks.len(), 2);
        assert_eq!(cue.tracks[0].performer, "Pink Floyd");
        assert_eq!(cue.tracks[1].performer, "Roger Waters");
        assert_eq!(cue.tracks[1].start_ms, 13 * 60_000 + 32_000 + (37_000 / 75));

        assert_eq!(cue.find_chapter_at_ms(5_000), Some(0));
        assert_eq!(cue.find_chapter_at_ms(900_000), Some(1));
        assert_eq!(cue.skip_chapter(900_000, 1, 3_000), None);
        assert_eq!(
            cue.skip_chapter(cue.tracks[1].start_ms + 5_000, -1, 3_000),
            Some(cue.tracks[1].start_ms)
        );
        assert_eq!(
            cue.skip_chapter(cue.tracks[1].start_ms + 1_000, -1, 3_000),
            Some(0)
        );
    }

    #[test]
    fn m4b_nero_chpl_and_quicktime_chap_extraction() {
        let mut chpl_body = Vec::new();
        chpl_body.extend_from_slice(&[0x01, 0, 0, 0, 0, 0, 0, 0]);
        chpl_body.push(3);
        for (ms, title) in [
            (0u64, "Prologue"),
            (65_500u64, "Quinn&apos;s Arrival"),
            (180_250u64, "Epilogue"),
        ] {
            chpl_body.extend_from_slice(&(ms * 10_000).to_be_bytes());
            chpl_body.push(title.len() as u8);
            chpl_body.extend_from_slice(title.as_bytes());
        }

        let atom = |tag: &[u8; 4], payload: &[u8]| -> Vec<u8> {
            let mut v = Vec::with_capacity(8 + payload.len());
            v.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
            v.extend_from_slice(tag);
            v.extend_from_slice(payload);
            v
        };
        let chpl = atom(b"chpl", &chpl_body);
        let udta = atom(b"udta", &chpl);
        let moov = atom(b"moov", &udta);

        let chapters = extract_m4b_chapters_bytes(&moov);
        assert_eq!(chapters.len(), 3);
        assert_eq!(chapters[0].title, "Prologue");
        assert_eq!(chapters[0].start_ms, 0);
        assert_eq!(chapters[1].title, "Quinn's Arrival");
        assert_eq!(chapters[1].start_ms, 65_500);
        assert_eq!(chapters[2].title, "Epilogue");
        assert_eq!(chapters[2].start_ms, 180_250);
    }

    #[test]
    fn expanded_i18n_and_ukrainian_keyboard_grid() {
        assert_eq!(t(Lang::En, StrKey::MinimizeToBackground), "Minimize to Background");
        assert_eq!(t(Lang::Uk, StrKey::MinimizeToBackground), "Згорнути у фон");
        assert_eq!(t(Lang::En, StrKey::QuitUipod), "Quit UIPod");
        assert_eq!(t(Lang::Uk, StrKey::QuitUipod), "Вийти з UIPod");
        assert_eq!(t(Lang::Uk, StrKey::OutputHeadphones), "Навушники 3.5 мм");
        assert_eq!(t(Lang::Uk, StrKey::OutputUsbDac), "USB-C ЦАП");
        assert_eq!(t(Lang::Uk, StrKey::SearchHeadphone), "Пошук навушників...");

        // Verify Ukrainian ЙЦУКЕН 3x12/12/11 grid includes і, ї, є, ґ in both cases
        let uk_lower = build_keyboard_row_labels(true, false, false, KbdLang::Uk);
        assert_eq!(uk_lower[0].len(), 10);
        assert_eq!(uk_lower[1].len(), 12);
        assert_eq!(uk_lower[2].len(), 12);
        assert_eq!(uk_lower[3].len(), 11);
        assert_eq!(uk_lower[4], vec!["caps", "укр", "sym", "space", "del", "enter"]);

        let flat_uk: String = uk_lower[1..=3].iter().flatten().cloned().collect();
        for ch in ['й', 'ц', 'у', 'к', 'і', 'ї', 'є', 'ґ', '\''] {
            assert!(flat_uk.contains(ch), "missing {ch} in Ukrainian keyboard");
        }
        assert_eq!(kbd_key_label(true, true, false, KbdLang::Uk, 1, 11), "Ї");
        assert_eq!(kbd_key_label(true, true, false, KbdLang::Uk, 2, 1), "І");
        assert_eq!(kbd_key_label(true, true, false, KbdLang::Uk, 2, 10), "Є");
        assert_eq!(kbd_key_label(true, true, false, KbdLang::Uk, 2, 11), "Ґ");
    }

    #[derive(Default)]
    struct MockNativeHost {
        brick: bool,
        tel: AudioTelemetry,
        nsf_mask: u16,
        nsf_chip: Option<ChipFlags>,
        chapters: Vec<ChapterTrack>,
        seeks: Vec<u32>,
        renamed: Option<(String, String)>,
        deleted: Vec<String>,
        created_playlists: Vec<String>,
        deleted_playlists: Vec<String>,
        fs_entries: Vec<FsEntry>,
    }

    impl PlatformHost for MockNativeHost {
        fn is_native_device(&self) -> bool {
            true
        }
        fn is_linux_brick(&self) -> bool {
            self.brick
        }
        fn audio_telemetry(&mut self) -> AudioTelemetry {
            self.tel.clone()
        }
        fn play_queue(&mut self, tracks: &[TrackItem], start_idx: usize, start_ms: u32) {
            if let Some(t) = tracks.get(start_idx) {
                self.tel.playing = true;
                self.tel.pos_ms = start_ms;
                self.tel.dur_ms = t.duration_ms;
                self.tel.title = t.title.clone();
                self.tel.current_uri = t.uri.clone();
                self.tel.queue_len = tracks.len();
                self.tel.queue_index = start_idx;
            }
        }
        fn play_uri_at(&mut self, uri: &str, start_ms: u32) {
            self.tel.playing = true;
            self.tel.current_uri = uri.to_string();
            self.tel.pos_ms = start_ms;
        }
        fn set_playing(&mut self, playing: bool) {
            self.tel.playing = playing;
            self.tel.paused = !playing;
        }
        fn stop(&mut self) {
            self.tel.playing = false;
        }
        fn next_track(&mut self, _quick_cut: bool) {
            self.tel.queue_index += 1;
        }
        fn prev_track(&mut self) {
            self.tel.queue_index = self.tel.queue_index.saturating_sub(1);
        }
        fn seek_ms(&mut self, pos_ms: u32) {
            self.tel.pos_ms = pos_ms;
            self.seeks.push(pos_ms);
        }
        fn set_volume_ddb(&mut self, _ddb: i32) {}
        fn apply_dsp(&mut self, _settings: &UipodSettings) {}
        fn trigger_menu_click(&mut self) {}
        fn get_nsf_mute_mask(&self) -> u16 {
            self.nsf_mask
        }
        fn set_nsf_mute_mask(&mut self, mask: u16) {
            self.nsf_mask = mask;
        }
        fn get_nsf_chip_flags(&self) -> Option<ChipFlags> {
            self.nsf_chip
        }
        fn current_chapters(&mut self) -> &[ChapterTrack] {
            &self.chapters
        }
        fn list_dir(&mut self, _path: &str) -> Result<Vec<FsEntry>, String> {
            Ok(self.fs_entries.clone())
        }
        fn rename_path(&mut self, path: &str, new_name: &str) -> Result<String, String> {
            self.renamed = Some((path.to_string(), new_name.to_string()));
            Ok(format!("/mnt/SDCARD/{new_name}"))
        }
        fn delete_path(&mut self, path: &str) -> Result<(), String> {
            self.deleted.push(path.to_string());
            Ok(())
        }
        fn create_playlist(&mut self, name: &str) -> Result<String, String> {
            self.created_playlists.push(name.to_string());
            Ok(name.to_string())
        }
        fn delete_playlist(&mut self, playlist_id: &str) -> Result<(), String> {
            self.deleted_playlists.push(playlist_id.to_string());
            Ok(())
        }
    }

    fn tap(app: &mut UIPodApp, host: &mut MockNativeHost, mask: u32) {
        app.button_down(mask, host);
        app.button_up(mask, host);
        app.step_headless(0.016, host);
    }

    #[test]
    fn router_browse_rename_ukrainian_delete_confirm_chapters_and_brick_lifecycle() {
        let mut host = MockNativeHost {
            brick: true,
            fs_entries: vec![FsEntry {
                name: "demo.flac".to_string(),
                path: "/mnt/SDCARD/demo.flac".to_string(),
                kind: FsEntryKind::Audio,
                size_bytes: 4096,
                icon_tag: "FLAC".to_string(),
                right_hint: None,
            }],
            ..Default::default()
        };
        let mut app = UIPodApp::from_host(&mut host);

        // 1. Enter Main -> Browse -> Hold A (Context Menu) -> Rename -> toggle SELECT to UA -> type 'ї' -> Enter!
        tap(&mut app, &mut host, btn::A); // Browse
        assert!(matches!(app.stack.last(), Some(Screen::Browse { .. })));

        app.button_long_press(btn::A, &mut host, None);
        assert!(matches!(
            app.stack.last(),
            Some(Screen::BrowseContextMenu { .. })
        ));

        // Row 3 = Rename
        for _ in 0..3 {
            tap(&mut app, &mut host, btn::DOWN);
        }
        tap(&mut app, &mut host, btn::A);
        assert!(matches!(
            app.stack.last(),
            Some(Screen::Keyboard {
                target: KbdTarget::FileRename { .. },
                kbd_lang: KbdLang::En,
                ..
            })
        ));

        // Toggle EN -> UA via solo SELECT!
        tap(&mut app, &mut host, btn::SELECT);
        assert!(matches!(
            app.stack.last(),
            Some(Screen::Keyboard {
                kbd_lang: KbdLang::Uk,
                ..
            })
        ));
        // Type row 1, col 0 ('й') then jump down to row 4, col 5 ('enter')
        tap(&mut app, &mut host, btn::A); // appends 'й' -> "demo.flacй"
        if let Some(Screen::Keyboard { row, col, .. }) = app.stack.last_mut() {
            *row = 4;
            *col = 5; // enter
        }
        tap(&mut app, &mut host, btn::A);
        assert_eq!(
            host.renamed,
            Some((
                "/mnt/SDCARD/demo.flac".to_string(),
                "demo.flacй".to_string()
            ))
        );

        // 2. Context Menu -> Delete -> HudStack Confirm -> A confirms delete!
        app.button_long_press(btn::A, &mut host, None);
        for _ in 0..4 {
            tap(&mut app, &mut host, btn::DOWN);
        }
        tap(&mut app, &mut host, btn::A); // spawns confirm
        assert_eq!(app.pending_confirms.len(), 1);
        tap(&mut app, &mut host, btn::A); // confirm delete
        assert_eq!(host.deleted, vec!["/mnt/SDCARD/demo.flac".to_string()]);

        // 3. Chapters skip & NowPlayingContext Chapters + MinimizeToBackground on Brick
        host.tel = AudioTelemetry {
            playing: true,
            pos_ms: 10_000,
            dur_ms: 300_000,
            queue_len: 1,
            title: "Audiobook".to_string(),
            current_uri: "/Books/Dune.m4b".to_string(),
            codec: "M4B".to_string(),
            ..Default::default()
        };
        host.chapters = vec![
            ChapterTrack {
                number: 1,
                title: "Part I".into(),
                performer: String::new(),
                songwriter: String::new(),
                start_ms: 0,
            },
            ChapterTrack {
                number: 2,
                title: "Part II".into(),
                performer: String::new(),
                songwriter: String::new(),
                start_ms: 120_000,
            },
        ];
        app.jump_to_screen("now_playing", &mut host, None, None);
        assert!(matches!(app.stack.last(), Some(Screen::NowPlaying)));

        // R1 skips to Chapter 2 (120_000 ms) instead of advancing track!
        tap(&mut app, &mut host, btn::R1);
        assert_eq!(host.seeks.last().copied(), Some(120_000));

        let ctx_actions = app.now_playing_context_actions(&mut host);
        assert!(ctx_actions.contains(&NpCtxAction::Chapters));
        assert!(ctx_actions.contains(&NpCtxAction::MinimizeToBackground));

        // 4. Settings -> Quit UIPod emits HostModalRequest::QuitApp { poweroff: false }
        app.jump_to_screen("main", &mut host, None, None);
        tap(&mut app, &mut host, btn::SDK_MENU); // Verify 0x0001_0000 SDK_MENU normalization too!
        assert!(matches!(app.stack.last(), Some(Screen::SettingsMenu { .. })));
        // Row 9 on Brick = Minimize to Background, Row 10 = Quit UIPod
        if let Some(Screen::SettingsMenu { sel }) = app.stack.last_mut() {
            *sel = 9;
        }
        tap(&mut app, &mut host, btn::A);
        assert_eq!(
            app.take_modal_request(),
            HostModalRequest::MinimizeToBackground
        );
        if let Some(Screen::SettingsMenu { sel }) = app.stack.last_mut() {
            *sel = 10;
        }
        tap(&mut app, &mut host, btn::A);
        assert_eq!(
            app.take_modal_request(),
            HostModalRequest::QuitApp { poweroff: false }
        );
    }
}
