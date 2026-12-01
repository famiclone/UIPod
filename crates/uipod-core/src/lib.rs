//! Shared platform-agnostic UIPod domain models, `PlatformHost` contract, and unified `UIPodApp`
//! router/controllers (`WASM` + `Linux` + `Android`).
//!
//! Zero OS/FFI dependencies and 100% `wasm32`-clean.

pub mod app;
pub mod autoeq;
pub mod chapters;
pub mod config;
pub mod filetypes;
pub mod host;
pub mod i18n;
pub mod playlists;
pub mod queue;
pub mod themes;

pub use app::{
    compute_scrub_rate_ms_per_sec, derive_4shade_ui, find_chapter_in_slice, fmt_ms,
    palette_to_ui_colors, skip_chapter_in_slice, ui_colors_to_palette, KbdLang, KbdTarget,
    NpCtxAction, PendingConfirm, QueueCtxAction, Screen, UIPodApp,
};
pub use autoeq::{
    bundled_autoeq_items, convert_parametric_eq_to_10band, format_rockbox_eq_cfg,
    parse_autoeq_index_md, percent_decode, percent_encode_path_segment, sanitize_preset_stem,
    search_autoeq_items, IndexedAutoEqItem, BUNDLED_AUTOEQ_INDEX_MD,
};
pub use chapters::{
    extract_m4b_chapters_bytes, extract_m4b_chapters_from_reader, parse_cue_timestamp_ms,
    parse_cuesheet_bytes, ChapterTrack, CueSheet, DEFAULT_CHAPTER_SKIP_THRESH_MS,
};
pub use config::{
    format_fx_speed, nearest_fx_speed_index, step_fx_speed, DspConfig, EqBandSetting,
    UipodSettings, DEFAULT_EQ_BANDS, EQ_BAND_CFG_KEYS, FX_SPEED_STEPS,
};
pub use filetypes::{
    classify_fs_extension, file_icon_for_fs_entry, is_companion_audio_bank,
    is_companion_audio_bank_path, is_midi_extension, is_nsf_container_extension,
    is_playable_audio_extension, is_playable_audio_path, is_playlist_extension,
    is_soundfont_extension, is_soundfont_path, is_standalone_audio_extension,
    is_standalone_audio_path, is_video_extension, path_extension_str, resolve_fs_entry_kind,
    PLAYABLE_AUDIO_EXTENSIONS,
};
pub use host::{
    btn, ArtistAlbumItem, AudioSinkKind, AudioTelemetry, AutoEqEntry, BackgroundTaskStatus,
    DownloadItemState, DownloadRow, EqPresetItem, FsEntry, FsEntryKind, HostModalRequest,
    InProcessPluginStep, LastFmState, LibrarySongFilter, ListenBrainzState, MediaSource,
    PlatformHost, PlaylistSummary, PluginListEntry, ServerConfig, SoundFontEntry, TrackItem,
    TvEpisodeItem, TvSeasonItem, TvShowItem, VideoItem, VideoPlaybackState,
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
pub use queue::{
    PlaybackQueue, QueueContext, QueueEntry, QueueInsertOutcome, QueueRemoveOutcome,
};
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
        assert_eq!(t(Lang::En, StrKey::AutoEqSearch), "Search");
        assert_eq!(t(Lang::Uk, StrKey::AutoEqSearch), "Пошук");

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
        seek_motor_calls: Vec<(i8, bool)>,
        played_queues: Vec<(Vec<TrackItem>, usize, u32)>,
        synced_queues: Vec<(Vec<TrackItem>, usize, Option<String>, bool)>,
        modals: Vec<HostModalRequest>,
        renamed: Option<(String, String)>,
        deleted: Vec<String>,
        created_playlists: Vec<String>,
        playlist_items: std::collections::HashMap<String, Vec<TrackItem>>,
        deleted_playlists: Vec<String>,
        fs_entries: Vec<FsEntry>,
        dir_map: std::collections::HashMap<String, Vec<FsEntry>>,
        artists: Vec<String>,
        albums: Vec<String>,
        artist_albums: std::collections::HashMap<String, Vec<ArtistAlbumItem>>,
        songs: Vec<TrackItem>,
        eq_presets: Vec<(String, String, [EqBandSetting; 10], i16)>,
        remote_playlists: std::collections::HashSet<String>,
        pinned_batches: Vec<Vec<(String, String)>>,
        removed_offline_uris: Vec<Vec<String>>,
        dl_progress: Option<(u32, u32)>,
        cancel_all_count: usize,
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
            self.played_queues
                .push((tracks.to_vec(), start_idx, start_ms));
            if let Some(t) = tracks.get(start_idx) {
                self.tel.playing = true;
                self.tel.paused = false;
                self.tel.pos_ms = start_ms;
                self.tel.dur_ms = t.duration_ms;
                self.tel.title = t.title.clone();
                self.tel.artist = t.artist.clone();
                self.tel.album = t.album.clone();
                self.tel.current_uri = t.uri.clone();
                self.tel.codec = t.codec.clone();
                self.tel.is_nsf = t.is_nsf;
                self.tel.nsf_chip_flags = t.nsf_chip_flags;
                self.tel.queue_len = tracks.len();
                self.tel.queue_index = start_idx;
            }
        }
        fn sync_queue_state(
            &mut self,
            tracks: &[TrackItem],
            current_idx: usize,
            context_subtitle: Option<&str>,
            invalidate_lookahead: bool,
        ) {
            self.synced_queues.push((
                tracks.to_vec(),
                current_idx,
                context_subtitle.map(str::to_owned),
                invalidate_lookahead,
            ));
            self.tel.queue_len = tracks.len();
            self.tel.queue_index = current_idx;
            if tracks.is_empty() {
                self.tel.playing = false;
                self.tel.paused = false;
                self.tel.current_uri.clear();
                self.tel.title.clear();
                self.tel.codec.clear();
                self.tel.is_nsf = false;
            } else if let Some(t) = tracks.get(current_idx) {
                self.tel.current_uri = t.uri.clone();
                self.tel.title = t.title.clone();
                self.tel.codec = t.codec.clone();
                self.tel.is_nsf = t.is_nsf;
                self.tel.nsf_chip_flags = t.nsf_chip_flags;
            }
        }
        fn on_modal_request(&mut self, req: &HostModalRequest) {
            self.modals.push(req.clone());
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
            self.tel.seek_gen = self.tel.seek_gen.wrapping_add(1).max(1);
            self.seeks.push(pos_ms);
        }
        fn set_seek_motor_dir(&mut self, dir: i8, active: bool) {
            self.seek_motor_calls.push((dir, active));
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
        fn list_dir(&mut self, path: &str) -> Result<Vec<FsEntry>, String> {
            if let Some(list) = self.dir_map.get(path) {
                return Ok(list.clone());
            }
            Ok(self.fs_entries.clone())
        }
        fn library_artists(&mut self) -> Vec<String> {
            self.artists.clone()
        }
        fn library_albums(&mut self, artist_filter: Option<&str>) -> Vec<String> {
            if let Some(a) = artist_filter {
                if let Some(list) = self.artist_albums.get(a) {
                    return list.iter().map(|it| it.title.clone()).collect();
                }
            }
            self.albums.clone()
        }
        fn library_artist_albums(&mut self, artist: &str) -> Vec<ArtistAlbumItem> {
            self.artist_albums
                .get(artist)
                .cloned()
                .unwrap_or_else(|| {
                    self.albums
                        .iter()
                        .map(|t| ArtistAlbumItem {
                            title: t.clone(),
                            year: 0,
                            track_count: 0,
                        })
                        .collect()
                })
        }
        fn library_songs(&mut self, filter: &LibrarySongFilter) -> Vec<TrackItem> {
            let mut out: Vec<TrackItem> = self
                .songs
                .iter()
                .filter(|t| {
                    filter.artist.as_ref().map_or(true, |a| &t.artist == a)
                        && filter.album.as_ref().map_or(true, |al| &t.album == al)
                        && filter.genre.as_ref().map_or(true, |g| &t.genre == g)
                })
                .cloned()
                .collect();
            if filter.album.is_some() {
                out.sort_by_key(|t| (t.disc_num, t.track_num, t.title.clone()));
            }
            out
        }
        fn list_playlists(&mut self) -> Vec<PlaylistSummary> {
            let mut out = Vec::new();
            for name in &self.created_playlists {
                let len = self.playlist_items.get(name).map(Vec::len).unwrap_or(0);
                out.push(PlaylistSummary {
                    id: name.clone(),
                    name: name.clone(),
                    track_count: len,
                    is_remote: self.remote_playlists.contains(name),
                });
            }
            out
        }
        fn offline_pin_batch(&mut self, items: &[(String, String)]) -> usize {
            self.pinned_batches.push(items.to_vec());
            let total = items.len() as u32;
            if total > 0 {
                self.dl_progress = Some((0, total));
            }
            items.len()
        }
        fn remove_offline_copy(&mut self, uri: &str) -> bool {
            let mut removed = false;
            for s in &mut self.songs {
                if s.uri == uri {
                    s.is_cached = false;
                    removed = true;
                }
            }
            for v in self.playlist_items.values_mut() {
                for s in v {
                    if s.uri == uri {
                        s.is_cached = false;
                        removed = true;
                    }
                }
            }
            self.removed_offline_uris.push(vec![uri.to_string()]);
            removed
        }
        fn offline_download_progress(&self) -> Option<(u32, u32)> {
            self.dl_progress
        }
        fn cancel_all_downloads(&mut self) -> usize {
            self.cancel_all_count += 1;
            let rem = self
                .dl_progress
                .map(|(d, t)| t.saturating_sub(d) as usize)
                .unwrap_or(0);
            self.dl_progress = None;
            rem
        }
        fn list_eq_presets(&mut self) -> Vec<EqPresetItem> {
            self.eq_presets
                .iter()
                .map(|(id, name, _, _)| EqPresetItem {
                    id: id.clone(),
                    name: name.clone(),
                })
                .collect()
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
            let cleaned = sanitize_preset_stem(name);
            let id = format!("eq:{}", cleaned.to_ascii_lowercase());
            if let Some(ex) = self.eq_presets.iter_mut().find(|(pid, _, _, _)| pid == &id) {
                ex.1 = cleaned;
                ex.2 = *bands;
                ex.3 = preamp_tenths;
            } else {
                self.eq_presets.push((id, cleaned, *bands, preamp_tenths));
            }
            Ok(())
        }
        fn playlist_tracks(&mut self, playlist_id: &str) -> Vec<TrackItem> {
            self.playlist_items
                .get(playlist_id)
                .cloned()
                .unwrap_or_default()
        }
        fn add_track_to_playlist(
            &mut self,
            playlist_id: &str,
            track: &TrackItem,
        ) -> Result<(), String> {
            self.playlist_items
                .entry(playlist_id.to_string())
                .or_default()
                .push(track.clone());
            Ok(())
        }
        fn remove_track_from_playlist(
            &mut self,
            playlist_id: &str,
            idx: usize,
        ) -> Result<(), String> {
            if let Some(v) = self.playlist_items.get_mut(playlist_id) {
                if idx < v.len() {
                    v.remove(idx);
                }
            }
            Ok(())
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

        // Row 4 = Rename (`[Play, Play Next, Add to Queue, Add to Playlist..., Rename, Delete]`)
        for _ in 0..4 {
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

        // 2. Context Menu -> Delete (Row 5) -> HudStack Confirm -> A confirms delete!
        app.button_long_press(btn::A, &mut host, None);
        for _ in 0..5 {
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
        assert_eq!(
            ctx_actions,
            vec![
                NpCtxAction::Queue,
                NpCtxAction::AddToPlaylist,
                NpCtxAction::Effects,
                NpCtxAction::Shuffle,
                NpCtxAction::Repeat,
                NpCtxAction::SleepTimer,
            ]
        );

        // 4. Settings -> Quit UIPod emits HostModalRequest::QuitApp { poweroff: false }
        app.jump_to_screen("main", &mut host, None, None);
        tap(&mut app, &mut host, btn::SDK_MENU); // Verify 0x0001_0000 SDK_MENU normalization too!
        assert!(matches!(app.stack.last(), Some(Screen::SettingsMenu { .. })));
        // Row 8 on Brick = Minimize to Background, Row 9 = Quit UIPod
        if let Some(Screen::SettingsMenu { sel }) = app.stack.last_mut() {
            *sel = 8;
        }
        tap(&mut app, &mut host, btn::A);
        assert_eq!(
            app.take_modal_request(),
            HostModalRequest::MinimizeToBackground
        );
        if let Some(Screen::SettingsMenu { sel }) = app.stack.last_mut() {
            *sel = 9;
        }
        tap(&mut app, &mut host, btn::A);
        assert_eq!(
            app.take_modal_request(),
            HostModalRequest::QuitApp { poweroff: false }
        );
    }

    #[test]
    fn seek_hold_accelerates_inertia_and_signals_scrub_mute_with_tape_off() {
        // 1. Verify inertia curve ramps smoothly over 0.5s -> 2.0s -> 5.5s for both a 3m song
        //    and a 3h audiobook!
        let song_dur = 180_000;
        let r_song_05 = compute_scrub_rate_ms_per_sec(0.5, song_dur);
        let r_song_20 = compute_scrub_rate_ms_per_sec(2.0, song_dur);
        let r_song_55 = compute_scrub_rate_ms_per_sec(5.5, song_dur);
        assert!(r_song_05 >= 3_000.0 && r_song_05 <= 8_000.0);
        assert!(r_song_20 > r_song_05);
        assert!(r_song_55 > r_song_20 && r_song_55 >= 60_000.0);

        let book_dur = 3 * 3600 * 1_000; // 3-hour .m4b audiobook
        let r_book_05 = compute_scrub_rate_ms_per_sec(0.5, book_dur);
        let r_book_25 = compute_scrub_rate_ms_per_sec(2.5, book_dur);
        let r_book_55 = compute_scrub_rate_ms_per_sec(5.5, book_dur);
        assert!(r_book_05 <= 8_000.0, "first 0.8s of audiobook scrub stays fine-grained");
        assert!(r_book_25 > 30_000.0);
        assert!(r_book_55 >= 300_000.0, "5s+ hold reaches multi-minute/sec scrub on 3h book");

        // 2. End-to-end `Now Playing` hold with Tape Mode OFF:
        let mut host = MockNativeHost {
            brick: true,
            tel: AudioTelemetry {
                playing: true,
                pos_ms: 5_000,
                dur_ms: 240_000,
                queue_len: 3,
                queue_index: 1,
                title: "Track 2".to_string(),
                current_uri: "/Music/Track2.flac".to_string(),
                codec: "FLAC".to_string(),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut app = UIPodApp::from_host(&mut host);
        app.settings.dsp.tape_enabled = false;
        app.settings.dsp.tape_ff_sound = false;
        app.jump_to_screen("now_playing", &mut host, None, None);

        // Short tap Left when pos_ms > 3_000 restarts at 0ms; when <= 3_000 steps to prev track!
        tap(&mut app, &mut host, btn::LEFT);
        assert_eq!(host.seeks.last().copied(), Some(0));
        host.tel.pos_ms = 1_500;
        app.sync_from_telemetry(host.tel.clone());
        tap(&mut app, &mut host, btn::LEFT);
        assert_eq!(host.tel.queue_index, 0);

        // Hold Right across 0.5s -> 2.0s -> 5.0s:
        app.button_down(btn::RIGHT, &host);
        for _ in 0..35 {
            app.step_headless(0.02, &mut host); // 0.70s total (`0.40s` past `0.30s` threshold)
        }
        assert_eq!(
            host.seek_motor_calls.first().copied(),
            Some((1, false)),
            "scrub engage must notify host with dir=+1 even when Tape Mode is OFF"
        );
        let pos_after_early = app.pos_ms;
        let step_early = pos_after_early - 1_500;

        for _ in 0..50 {
            app.step_headless(0.02, &mut host); // +1.0s deeper into hold
        }
        let step_mid = app.pos_ms - pos_after_early;
        let pos_after_mid = app.pos_ms;

        for _ in 0..50 {
            app.step_headless(0.08, &mut host); // +4.0s deeper into hold (accelerating!)
        }
        let step_late = app.pos_ms - pos_after_mid;
        assert!(
            step_late > step_mid && step_mid > step_early,
            "scrub step must accelerate ({step_early} -> {step_mid} -> {step_late})"
        );

        let target = app.pos_ms;
        app.button_up(btn::RIGHT, &mut host);
        assert_eq!(
            host.seek_motor_calls.last().copied(),
            Some((0, false)),
            "releasing Right must clear scrub mute dir=0"
        );
        assert_eq!(host.seeks.last().copied(), Some(target));
    }

    #[test]
    fn visualizer_left_right_control_tracks_and_seek_while_up_down_switch_presets() {
        let mut host = MockNativeHost {
            brick: true,
            tel: AudioTelemetry {
                playing: true,
                pos_ms: 1_000,
                dur_ms: 180_000,
                queue_len: 4,
                queue_index: 1,
                title: "Song B".to_string(),
                current_uri: "/Music/SongB.flac".to_string(),
                codec: "FLAC".to_string(),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut app = UIPodApp::from_host(&mut host);
        app.jump_to_screen("visualizer", &mut host, None, None);
        assert!(matches!(app.stack.last(), Some(Screen::VisualizerActive)));

        let p0 = app.viz_preset;
        // 1. Right / Left short tap switches tracks WITHOUT changing preset!
        tap(&mut app, &mut host, btn::RIGHT);
        assert_eq!(host.tel.queue_index, 2);
        assert_eq!(app.viz_preset, p0);

        tap(&mut app, &mut host, btn::LEFT);
        assert_eq!(host.tel.queue_index, 1);
        assert_eq!(app.viz_preset, p0);

        // 2. Right hold on Visualizer engages accelerated FF + scrub mute!
        app.button_down(btn::RIGHT, &host);
        for _ in 0..30 {
            app.step_headless(0.02, &mut host); // 0.60s
        }
        assert_eq!(host.seek_motor_calls.last().copied(), Some((1, false)));
        assert!(app.pos_ms > 1_000);
        let scrubbed_to = app.pos_ms;
        app.button_up(btn::RIGHT, &mut host);
        assert_eq!(host.seek_motor_calls.last().copied(), Some((0, false)));
        assert_eq!(host.seeks.last().copied(), Some(scrubbed_to));

        // 3. Down / Up switches visualizer presets!
        tap(&mut app, &mut host, btn::DOWN);
        let p1 = app.viz_preset;
        assert_ne!(p1, p0);
        tap(&mut app, &mut host, btn::UP);
        assert_eq!(app.viz_preset, p0);

        // 4. A and START each toggle Play/Pause cleanly once!
        tap(&mut app, &mut host, btn::A);
        assert!(!host.tel.playing);
        tap(&mut app, &mut host, btn::START);
        assert!(host.tel.playing);

        // 5. Y (or B) returns from Visualizer to previous screen
        tap(&mut app, &mut host, btn::Y);
        assert!(!matches!(app.stack.last(), Some(Screen::VisualizerActive)));
    }

    #[test]
    fn continuous_60fps_virtual_scrub_inertia_and_stale_elapsed_immunity() {
        let dt = 1.0f32 / 60.0;

        for (label, dur_ms, screen_id) in [
            ("4min_song_now_playing", 240_000u32, "now_playing"),
            ("60min_audiobook_now_playing", 3_600_000u32, "now_playing"),
            ("4min_song_visualizer", 240_000u32, "visualizer"),
            ("60min_audiobook_visualizer", 3_600_000u32, "visualizer"),
        ] {
            let mut host = MockNativeHost {
                brick: true,
                tel: AudioTelemetry {
                    playing: true,
                    pos_ms: 8_000,
                    dur_ms,
                    queue_len: 3,
                    queue_index: 0,
                    title: label.to_string(),
                    current_uri: format!("/Media/{label}.m4b"),
                    codec: "AAC".to_string(),
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut app = UIPodApp::from_host(&mut host);
            app.jump_to_screen(screen_id, &mut host, None, None);

            // 1. Hold Right for 0.15s (`9` frames at 60 FPS, `< 0.28s` tap window) -> Next Track, zero seek!
            app.sync_held_buttons(btn::RIGHT, &mut host);
            for _ in 0..9 {
                app.step_headless(dt, &mut host);
            }
            assert!(
                !app.seek_active,
                "[{label}] 0.15s hold must stay inside tap window (< 0.28s)"
            );
            app.sync_held_buttons(0, &mut host);
            assert_eq!(
                host.tel.queue_index, 1,
                "[{label}] release at 0.15s must trigger Next Track"
            );
            assert!(
                host.seeks.is_empty(),
                "[{label}] release at 0.15s must perform zero seeks"
            );

            // Reset playhead to 5_000 ms for the continuous 4.50s (`270` frames) inertia run
            host.tel.pos_ms = 5_000;
            app.sync_from_telemetry(host.tel.clone());

            // 2. Hold `BTN_RIGHT` continuously at 60 FPS for 4.50s while forcing stale
            //    `host.tel.pos_ms = 0` mid-scrub to verify `scrub_pos_ms` never snaps backward!
            app.sync_held_buttons(btn::RIGHT, &mut host);
            let mut prev_scrub_f = app.pos_ms as f64;
            let mut pos_at_03 = 0.0f64;
            let mut pos_at_13 = 0.0f64;
            let mut pos_at_20 = 0.0f64;
            let mut pos_at_30 = 0.0f64;
            let mut pos_at_35 = 0.0f64;
            let mut pos_at_45 = 0.0f64;

            for frame in 1..=270 {
                if app.seek_active {
                    // Simulate lagging/stale audio decoder reporting `elapsed_ms = 0` every frame
                    host.tel.pos_ms = 0;
                }
                // Also simulate duplicate key-down repeat noise every 5 frames while held:
                if frame % 5 == 0 {
                    app.button_down(btn::RIGHT, &host);
                }
                app.sync_held_buttons(btn::RIGHT, &mut host);
                app.step_headless(dt, &mut host);

                let cur_f = if app.seek_active {
                    app.scrub_pos_ms
                } else {
                    app.pos_ms as f64
                };
                assert!(
                    cur_f >= prev_scrub_f,
                    "[{label}] frame {frame}: stale host.elapsed_ms=0 pulled scrub playhead backward ({prev_scrub_f} -> {cur_f})"
                );
                prev_scrub_f = cur_f;

                match frame {
                    18 => pos_at_03 = cur_f,  // 0.30s
                    78 => pos_at_13 = cur_f,  // 1.30s
                    120 => pos_at_20 = cur_f, // 2.00s
                    180 => pos_at_30 = cur_f, // 3.00s
                    210 => pos_at_35 = cur_f, // 3.50s
                    270 => pos_at_45 = cur_f, // 4.50s
                    _ => {}
                }
            }

            let dist_03_13 = pos_at_13 - pos_at_03;
            let dist_20_30 = pos_at_30 - pos_at_20;
            let dist_35_45 = pos_at_45 - pos_at_35;
            assert!(
                dist_03_13 > 2_000.0,
                "[{label}] expected meaningful initial nudge in 0.3..1.3s, got {dist_03_13:.1} ms"
            );
            assert!(
                dist_20_30 > dist_03_13 * 3.0,
                "[{label}] distance in 2.0..3.0s ({dist_20_30:.1} ms) must be > 3x 0.3..1.3s ({dist_03_13:.1} ms)"
            );
            assert!(
                dist_35_45 > dist_03_13 * 7.0,
                "[{label}] distance in 3.5..4.5s ({dist_35_45:.1} ms) must be > 7x 0.3..1.3s ({dist_03_13:.1} ms)"
            );

            // 3. Continue holding to track boundary (`dur_ms`) -> clamps cleanly without wrapping or skipping!
            let idx_before_clamp = host.tel.queue_index;
            for _ in 0..480 {
                host.tel.pos_ms = 0;
                app.step_headless(dt, &mut host);
            }
            assert_eq!(app.pos_ms, dur_ms, "[{label}] must clamp cleanly at dur_ms");
            assert_eq!(
                host.tel.queue_index, idx_before_clamp,
                "[{label}] boundary clamp while held must never auto-skip tracks"
            );
            assert!(
                host.seeks.is_empty(),
                "[{label}] commit-on-release strategy must not spam seeks while held"
            );

            // Release Right -> commits exact `seek_ms(dur_ms)` once and unmutes (`dir = 0`)
            app.sync_held_buttons(0, &mut host);
            assert_eq!(host.seeks, vec![dur_ms]);
            assert_eq!(host.seek_motor_calls.last().copied(), Some((0, false)));
        }
    }

    #[test]
    fn canonical_audio_extension_registry_and_companion_banks() {
        for ext in [
            "minigsf", "MINIGSF", ".minigsf", "gsf", "nsf", "nsfe", "spc", "vgm", "vgz", "opus",
            "m4b", "wv", "gbs", "hes", "kss", "sgc", "ay", "vtx", "sid", "sap", "cmc", "cm3",
            "cmr", "cms", "dmc", "dlt", "mpt", "mpd", "rmt", "tmc", "tm8", "tm2", "mod", "mid",
            "midi", "kar", "rmi", "mp1", "mp2", "mp3", "mpa", "mpga", "flac", "ogg", "oga", "spx",
            "wav", "w64", "aif", "aiff", "au", "snd", "m4a", "mp4", "aac", "ape", "mac", "mpc",
            "tta", "shn", "wma", "asf", "ac3", "a52", "adx",
        ] {
            assert!(
                is_playable_audio_extension(ext),
                "expected {ext:?} to be a playable audio extension"
            );
        }

        for non_audio in ["gsflib", "GSFLIB", ".gsflib", "sf2", "epub", "txt", "m3u8", ""] {
            assert!(
                !is_playable_audio_extension(non_audio),
                "expected {non_audio:?} NOT to be a standalone playable audio extension"
            );
        }

        assert!(is_companion_audio_bank("gsflib"));
        assert!(is_companion_audio_bank("GSFLIB"));
        assert!(is_companion_audio_bank(".gsflib"));
        assert!(!is_companion_audio_bank("minigsf"));
        assert!(!is_companion_audio_bank("sf2"));

        assert_eq!(
            uipod_ui::FileIconKind::from_tag("MINIGSF"),
            uipod_ui::FileIconKind::Audio("GSF".to_string())
        );
        assert_eq!(
            uipod_ui::FileIconKind::from_tag("GSFLIB"),
            uipod_ui::FileIconKind::Text("LIB".to_string())
        );
    }

    #[test]
    fn folder_browser_minigsf_plays_2_track_queue_skipping_gsflib_without_viewer_modal() {
        let dir = "/mnt/SDCARD/Music/GBA";
        let make_entry = |name: &str| {
            let ext = path_extension_str(name);
            let (kind, icon_tag) = classify_fs_extension(ext);
            FsEntry {
                name: name.to_string(),
                path: format!("{dir}/{name}"),
                kind,
                size_bytes: 2048,
                icon_tag,
                right_hint: None,
            }
        };

        let mut host = MockNativeHost {
            brick: true,
            fs_entries: vec![
                make_entry("01 Main Theme.minigsf"),
                make_entry("02 Battle.minigsf"),
                make_entry("game.gsflib"),
            ],
            ..Default::default()
        };
        let mut app = UIPodApp::from_host(&mut host);

        // Open `Files` (`Screen::Browse`) -> `game.gsflib` is hidden; row 0 is `01 Main Theme.minigsf`
        app.push_screen(
            Screen::Browse {
                path: dir.to_string(),
                sel: 0,
            },
            &mut host,
            None,
        );
        let visible = UIPodApp::browse_visible_entries(&mut host, dir);
        assert_eq!(
            visible.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            vec!["01 Main Theme.minigsf", "02 Battle.minigsf"]
        );

        // Press `A` on `01 Main Theme.minigsf` -> starts 2-track queue (`01`, `02`, excluding `game.gsflib`)
        tap(&mut app, &mut host, btn::A);
        assert!(matches!(app.stack.last(), Some(Screen::NowPlaying)));
        assert!(app.audio_playing);
        assert!(
            host.modals.is_empty(),
            "must NEVER emit OpenFileWithViewer / 'Viewer plugin not found': {:?}",
            host.modals
        );
        assert_eq!(app.peek_modal_request(), &HostModalRequest::None);

        assert_eq!(host.played_queues.len(), 1);
        let (ref queue, start_idx, start_ms) = host.played_queues[0];
        assert_eq!(start_idx, 0);
        assert_eq!(start_ms, 0);
        assert_eq!(
            queue.iter().map(|t| t.uri.as_str()).collect::<Vec<_>>(),
            vec![
                "/mnt/SDCARD/Music/GBA/01 Main Theme.minigsf",
                "/mnt/SDCARD/Music/GBA/02 Battle.minigsf",
            ]
        );
    }

    #[test]
    fn first_class_playback_queue_play_next_add_to_queue_now_playing_and_editing() {
        let make_track = |id: &str, title: &str, artist: &str, album: &str| TrackItem {
            id: id.to_string(),
            uri: format!("/Music/{id}.flac"),
            title: title.to_string(),
            artist: artist.to_string(),
            album: album.to_string(),
            codec: "FLAC".to_string(),
            duration_ms: 180_000,
            is_cached: true,
            ..Default::default()
        };
        let album_tracks = vec![
            make_track("T1", "Track 1", "Daft Punk", "Discovery"),
            make_track("T2", "Track 2", "Daft Punk", "Discovery"),
            make_track("T3", "Track 3", "Daft Punk", "Discovery"),
            make_track("T4", "Track 4", "Daft Punk", "Discovery"),
            make_track("T5", "Track 5", "Daft Punk", "Discovery"),
        ];
        let extra_song = make_track("S1", "Bonus Song", "Justice", "Cross");

        let mut dir_map = std::collections::HashMap::new();
        dir_map.insert(
            "/mnt/SDCARD".to_string(),
            vec![FsEntry {
                name: "SynthFolder".to_string(),
                path: "/mnt/SDCARD/SynthFolder".to_string(),
                kind: FsEntryKind::Dir,
                size_bytes: 0,
                icon_tag: "DIR".to_string(),
                right_hint: None,
            }],
        );
        dir_map.insert(
            "/mnt/SDCARD/SynthFolder".to_string(),
            vec![
                FsEntry {
                    name: "F1.flac".to_string(),
                    path: "/mnt/SDCARD/SynthFolder/F1.flac".to_string(),
                    kind: FsEntryKind::Audio,
                    size_bytes: 1024,
                    icon_tag: "FLAC".to_string(),
                    right_hint: None,
                },
                FsEntry {
                    name: "F2.flac".to_string(),
                    path: "/mnt/SDCARD/SynthFolder/F2.flac".to_string(),
                    kind: FsEntryKind::Audio,
                    size_bytes: 1024,
                    icon_tag: "FLAC".to_string(),
                    right_hint: None,
                },
                FsEntry {
                    name: "F3.flac".to_string(),
                    path: "/mnt/SDCARD/SynthFolder/F3.flac".to_string(),
                    kind: FsEntryKind::Audio,
                    size_bytes: 1024,
                    icon_tag: "FLAC".to_string(),
                    right_hint: None,
                },
                FsEntry {
                    name: "bank.gsflib".to_string(),
                    path: "/mnt/SDCARD/SynthFolder/bank.gsflib".to_string(),
                    kind: FsEntryKind::CompanionBank,
                    size_bytes: 2048,
                    icon_tag: "GSFLIB".to_string(),
                    right_hint: None,
                },
            ],
        );

        let mut all_songs = album_tracks.clone();
        all_songs.push(extra_song);

        let mut host = MockNativeHost {
            brick: true,
            albums: vec!["Discovery".to_string()],
            songs: all_songs,
            dir_map,
            ..Default::default()
        };
        let mut app = UIPodApp::from_host(&mut host);

        // 0. Before playback starts, `Playlists` pins `Queue` at index 0 with count `0`
        let pl_empty = app.playlists_items_summary(&mut host);
        assert_eq!(pl_empty[0], ("Queue".to_string(), "0".to_string()));
        let (_, empty_legend, empty_rows) = app.queue_view_summary(0);
        assert_eq!(empty_legend, "");
        assert_eq!(empty_rows, vec![("Queue is empty".to_string(), String::new())]);

        // 1. Start playback on Album (`5` tracks) at Track 2 (`sel = 1`)
        app.push_screen(
            Screen::AlbumSongs {
                artist: None,
                album: "Discovery".to_string(),
                sel: 1,
            },
            &mut host,
            None,
        );
        tap(&mut app, &mut host, btn::A);
        assert!(matches!(app.stack.last(), Some(Screen::NowPlaying)));
        assert_eq!(app.queue.len(), 5);
        assert_eq!(app.queue.current_index(), 1);
        assert_eq!(
            app.queue.context().display_label(Lang::En).as_deref(),
            Some("Discovery")
        );

        // 2. Navigate to `Files` (`/mnt/SDCARD`), `Hold A` on `SynthFolder` (3 audio files + 1 `.gsflib`),
        //    select `Play Next` (row 2: `[Play, Shuffle, Play Next, Add to Queue, ...]`)!
        app.push_screen(
            Screen::Browse {
                path: "/mnt/SDCARD".to_string(),
                sel: 0,
            },
            &mut host,
            None,
        );
        app.button_long_press(btn::A, &mut host, None);
        assert!(matches!(
            app.stack.last(),
            Some(Screen::BrowseContextMenu { .. })
        ));
        tap(&mut app, &mut host, btn::DOWN);
        tap(&mut app, &mut host, btn::DOWN); // row 2 = Play Next
        tap(&mut app, &mut host, btn::A);
        assert_eq!(
            host.synced_queues.last().map(|s| s.3),
            Some(true),
            "Play Next must signal invalidate_lookahead = true"
        );

        // 3. Navigate to `AllSongs`, focus `S1` (index 5), `Hold A` -> `Add to Queue`
        //    (row 2: `[Play, Play Next, Add to Queue, ...]`)
        app.push_screen(Screen::AllSongs { sel: 5 }, &mut host, None);
        app.button_long_press(btn::A, &mut host, None);
        tap(&mut app, &mut host, btn::DOWN);
        tap(&mut app, &mut host, btn::DOWN); // row 2 = Add to Queue
        tap(&mut app, &mut host, btn::A);

        // Exact queue check (Spec 4.1): `[T1, T2 (active), F1, F2, F3, T3, T4, T5, S1]`!
        let uris: Vec<&str> = app.queue.entries().iter().map(|e| e.uri.as_str()).collect();
        assert_eq!(
            uris,
            vec![
                "/Music/T1.flac",
                "/Music/T2.flac",
                "/mnt/SDCARD/SynthFolder/F1.flac",
                "/mnt/SDCARD/SynthFolder/F2.flac",
                "/mnt/SDCARD/SynthFolder/F3.flac",
                "/Music/T3.flac",
                "/Music/T4.flac",
                "/Music/T5.flac",
                "/Music/S1.flac",
            ]
        );
        assert_eq!(app.queue.current_index(), 1);
        assert_eq!(app.queue.context(), &QueueContext::Custom);

        // 4. `Now Playing` `Hold A` opens multi-action context menu led by `Queue (9)` (NO `PlayPause`!)
        app.jump_to_screen("now_playing", &mut host, None, None);
        app.button_long_press(btn::A, &mut host, None);
        assert!(matches!(
            app.stack.last(),
            Some(Screen::NowPlayingContext { sel: 0 })
        ));
        let np_actions = app.now_playing_context_actions(&mut host);
        assert_eq!(np_actions[0], NpCtxAction::Queue);
        assert_eq!(np_actions[1], NpCtxAction::AddToPlaylist);
        let np_items = app.now_playing_context_items_summary(&mut host);
        assert_eq!(np_items[0].0, "Queue (9)");
        assert_eq!(np_items[1].0, "Add to Playlist");
        assert!(!np_items.iter().any(|(lbl, _)| lbl == "Pause" || lbl == "Resume"));

        // `Playlists` top row shows `Queue` (`9`) followed directly by `+ Add Playlist`
        let pl_populated = app.playlists_items_summary(&mut host);
        assert_eq!(pl_populated[0], ("Queue".to_string(), "9".to_string()));
        assert_eq!(pl_populated[1].0, "+ Add Playlist");

        // Press `A` on `Queue (9)` -> opens `Screen::Queue` pre-positioned on `current_index == 1`!
        tap(&mut app, &mut host, btn::A);
        assert!(matches!(app.stack.last(), Some(Screen::Queue { sel: 1 })));
        let (q_title, q_legend, q_rows) = app.queue_view_summary(1);
        assert_eq!(q_title, "Queue · Custom");
        assert_eq!(q_legend, "2 / 9");
        assert!(q_rows[1].0.starts_with("» Track 2"));

        // 5. Queue editing inside `Screen::Queue` (Spec 4.3):
        // - `Play Next` is hidden on `idx == current_index (1)` and `idx == current_index + 1 (2)`
        assert!(!app.queue_context_actions(1).contains(&QueueCtxAction::PlayNext));
        assert!(!app.queue_context_actions(2).contains(&QueueCtxAction::PlayNext));
        assert!(app.queue_context_actions(0).contains(&QueueCtxAction::PlayNext));
        assert!(app.queue_context_actions(8).contains(&QueueCtxAction::PlayNext));

        // - Move `T1` (`idx = 0 < current_index = 1`) via `Play Next`:
        //   `current_index` adjusts to `0` (`T2` stays active!) and `T1` lands at `1`!
        tap(&mut app, &mut host, btn::UP); // sel = 0 (`T1`)
        app.button_long_press(btn::A, &mut host, None);
        tap(&mut app, &mut host, btn::DOWN); // row 1 = `Play Next`
        tap(&mut app, &mut host, btn::A);
        assert_eq!(app.queue.current_index(), 0);
        assert_eq!(app.queue.entries()[0].uri, "/Music/T2.flac");
        assert_eq!(app.queue.entries()[1].uri, "/Music/T1.flac");

        // - Tap `A` on row `3` (`F2`) -> jumps immediately to `3` without clearing rest of queue!
        if let Some(Screen::Queue { sel }) = app.stack.last_mut() {
            *sel = 3;
        }
        tap(&mut app, &mut host, btn::A);
        assert_eq!(app.queue.current_index(), 3);
        assert_eq!(app.queue.len(), 9);

        // - Remove before `current_index` (`idx = 0`) -> `current_index` decrements `3 -> 2`
        if let Some(Screen::Queue { sel }) = app.stack.last_mut() {
            *sel = 0;
        }
        app.button_long_press(btn::A, &mut host, None);
        // actions for idx=0 (current=3): `[PlayNow, PlayNext, RemoveFromQueue, ...]` -> row 2
        tap(&mut app, &mut host, btn::DOWN);
        tap(&mut app, &mut host, btn::DOWN);
        tap(&mut app, &mut host, btn::A);
        assert_eq!(app.queue.len(), 8);
        assert_eq!(app.queue.current_index(), 2);
        assert_eq!(
            app.queue.entries()[2].uri,
            "/mnt/SDCARD/SynthFolder/F2.flac"
        );

        // - Remove AT `current_index` (`idx = 2`) -> advances cleanly to next track (`F3` now at `2`)!
        if let Some(Screen::Queue { sel }) = app.stack.last_mut() {
            *sel = 2;
        }
        app.button_long_press(btn::A, &mut host, None);
        // actions for idx=2 == current_index: `[PlayNow, RemoveFromQueue, ...]` (PlayNext hidden -> row 1!)
        tap(&mut app, &mut host, btn::DOWN);
        tap(&mut app, &mut host, btn::A);
        assert_eq!(app.queue.len(), 7);
        assert_eq!(app.queue.current_index(), 2);
        assert_eq!(
            app.queue.entries()[2].uri,
            "/mnt/SDCARD/SynthFolder/F3.flac"
        );

        // - Remove AFTER `current_index` (`idx = 3` = `T3`) -> `current_index` stays `2`
        if let Some(Screen::Queue { sel }) = app.stack.last_mut() {
            *sel = 3;
        }
        app.button_long_press(btn::A, &mut host, None);
        // idx = 3 == current_index + 1 -> PlayNext hidden -> row 1 = RemoveFromQueue
        tap(&mut app, &mut host, btn::DOWN);
        tap(&mut app, &mut host, btn::A);
        assert_eq!(app.queue.len(), 6);
        assert_eq!(app.queue.current_index(), 2);

        // - `Clear Upcoming` -> truncates `current_index + 1 ..`, leaving `[T1, F1, F3]` (`len = 3`)!
        if let Some(Screen::Queue { sel }) = app.stack.last_mut() {
            *sel = 2;
        }
        app.button_long_press(btn::A, &mut host, None);
        // `[PlayNow, RemoveFromQueue, ClearUpcoming, ClearQueue, SaveAsPlaylist]` -> row 2
        tap(&mut app, &mut host, btn::DOWN);
        tap(&mut app, &mut host, btn::DOWN);
        tap(&mut app, &mut host, btn::A);
        assert_eq!(app.queue.len(), 3);
        assert_eq!(app.queue.current_index(), 2);

        // - `Save as Playlist...` -> opens Virtual Keyboard -> saves `<name>.m3u8` with all 3 queue tracks!
        app.button_long_press(btn::A, &mut host, None);
        // row 4 = SaveAsPlaylist
        for _ in 0..4 {
            tap(&mut app, &mut host, btn::DOWN);
        }
        tap(&mut app, &mut host, btn::A);
        assert!(matches!(
            app.stack.last(),
            Some(Screen::Keyboard {
                target: KbdTarget::SaveQueueAsPlaylist,
                ..
            })
        ));
        if let Some(Screen::Keyboard { text, row, col, .. }) = app.stack.last_mut() {
            *text = "Roadtrip".to_string();
            *row = 4;
            *col = 5; // enter
        }
        tap(&mut app, &mut host, btn::A);
        assert_eq!(host.created_playlists, vec!["Roadtrip".to_string()]);
        assert_eq!(
            host.playlist_items
                .get("Roadtrip")
                .unwrap()
                .iter()
                .map(|t| t.uri.as_str())
                .collect::<Vec<_>>(),
            vec![
                "/Music/T1.flac",
                "/mnt/SDCARD/SynthFolder/F1.flac",
                "/mnt/SDCARD/SynthFolder/F3.flac",
            ]
        );
    }

    #[test]
    fn now_playing_context_menu_pcm_vs_nsf_mid_and_effects_navigation() {
        let mut host = MockNativeHost::default();
        let mut app = UIPodApp::from_host(&mut host);

        let pcm_tracks = vec![
            TrackItem {
                id: "1".into(),
                uri: "/Music/Track1.flac".into(),
                title: "Track 1".into(),
                codec: "FLAC".into(),
                duration_ms: 180_000,
                ..Default::default()
            },
            TrackItem {
                id: "2".into(),
                uri: "/Music/Track2.mp3".into(),
                title: "Track 2".into(),
                codec: "MP3".into(),
                duration_ms: 200_000,
                ..Default::default()
            },
            TrackItem {
                id: "3".into(),
                uri: "/Music/Track3.wav".into(),
                title: "Track 3".into(),
                codec: "WAV".into(),
                duration_ms: 150_000,
                ..Default::default()
            },
        ];

        // 1. Standard PCM (.flac / .mp3 / .wav) -> exact 6 items
        for start_idx in 0..pcm_tracks.len() {
            app.start_playback_from_source(&pcm_tracks, start_idx, 0, false, None, &mut host);
            app.jump_to_screen("now_playing", &mut host, None, None);
            app.button_long_press(btn::A, &mut host, None);
            let labels: Vec<String> = app
                .now_playing_context_items_summary(&mut host)
                .into_iter()
                .map(|(l, _)| l)
                .collect();
            assert_eq!(
                labels,
                vec![
                    "Queue (3)",
                    "Add to Playlist",
                    "Effects",
                    "Shuffle",
                    "Repeat",
                    "Sleep Timer",
                ]
            );
        }

        // Verify `Repeat` inline cycle: Off -> All -> One -> Off (never "Shuffle"!)
        assert_eq!(app.now_playing_context_items_summary(&mut host)[4].1, "Off");
        if let Some(Screen::NowPlayingContext { sel }) = app.stack.last_mut() {
            *sel = 4;
        }
        tap(&mut app, &mut host, btn::RIGHT);
        assert_eq!(app.now_playing_context_items_summary(&mut host)[4].1, "All");
        tap(&mut app, &mut host, btn::RIGHT);
        assert_eq!(app.now_playing_context_items_summary(&mut host)[4].1, "One");
        tap(&mut app, &mut host, btn::RIGHT);
        assert_eq!(app.now_playing_context_items_summary(&mut host)[4].1, "Off");

        // Verify `Effects` pushes `EffectsMenu` directly and `B` returns cleanly to `NowPlaying`
        if let Some(Screen::NowPlayingContext { sel }) = app.stack.last_mut() {
            *sel = 2;
        }
        tap(&mut app, &mut host, btn::A);
        assert!(matches!(app.stack.last(), Some(Screen::EffectsMenu { sel: 0 })));
        tap(&mut app, &mut host, btn::B);
        assert!(matches!(app.stack.last(), Some(Screen::NowPlaying)));

        // 2. Switch to `.nsf` track -> conditional `APU Channels` & `Endless Loop` appear
        let nsf_track = TrackItem {
            id: "nsf1".into(),
            uri: "/Music/MegaMan2.nsf#0".into(),
            title: "Dr. Wily Stage 1".into(),
            codec: "NSF".into(),
            is_nsf: true,
            nsf_chip_flags: 0,
            duration_ms: 120_000,
            ..Default::default()
        };
        host.nsf_chip = Some(ChipFlags(0));
        app.start_playback_from_source(&[nsf_track], 0, 0, false, None, &mut host);
        let nsf_labels: Vec<String> = app
            .now_playing_context_items_summary(&mut host)
            .into_iter()
            .map(|(l, _)| l)
            .collect();
        assert_eq!(
            nsf_labels,
            vec![
                "Queue (1)",
                "Add to Playlist",
                "APU Channels",
                "Endless Loop",
                "Effects",
                "Shuffle",
                "Repeat",
                "Sleep Timer",
            ]
        );

        // 3. Switch to `.mid` track -> `APU Channels` disappears and `SoundFont` appears
        host.nsf_chip = None;
        let mid_track = TrackItem {
            id: "mid1".into(),
            uri: "/Music/Doom_E1M1.mid".into(),
            title: "At Doom's Gate".into(),
            codec: "MIDI".into(),
            duration_ms: 105_000,
            ..Default::default()
        };
        app.start_playback_from_source(&[mid_track], 0, 0, false, None, &mut host);
        let mid_labels: Vec<String> = app
            .now_playing_context_items_summary(&mut host)
            .into_iter()
            .map(|(l, _)| l)
            .collect();
        assert_eq!(
            mid_labels,
            vec![
                "Queue (1)",
                "Add to Playlist",
                "SoundFont",
                "Effects",
                "Shuffle",
                "Repeat",
                "Sleep Timer",
            ]
        );

        // 4. Switch back to `.flac` -> format-specific items disappear again
        app.start_playback_from_source(&pcm_tracks[..1], 0, 0, false, None, &mut host);
        let back_to_flac: Vec<String> = app
            .now_playing_context_items_summary(&mut host)
            .into_iter()
            .map(|(l, _)| l)
            .collect();
        assert_eq!(
            back_to_flac,
            vec![
                "Queue (1)",
                "Add to Playlist",
                "Effects",
                "Shuffle",
                "Repeat",
                "Sleep Timer",
            ]
        );
    }

    #[test]
    fn zero_favourites_in_playlists_and_add_to_playlist_picker() {
        let mut host = MockNativeHost::default();
        let _ = host.create_playlist("Night Drive");
        let app = UIPodApp::from_host(&mut host);

        let pl_rows = app.playlists_items_summary(&mut host);
        let pl_names: Vec<&str> = pl_rows.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(pl_names, vec!["Queue", "+ Add Playlist", "Night Drive"]);
        assert!(!pl_names.iter().any(|n| n.to_ascii_lowercase().contains("favourit")));

        let picker_rows = app.add_to_playlist_items_summary(&mut host);
        let picker_names: Vec<&str> = picker_rows.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(picker_names, vec!["Night Drive", "+ Add Playlist"]);
        assert!(!picker_names.iter().any(|n| n.to_ascii_lowercase().contains("favourit")));
    }

    #[test]
    fn settings_sound_exact_tree_autoeq_browse_presets_and_speed_steps() {
        let mut host = MockNativeHost::default();
        let mut app = UIPodApp::from_host(&mut host);

        // 1. Exact 9 items in `Settings -> Sound`
        let sound_labels: Vec<String> = app
            .sound_menu_items_summary()
            .into_iter()
            .map(|(l, _)| l)
            .collect();
        assert_eq!(
            sound_labels,
            vec![
                "Equalizer",
                "Effects",
                "Crossfade",
                "ReplayGain",
                "SoundFont",
                "Headphone Warmth",
                "Direct DAC",
                "Balance",
                "Menu Click",
            ]
        );

        // 2. Exact 5 items in `Equalizer`
        let eq_labels: Vec<String> = app
            .equalizer_menu_items_summary()
            .into_iter()
            .map(|(l, _)| l)
            .collect();
        assert_eq!(
            eq_labels,
            vec![
                "Enable EQ",
                "Graphic Equalizer",
                "AutoEQ",
                "Browse Presets",
                "Reset EQ",
            ]
        );

        // 3. `AutoEQ`: Row 0 is exact `"Search"`, rows 1.. are real AutoEQ DB entries (no fake "Bundled" / "Studio Warm")
        let autoeq_all = app.autoeq_items_summary("", &mut host);
        assert!(autoeq_all.len() > 1000, "expected real AutoEQ database entries");
        assert_eq!(autoeq_all[0].0, "Search");
        assert!(!autoeq_all.iter().any(|(l, r)| l == "Studio Warm" || r == "Bundled"));

        // Search for "HD 650" -> select row 1 -> saves to `eqs` (`Browse Presets`) & enables EQ
        app.push_screen(
            Screen::EqualizerMenu { sel: 2 },
            &mut host,
            None,
        );
        tap(&mut app, &mut host, btn::A); // opens AutoEqList
        assert!(matches!(app.stack.last(), Some(Screen::AutoEqList { .. })));
        if let Some(Screen::AutoEqList { query, sel }) = app.stack.last_mut() {
            *query = "Sennheiser HD 650".to_string();
            *sel = 1;
        }
        tap(&mut app, &mut host, btn::A);
        assert!(app.settings.dsp.eq_enabled);
        assert_eq!(app.settings.autoeq_profile, "Sennheiser HD 650");
        assert_eq!(
            app.eq_presets_items_summary(&mut host),
            vec!["Sennheiser HD 650".to_string()]
        );

        // `Reset EQ` (row 4 of Equalizer) resets preamp + all 10 bands to 0.0 dB
        if let Some(Screen::EqualizerMenu { sel }) = app.stack.last_mut() {
            *sel = 4;
        }
        tap(&mut app, &mut host, btn::A);
        assert_eq!(app.settings.dsp.eq_preamp_tenths_db, 0);
        assert_eq!(app.settings.dsp.eq_bands_tenths_db, [0; 10]);

        // 4. Exact 7 items in `Effects` with classic multiplier & fraction `Speed` (`1.0x` .. `1/16x`)
        let fx_rows = app.effects_menu_items_summary();
        let fx_labels: Vec<&str> = fx_rows.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(
            fx_labels,
            vec![
                "Enable",
                "Speed",
                "Tape Mode",
                "Reverb",
                "Delay",
                "Chorus",
                "Flanger",
            ]
        );
        assert_eq!(fx_rows[1].1, "1.0x");

        app.push_screen(Screen::EffectsMenu { sel: 1 }, &mut host, None);
        // Step LEFT down through `0.5x` all the way to `1/16x`
        let mut seen_speeds = vec![app.effects_menu_items_summary()[1].1.clone()];
        for _ in 0..10 {
            tap(&mut app, &mut host, btn::LEFT);
            seen_speeds.push(app.effects_menu_items_summary()[1].1.clone());
        }
        assert_eq!(
            seen_speeds,
            vec![
                "1.0x", "0.85x", "0.75x", "0.65x", "0.5x", "1/3x", "1/4x", "1/6x", "1/8x",
                "1/12x", "1/16x"
            ]
        );
        assert_eq!(app.settings.dsp.speed_permille, 62);
    }

    #[test]
    fn artists_albums_tracks_two_level_hierarchy() {
        let mut host = MockNativeHost {
            artists: vec!["Boards of Canada".to_string()],
            albums: vec![
                "Music Has the Right to Children".to_string(),
                "Geogaddi".to_string(),
            ],
            ..Default::default()
        };
        host.artist_albums.insert(
            "Boards of Canada".to_string(),
            vec![
                ArtistAlbumItem {
                    title: "Music Has the Right to Children".to_string(),
                    year: 1998,
                    track_count: 3,
                },
                ArtistAlbumItem {
                    title: "Geogaddi".to_string(),
                    year: 2002,
                    track_count: 3,
                },
            ],
        );
        // Seed 6 tracks (intentionally out of track_num order in Album A to verify disc/track ordering)
        for (id, album, disc_num, track_num, title) in [
            ("a3", "Music Has the Right to Children", 1, 3, "Roygbiv"),
            ("a1", "Music Has the Right to Children", 1, 1, "Wildlife Analysis"),
            ("a2", "Music Has the Right to Children", 1, 2, "An Eagle in Your Mind"),
            ("b1", "Geogaddi", 1, 1, "Music Is Math"),
            ("b2", "Geogaddi", 1, 2, "Gyroscope"),
            ("b3", "Geogaddi", 1, 3, "1969"),
        ] {
            host.songs.push(TrackItem {
                id: id.into(),
                uri: format!("/Music/{id}.flac"),
                title: title.into(),
                artist: "Boards of Canada".into(),
                album: album.into(),
                disc_num,
                track_num,
                duration_ms: 180_000,
                codec: "FLAC".into(),
                ..Default::default()
            });
        }

        let mut app = UIPodApp::from_host(&mut host);
        app.push_screen(Screen::Artists { sel: 0 }, &mut host, None);

        // Press A on Artist -> pushes `Screen::ArtistAlbums` (`[All Songs, Album A, Album B]`)
        tap(&mut app, &mut host, btn::A);
        assert!(matches!(
            app.stack.last(),
            Some(Screen::ArtistAlbums { artist, sel: 0 }) if artist == "Boards of Canada"
        ));
        let rows = app.artist_albums_items_summary("Boards of Canada", &mut host);
        assert_eq!(
            rows,
            vec![
                ("All Songs".to_string(), "6".to_string()),
                (
                    "Music Has the Right to Children".to_string(),
                    "1998 · 3".to_string()
                ),
                ("Geogaddi".to_string(), "2002 · 3".to_string()),
            ]
        );

        // Select Row 1 (`Music Has the Right to Children`) -> opens `Screen::AlbumSongs` with 3 ordered tracks
        tap(&mut app, &mut host, btn::DOWN);
        tap(&mut app, &mut host, btn::A);
        match app.stack.last() {
            Some(Screen::AlbumSongs {
                artist: Some(a),
                album,
                sel: 0,
            }) => {
                assert_eq!(a, "Boards of Canada");
                assert_eq!(album, "Music Has the Right to Children");
                let songs = host.library_songs(&LibrarySongFilter {
                    artist: Some(a.clone()),
                    album: Some(album.clone()),
                    genre: None,
                });
                let titles: Vec<&str> = songs.iter().map(|s| s.title.as_str()).collect();
                assert_eq!(
                    titles,
                    vec!["Wildlife Analysis", "An Eagle in Your Mind", "Roygbiv"]
                );
            }
            other => panic!("expected Screen::AlbumSongs, got {:?}", other.map(|_| ())),
        }

        // Back to `ArtistAlbums` -> select Row 0 (`All Songs`) -> opens `Screen::ArtistSongs` with all 6 tracks
        tap(&mut app, &mut host, btn::B);
        tap(&mut app, &mut host, btn::UP);
        tap(&mut app, &mut host, btn::A);
        assert!(matches!(
            app.stack.last(),
            Some(Screen::ArtistSongs { artist, sel: 0 }) if artist == "Boards of Canada"
        ));
        let all_songs = host.library_songs(&LibrarySongFilter {
            artist: Some("Boards of Canada".into()),
            album: None,
            genre: None,
        });
        assert_eq!(all_songs.len(), 6);
    }

    #[test]
    fn settings_menus_exact_layout_sources_display_power_root() {
        let mut host = MockNativeHost {
            brick: true,
            ..Default::default()
        };
        let mut app = UIPodApp::from_host(&mut host);

        // 1. Root `Settings` does NOT contain `"Offline Mode"`
        let root_labels: Vec<String> = app
            .settings_menu_items_summary(&host)
            .into_iter()
            .map(|(l, _)| l)
            .collect();
        assert!(
            !root_labels.iter().any(|l| l == "Offline Mode"),
            "Root Settings must NOT contain Offline Mode: {:?}",
            root_labels
        );

        // 2. `Settings -> Sources` does NOT contain `"Active Source"` and starts with `"Offline Mode"`
        let sources_labels: Vec<String> = app
            .sources_menu_items_summary(&host)
            .into_iter()
            .map(|(l, _)| l)
            .collect();
        assert!(
            !sources_labels.iter().any(|l| l == "Active Source"),
            "Settings -> Sources must NOT contain Active Source: {:?}",
            sources_labels
        );
        assert_eq!(sources_labels.first().map(String::as_str), Some("Offline Mode"));

        // 3. `Brightness` and `Display Poweroff` live in `Settings -> Display`, NOT `Settings -> Power`
        let display_labels: Vec<String> = app
            .display_menu_items_summary()
            .into_iter()
            .map(|(l, _)| l)
            .collect();
        assert!(display_labels.iter().any(|l| l == "Brightness"));
        assert!(display_labels.iter().any(|l| l == "Display Poweroff"));

        let power_labels: Vec<String> = app
            .power_menu_items_summary(&host)
            .into_iter()
            .map(|(l, _)| l)
            .collect();
        assert!(!power_labels.iter().any(|l| l == "Brightness"));
        assert!(!power_labels.iter().any(|l| l == "Display Poweroff"));

        // Verify `Brightness` & `Display Poweroff` controls work inside `Settings -> Display`
        let br_idx = display_labels
            .iter()
            .position(|l| l == "Brightness")
            .unwrap();
        let dp_idx = display_labels
            .iter()
            .position(|l| l == "Display Poweroff")
            .unwrap();
        let br0 = app.display_menu_items_summary()[br_idx].1.clone();
        app.push_screen(Screen::DisplayMenu { sel: br_idx }, &mut host, None);
        tap(&mut app, &mut host, btn::RIGHT);
        assert_ne!(app.display_menu_items_summary()[br_idx].1, br0);

        if let Some(Screen::DisplayMenu { sel }) = app.stack.last_mut() {
            *sel = dp_idx;
        }
        let dp0 = app.display_menu_items_summary()[dp_idx].1.clone();
        tap(&mut app, &mut host, btn::RIGHT);
        assert_ne!(app.display_menu_items_summary()[dp_idx].1, dp0);
    }

    #[test]
    fn navidrome_buffering_ui_batch_download_and_sources_live_progress() {
        let mut host = MockNativeHost {
            brick: true,
            artists: vec!["Tycho".to_string()],
            albums: vec!["Dive".to_string()],
            ..Default::default()
        };
        host.artist_albums.insert(
            "Tycho".to_string(),
            vec![ArtistAlbumItem {
                title: "Dive".to_string(),
                year: 2011,
                track_count: 2,
            }],
        );
        let nd1 = TrackItem {
            id: "nd:1".into(),
            uri: "navidrome://t1.flac".into(),
            title: "A Walk".into(),
            artist: "Tycho".into(),
            album: "Dive".into(),
            duration_ms: 316_000,
            is_remote: true,
            is_cached: false,
            ..Default::default()
        };
        let nd2 = TrackItem {
            id: "nd:2".into(),
            uri: "navidrome://t2.flac".into(),
            title: "Hours".into(),
            artist: "Tycho".into(),
            album: "Dive".into(),
            duration_ms: 344_000,
            is_remote: true,
            is_cached: false,
            ..Default::default()
        };
        host.songs = vec![nd1.clone(), nd2.clone()];
        host.created_playlists.push("Subsonic Chill".to_string());
        host.remote_playlists.insert("Subsonic Chill".to_string());
        host.playlist_items
            .insert("Subsonic Chill".to_string(), vec![nd1.clone(), nd2.clone()]);

        let mut app = UIPodApp::from_host(&mut host);

        // 1. Buffering UI indicator in `Now Playing` (`EN` & `UK`) + instant skip/back responsiveness
        app.start_playback_from_source(&host.songs.clone(), 0, 0, false, None, &mut host);
        host.tel.is_buffering = true;
        app.sync_from_telemetry(host.tel.clone());
        app.jump_to_screen("now_playing", &mut host, None, None);
        let (_, _, _, is_buf_en, status_en) = app.now_playing_status_summary();
        assert!(is_buf_en);
        assert_eq!(status_en, "Buffering...");

        app.set_language(true, &mut host);
        let (_, _, _, is_buf_uk, status_uk) = app.now_playing_status_summary();
        assert!(is_buf_uk);
        assert_eq!(status_uk, "Підвантаження...");
        app.set_language(false, &mut host);

        // Skipping `Right` while buffering responds immediately without blocking
        tap(&mut app, &mut host, btn::RIGHT);
        assert_eq!(host.tel.queue_index, 1);
        // Once stream_prepare finishes, `is_buffering` clears
        host.tel.is_buffering = false;
        app.sync_from_telemetry(host.tel.clone());
        let (_, _, _, is_buf_done, status_done) = app.now_playing_status_summary();
        assert!(!is_buf_done);
        assert!(status_done.is_empty());

        // 2. `Library -> Artists` -> `Hold A` -> `Download` enqueues uncached remote tracks in batch!
        app.push_screen(Screen::Artists { sel: 0 }, &mut host, None);
        app.button_long_press(btn::A, &mut host, None);
        let artist_ctx = app.top_context_menu_items_summary(&mut host);
        assert!(
            artist_ctx.iter().any(|(l, _)| l == "Download"),
            "Artist Hold-A context menu must include Download: {:?}",
            artist_ctx
        );
        let dl_pos = artist_ctx.iter().position(|(l, _)| l == "Download").unwrap();
        for _ in 0..dl_pos {
            tap(&mut app, &mut host, btn::DOWN);
        }
        tap(&mut app, &mut host, btn::A);
        assert_eq!(host.pinned_batches.len(), 1);
        assert_eq!(host.pinned_batches[0].len(), 2);

        // 3. `Settings -> Sources` displays live `Downloading` -> `1 / 2` row and cancels on `A`!
        host.dl_progress = Some((1, 2));
        let src_rows = app.sources_menu_items_summary(&host);
        assert_eq!(
            src_rows[1],
            ("Downloading".to_string(), "1 / 2".to_string())
        );

        app.push_screen(Screen::SourcesMenu { sel: 1 }, &mut host, None);
        tap(&mut app, &mut host, btn::A); // cancels active batch!
        assert_eq!(host.cancel_all_count, 1);
        assert_eq!(host.dl_progress, None);
        let src_rows_after = app.sources_menu_items_summary(&host);
        assert!(!src_rows_after.iter().any(|(l, _)| l == "Downloading"));

        // 4. `Library -> Albums` -> `Hold A` -> includes `Download`
        app.push_screen(Screen::Albums { sel: 0 }, &mut host, None);
        app.button_long_press(btn::A, &mut host, None);
        let album_ctx = app.top_context_menu_items_summary(&mut host);
        assert!(
            album_ctx.iter().any(|(l, _)| l == "Download"),
            "Album Hold-A context menu must include Download: {:?}",
            album_ctx
        );
        tap(&mut app, &mut host, btn::B);

        // 5. `Playlists` -> `Hold A` on remote/hybrid playlist -> includes `Download` and pins batch!
        app.push_screen(Screen::Playlists { sel: 2 }, &mut host, None);
        app.button_long_press(btn::A, &mut host, None);
        let pl_ctx = app.top_context_menu_items_summary(&mut host);
        assert!(
            pl_ctx.iter().any(|(l, _)| l == "Download"),
            "Playlist Hold-A context menu must include Download: {:?}",
            pl_ctx
        );
        let pl_dl_pos = pl_ctx.iter().position(|(l, _)| l == "Download").unwrap();
        for _ in 0..pl_dl_pos {
            tap(&mut app, &mut host, btn::DOWN);
        }
        tap(&mut app, &mut host, btn::A);
        assert_eq!(host.pinned_batches.len(), 2);
        assert_eq!(host.pinned_batches[1].len(), 2);

        // When 100% of remote tracks in the container are cached, context menu offers `Remove Offline Copy`
        for s in &mut host.songs {
            s.is_cached = true;
        }
        app.push_screen(Screen::Albums { sel: 0 }, &mut host, None);
        app.button_long_press(btn::A, &mut host, None);
        let cached_ctx = app.top_context_menu_items_summary(&mut host);
        assert!(cached_ctx.iter().any(|(l, _)| l == "Remove Offline Copy"));
    }

    #[test]
    fn now_playing_bounce_preset_registration_and_hold_a_context_controls() {
        let bounce_idx = uipod_ui::VIZ_PRESETS
            .iter()
            .position(|p| p.id == "dvd_bounce")
            .expect("dvd_bounce preset must be registered in VIZ_PRESETS");
        assert_eq!(bounce_idx, uipod_ui::VIZ_PRESET_DVD_BOUNCE_IDX);
        assert_eq!(uipod_ui::VIZ_PRESETS[bounce_idx].name_en, "DVD Bounce");
        assert_eq!(uipod_ui::VIZ_PRESETS[bounce_idx].name_uk, "Заставка");

        let mut host = MockNativeHost {
            brick: true,
            tel: AudioTelemetry {
                playing: true,
                pos_ms: 4_000,
                dur_ms: 210_000,
                queue_len: 3,
                queue_index: 0,
                title: "Bounce Track".to_string(),
                current_uri: "/Music/Bounce.flac".to_string(),
                codec: "FLAC".to_string(),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut app = UIPodApp::from_host(&mut host);
        app.viz_preset = bounce_idx;
        app.jump_to_screen("visualizer", &mut host, None, None);
        assert!(matches!(app.stack.last(), Some(Screen::VisualizerActive)));

        // Hold A on VisualizerActive (including Bounce) opens the 6-item Now Playing context menu
        app.button_long_press(btn::A, &mut host, None);
        assert!(matches!(
            app.stack.last(),
            Some(Screen::NowPlayingContext { .. })
        ));
        let np_items = app.now_playing_context_items_summary(&mut host);
        assert_eq!(np_items.len(), 6, "expected 6-item NowPlayingContext: {np_items:?}");
        tap(&mut app, &mut host, btn::B);
        assert!(matches!(app.stack.last(), Some(Screen::VisualizerActive)));

        // MENU opens VisualizerContextMenu while Bounce stays selected
        tap(&mut app, &mut host, btn::MENU);
        assert!(matches!(
            app.stack.last(),
            Some(Screen::VisualizerContextMenu { .. })
        ));
        tap(&mut app, &mut host, btn::B);
        assert!(matches!(app.stack.last(), Some(Screen::VisualizerActive)));
        assert_eq!(app.viz_preset, bounce_idx);
    }
}
