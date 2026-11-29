//! Input state machine, `650ms` `tp_hold` physics, seek/chapter transport, and screen controllers.

use uipod_ui::{PlayMode, UiEngine, VizEngine, VIZ_PRESETS};

use super::keyboard::{kbd_key_label, kbd_remap_col, kbd_row_len, KbdLang, KbdTarget};
use super::{
    derive_4shade_ui, parent_dir_of, skip_chapter_in_slice, BrowseCtxAction, MainRowAction,
    NpCtxAction, PendingConfirm, PlaylistCtxAction, PlaylistTrackCtxAction, PowerRowAction,
    QueueCtxAction, Screen, SoundRowAction, SourcesRowAction, TrackCtxAction, UIPodApp, CPU_FREQS,
    DISPLAY_OFF_TIMES, IDLE_OFF_TIMES, RG_TYPES, SLEEP_TIMERS, VIZ_DELAYS, VIZ_TRANSITIONS,
};
use crate::config::step_fx_speed;
use crate::host::{
    btn, FsEntry, FsEntryKind, HostModalRequest, InProcessPluginStep, LibrarySongFilter,
    MediaSource, PlatformHost, TrackItem,
};
use crate::i18n::{
    Lang, MainMenuId, StrKey, AUDIO_QUALITY_EN, REPEAT_MODES_EN, VIDEO_QUALITY_EN,
};
use crate::queue::{QueueEntry, QueueInsertOutcome, QueueRemoveOutcome};
use crate::themes::{parse_hex_rgb, THEME_PRESETS};

pub(crate) const SEEK_TAP_WINDOW_SEC: f64 = 0.28;

impl UIPodApp {
    /// Lists visible entries for `Screen::Browse`, hiding companion sample banks (`.gsflib`)
    /// so support ROM/sample libraries never clutter track folders or get opened as standalone files.
    pub(crate) fn browse_visible_entries(host: &mut dyn PlatformHost, path: &str) -> Vec<FsEntry> {
        host.list_dir(path)
            .unwrap_or_default()
            .into_iter()
            .filter(|e| {
                crate::filetypes::resolve_fs_entry_kind(e) != FsEntryKind::CompanionBank
                    && !crate::filetypes::is_companion_audio_bank_path(&e.path)
            })
            .collect()
    }

    /// Collects standalone playable audio tracks for a folder queue, guaranteeing companion
    /// sample banks (`.gsflib`) and SoundFonts (`.sf2`) are always excluded.
    pub(crate) fn collect_playable_folder_tracks(
        host: &mut dyn PlatformHost,
        folder_path: &str,
    ) -> Vec<TrackItem> {
        host.collect_folder_tracks(folder_path)
            .into_iter()
            .filter(|t| {
                !crate::filetypes::is_companion_audio_bank_path(&t.uri)
                    && !crate::filetypes::is_soundfont_path(&t.uri)
            })
            .collect()
    }

    /// Synchronizes `held_buttons` with the continuous physical `held_mask` polled by the host
    /// (`SdlDisplayContext::poll_input` / `WasmHost`) so 60 FPS FF/RW scrub integration never
    /// drops or misses a physical hold transition.
    pub fn sync_held_buttons(&mut self, raw_held_mask: u32, host: &mut dyn PlatformHost) {
        if self.hold_locked {
            if self.held_buttons != 0 {
                self.clear_transient_inputs(host);
            }
            return;
        }
        let mask = btn::normalize_buttons(raw_held_mask);
        let newly_pressed = mask & !self.held_buttons;
        let newly_released = self.held_buttons & !mask;
        if newly_pressed != 0 {
            self.button_down(newly_pressed, host);
        }
        if newly_released != 0 {
            self.button_up(newly_released, host);
        }
    }

    pub(crate) fn is_context_aware_screen(&self, host: &dyn PlatformHost) -> bool {
        match self.stack.last() {
            Some(Screen::PluginActive) => {
                host.uses_in_process_plugins() && host.wasm_plugin_is_active()
            }
            Some(
                Screen::NowPlaying
                | Screen::VisualizerActive
                | Screen::NsfChannels { .. }
                | Screen::NsfContainer { .. }
                | Screen::NsfSfx { .. }
                | Screen::VideoPlayer { .. }
                | Screen::MainMenu { .. }
                | Screen::Browse { .. }
                | Screen::FolderPicker { .. }
                | Screen::Artists { .. }
                | Screen::ArtistAlbums { .. }
                | Screen::ArtistSongs { .. }
                | Screen::Albums { .. }
                | Screen::AlbumSongs { .. }
                | Screen::Genres { .. }
                | Screen::GenreSongs { .. }
                | Screen::AllSongs { .. }
                | Screen::Podcasts { .. }
                | Screen::Audiobooks { .. }
                | Screen::Playlists { .. }
                | Screen::Queue { .. }
                | Screen::PlaylistTracks { .. }
                | Screen::Downloads { .. },
            ) => true,
            Some(Screen::SourcesMenu { sel }) => matches!(
                self.sources_menu_rows(host).get(*sel),
                Some(SourcesRowAction::DownloadingProgress { .. })
            ),
            _ => false,
        }
    }

    pub fn button_down(&mut self, raw_mask: u32, host: &dyn PlatformHost) {
        if self.hold_locked {
            return;
        }
        let mask = btn::normalize_buttons(raw_mask);
        let prev_held = self.held_buttons;
        self.held_buttons |= mask;

        let on_keyboard = matches!(self.stack.last(), Some(Screen::Keyboard { .. }));
        let on_transport_seek = matches!(
            self.stack.last(),
            Some(Screen::NowPlaying | Screen::VisualizerActive)
        );
        let b_captured_by_plugin = matches!(self.stack.last(), Some(Screen::PluginActive))
            && host.uses_in_process_plugins()
            && host.wasm_plugin_captures_b_button();
        let ctx_aware = self.is_context_aware_screen(host);

        let mut immediate = mask;

        // Defer `SELECT` to solo release so `SELECT + VOL ±` brightness never triggers solo `SELECT`!
        if (mask & btn::SELECT) != 0 {
            immediate &= !btn::SELECT;
            self.select_solo = true;
        }
        if (mask & !btn::SELECT) != 0 {
            self.select_solo = false;
        }

        // `B` uses `650 ms` `tp_hold` (`Hold B` -> Main Menu, tap on release) everywhere except
        // Keyboard and gameplay plugins where `B` is an immediate action/jump button!
        if (mask & btn::B) != 0 && !on_keyboard && !b_captured_by_plugin {
            immediate &= !btn::B;
            self.b_deferred = true;
            self.b_hold_sec = 0.0;
            self.b_hold_fired = false;
        }

        // `A` uses `650 ms` `tp_hold` (`Hold A` -> Context Menu, tap on release) on context-aware screens
        if (mask & btn::A) != 0 && ctx_aware {
            immediate &= !btn::A;
            self.a_deferred = true;
            self.a_hold_sec = 0.0;
            self.a_hold_fired = false;
        }

        // `LEFT` / `RIGHT` on Now Playing & Visualizer: `< 0.28s` tap skips track/chapter on release;
        // `>= 0.28s` hold engages frame-continuous 60 FPS virtual scrub (`<<`/`>>`).
        // Guarded by `prev_held` so duplicate key-down events never reset `seek_hold_sec`.
        if on_transport_seek && (mask & (btn::LEFT | btn::RIGHT)) != 0 {
            immediate &= !(btn::LEFT | btn::RIGHT);
            let new_dir = if (mask & btn::RIGHT) != 0 { 1 } else { -1 };
            let active_bit = if new_dir > 0 { btn::RIGHT } else { btn::LEFT };
            if (prev_held & active_bit) == 0 {
                if self.seek_active && self.seek_dir != 0 && self.seek_dir != new_dir {
                    self.seek_dir = new_dir;
                    self.seek_hold_sec = SEEK_TAP_WINDOW_SEC;
                } else {
                    self.seek_dir = new_dir;
                    self.seek_hold_sec = 0.0;
                    self.seek_active = false;
                }
            }
        }

        self.pending_pressed |= immediate;
        if immediate != 0 {
            self.repeat_btn = immediate;
            self.repeat_timer = 0.0;
        }
    }

    pub fn button_up(&mut self, raw_mask: u32, host: &mut dyn PlatformHost) {
        let mask = btn::normalize_buttons(raw_mask);
        self.held_buttons &= !mask;
        if (self.repeat_btn & mask) != 0 {
            self.repeat_btn = 0;
            self.repeat_timer = 0.0;
        }

        if (mask & btn::B) != 0 && self.b_deferred {
            self.b_deferred = false;
            if !self.b_hold_fired && !self.hold_locked {
                self.pending_pressed |= btn::B;
            }
            self.b_hold_fired = false;
            self.b_hold_sec = 0.0;
        }

        if (mask & btn::SELECT) != 0 {
            if self.select_solo && !self.hold_locked {
                self.pending_pressed |= btn::SELECT;
            }
            self.select_solo = false;
        }

        if (mask & btn::A) != 0 && self.a_deferred {
            self.a_deferred = false;
            if !self.a_hold_fired && !self.hold_locked {
                self.pending_pressed |= btn::A;
            }
            self.a_hold_fired = false;
            self.a_hold_sec = 0.0;
        }

        let on_transport_seek = matches!(
            self.stack.last(),
            Some(Screen::NowPlaying | Screen::VisualizerActive)
        );
        if (mask & (btn::LEFT | btn::RIGHT)) != 0 && self.seek_dir != 0 {
            let active_bit = if self.seek_dir > 0 {
                btn::RIGHT
            } else {
                btn::LEFT
            };
            if (self.held_buttons & active_bit) == 0 {
                let remaining_lr = self.held_buttons & (btn::LEFT | btn::RIGHT);
                if remaining_lr != 0 && self.seek_active {
                    self.seek_dir = if (remaining_lr & btn::RIGHT) != 0 {
                        1
                    } else {
                        -1
                    };
                    self.seek_hold_sec = SEEK_TAP_WINDOW_SEC;
                    let motor_on = self.settings.dsp.fx_enabled
                        && self.settings.dsp.tape_enabled
                        && self.settings.dsp.tape_ff_sound;
                    host.set_seek_motor_dir(self.seek_dir, motor_on);
                } else if self.seek_active {
                    let target_ms = if self.dur_ms > 0 {
                        (self.scrub_pos_ms as u32).min(self.dur_ms)
                    } else {
                        self.scrub_pos_ms as u32
                    };
                    self.finish_seek_state(host);
                    self.commit_seek_ms(target_ms, host);
                    self.save_bookmark_if_needed(host);
                    self.state_dirty = true;
                } else if !self.hold_locked && on_transport_seek {
                    let dir = self.seek_dir;
                    self.seek_dir = 0;
                    self.seek_hold_sec = 0.0;
                    self.pending_np_skip = 0;
                    self.emit_click(host);
                    if dir < 0 {
                        self.skip_prev_or_chapter(true, host);
                    } else {
                        self.skip_next_or_chapter(host);
                    }
                } else {
                    self.seek_dir = 0;
                    self.seek_hold_sec = 0.0;
                }
            }
        }
    }

    pub fn button_long_press(
        &mut self,
        raw_mask: u32,
        host: &mut dyn PlatformHost,
        mut ui: Option<&mut UiEngine>,
    ) {
        let mask = btn::normalize_buttons(raw_mask);
        if self.hold_locked || self.hud_has_active_confirm(ui.as_deref()) {
            return;
        }
        let b_captured_by_plugin = matches!(self.stack.last(), Some(Screen::PluginActive))
            && host.uses_in_process_plugins()
            && host.wasm_plugin_captures_b_button();
        if (mask & btn::B) != 0 {
            if b_captured_by_plugin {
                return;
            }
            self.b_deferred = false;
            self.b_hold_fired = true;
            self.go_home(host, ui.as_deref_mut());
        } else if (mask & btn::A) != 0 {
            self.a_deferred = false;
            self.a_hold_fired = true;
            let _ = self.open_context_menu_for_top(host, ui.as_deref_mut());
        }
    }

    pub(crate) fn save_bookmark_if_needed(&self, host: &mut dyn PlatformHost) {
        if !self.last_telemetry.current_uri.is_empty() && self.dur_ms > 0 {
            host.save_resume_bookmark_ms(&self.last_telemetry.current_uri, self.pos_ms, self.dur_ms);
        }
    }

    pub(crate) fn start_playback_from_source(
        &mut self,
        tracks: &[TrackItem],
        start_idx: usize,
        start_ms: u32,
        shuffle: bool,
        context_subtitle: Option<String>,
        host: &mut dyn PlatformHost,
    ) {
        if tracks.is_empty() {
            return;
        }
        self.save_bookmark_if_needed(host);
        let entries: Vec<QueueEntry> = tracks
            .iter()
            .cloned()
            .map(QueueEntry::from_track)
            .collect();
        let seed = self.clock_ms.wrapping_add(self.pos_ms as u64);
        self.queue
            .set_from_source_seeded(entries, start_idx, shuffle, seed, context_subtitle);
        let ordered = self.queue.to_track_items();
        let idx = self.queue.current_index();
        host.play_queue(&ordered, idx, start_ms);
        host.sync_queue_state(
            &ordered,
            idx,
            self.queue.context().to_saved_label().as_deref(),
            false,
        );
        self.audio_playing = true;
        self.has_resumable = true;
        self.play_mode = PlayMode::Play;
        self.pos_ms = start_ms;
        self.dur_ms = ordered[idx].duration_ms;
        self.last_telemetry.playing = true;
        self.last_telemetry.paused = false;
        self.last_telemetry.pos_ms = start_ms;
        self.last_telemetry.dur_ms = ordered[idx].duration_ms;
        self.last_telemetry.title = ordered[idx].title.clone();
        self.last_telemetry.artist = ordered[idx].artist.clone();
        self.last_telemetry.album = ordered[idx].album.clone();
        self.last_telemetry.current_uri = ordered[idx].uri.clone();
        self.last_telemetry.codec = ordered[idx].codec.clone();
        self.last_telemetry.is_nsf = ordered[idx].is_nsf;
        self.last_telemetry.nsf_chip_flags = ordered[idx].nsf_chip_flags;
        self.last_telemetry.queue_len = ordered.len();
        self.last_telemetry.queue_index = idx;
        self.state_dirty = true;
    }

    pub(crate) fn jump_in_queue(&mut self, idx: usize, host: &mut dyn PlatformHost) {
        if idx >= self.queue.len() {
            return;
        }
        self.save_bookmark_if_needed(host);
        if !self.queue.jump_to(idx) {
            return;
        }
        let ordered = self.queue.to_track_items();
        let resume = host.get_resume_bookmark_ms(&ordered[idx].uri).unwrap_or(0);
        host.play_queue(&ordered, idx, resume);
        host.sync_queue_state(
            &ordered,
            idx,
            self.queue.context().to_saved_label().as_deref(),
            false,
        );
        self.audio_playing = true;
        self.has_resumable = true;
        self.play_mode = PlayMode::Play;
        self.pos_ms = resume;
        self.dur_ms = ordered[idx].duration_ms;
        self.last_telemetry.playing = true;
        self.last_telemetry.paused = false;
        self.last_telemetry.pos_ms = resume;
        self.last_telemetry.dur_ms = ordered[idx].duration_ms;
        self.last_telemetry.title = ordered[idx].title.clone();
        self.last_telemetry.artist = ordered[idx].artist.clone();
        self.last_telemetry.album = ordered[idx].album.clone();
        self.last_telemetry.current_uri = ordered[idx].uri.clone();
        self.last_telemetry.codec = ordered[idx].codec.clone();
        self.last_telemetry.is_nsf = ordered[idx].is_nsf;
        self.last_telemetry.nsf_chip_flags = ordered[idx].nsf_chip_flags;
        self.last_telemetry.queue_len = ordered.len();
        self.last_telemetry.queue_index = idx;
        self.state_dirty = true;
    }

    pub(crate) fn queue_play_next_slice(
        &mut self,
        new_tracks: &[TrackItem],
        host: &mut dyn PlatformHost,
        mut ui: Option<&mut UiEngine>,
    ) {
        if new_tracks.is_empty() {
            self.hud_toast(
                "no_music",
                self.ts(StrKey::NoMusicFound),
                1800,
                ui.as_deref_mut(),
            );
            return;
        }
        let stopped_no_active =
            !self.audio_playing && !self.has_resumable && self.play_mode == PlayMode::Stop;
        let entries: Vec<QueueEntry> = new_tracks
            .iter()
            .cloned()
            .map(QueueEntry::from_track)
            .collect();
        match self.queue.play_next(entries, stopped_no_active) {
            QueueInsertOutcome::EmptyInput => {}
            QueueInsertOutcome::StartedPlayback { count } => {
                let ordered = self.queue.to_track_items();
                let resume = host.get_resume_bookmark_ms(&ordered[0].uri).unwrap_or(0);
                host.play_queue(&ordered, 0, resume);
                host.sync_queue_state(
                    &ordered,
                    0,
                    self.queue.context().to_saved_label().as_deref(),
                    false,
                );
                self.audio_playing = true;
                self.has_resumable = true;
                self.play_mode = PlayMode::Play;
                self.pos_ms = resume;
                self.dur_ms = ordered[0].duration_ms;
                self.last_telemetry.playing = true;
                self.last_telemetry.paused = false;
                self.last_telemetry.queue_len = ordered.len();
                self.last_telemetry.queue_index = 0;
                self.last_telemetry.current_uri = ordered[0].uri.clone();
                self.last_telemetry.title = ordered[0].title.clone();
                let msg = if count == 1 {
                    self.ts(StrKey::PlayingNext).to_string()
                } else if self.is_uk() {
                    format!("{count} треків гратимуть наступними")
                } else {
                    format!("{count} tracks playing next")
                };
                self.hud_toast("play_next", &msg, 1800, ui.as_deref_mut());
                self.state_dirty = true;
            }
            QueueInsertOutcome::InsertedNext {
                count,
                invalidate_lookahead,
            } => {
                let ordered = self.queue.to_track_items();
                let cur = self.queue.current_index();
                host.sync_queue_state(
                    &ordered,
                    cur,
                    self.queue.context().to_saved_label().as_deref(),
                    invalidate_lookahead,
                );
                self.last_telemetry.queue_len = ordered.len();
                self.last_telemetry.queue_index = cur;
                let msg = if count == 1 {
                    self.ts(StrKey::PlayingNext).to_string()
                } else if self.is_uk() {
                    format!("{count} треків гратимуть наступними")
                } else {
                    format!("{count} tracks playing next")
                };
                self.hud_toast("play_next", &msg, 1800, ui.as_deref_mut());
                self.state_dirty = true;
            }
            QueueInsertOutcome::Appended { .. } => {}
        }
    }

    pub(crate) fn queue_add_slice(
        &mut self,
        new_tracks: &[TrackItem],
        host: &mut dyn PlatformHost,
        mut ui: Option<&mut UiEngine>,
    ) {
        if new_tracks.is_empty() {
            self.hud_toast(
                "no_music",
                self.ts(StrKey::NoMusicFound),
                1800,
                ui.as_deref_mut(),
            );
            return;
        }
        let stopped_no_active =
            !self.audio_playing && !self.has_resumable && self.play_mode == PlayMode::Stop;
        let entries: Vec<QueueEntry> = new_tracks
            .iter()
            .cloned()
            .map(QueueEntry::from_track)
            .collect();
        match self.queue.add_to_queue(entries, stopped_no_active) {
            QueueInsertOutcome::EmptyInput => {}
            QueueInsertOutcome::StartedPlayback { count } => {
                let ordered = self.queue.to_track_items();
                let resume = host.get_resume_bookmark_ms(&ordered[0].uri).unwrap_or(0);
                host.play_queue(&ordered, 0, resume);
                host.sync_queue_state(
                    &ordered,
                    0,
                    self.queue.context().to_saved_label().as_deref(),
                    false,
                );
                self.audio_playing = true;
                self.has_resumable = true;
                self.play_mode = PlayMode::Play;
                self.pos_ms = resume;
                self.dur_ms = ordered[0].duration_ms;
                self.last_telemetry.playing = true;
                self.last_telemetry.paused = false;
                self.last_telemetry.queue_len = ordered.len();
                self.last_telemetry.queue_index = 0;
                self.last_telemetry.current_uri = ordered[0].uri.clone();
                self.last_telemetry.title = ordered[0].title.clone();
                let msg = if count == 1 {
                    self.ts(StrKey::AddedToQueue).to_string()
                } else if self.is_uk() {
                    format!("+{count} у чергу")
                } else {
                    format!("+{count} to Queue")
                };
                self.hud_toast("added_queue", &msg, 1800, ui.as_deref_mut());
                self.state_dirty = true;
            }
            QueueInsertOutcome::Appended {
                count,
                invalidate_lookahead,
            } => {
                let ordered = self.queue.to_track_items();
                let cur = self.queue.current_index();
                host.sync_queue_state(
                    &ordered,
                    cur,
                    self.queue.context().to_saved_label().as_deref(),
                    invalidate_lookahead,
                );
                self.last_telemetry.queue_len = ordered.len();
                self.last_telemetry.queue_index = cur;
                let msg = if count == 1 {
                    self.ts(StrKey::AddedToQueue).to_string()
                } else if self.is_uk() {
                    format!("+{count} у чергу")
                } else {
                    format!("+{count} to Queue")
                };
                self.hud_toast("added_queue", &msg, 1800, ui.as_deref_mut());
                self.state_dirty = true;
            }
            QueueInsertOutcome::InsertedNext { .. } => {}
        }
    }

    pub(crate) fn clear_playback_queue(&mut self, host: &mut dyn PlatformHost) {
        self.save_bookmark_if_needed(host);
        self.queue.clear();
        host.stop();
        host.sync_queue_state(&[], 0, None, true);
        self.audio_playing = false;
        self.has_resumable = false;
        self.play_mode = PlayMode::Stop;
        self.pos_ms = 0;
        self.last_telemetry.playing = false;
        self.last_telemetry.paused = false;
        self.last_telemetry.queue_len = 0;
        self.last_telemetry.queue_index = 0;
        self.last_telemetry.current_uri.clear();
        self.last_telemetry.title.clear();
        self.state_dirty = true;
    }

    pub(crate) fn open_save_queue_as_playlist_keyboard(
        &mut self,
        host: &mut dyn PlatformHost,
        mut ui: Option<&mut UiEngine>,
    ) {
        if self.queue.is_empty() {
            let msg = self.ts(StrKey::QueueEmpty);
            self.hud_toast("queue_empty", msg, 1800, ui.as_deref_mut());
            return;
        }
        let init_lang = if self.is_uk() {
            KbdLang::Uk
        } else {
            KbdLang::En
        };
        self.push_screen(
            Screen::Keyboard {
                target: KbdTarget::SaveQueueAsPlaylist,
                text: String::new(),
                row: 1,
                col: 0,
                caps: false,
                sym_mode: false,
                allow_symbols: true,
                kbd_lang: init_lang,
            },
            host,
            ui,
        );
    }

    pub(crate) fn resolve_browse_entry_tracks(
        host: &mut dyn PlatformHost,
        dir_path: &str,
        entry: &FsEntry,
    ) -> Vec<TrackItem> {
        match crate::filetypes::resolve_fs_entry_kind(entry) {
            FsEntryKind::Dir => Self::collect_playable_folder_tracks(host, &entry.path),
            FsEntryKind::NsfContainer => {
                let (music, sfx, _) = Self::nsf_split_subtracks(host, &entry.path);
                if !music.is_empty() {
                    music
                } else if !sfx.is_empty() {
                    sfx
                } else {
                    vec![TrackItem {
                        id: entry.path.clone(),
                        uri: entry.path.clone(),
                        title: entry
                            .name
                            .rsplit_once('.')
                            .map(|(s, _)| s)
                            .unwrap_or(&entry.name)
                            .to_string(),
                        codec: "NSF".to_string(),
                        is_nsf: true,
                        is_cached: true,
                        ..Default::default()
                    }]
                }
            }
            FsEntryKind::Playlist => host.playlist_tracks(&entry.path),
            FsEntryKind::Audio => {
                let folder_tracks = Self::collect_playable_folder_tracks(host, dir_path);
                if let Some(found) = folder_tracks.into_iter().find(|t| t.uri == entry.path) {
                    vec![found]
                } else {
                    let ext = crate::filetypes::path_extension_str(&entry.path);
                    vec![TrackItem {
                        id: entry.path.clone(),
                        uri: entry.path.clone(),
                        title: entry
                            .name
                            .rsplit_once('.')
                            .map(|(s, _)| s)
                            .unwrap_or(&entry.name)
                            .to_string(),
                        codec: if !entry.icon_tag.is_empty() {
                            entry.icon_tag.clone()
                        } else {
                            ext.to_ascii_uppercase()
                        },
                        is_cached: true,
                        ..Default::default()
                    }]
                }
            }
            _ => Vec::new(),
        }
    }

    pub(crate) fn toggle_play_pause(&mut self, host: &mut dyn PlatformHost) {
        let should_play = !self.audio_playing && self.play_mode != PlayMode::Play;
        if !should_play {
            self.save_bookmark_if_needed(host);
        } else {
            self.has_resumable = true;
        }
        self.audio_playing = should_play;
        if !self.seek_active {
            self.play_mode = if should_play {
                PlayMode::Play
            } else if self.has_resumable {
                PlayMode::Pause
            } else {
                PlayMode::Stop
            };
        }
        host.set_playing(should_play);
        self.state_dirty = true;
    }

    pub(crate) fn skip_next_or_chapter(&mut self, host: &mut dyn PlatformHost) {
        let chapters = host.current_chapters();
        if !chapters.is_empty() {
            if let Some(target_ms) = skip_chapter_in_slice(chapters, self.pos_ms as u64, 1) {
                let clamped = (target_ms as u32).min(self.dur_ms);
                self.commit_seek_ms(clamped, host);
                self.state_dirty = true;
                return;
            }
        }
        self.save_bookmark_if_needed(host);
        let rapid_double = self.clock_ms.saturating_sub(self.last_np_skip_ms) <= 500;
        self.last_np_skip_ms = self.clock_ms;
        let quick_cut = !rapid_double
            && self.settings.dsp.dj_mode > 0
            && self.settings.dsp.dj_quick_cut
            && self.audio_playing;
        host.next_track(quick_cut);
        self.state_dirty = true;
    }

    pub(crate) fn skip_prev_or_chapter(&mut self, restart_within_3s: bool, host: &mut dyn PlatformHost) {
        let chapters = host.current_chapters();
        if !chapters.is_empty() {
            if let Some(target_ms) = skip_chapter_in_slice(chapters, self.pos_ms as u64, -1) {
                let clamped = (target_ms as u32).min(self.dur_ms);
                self.commit_seek_ms(clamped, host);
                self.state_dirty = true;
                return;
            }
        }
        if restart_within_3s && self.pos_ms > 3_000 {
            self.commit_seek_ms(0, host);
            self.state_dirty = true;
        } else {
            self.save_bookmark_if_needed(host);
            host.prev_track();
            self.state_dirty = true;
        }
    }

    pub(crate) fn go_home(&mut self, host: &mut dyn PlatformHost, mut ui: Option<&mut UiEngine>) {
        self.cancel_seek_if_active(host);
        self.emit_click(host);
        if self
            .stack
            .iter()
            .any(|s| matches!(s, Screen::VideoPlayer { .. }))
        {
            host.video_stop();
        }
        if host.uses_in_process_plugins() {
            host.wasm_plugin_force_close();
            self.sync_queue_from_host(host);
        }
        if matches!(self.stack.last(), Some(Screen::MainMenu { .. })) && self.stack.len() == 1 {
            return;
        }
        if let Some(u) = ui.as_deref_mut() {
            u.snapshot_fbo_for_transition();
        }
        self.stack.clear();
        self.stack.push(Screen::MainMenu { sel: 0 });
        self.start_transition(-1);
        self.state_dirty = true;
    }

    pub(crate) fn nsf_split_subtracks(
        host: &mut dyn PlatformHost,
        container_uri: &str,
    ) -> (Vec<TrackItem>, Vec<TrackItem>, String) {
        let all = host.list_nsf_subtracks(container_uri);
        let mut music = Vec::new();
        let mut sfx = Vec::new();
        let mut game_title = String::new();
        for t in all {
            if game_title.is_empty() && !t.album.is_empty() {
                game_title = t.album.clone();
            }
            if t.nsf_is_sfx {
                sfx.push(t);
            } else {
                music.push(t);
            }
        }
        if game_title.is_empty() {
            game_title = container_uri
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(container_uri)
                .rsplit_once('.')
                .map(|(s, _)| s)
                .unwrap_or(container_uri)
                .to_string();
        }
        (music, sfx, game_title)
    }

    /// Resolves `(menu_title, tracks, start_idx, is_container, context_subtitle)` for `Hold A`
    /// across both single-track rows and multi-track container rows (`Artists`, `Albums`, `Genres`,
    /// `NsfContainer`).
    pub(crate) fn resolve_track_context_for_top(
        &self,
        host: &mut dyn PlatformHost,
    ) -> Option<(String, Vec<TrackItem>, usize, bool, Option<String>)> {
        match self.stack.last()? {
            Screen::AllSongs { sel } => {
                let songs = host.library_songs(&LibrarySongFilter::default());
                let t = songs.get(*sel)?;
                Some((
                    t.title.clone(),
                    songs,
                    *sel,
                    false,
                    Some(self.ts(StrKey::AllSongs).to_string()),
                ))
            }
            Screen::Artists { sel } => {
                let artists = host.library_artists();
                let artist = artists.get(*sel)?.clone();
                let songs = host.library_songs(&LibrarySongFilter {
                    artist: Some(artist.clone()),
                    ..Default::default()
                });
                if songs.is_empty() {
                    return None;
                }
                Some((artist.clone(), songs, 0, true, Some(artist)))
            }
            Screen::ArtistAlbums { artist, sel } => {
                if *sel == 0 {
                    let songs = host.library_songs(&LibrarySongFilter {
                        artist: Some(artist.clone()),
                        ..Default::default()
                    });
                    if songs.is_empty() {
                        return None;
                    }
                    Some((
                        self.ts(StrKey::AllSongs).to_string(),
                        songs,
                        0,
                        true,
                        Some(artist.clone()),
                    ))
                } else {
                    let albums = host.library_artist_albums(artist);
                    let alb = albums.get(sel - 1)?;
                    let songs = host.library_songs(&LibrarySongFilter {
                        artist: Some(artist.clone()),
                        album: Some(alb.title.clone()),
                        ..Default::default()
                    });
                    if songs.is_empty() {
                        return None;
                    }
                    let disp = if alb.title.is_empty() {
                        self.ts(StrKey::UnknownAlbum).to_string()
                    } else {
                        alb.title.clone()
                    };
                    Some((disp.clone(), songs, 0, true, Some(disp)))
                }
            }
            Screen::ArtistSongs { artist, sel } => {
                let songs = host.library_songs(&LibrarySongFilter {
                    artist: Some(artist.clone()),
                    ..Default::default()
                });
                let t = songs.get(*sel)?;
                Some((t.title.clone(), songs, *sel, false, Some(artist.clone())))
            }
            Screen::Albums { sel } => {
                let albums = host.library_albums(None);
                let album = albums.get(*sel)?.clone();
                let songs = host.library_songs(&LibrarySongFilter {
                    album: Some(album.clone()),
                    ..Default::default()
                });
                if songs.is_empty() {
                    return None;
                }
                Some((album.clone(), songs, 0, true, Some(album)))
            }
            Screen::AlbumSongs {
                artist,
                album,
                sel,
            } => {
                let songs = host.library_songs(&LibrarySongFilter {
                    artist: artist.clone(),
                    album: Some(album.clone()),
                    ..Default::default()
                });
                let t = songs.get(*sel)?;
                Some((t.title.clone(), songs, *sel, false, Some(album.clone())))
            }
            Screen::Genres { sel } => {
                let genres = host.library_genres();
                let genre = genres.get(*sel)?.clone();
                let songs = host.library_songs(&LibrarySongFilter {
                    genre: Some(genre.clone()),
                    ..Default::default()
                });
                if songs.is_empty() {
                    return None;
                }
                Some((genre.clone(), songs, 0, true, Some(genre)))
            }
            Screen::GenreSongs { genre, sel } => {
                let songs = host.library_songs(&LibrarySongFilter {
                    genre: Some(genre.clone()),
                    ..Default::default()
                });
                let t = songs.get(*sel)?;
                Some((t.title.clone(), songs, *sel, false, Some(genre.clone())))
            }
            Screen::Podcasts { sel } => {
                let items = host.podcasts_list();
                let t = items.get(*sel)?;
                Some((
                    t.title.clone(),
                    items,
                    *sel,
                    false,
                    Some(self.ts(StrKey::Podcasts).to_string()),
                ))
            }
            Screen::Audiobooks { sel } => {
                let items = host.audiobooks_list();
                let t = items.get(*sel)?;
                Some((
                    t.title.clone(),
                    items,
                    *sel,
                    false,
                    Some(self.ts(StrKey::Audiobooks).to_string()),
                ))
            }
            Screen::NsfContainer { container_uri, sel } => {
                let (music, sfx, game_title) = Self::nsf_split_subtracks(host, container_uri);
                let mut cur = *sel;
                if !music.is_empty() {
                    if cur == 0 {
                        return Some((game_title.clone(), music, 0, true, Some(game_title)));
                    }
                    cur -= 1;
                    if cur < music.len() {
                        let title = music[cur].title.clone();
                        return Some((title, music, cur, false, Some(game_title)));
                    }
                    cur -= music.len();
                }
                if !sfx.is_empty() && cur == 0 {
                    let sfx_lbl = if self.is_uk() {
                        format!("Звукові ефекти ({})", sfx.len())
                    } else {
                        format!("Sound Effects ({})", sfx.len())
                    };
                    return Some((sfx_lbl.clone(), sfx, 0, true, Some(sfx_lbl)));
                }
                None
            }
            Screen::NsfSfx { container_uri, sel } => {
                let (_, sfx, game_title) = Self::nsf_split_subtracks(host, container_uri);
                let t = sfx.get(*sel)?;
                Some((t.title.clone(), sfx, *sel, false, Some(game_title)))
            }
            _ => None,
        }
    }

    pub(crate) fn current_playing_track_item(&self) -> Option<TrackItem> {
        if self.last_telemetry.title.is_empty() && self.last_telemetry.current_uri.is_empty() {
            return None;
        }
        Some(TrackItem {
            id: self.last_telemetry.current_uri.clone(),
            uri: self.last_telemetry.current_uri.clone(),
            title: self.last_telemetry.title.clone(),
            artist: self.last_telemetry.artist.clone(),
            album: self.last_telemetry.album.clone(),
            genre: String::new(),
            codec: self.last_telemetry.codec.clone(),
            bitdepth: self.last_telemetry.bitdepth.clone(),
            samplerate: self.last_telemetry.samplerate_label.clone(),
            duration_ms: self.dur_ms,
            track_num: 0,
            disc_num: 0,
            is_nsf: self.last_telemetry.is_nsf,
            nsf_subtrack: None,
            nsf_is_sfx: false,
            nsf_chip_flags: self.last_telemetry.nsf_chip_flags,
            nsf_loop_ms: self.last_telemetry.nsf_loop_ms,
            is_remote: false,
            is_cached: true,
        })
    }

    pub(crate) fn open_context_menu_for_top(
        &mut self,
        host: &mut dyn PlatformHost,
        mut ui: Option<&mut UiEngine>,
    ) -> bool {
        let Some(top) = self.stack.last().cloned() else {
            return false;
        };
        match top {
            Screen::NowPlaying => {
                self.emit_click(host);
                self.push_screen(
                    Screen::NowPlayingContext { sel: 0 },
                    host,
                    ui.as_deref_mut(),
                );
                true
            }
            Screen::VisualizerActive => {
                self.emit_click(host);
                self.push_screen(
                    Screen::VisualizerContextMenu { sel: 0 },
                    host,
                    ui.as_deref_mut(),
                );
                true
            }
            Screen::NsfChannels { sel } => {
                if let Some(cflags) = self.active_nsf_chip_flags_for_ui(host) {
                    if sel < cflags.channel_descriptors().len() {
                        Self::solo_or_restore_nsf_channel(host, cflags, sel);
                        self.emit_click(host);
                        self.state_dirty = true;
                        return true;
                    }
                }
                false
            }
            Screen::VideoPlayer { .. } => {
                self.emit_click(host);
                self.push_screen(
                    Screen::VideoContextMenu { sel: 0 },
                    host,
                    ui.as_deref_mut(),
                );
                true
            }
            Screen::MainMenu { .. } => {
                self.emit_click(host);
                self.push_screen(Screen::SettingsMenu { sel: 0 }, host, ui.as_deref_mut());
                true
            }
            Screen::Browse { path, sel } => {
                let entries = Self::browse_visible_entries(host, &path);
                if let Some(entry) = entries.get(sel).cloned() {
                    self.emit_click(host);
                    self.push_screen(
                        Screen::BrowseContextMenu {
                            dir_path: path,
                            entry,
                            sel: 0,
                        },
                        host,
                        ui.as_deref_mut(),
                    );
                    return true;
                }
                false
            }
            Screen::FolderPicker { kind, path, sel } => {
                let subdirs: Vec<FsEntry> = host
                    .list_dir(&path)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|e| e.kind == FsEntryKind::Dir && e.path != "@plugins_hub")
                    .collect();
                let target_path = if let Some(entry) =
                    subdirs.get(sel.min(subdirs.len().saturating_sub(1)))
                {
                    entry.path.clone()
                } else {
                    path.clone()
                };
                let folder_name = target_path
                    .trim_end_matches('/')
                    .rsplit('/')
                    .next()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&target_path)
                    .to_string();

                self.emit_click(host);
                host.add_library_folder(kind, Some(&target_path));
                let updated = host.list_library_folders(kind);
                let added_idx = updated
                    .iter()
                    .position(|p| p == &target_path)
                    .unwrap_or_else(|| updated.len().saturating_sub(1));
                self.pending_pressed &= !btn::A;
                self.pop_screen(host, ui.as_deref_mut());
                self.set_top_sel(added_idx);
                let msg = if self.is_uk() {
                    format!("Додано: {folder_name}")
                } else {
                    format!("Added: {folder_name}")
                };
                self.hud_toast("folder_added", &msg, 1500, ui.as_deref_mut());
                self.state_dirty = true;
                true
            }
            Screen::Playlists { sel } => {
                if sel == 0 {
                    self.emit_click(host);
                    let q_sel = self.queue.current_index();
                    self.push_screen(Screen::Queue { sel: q_sel }, host, ui.as_deref_mut());
                    true
                } else if sel >= 2 {
                    let pls = host.list_playlists();
                    if let Some(pl) = pls.get(sel - 2) {
                        self.emit_click(host);
                        self.push_screen(
                            Screen::PlaylistContextMenu {
                                playlist_id: pl.id.clone(),
                                title: pl.name.clone(),
                                is_remote: pl.is_remote,
                                sel: 0,
                            },
                            host,
                            ui.as_deref_mut(),
                        );
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            }
            Screen::Queue { sel } => {
                if sel < self.queue.len() {
                    self.emit_click(host);
                    self.push_screen(
                        Screen::QueueContextMenu {
                            target_idx: sel,
                            sel: 0,
                        },
                        host,
                        ui.as_deref_mut(),
                    );
                    true
                } else {
                    false
                }
            }
            Screen::PlaylistTracks {
                playlist_id,
                title,
                is_remote,
                sel,
            } => {
                let tracks = host.playlist_tracks(&playlist_id);
                if let Some(track) = tracks.get(sel).cloned() {
                    self.emit_click(host);
                    self.push_screen(
                        Screen::PlaylistTrackContextMenu {
                            playlist_id,
                            playlist_title: title,
                            is_remote,
                            track_idx: sel,
                            track,
                            sel: 0,
                        },
                        host,
                        ui.as_deref_mut(),
                    );
                    true
                } else {
                    false
                }
            }
            Screen::Downloads { sel } => {
                let (_, _, rows) = host.list_downloads();
                if let Some(row) = rows.get(sel) {
                    self.emit_click(host);
                    self.push_screen(
                        Screen::DownloadContextMenu {
                            idx: sel,
                            title: row.title.clone(),
                            sel: 0,
                        },
                        host,
                        ui.as_deref_mut(),
                    );
                    true
                } else {
                    false
                }
            }
            Screen::SourcesMenu { sel } => {
                if matches!(
                    self.sources_menu_rows(host).get(sel),
                    Some(SourcesRowAction::DownloadingProgress { .. })
                ) {
                    host.cancel_all_downloads();
                    self.emit_click(host);
                    let new_len = self.sources_menu_rows(host).len();
                    self.set_top_sel(sel.min(new_len.saturating_sub(1)));
                    let msg = self.ts(StrKey::DownloadsCancelled);
                    self.hud_toast("dl_cancelled", msg, 1800, ui.as_deref_mut());
                    self.state_dirty = true;
                    true
                } else {
                    false
                }
            }
            Screen::Artists { .. }
            | Screen::ArtistAlbums { .. }
            | Screen::ArtistSongs { .. }
            | Screen::Albums { .. }
            | Screen::AlbumSongs { .. }
            | Screen::Genres { .. }
            | Screen::GenreSongs { .. }
            | Screen::AllSongs { .. }
            | Screen::Podcasts { .. }
            | Screen::Audiobooks { .. }
            | Screen::NsfContainer { .. }
            | Screen::NsfSfx { .. } => {
                if let Some((title, tracks, start_idx, is_container, context_subtitle)) =
                    self.resolve_track_context_for_top(host)
                {
                    self.emit_click(host);
                    self.push_screen(
                        Screen::TrackContextMenu {
                            title,
                            tracks,
                            start_idx,
                            is_container,
                            context_subtitle,
                            sel: 0,
                        },
                        host,
                        ui.as_deref_mut(),
                    );
                    true
                } else {
                    false
                }
            }
            Screen::PluginActive => {
                if host.uses_in_process_plugins() && host.wasm_plugin_open_context_menu() {
                    self.emit_click(host);
                    self.state_dirty = true;
                    true
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    pub(crate) fn execute_confirm_action(
        &mut self,
        action: PendingConfirm,
        host: &mut dyn PlatformHost,
        mut ui: Option<&mut UiEngine>,
    ) {
        match action {
            PendingConfirm::RemoveLibraryFolder { kind, idx } => {
                host.remove_library_folder(kind, idx);
                let new_len = host.list_library_folders(kind).len();
                if let Some(Screen::LibraryFolderList { sel, .. }) = self.stack.last_mut() {
                    if *sel > new_len {
                        *sel = new_len;
                    }
                }
                self.state_dirty = true;
            }
            PendingConfirm::DeleteFsPath { path } => {
                match host.delete_path(&path) {
                    Ok(()) => {
                        let msg = self.ts(StrKey::ItemDeleted);
                        self.hud_toast("fs_deleted", msg, 1800, ui.as_deref_mut());
                        if let Some(Screen::Browse {
                            path: dir_p, sel, ..
                        }) = self.stack.last_mut()
                        {
                            let len = Self::browse_visible_entries(host, dir_p).len();
                            if *sel >= len && len > 0 {
                                *sel = len - 1;
                            }
                        }
                    }
                    Err(err) => {
                        self.hud_toast("fs_err", &err, 2200, ui.as_deref_mut());
                    }
                }
                self.state_dirty = true;
            }
            PendingConfirm::DeletePlaylist { playlist_id } => {
                match host.delete_playlist(&playlist_id) {
                    Ok(()) => {
                        let msg = self.ts(StrKey::ItemDeleted);
                        self.hud_toast("pl_deleted", msg, 1800, ui.as_deref_mut());
                        if matches!(self.stack.last(), Some(Screen::PlaylistContextMenu { .. })) {
                            self.pop_screen(host, ui.as_deref_mut());
                        }
                        if let Some(Screen::Playlists { sel }) = self.stack.last_mut() {
                            let max_rows = host.list_playlists().len() + 1;
                            if *sel > max_rows {
                                *sel = max_rows;
                            }
                        }
                    }
                    Err(err) => {
                        self.hud_toast("pl_err", &err, 2200, ui.as_deref_mut());
                    }
                }
                self.state_dirty = true;
            }
            PendingConfirm::ClearLastFmCache => {
                host.clear_lastfm_queue();
                self.state_dirty = true;
            }
            PendingConfirm::SignOutLastFm => {
                host.sign_out_lastfm();
                self.state_dirty = true;
            }
            PendingConfirm::ClearListenBrainzCache => {
                host.clear_listenbrainz_queue();
                self.state_dirty = true;
            }
            PendingConfirm::SignOutListenBrainz => {
                host.sign_out_listenbrainz();
                self.state_dirty = true;
            }
        }
    }

    pub(crate) fn commit_keyboard_enter(
        &mut self,
        target: KbdTarget,
        text: String,
        host: &mut dyn PlatformHost,
        mut ui: Option<&mut UiEngine>,
    ) {
        match target {
            KbdTarget::HexBackground
            | KbdTarget::HexForeground
            | KbdTarget::HexShade1
            | KbdTarget::HexShade2 => {
                if let Some(rgb) = parse_hex_rgb(&text) {
                    match target {
                        KbdTarget::HexBackground => {
                            self.theme = derive_4shade_ui(rgb, self.theme.fg_rgb);
                        }
                        KbdTarget::HexForeground => {
                            self.theme = derive_4shade_ui(self.theme.bg_rgb, rgb);
                        }
                        KbdTarget::HexShade1 => self.theme.fg1_rgb = rgb,
                        KbdTarget::HexShade2 => self.theme.fg2_rgb = rgb,
                        _ => {}
                    }
                    self.settings.theme_idx = None;
                    self.persist_settings(host);
                }
                self.pop_screen(host, ui);
            }
            KbdTarget::FileRename { path } => {
                let trimmed = text.trim();
                self.pop_screen(host, ui.as_deref_mut());
                if !trimmed.is_empty() {
                    match host.rename_path(&path, trimmed) {
                        Ok(_) => {
                            let msg = self.ts(StrKey::ItemRenamed);
                            self.hud_toast("fs_renamed", msg, 1800, ui.as_deref_mut());
                        }
                        Err(err) => {
                            self.hud_toast("fs_err", &err, 2200, ui.as_deref_mut());
                        }
                    }
                }
                self.state_dirty = true;
            }
            KbdTarget::NewPlaylistName => {
                let trimmed = text.trim().to_string();
                self.pop_screen(host, ui.as_deref_mut());
                if !trimmed.is_empty() {
                    match host.create_playlist(&trimmed) {
                        Ok(new_id) => {
                            // If created from AddToPlaylistPicker, immediately add the pending tracks!
                            if let Some(Screen::AddToPlaylistPicker { tracks, .. }) =
                                self.stack.last().cloned()
                            {
                                for t in &tracks {
                                    let _ = host.add_track_to_playlist(&new_id, t);
                                }
                                let msg = self.ts(StrKey::AddedToPlaylist);
                                self.hud_toast("added_playlist", msg, 1800, ui.as_deref_mut());
                                self.pop_screen(host, ui.as_deref_mut());
                            }
                        }
                        Err(err) => {
                            self.hud_toast("pl_err", &err, 2200, ui.as_deref_mut());
                        }
                    }
                }
                self.state_dirty = true;
            }
            KbdTarget::SaveQueueAsPlaylist => {
                let raw = text.trim();
                let stem = raw
                    .strip_suffix(".m3u8")
                    .or_else(|| raw.strip_suffix(".M3U8"))
                    .unwrap_or(raw)
                    .trim()
                    .to_string();
                self.pop_screen(host, ui.as_deref_mut());
                if !stem.is_empty() && !self.queue.is_empty() {
                    match host.create_playlist(&stem) {
                        Ok(new_id) => {
                            for t in self.queue.to_track_items() {
                                let _ = host.add_track_to_playlist(&new_id, &t);
                            }
                            let msg = self.ts(StrKey::PlaylistSaved);
                            self.hud_toast("pl_saved", msg, 1800, ui.as_deref_mut());
                        }
                        Err(err) => {
                            self.hud_toast("pl_err", &err, 2200, ui.as_deref_mut());
                        }
                    }
                }
                self.state_dirty = true;
            }
            KbdTarget::RenamePlaylist { playlist_id } => {
                let trimmed = text.trim().to_string();
                self.pop_screen(host, ui.as_deref_mut());
                if !trimmed.is_empty() {
                    match host.rename_playlist(&playlist_id, &trimmed) {
                        Ok(()) => {
                            if let Some(Screen::PlaylistContextMenu { title, .. }) =
                                self.stack.last_mut()
                            {
                                *title = trimmed;
                            }
                            let msg = self.ts(StrKey::ItemRenamed);
                            self.hud_toast("pl_renamed", msg, 1800, ui.as_deref_mut());
                        }
                        Err(err) => {
                            self.hud_toast("pl_err", &err, 2200, ui.as_deref_mut());
                        }
                    }
                }
                self.state_dirty = true;
            }
            KbdTarget::AutoEqSearchQuery => {
                let q = text.trim().to_string();
                self.autoeq_cache = None;
                self.pop_screen(host, ui.as_deref_mut());
                if let Some(Screen::AutoEqList { query, sel }) = self.stack.last_mut() {
                    *query = q;
                    let n = host.search_autoeq(query).len();
                    *sel = usize::from(n > 0);
                }
                self.state_dirty = true;
            }
            KbdTarget::ServerUrl(is_jf) => {
                let mut cfg = host.get_server_config(is_jf);
                cfg.url = text.trim().to_string();
                host.set_server_config(is_jf, cfg);
                self.state_dirty = true;
                self.pop_screen(host, ui);
            }
            KbdTarget::ServerUser(is_jf) => {
                let mut cfg = host.get_server_config(is_jf);
                cfg.username = text.trim().to_string();
                host.set_server_config(is_jf, cfg);
                self.state_dirty = true;
                self.pop_screen(host, ui);
            }
            KbdTarget::ServerPassword(is_jf) => {
                let mut cfg = host.get_server_config(is_jf);
                cfg.password = text;
                host.set_server_config(is_jf, cfg);
                self.state_dirty = true;
                self.pop_screen(host, ui);
            }
            KbdTarget::LastFmUsername => {
                let username = text.trim().to_string();
                self.pop_screen(host, ui.as_deref_mut());
                if !username.is_empty() {
                    self.push_screen(
                        Screen::Keyboard {
                            target: KbdTarget::LastFmPassword { username },
                            text: String::new(),
                            row: 1,
                            col: 0,
                            caps: false,
                            sym_mode: false,
                            allow_symbols: true,
                            kbd_lang: KbdLang::En,
                        },
                        host,
                        ui,
                    );
                }
            }
            KbdTarget::LastFmPassword { username } => {
                self.pop_screen(host, ui.as_deref_mut());
                if !text.is_empty() {
                    match host.login_lastfm_password(&username, &text) {
                        Ok(()) => {
                            let msg = format!("{}: {}", self.ts(StrKey::SignedIn), username);
                            self.hud_toast("lfm_login", &msg, 2000, ui.as_deref_mut());
                        }
                        Err(err) => {
                            self.hud_toast("lfm_err", &err, 2200, ui.as_deref_mut());
                        }
                    }
                }
                self.state_dirty = true;
            }
            KbdTarget::LastFmApiKey => {
                host.set_lastfm_api_credentials(text.trim(), "");
                self.state_dirty = true;
                self.pop_screen(host, ui);
            }
            KbdTarget::LastFmApiSecret => {
                let cur_key = host.lastfm_state().api_key;
                host.set_lastfm_api_credentials(&cur_key, text.trim());
                self.state_dirty = true;
                self.pop_screen(host, ui);
            }
            KbdTarget::ListenBrainzToken => {
                host.set_listenbrainz_token(text.trim());
                self.state_dirty = true;
                self.pop_screen(host, ui);
            }
            KbdTarget::ListenBrainzUrl => {
                let url = if text.trim().is_empty() {
                    "https://api.listenbrainz.org".to_string()
                } else {
                    text.trim().to_string()
                };
                host.set_listenbrainz_url(&url);
                self.state_dirty = true;
                self.pop_screen(host, ui);
            }
        }
    }

    pub(crate) fn handle_input(
        &mut self,
        dt: f32,
        pcm_interleaved: &[i16],
        sample_rate: u32,
        host: &mut dyn PlatformHost,
        mut ui: Option<&mut UiEngine>,
        mut viz: Option<&mut VizEngine>,
    ) {
        if self.seek_settle_sec > 0.0 {
            self.seek_settle_sec = (self.seek_settle_sec - dt).max(0.0);
        }
        if let Some(ref mut guard) = self.scrub_commit_guard {
            guard.remaining_sec = (guard.remaining_sec - dt).max(0.0);
            if guard.remaining_sec <= 0.0 {
                self.scrub_commit_guard = None;
            }
        }

        // Poll active VideoPlayer & Last.fm QR Auth state
        if matches!(self.stack.last(), Some(Screen::VideoPlayer { .. })) {
            let vst = host.video_poll_state(dt);
            if vst.finished {
                host.video_stop();
                self.pop_screen(host, ui.as_deref_mut());
                return;
            }
        }
        if matches!(self.stack.last(), Some(Screen::LastFmQrAuth)) {
            if let Some(res) = host.poll_lastfm_qr_auth() {
                match res {
                    Ok(user) => {
                        let msg = format!("{}: {}", self.ts(StrKey::SignedIn), user);
                        self.hud_toast("lfm_qr_ok", &msg, 2000, ui.as_deref_mut());
                        self.pop_screen(host, ui.as_deref_mut());
                        return;
                    }
                    Err(err) => {
                        self.hud_toast("lfm_qr_err", &err, 2200, ui.as_deref_mut());
                    }
                }
            }
        }

        // 0. Modal Confirmation HUD routing (`A` confirms, `B` cancels)
        if self.hud_has_active_confirm(ui.as_deref()) {
            self.b_hold_sec = 0.0;
            self.a_hold_sec = 0.0;
            self.repeat_timer = 0.0;
            self.pending_np_skip = 0;
            self.cancel_seek_if_active(host);

            let pressed = self.pending_pressed;
            self.pending_pressed = 0;

            if let Some(top_id) = self.hud_top_confirm_id(ui.as_deref()) {
                if (pressed & btn::A) != 0 {
                    self.emit_click(host);
                    self.hud_confirm_resolve(top_id, ui.as_deref_mut());
                    if let Some(pos) = self
                        .pending_confirms
                        .iter()
                        .position(|(cid, _)| *cid == top_id)
                    {
                        let (_, act) = self.pending_confirms.remove(pos);
                        self.execute_confirm_action(act, host, ui.as_deref_mut());
                    }
                } else if (pressed & btn::B) != 0 {
                    self.emit_click(host);
                    self.hud_confirm_resolve(top_id, ui.as_deref_mut());
                    self.pending_confirms.retain(|(cid, _)| *cid != top_id);
                }
            }
            return;
        }

        // 1. Firmware `650 ms` `Hold B` -> Home (`apps/action.c` `global_home_action`)
        let b_captured_by_plugin = matches!(self.stack.last(), Some(Screen::PluginActive))
            && host.uses_in_process_plugins()
            && host.wasm_plugin_captures_b_button();
        if b_captured_by_plugin {
            self.b_deferred = false;
            self.b_hold_sec = 0.0;
        } else if self.b_deferred && (self.held_buttons & btn::B) != 0 && !self.b_hold_fired {
            self.b_hold_sec += dt;
            if self.b_hold_sec >= 0.65 {
                self.b_hold_fired = true;
                self.go_home(host, ui.as_deref_mut());
                return;
            }
        }

        // 2. Firmware `650 ms` `Hold A` -> Context Menu (`apps/action.c` `global_context_action`)
        if self.a_deferred && (self.held_buttons & btn::A) != 0 && !self.a_hold_fired {
            self.a_hold_sec += dt;
            if self.a_hold_sec >= 0.65 {
                self.a_hold_fired = true;
                if self.open_context_menu_for_top(host, ui.as_deref_mut()) {
                    return;
                }
            }
        }

        // 3. Frame-continuous 60 FPS `Now Playing` & `Visualizer` virtual scrub (`>= 0.28s`)
        //    driven strictly from raw `held_buttons & (LEFT | RIGHT)` + `dt`
        let on_transport_seek = matches!(
            self.stack.last(),
            Some(Screen::NowPlaying | Screen::VisualizerActive)
        );
        let held_lr = self.held_buttons & (btn::LEFT | btn::RIGHT);
        if on_transport_seek && held_lr != 0 {
            let desired_dir: i8 = if (held_lr & btn::RIGHT) != 0 && (held_lr & btn::LEFT) == 0 {
                1
            } else if (held_lr & btn::LEFT) != 0 && (held_lr & btn::RIGHT) == 0 {
                -1
            } else if self.seek_dir != 0 {
                self.seek_dir
            } else {
                1
            };
            if self.seek_dir != desired_dir {
                self.seek_dir = desired_dir;
                if self.seek_active {
                    self.seek_hold_sec = SEEK_TAP_WINDOW_SEC;
                    let motor_on = self.settings.dsp.fx_enabled
                        && self.settings.dsp.tape_enabled
                        && self.settings.dsp.tape_ff_sound;
                    host.set_seek_motor_dir(self.seek_dir, motor_on);
                } else {
                    self.seek_hold_sec = 0.0;
                }
            }

            self.seek_hold_sec += dt as f64;
            if self.seek_hold_sec >= SEEK_TAP_WINDOW_SEC {
                if !self.seek_active {
                    self.seek_active = true;
                    self.scrub_pos_ms = self.pos_ms as f64;
                    let motor_on = self.settings.dsp.fx_enabled
                        && self.settings.dsp.tape_enabled
                        && self.settings.dsp.tape_ff_sound;
                    host.set_seek_motor_dir(self.seek_dir, motor_on);
                }
                self.play_mode = if self.seek_dir > 0 {
                    PlayMode::FastForward
                } else {
                    PlayMode::Rewind
                };
                let t = (self.seek_hold_sec - SEEK_TAP_WINDOW_SEC).max(0.0);
                let speed_ms_per_sec =
                    super::compute_scrub_rate_ms_per_sec(t as f32, self.dur_ms) as f64;
                let delta_ms = (self.seek_dir as f64) * speed_ms_per_sec * (dt as f64);
                self.scrub_pos_ms = if self.dur_ms > 0 {
                    (self.scrub_pos_ms + delta_ms).clamp(0.0, self.dur_ms as f64)
                } else {
                    (self.scrub_pos_ms + delta_ms).max(0.0)
                };
                self.pos_ms = self.scrub_pos_ms as u32;
                self.state_dirty = true;
            }
        } else if self.seek_active && !on_transport_seek {
            self.cancel_seek_if_active(host);
        }

        let is_plugin = matches!(self.stack.last(), Some(Screen::PluginActive));
        let is_viz = matches!(self.stack.last(), Some(Screen::VisualizerActive));
        let on_nsf_channels = matches!(self.stack.last(), Some(Screen::NsfChannels { .. }));

        let repeat_mask = if on_transport_seek || on_nsf_channels {
            btn::UP | btn::DOWN
        } else {
            btn::UP | btn::DOWN | btn::LEFT | btn::RIGHT
        };
        if !is_plugin && (self.held_buttons & repeat_mask) != 0 {
            self.repeat_timer += dt;
            if self.repeat_timer > 0.30 {
                self.repeat_timer -= 0.085;
                self.pending_pressed |= self.held_buttons & repeat_mask;
            }
        }

        let pressed = self.pending_pressed;
        self.pending_pressed = 0;

        let np_skip = self.pending_np_skip;
        self.pending_np_skip = 0;
        if on_transport_seek && np_skip != 0 {
            self.emit_click(host);
            if np_skip < 0 {
                self.skip_prev_or_chapter(true, host);
            } else {
                self.skip_next_or_chapter(host);
            }
        }

        let on_video = matches!(self.stack.last(), Some(Screen::VideoPlayer { .. }));
        let on_browser_play = matches!(
            self.stack.last(),
            Some(
                Screen::Browse { .. }
                    | Screen::FolderPicker { .. }
                    | Screen::NsfContainer { .. }
                    | Screen::NsfSfx { .. }
            )
        );

        // Global `START` Play/Pause outside games, video player, and File Browser direct-play
        if !is_plugin && !on_video && !on_browser_play && (pressed & btn::START) != 0 {
            self.emit_click(host);
            self.toggle_play_pause(host);
        }

        if is_plugin {
            if host.uses_in_process_plugins() {
                let step = host.wasm_plugin_update(
                    dt,
                    pressed,
                    self.held_buttons,
                    pcm_interleaved,
                    sample_rate,
                    self.is_uk(),
                );
                match step {
                    InProcessPluginStep::Exit => {
                        self.emit_click(host);
                        self.sync_queue_from_host(host);
                        self.pop_screen(host, ui.as_deref_mut());
                    }
                    InProcessPluginStep::Click => {
                        self.emit_click(host);
                    }
                    InProcessPluginStep::Toast(msg) => {
                        self.hud_toast("plugin_toast", &msg, 1500, ui.as_deref_mut());
                        self.state_dirty = true;
                    }
                    InProcessPluginStep::Continue => {}
                }
            } else if (pressed & btn::B) != 0 {
                self.pop_screen(host, ui.as_deref_mut());
            }
            return;
        }

        if is_viz {
            if (pressed & (btn::B | btn::Y)) != 0 {
                self.emit_click(host);
                self.pop_screen(host, ui.as_deref_mut());
                return;
            }
            if (pressed & btn::MENU) != 0 {
                self.emit_click(host);
                self.push_screen(
                    Screen::VisualizerContextMenu { sel: 0 },
                    host,
                    ui.as_deref_mut(),
                );
                return;
            }
            if (pressed & btn::A) != 0 {
                self.emit_click(host);
                self.toggle_play_pause(host);
            } else if (pressed & (btn::UP | btn::L2)) != 0 {
                self.emit_click(host);
                let next = (self.viz_preset + VIZ_PRESETS.len() - 1) % VIZ_PRESETS.len();
                self.set_viz_preset(next, viz.as_deref_mut(), host);
            } else if (pressed & (btn::DOWN | btn::R2)) != 0 {
                self.emit_click(host);
                let next = (self.viz_preset + 1) % VIZ_PRESETS.len();
                self.set_viz_preset(next, viz.as_deref_mut(), host);
            } else if (pressed & btn::L1) != 0 {
                self.skip_prev_or_chapter(false, host);
            } else if (pressed & btn::R1) != 0 {
                self.skip_next_or_chapter(host);
            }
            return;
        }

        // Momentary X-hold bypass while on Graphic Equalizer
        let on_graphic_eq = matches!(self.stack.last(), Some(Screen::GraphicEq { .. }));
        let want_eq_bypass = on_graphic_eq && (self.held_buttons & btn::X) != 0;
        if want_eq_bypass != self.settings.dsp.eq_bypass {
            self.settings.dsp.eq_bypass = want_eq_bypass;
            host.apply_dsp(&self.settings);
            self.state_dirty = true;
        }

        if pressed == 0 {
            return;
        }

        let Some(current) = self.stack.last().cloned() else {
            return;
        };

        match current {
            Screen::MainMenu { mut sel } => {
                let rows = self.visible_main_rows();
                let count = rows.len().max(1);
                sel = sel.min(count - 1);
                if (pressed & btn::UP) != 0 {
                    sel = (sel + count - 1) % count;
                    self.emit_click(host);
                    self.set_top_sel(sel);
                } else if (pressed & btn::DOWN) != 0 {
                    sel = (sel + 1) % count;
                    self.emit_click(host);
                    self.set_top_sel(sel);
                } else if (pressed & btn::MENU) != 0 {
                    self.emit_click(host);
                    self.push_screen(Screen::SettingsMenu { sel: 0 }, host, ui.as_deref_mut());
                } else if (pressed & btn::A) != 0 {
                    self.emit_click(host);
                    match rows[sel] {
                        MainRowAction::Settings => {
                            self.push_screen(
                                Screen::SettingsMenu { sel: 0 },
                                host,
                                ui.as_deref_mut(),
                            );
                        }
                        MainRowAction::NowPlaying => {
                            if (self.last_telemetry.queue_len > 0 || !self.queue.is_empty())
                                && (self.audio_playing || self.has_resumable)
                            {
                                self.push_screen(Screen::NowPlaying, host, ui.as_deref_mut());
                            } else {
                                self.hud_toast(
                                    "",
                                    self.ts(StrKey::NothingToResume),
                                    2000,
                                    ui.as_deref_mut(),
                                );
                            }
                        }
                        MainRowAction::Toggleable(id) => match id {
                            MainMenuId::Browse => {
                                let (dir, init_sel) =
                                    if let Some((saved_dir, saved_name)) = host.load_last_browse_dir()
                                    {
                                        if host.list_dir(&saved_dir).is_ok() {
                                            let entries =
                                                Self::browse_visible_entries(host, &saved_dir);
                                            let idx = entries
                                                .iter()
                                                .position(|e| e.name == saved_name)
                                                .unwrap_or(0);
                                            (saved_dir, idx)
                                        } else {
                                            (host.browse_default_root(), 0)
                                        }
                                    } else {
                                        (host.browse_default_root(), 0)
                                    };
                                self.push_screen(
                                    Screen::Browse {
                                        path: dir,
                                        sel: init_sel,
                                    },
                                    host,
                                    ui.as_deref_mut(),
                                );
                            }
                            MainMenuId::Extras => self.push_screen(
                                Screen::ExtrasMenu { sel: 0 },
                                host,
                                ui.as_deref_mut(),
                            ),
                            MainMenuId::Artists => self.push_screen(
                                Screen::Artists { sel: 0 },
                                host,
                                ui.as_deref_mut(),
                            ),
                            MainMenuId::Albums => self.push_screen(
                                Screen::Albums { sel: 0 },
                                host,
                                ui.as_deref_mut(),
                            ),
                            MainMenuId::Genres => self.push_screen(
                                Screen::Genres { sel: 0 },
                                host,
                                ui.as_deref_mut(),
                            ),
                            MainMenuId::Videos => {
                                if host.list_movies().is_empty() {
                                    self.push_screen(
                                        Screen::EmptySection {
                                            title_en: "Videos",
                                            title_uk: "Відео",
                                            hint_en: "No videos found",
                                            hint_uk: "Відео не знайдено",
                                        },
                                        host,
                                        ui.as_deref_mut(),
                                    );
                                } else {
                                    self.push_screen(
                                        Screen::VideosList { sel: 0 },
                                        host,
                                        ui.as_deref_mut(),
                                    );
                                }
                            }
                            MainMenuId::Songs => self.push_screen(
                                Screen::AllSongs { sel: 0 },
                                host,
                                ui.as_deref_mut(),
                            ),
                            MainMenuId::Playlists => self.push_screen(
                                Screen::Playlists { sel: 0 },
                                host,
                                ui.as_deref_mut(),
                            ),
                            MainMenuId::Podcasts => {
                                if host.podcasts_list().is_empty() {
                                    self.push_screen(
                                        Screen::EmptySection {
                                            title_en: "Podcasts",
                                            title_uk: "Подкасти",
                                            hint_en: "No podcasts found",
                                            hint_uk: "Подкасти не знайдено",
                                        },
                                        host,
                                        ui.as_deref_mut(),
                                    );
                                } else {
                                    self.push_screen(
                                        Screen::Podcasts { sel: 0 },
                                        host,
                                        ui.as_deref_mut(),
                                    );
                                }
                            }
                            MainMenuId::Audiobooks => {
                                if host.audiobooks_list().is_empty() {
                                    self.push_screen(
                                        Screen::EmptySection {
                                            title_en: "Audiobooks",
                                            title_uk: "Аудіокниги",
                                            hint_en: "No audiobooks (.m4b) found",
                                            hint_uk: "Аудіокниги (.m4b) не знайдено",
                                        },
                                        host,
                                        ui.as_deref_mut(),
                                    );
                                } else {
                                    self.push_screen(
                                        Screen::Audiobooks { sel: 0 },
                                        host,
                                        ui.as_deref_mut(),
                                    );
                                }
                            }
                            MainMenuId::Television => {
                                if host.list_tv_shows().is_empty() {
                                    self.push_screen(
                                        Screen::EmptySection {
                                            title_en: "Television",
                                            title_uk: "Серіали",
                                            hint_en: "Connect Jellyfin or add TV folders",
                                            hint_uk: "Підключіть Jellyfin або додайте теки серіалів",
                                        },
                                        host,
                                        ui.as_deref_mut(),
                                    );
                                } else {
                                    self.push_screen(
                                        Screen::TvShows { sel: 0 },
                                        host,
                                        ui.as_deref_mut(),
                                    );
                                }
                            }
                            MainMenuId::Shuffle => {
                                let songs = host.library_songs(&LibrarySongFilter::default());
                                if songs.is_empty() {
                                    self.hud_toast(
                                        "no_music",
                                        self.ts(StrKey::NoMusicFound),
                                        2000,
                                        ui.as_deref_mut(),
                                    );
                                } else {
                                    let ctx =
                                        Some(self.main_menu_label(MainMenuId::Shuffle).to_string());
                                    self.start_playback_from_source(&songs, 0, 0, true, ctx, host);
                                    self.push_screen(Screen::NowPlaying, host, ui.as_deref_mut());
                                }
                            }
                        },
                    }
                }
            }

            Screen::Browse { path, mut sel } => {
                let entries = Self::browse_visible_entries(host, &path);
                let count = entries.len().max(1);
                sel = sel.min(count - 1);

                if (pressed & btn::B) != 0 {
                    self.emit_click(host);
                    let prev_is_browse = self.stack.len() >= 2
                        && matches!(self.stack[self.stack.len() - 2], Screen::Browse { .. });
                    if prev_is_browse {
                        self.pop_screen(host, ui.as_deref_mut());
                    } else if let Some((parent, child_name)) =
                        parent_dir_of(&path, &host.browse_default_root())
                    {
                        let p_entries = Self::browse_visible_entries(host, &parent);
                        let p_sel = p_entries
                            .iter()
                            .position(|e| e.name == child_name)
                            .unwrap_or(0);
                        host.save_last_browse_dir(&parent, &child_name);
                        if let Some(u) = ui.as_deref_mut() {
                            u.snapshot_fbo_for_transition();
                        }
                        if let Some(last) = self.stack.last_mut() {
                            *last = Screen::Browse {
                                path: parent,
                                sel: p_sel,
                            };
                        }
                        self.start_transition(-1);
                        self.state_dirty = true;
                    } else {
                        self.pop_screen(host, ui.as_deref_mut());
                    }
                } else if self.nav_list(pressed, &mut sel, count, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                    if let Some(e) = entries.get(sel) {
                        host.save_last_browse_dir(&path, &e.name);
                    }
                } else if (pressed & btn::MENU) != 0 {
                    let _ = self.open_context_menu_for_top(host, ui.as_deref_mut());
                } else if (pressed & (btn::A | btn::START)) != 0 {
                    let is_start = (pressed & btn::START) != 0;
                    let Some(entry) = entries.get(sel).cloned() else {
                        if is_start {
                            self.emit_click(host);
                            self.toggle_play_pause(host);
                        }
                        return;
                    };
                    host.save_last_browse_dir(&path, &entry.name);
                    self.emit_click(host);

                    let eff_kind = crate::filetypes::resolve_fs_entry_kind(&entry);
                    match eff_kind {
                        FsEntryKind::Dir => {
                            if is_start {
                                let tracks = Self::collect_playable_folder_tracks(host, &entry.path);
                                if !tracks.is_empty() {
                                    self.start_playback_from_source(
                                        &tracks,
                                        0,
                                        0,
                                        false,
                                        Some(entry.name),
                                        host,
                                    );
                                    self.push_screen(Screen::NowPlaying, host, ui.as_deref_mut());
                                } else {
                                    self.toggle_play_pause(host);
                                }
                            } else if entry.path == "@plugins_hub" {
                                self.push_screen(
                                    Screen::PluginsHub { sel: 0 },
                                    host,
                                    ui.as_deref_mut(),
                                );
                            } else {
                                self.push_screen(
                                    Screen::Browse {
                                        path: entry.path,
                                        sel: 0,
                                    },
                                    host,
                                    ui.as_deref_mut(),
                                );
                            }
                        }
                        FsEntryKind::NsfContainer => {
                            if is_start {
                                let (music, sfx, game_title) =
                                    Self::nsf_split_subtracks(host, &entry.path);
                                let list = if !music.is_empty() { music } else { sfx };
                                if !list.is_empty() {
                                    self.start_playback_from_source(
                                        &list,
                                        0,
                                        0,
                                        false,
                                        Some(game_title),
                                        host,
                                    );
                                    self.push_screen(Screen::NowPlaying, host, ui.as_deref_mut());
                                }
                            } else {
                                self.push_screen(
                                    Screen::NsfContainer {
                                        container_uri: entry.path,
                                        sel: 0,
                                    },
                                    host,
                                    ui.as_deref_mut(),
                                );
                            }
                        }
                        FsEntryKind::Audio => {
                            let folder_tracks = Self::collect_playable_folder_tracks(host, &path);
                            let resume_ms = host.get_resume_bookmark_ms(&entry.path).unwrap_or(0);
                            let folder_name = path
                                .trim_end_matches(['/', '\\'])
                                .rsplit(['/', '\\'])
                                .next()
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned);
                            if let Some(idx) =
                                folder_tracks.iter().position(|t| t.uri == entry.path)
                            {
                                self.start_playback_from_source(
                                    &folder_tracks,
                                    idx,
                                    resume_ms,
                                    false,
                                    folder_name,
                                    host,
                                );
                            } else {
                                let single = Self::resolve_browse_entry_tracks(host, &path, &entry);
                                if !single.is_empty() {
                                    self.start_playback_from_source(
                                        &single,
                                        0,
                                        resume_ms,
                                        false,
                                        folder_name,
                                        host,
                                    );
                                } else {
                                    host.play_uri_at(&entry.path, resume_ms);
                                    self.audio_playing = true;
                                    self.has_resumable = true;
                                    self.play_mode = PlayMode::Play;
                                }
                            }
                            self.push_screen(Screen::NowPlaying, host, ui.as_deref_mut());
                        }
                        FsEntryKind::Playlist => {
                            self.push_screen(
                                Screen::PlaylistTracks {
                                    playlist_id: entry.path,
                                    title: entry.name,
                                    is_remote: false,
                                    sel: 0,
                                },
                                host,
                                ui.as_deref_mut(),
                            );
                        }
                        FsEntryKind::Video => {
                            let _ = host.video_start(&entry.path, &entry.name);
                            self.push_screen(
                                Screen::VideoPlayer {
                                    title: entry.name,
                                    uri: entry.path,
                                },
                                host,
                                ui.as_deref_mut(),
                            );
                        }
                        FsEntryKind::SoundFont => {
                            if host.apply_soundfont(Some(&entry.path)).is_ok() {
                                let msg = self.ts(StrKey::SoundFontApplied);
                                self.hud_toast("sf2_ok", msg, 1800, ui.as_deref_mut());
                            }
                        }
                        FsEntryKind::CompanionBank => {
                            // Companion sample/ROM bank (e.g. `.gsflib`) is loaded automatically
                            // by sibling `.minigsf` tracks; never open as a standalone viewer file.
                        }
                        FsEntryKind::EbookOrText => {
                            if host.uses_in_process_plugins() {
                                let ok = if entry.path == "/tmp/uipod/about.txt" {
                                    host.wasm_plugin_launch_about(self.is_uk())
                                } else {
                                    host.wasm_plugin_launch(
                                        "text_viewer",
                                        Some(&entry.path),
                                        self.is_uk(),
                                    )
                                };
                                if ok {
                                    self.push_screen(Screen::PluginActive, host, ui.as_deref_mut());
                                }
                            } else {
                                self.emit_modal(
                                    HostModalRequest::OpenFileWithViewer {
                                        file_path: entry.path,
                                    },
                                    host,
                                );
                            }
                        }
                        FsEntryKind::Plugin => {
                            if host.uses_in_process_plugins() {
                                if host.wasm_plugin_launch(&entry.path, None, self.is_uk()) {
                                    self.push_screen(Screen::PluginActive, host, ui.as_deref_mut());
                                }
                            } else {
                                self.emit_modal(
                                    HostModalRequest::LaunchNativePlugin {
                                        plugin_id: entry.path,
                                        open_path: None,
                                    },
                                    host,
                                );
                            }
                        }
                        FsEntryKind::Other => {
                            if !host.uses_in_process_plugins() {
                                self.emit_modal(
                                    HostModalRequest::OpenFileWithViewer {
                                        file_path: entry.path,
                                    },
                                    host,
                                );
                            }
                        }
                    }
                }
            }

            Screen::BrowseContextMenu {
                dir_path,
                entry,
                mut sel,
            } => {
                let actions = Self::browse_context_actions(&entry);
                let row_count = actions.len().max(1);
                if self.nav_list(pressed, &mut sel, row_count, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::A) != 0 {
                    self.emit_click(host);
                    let Some(&act) = actions.get(sel) else {
                        return;
                    };
                    let eff_kind = crate::filetypes::resolve_fs_entry_kind(&entry);
                    match act {
                        BrowseCtxAction::Open => {
                            self.pop_screen(host, ui.as_deref_mut());
                            match eff_kind {
                                FsEntryKind::Dir if entry.path == "@plugins_hub" => {
                                    self.push_screen(
                                        Screen::PluginsHub { sel: 0 },
                                        host,
                                        ui.as_deref_mut(),
                                    );
                                }
                                FsEntryKind::Video => {
                                    let _ = host.video_start(&entry.path, &entry.name);
                                    self.push_screen(
                                        Screen::VideoPlayer {
                                            title: entry.name,
                                            uri: entry.path,
                                        },
                                        host,
                                        ui.as_deref_mut(),
                                    );
                                }
                                FsEntryKind::SoundFont => {
                                    if host.apply_soundfont(Some(&entry.path)).is_ok() {
                                        let msg = self.ts(StrKey::SoundFontApplied);
                                        self.hud_toast("sf2_ok", msg, 1800, ui.as_deref_mut());
                                    }
                                }
                                FsEntryKind::EbookOrText => {
                                    if host.uses_in_process_plugins() {
                                        let ok = if entry.path == "/tmp/uipod/about.txt" {
                                            host.wasm_plugin_launch_about(self.is_uk())
                                        } else {
                                            host.wasm_plugin_launch(
                                                "text_viewer",
                                                Some(&entry.path),
                                                self.is_uk(),
                                            )
                                        };
                                        if ok {
                                            self.push_screen(
                                                Screen::PluginActive,
                                                host,
                                                ui.as_deref_mut(),
                                            );
                                        }
                                    } else {
                                        self.emit_modal(
                                            HostModalRequest::OpenFileWithViewer {
                                                file_path: entry.path,
                                            },
                                            host,
                                        );
                                    }
                                }
                                FsEntryKind::Plugin => {
                                    if host.uses_in_process_plugins() {
                                        if host.wasm_plugin_launch(&entry.path, None, self.is_uk())
                                        {
                                            self.push_screen(
                                                Screen::PluginActive,
                                                host,
                                                ui.as_deref_mut(),
                                            );
                                        }
                                    } else {
                                        self.emit_modal(
                                            HostModalRequest::LaunchNativePlugin {
                                                plugin_id: entry.path,
                                                open_path: None,
                                            },
                                            host,
                                        );
                                    }
                                }
                                _ => {
                                    if !host.uses_in_process_plugins() {
                                        self.emit_modal(
                                            HostModalRequest::OpenFileWithViewer {
                                                file_path: entry.path,
                                            },
                                            host,
                                        );
                                    }
                                }
                            }
                        }
                        BrowseCtxAction::Play | BrowseCtxAction::Shuffle => {
                            let shuffle = act == BrowseCtxAction::Shuffle;
                            self.pop_screen(host, ui.as_deref_mut());
                            if eff_kind == FsEntryKind::Audio {
                                let folder_tracks =
                                    Self::collect_playable_folder_tracks(host, &dir_path);
                                let resume_ms =
                                    host.get_resume_bookmark_ms(&entry.path).unwrap_or(0);
                                let folder_name = dir_path
                                    .trim_end_matches(['/', '\\'])
                                    .rsplit(['/', '\\'])
                                    .next()
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_owned);
                                if let Some(idx) =
                                    folder_tracks.iter().position(|t| t.uri == entry.path)
                                {
                                    self.start_playback_from_source(
                                        &folder_tracks,
                                        idx,
                                        resume_ms,
                                        shuffle,
                                        folder_name,
                                        host,
                                    );
                                } else {
                                    let single = Self::resolve_browse_entry_tracks(
                                        host, &dir_path, &entry,
                                    );
                                    self.start_playback_from_source(
                                        &single,
                                        0,
                                        resume_ms,
                                        shuffle,
                                        folder_name,
                                        host,
                                    );
                                }
                                self.push_screen(Screen::NowPlaying, host, ui.as_deref_mut());
                            } else {
                                let tracks =
                                    Self::resolve_browse_entry_tracks(host, &dir_path, &entry);
                                if tracks.is_empty() {
                                    self.hud_toast(
                                        "no_music",
                                        self.ts(StrKey::NoMusicFound),
                                        1800,
                                        ui.as_deref_mut(),
                                    );
                                } else {
                                    self.start_playback_from_source(
                                        &tracks,
                                        0,
                                        0,
                                        shuffle,
                                        Some(entry.name),
                                        host,
                                    );
                                    self.push_screen(Screen::NowPlaying, host, ui.as_deref_mut());
                                }
                            }
                        }
                        BrowseCtxAction::PlayNext => {
                            let tracks = Self::resolve_browse_entry_tracks(host, &dir_path, &entry);
                            self.pop_screen(host, ui.as_deref_mut());
                            self.queue_play_next_slice(&tracks, host, ui.as_deref_mut());
                        }
                        BrowseCtxAction::AddToQueue => {
                            let tracks = Self::resolve_browse_entry_tracks(host, &dir_path, &entry);
                            self.pop_screen(host, ui.as_deref_mut());
                            self.queue_add_slice(&tracks, host, ui.as_deref_mut());
                        }
                        BrowseCtxAction::AddToPlaylist => {
                            self.pop_screen(host, ui.as_deref_mut());
                            let tracks = Self::resolve_browse_entry_tracks(host, &dir_path, &entry);
                            if !tracks.is_empty() {
                                self.push_screen(
                                    Screen::AddToPlaylistPicker { tracks, sel: 0 },
                                    host,
                                    ui.as_deref_mut(),
                                );
                            }
                        }
                        BrowseCtxAction::Rename => {
                            self.pop_screen(host, ui.as_deref_mut());
                            let init_lang = if self.is_uk() {
                                KbdLang::Uk
                            } else {
                                KbdLang::En
                            };
                            self.push_screen(
                                Screen::Keyboard {
                                    target: KbdTarget::FileRename { path: entry.path },
                                    text: entry.name,
                                    row: 1,
                                    col: 0,
                                    caps: false,
                                    sym_mode: false,
                                    allow_symbols: true,
                                    kbd_lang: init_lang,
                                },
                                host,
                                ui.as_deref_mut(),
                            );
                        }
                        BrowseCtxAction::Delete => {
                            self.pop_screen(host, ui.as_deref_mut());
                            let q = self.ts(StrKey::DeleteConfirmTitle);
                            self.spawn_confirm(
                                q,
                                &entry.name,
                                PendingConfirm::DeleteFsPath { path: entry.path },
                                ui.as_deref_mut(),
                            );
                        }
                    }
                }
            }

            Screen::NsfContainer {
                container_uri,
                mut sel,
            } => {
                let (music, sfx, game_title) = Self::nsf_split_subtracks(host, &container_uri);
                let row_count = (if music.is_empty() { 0 } else { 1 + music.len() })
                    + usize::from(!sfx.is_empty());
                if self.nav_list(pressed, &mut sel, row_count.max(1), host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::MENU) != 0 {
                    let _ = self.open_context_menu_for_top(host, ui.as_deref_mut());
                } else if (pressed & (btn::A | btn::START)) != 0 {
                    let is_start = (pressed & btn::START) != 0;
                    let mut cur = sel;
                    if !music.is_empty() {
                        if cur == 0 {
                            self.emit_click(host);
                            self.start_playback_from_source(
                                &music,
                                0,
                                0,
                                true,
                                Some(game_title),
                                host,
                            );
                            self.push_screen(Screen::NowPlaying, host, ui.as_deref_mut());
                            return;
                        }
                        cur -= 1;
                        if cur < music.len() {
                            self.emit_click(host);
                            self.start_playback_from_source(
                                &music,
                                cur,
                                0,
                                false,
                                Some(game_title),
                                host,
                            );
                            self.push_screen(Screen::NowPlaying, host, ui.as_deref_mut());
                            return;
                        }
                        cur -= music.len();
                    }
                    if !is_start && !sfx.is_empty() && cur == 0 {
                        self.emit_click(host);
                        self.push_screen(
                            Screen::NsfSfx {
                                container_uri,
                                sel: 0,
                            },
                            host,
                            ui.as_deref_mut(),
                        );
                    }
                }
            }

            Screen::NsfSfx {
                container_uri,
                mut sel,
            } => {
                let (_, sfx, game_title) = Self::nsf_split_subtracks(host, &container_uri);
                if self.nav_list(pressed, &mut sel, sfx.len().max(1), host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::MENU) != 0 {
                    let _ = self.open_context_menu_for_top(host, ui.as_deref_mut());
                } else if (pressed & (btn::A | btn::START)) != 0 && sel < sfx.len() {
                    self.emit_click(host);
                    self.start_playback_from_source(&sfx, sel, 0, false, Some(game_title), host);
                    self.push_screen(Screen::NowPlaying, host, ui.as_deref_mut());
                }
            }

            Screen::ExtrasMenu { mut sel } => {
                if self.nav_list(pressed, &mut sel, 2, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::A) != 0 {
                    self.emit_click(host);
                    if sel == 0 {
                        self.push_screen(Screen::PluginsHub { sel: 0 }, host, ui.as_deref_mut());
                    } else {
                        self.push_screen(Screen::Downloads { sel: 0 }, host, ui.as_deref_mut());
                    }
                }
            }

            Screen::PluginsHub { mut sel } => {
                if self.nav_list(pressed, &mut sel, 5, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::A) != 0 {
                    self.emit_click(host);
                    if sel < 4 {
                        self.push_screen(
                            Screen::PluginCategory {
                                cat: sel as u8,
                                sel: 0,
                            },
                            host,
                            ui.as_deref_mut(),
                        );
                    } else {
                        let total = host.rescan_plugins();
                        let msg = if self.is_uk() {
                            format!("Плагіни оновлено ({total})")
                        } else {
                            format!("Plugins rescanned ({total})")
                        };
                        self.hud_toast("plg_scan", &msg, 1800, ui.as_deref_mut());
                    }
                }
            }

            Screen::PluginCategory { cat, mut sel } => {
                let entries = host.list_plugins_by_category(cat);
                if self.nav_list(
                    pressed,
                    &mut sel,
                    entries.len().max(1),
                    host,
                    ui.as_deref_mut(),
                ) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::A) != 0 {
                    if let Some(pl) = entries.get(sel) {
                        self.emit_click(host);
                        if pl.is_builtin_viz_demo {
                            self.viz_preset = 0;
                            self.viz_custom = false;
                            if let Some(v) = viz.as_deref_mut() {
                                v.set_preset(0);
                            }
                            self.viz_fade = 0.0;
                            self.push_screen(
                                Screen::VisualizerActive,
                                host,
                                ui.as_deref_mut(),
                            );
                        } else if host.uses_in_process_plugins() {
                            let ok = if pl.id == "text_viewer" {
                                host.wasm_plugin_launch_about(self.is_uk())
                            } else {
                                host.wasm_plugin_launch(&pl.id, None, self.is_uk())
                            };
                            if ok {
                                self.push_screen(
                                    Screen::PluginActive,
                                    host,
                                    ui.as_deref_mut(),
                                );
                            }
                        } else {
                            self.emit_modal(
                                HostModalRequest::LaunchNativePlugin {
                                    plugin_id: pl.id.clone(),
                                    open_path: None,
                                },
                                host,
                            );
                        }
                    }
                }
            }

            Screen::Downloads { mut sel } => {
                let (_, _, rows) = host.list_downloads();
                let count = if rows.is_empty() { 1 } else { rows.len() + 1 };
                if self.nav_list(pressed, &mut sel, count, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::MENU) != 0 {
                    let _ = self.open_context_menu_for_top(host, ui.as_deref_mut());
                } else if (pressed & btn::A) != 0 && !rows.is_empty() {
                    self.emit_click(host);
                    if sel < rows.len() {
                        self.push_screen(
                            Screen::DownloadContextMenu {
                                idx: sel,
                                title: rows[sel].title.clone(),
                                sel: 0,
                            },
                            host,
                            ui.as_deref_mut(),
                        );
                    } else {
                        host.clear_finished_downloads();
                        self.set_top_sel(0);
                        self.state_dirty = true;
                    }
                }
            }

            Screen::DownloadContextMenu { idx, mut sel, .. } => {
                if self.nav_list(pressed, &mut sel, 2, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::A) != 0 {
                    self.emit_click(host);
                    if sel == 0 {
                        host.cancel_download(idx);
                    } else {
                        host.clear_finished_downloads();
                    }
                    self.state_dirty = true;
                    self.pop_screen(host, ui.as_deref_mut());
                }
            }

            Screen::VideosList { mut sel } => {
                let movies = host.list_movies();
                if self.nav_list(
                    pressed,
                    &mut sel,
                    movies.len().max(1),
                    host,
                    ui.as_deref_mut(),
                ) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::A) != 0 {
                    if let Some(m) = movies.get(sel) {
                        self.emit_click(host);
                        let _ = host.video_start(&m.uri, &m.title);
                        self.push_screen(
                            Screen::VideoPlayer {
                                title: m.title.clone(),
                                uri: m.uri.clone(),
                            },
                            host,
                            ui.as_deref_mut(),
                        );
                    }
                }
            }

            Screen::TvShows { mut sel } => {
                let shows = host.list_tv_shows();
                if self.nav_list(
                    pressed,
                    &mut sel,
                    shows.len().max(1),
                    host,
                    ui.as_deref_mut(),
                ) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::A) != 0 {
                    if let Some(sh) = shows.get(sel) {
                        self.emit_click(host);
                        self.push_screen(
                            Screen::TvSeasons {
                                show_id: sh.id.clone(),
                                show_title: sh.title.clone(),
                                sel: 0,
                            },
                            host,
                            ui.as_deref_mut(),
                        );
                    }
                }
            }

            Screen::TvSeasons {
                show_id, mut sel, ..
            } => {
                let seasons = host.list_tv_seasons(&show_id);
                if self.nav_list(
                    pressed,
                    &mut sel,
                    seasons.len().max(1),
                    host,
                    ui.as_deref_mut(),
                ) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::A) != 0 {
                    if let Some(sn) = seasons.get(sel) {
                        self.emit_click(host);
                        self.push_screen(
                            Screen::TvEpisodes {
                                season_id: sn.id.clone(),
                                season_title: sn.title.clone(),
                                sel: 0,
                            },
                            host,
                            ui.as_deref_mut(),
                        );
                    }
                }
            }

            Screen::TvEpisodes {
                season_id, mut sel, ..
            } => {
                let eps = host.list_tv_episodes(&season_id);
                if self.nav_list(pressed, &mut sel, eps.len().max(1), host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::A) != 0 {
                    if let Some(ep) = eps.get(sel) {
                        self.emit_click(host);
                        let _ = host.video_start(&ep.uri, &ep.title);
                        self.push_screen(
                            Screen::VideoPlayer {
                                title: ep.title.clone(),
                                uri: ep.uri.clone(),
                            },
                            host,
                            ui.as_deref_mut(),
                        );
                    }
                }
            }

            Screen::VideoPlayer { .. } => {
                let st = host.video_poll_state(0.0);
                if (pressed & btn::B) != 0 {
                    self.emit_click(host);
                    host.video_stop();
                    self.pop_screen(host, ui.as_deref_mut());
                    return;
                }
                if (pressed & (btn::A | btn::START)) != 0 {
                    self.emit_click(host);
                    host.video_set_paused(!st.paused);
                } else if (pressed & btn::MENU) != 0 {
                    self.emit_click(host);
                    self.push_screen(
                        Screen::VideoContextMenu { sel: 0 },
                        host,
                        ui.as_deref_mut(),
                    );
                } else if (pressed & btn::X) != 0 {
                    self.emit_click(host);
                    host.video_set_aspect_stretch(!st.aspect_stretch);
                } else if (pressed & (btn::LEFT | btn::L2)) != 0 {
                    host.video_seek_ms(st.pos_ms.saturating_sub(10_000));
                } else if (pressed & (btn::RIGHT | btn::R2)) != 0 {
                    host.video_seek_ms((st.pos_ms + 10_000).min(st.dur_ms.max(10_000)));
                } else if (pressed & btn::UP) != 0 {
                    self.adjust_volume(2, host, ui.as_deref_mut());
                } else if (pressed & btn::DOWN) != 0 {
                    self.adjust_volume(-2, host, ui.as_deref_mut());
                }
                self.state_dirty = true;
            }

            Screen::VideoContextMenu { mut sel } => {
                if (pressed & btn::MENU) != 0 {
                    self.emit_click(host);
                    self.pop_screen(host, ui.as_deref_mut());
                    return;
                }
                if self.nav_list(pressed, &mut sel, 3, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & (btn::A | btn::LEFT | btn::RIGHT)) != 0 {
                    let dir = if (pressed & btn::LEFT) != 0 { -1 } else { 1 };
                    self.emit_click(host);
                    match sel {
                        0 => {
                            let st = host.video_poll_state(0.0);
                            host.video_set_aspect_stretch(!st.aspect_stretch);
                        }
                        1 => host.video_cycle_audio_track(dir),
                        _ => host.video_cycle_subtitle_track(dir),
                    }
                    self.state_dirty = true;
                }
            }

            Screen::TrackContextMenu {
                tracks,
                start_idx,
                is_container,
                context_subtitle,
                mut sel,
                ..
            } => {
                let actions = Self::track_context_actions(&tracks, start_idx, is_container);
                let row_count = actions.len().max(1);
                if self.nav_list(pressed, &mut sel, row_count, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::A) != 0 {
                    self.emit_click(host);
                    let Some(&act) = actions.get(sel) else {
                        return;
                    };
                    match act {
                        TrackCtxAction::Play => {
                            self.pop_screen(host, ui.as_deref_mut());
                            if !tracks.is_empty() {
                                let idx = start_idx.min(tracks.len() - 1);
                                let resume =
                                    host.get_resume_bookmark_ms(&tracks[idx].uri).unwrap_or(0);
                                self.start_playback_from_source(
                                    &tracks,
                                    idx,
                                    resume,
                                    false,
                                    context_subtitle,
                                    host,
                                );
                                self.push_screen(Screen::NowPlaying, host, ui.as_deref_mut());
                            }
                        }
                        TrackCtxAction::Shuffle => {
                            self.pop_screen(host, ui.as_deref_mut());
                            if !tracks.is_empty() {
                                let idx = if is_container {
                                    0
                                } else {
                                    start_idx.min(tracks.len() - 1)
                                };
                                self.start_playback_from_source(
                                    &tracks,
                                    idx,
                                    0,
                                    true,
                                    context_subtitle,
                                    host,
                                );
                                self.push_screen(Screen::NowPlaying, host, ui.as_deref_mut());
                            }
                        }
                        TrackCtxAction::PlayNext => {
                            let slice: Vec<TrackItem> = if is_container {
                                tracks
                            } else {
                                tracks.get(start_idx).cloned().into_iter().collect()
                            };
                            self.pop_screen(host, ui.as_deref_mut());
                            self.queue_play_next_slice(&slice, host, ui.as_deref_mut());
                        }
                        TrackCtxAction::AddToQueue => {
                            let slice: Vec<TrackItem> = if is_container {
                                tracks
                            } else {
                                tracks.get(start_idx).cloned().into_iter().collect()
                            };
                            self.pop_screen(host, ui.as_deref_mut());
                            self.queue_add_slice(&slice, host, ui.as_deref_mut());
                        }
                        TrackCtxAction::AddToPlaylist => {
                            let picked: Vec<TrackItem> = if is_container {
                                tracks
                            } else {
                                tracks.get(start_idx).cloned().into_iter().collect()
                            };
                            self.pop_screen(host, ui.as_deref_mut());
                            if !picked.is_empty() {
                                self.push_screen(
                                    Screen::AddToPlaylistPicker {
                                        tracks: picked,
                                        sel: 0,
                                    },
                                    host,
                                    ui.as_deref_mut(),
                                );
                            }
                        }
                        TrackCtxAction::DownloadOffline => {
                            let slice: Vec<TrackItem> = if is_container {
                                tracks
                            } else {
                                tracks.get(start_idx).cloned().into_iter().collect()
                            };
                            self.pop_screen(host, ui.as_deref_mut());
                            self.enqueue_offline_batch_with_toast(
                                &slice,
                                host,
                                ui.as_deref_mut(),
                            );
                        }
                        TrackCtxAction::RemoveOfflineCopy => {
                            let slice: Vec<TrackItem> = if is_container {
                                tracks
                            } else {
                                tracks.get(start_idx).cloned().into_iter().collect()
                            };
                            self.pop_screen(host, ui.as_deref_mut());
                            self.remove_offline_copies_with_toast(
                                &slice,
                                host,
                                ui.as_deref_mut(),
                            );
                        }
                        TrackCtxAction::NowPlaying => {
                            self.pop_screen(host, ui.as_deref_mut());
                            self.push_screen(Screen::NowPlaying, host, ui.as_deref_mut());
                        }
                    }
                }
            }

            Screen::EmptySection { .. } => {
                if (pressed & btn::B) != 0 {
                    self.emit_click(host);
                    self.pop_screen(host, ui.as_deref_mut());
                }
            }

            Screen::Artists { mut sel } => {
                let artists = host.library_artists();
                if self.nav_list(
                    pressed,
                    &mut sel,
                    artists.len().max(1),
                    host,
                    ui.as_deref_mut(),
                ) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::MENU) != 0 {
                    let _ = self.open_context_menu_for_top(host, ui.as_deref_mut());
                } else if (pressed & btn::A) != 0 {
                    if let Some(artist) = artists.get(sel).cloned() {
                        self.emit_click(host);
                        self.push_screen(
                            Screen::ArtistAlbums { artist, sel: 0 },
                            host,
                            ui.as_deref_mut(),
                        );
                    }
                }
            }

            Screen::ArtistAlbums { artist, mut sel } => {
                let albums = host.library_artist_albums(&artist);
                let row_count = 1 + albums.len();
                if self.nav_list(pressed, &mut sel, row_count, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::MENU) != 0 {
                    let _ = self.open_context_menu_for_top(host, ui.as_deref_mut());
                } else if (pressed & btn::A) != 0 {
                    self.emit_click(host);
                    if sel == 0 {
                        self.push_screen(
                            Screen::ArtistSongs { artist, sel: 0 },
                            host,
                            ui.as_deref_mut(),
                        );
                    } else if let Some(alb) = albums.get(sel - 1) {
                        self.push_screen(
                            Screen::AlbumSongs {
                                artist: Some(artist),
                                album: alb.title.clone(),
                                sel: 0,
                            },
                            host,
                            ui.as_deref_mut(),
                        );
                    }
                }
            }

            Screen::ArtistSongs { artist, mut sel } => {
                let songs = host.library_songs(&LibrarySongFilter {
                    artist: Some(artist.clone()),
                    ..Default::default()
                });
                if self.nav_list(pressed, &mut sel, songs.len().max(1), host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::MENU) != 0 {
                    let _ = self.open_context_menu_for_top(host, ui.as_deref_mut());
                } else if (pressed & btn::A) != 0 && sel < songs.len() {
                    self.emit_click(host);
                    self.start_playback_from_source(&songs, sel, 0, false, Some(artist), host);
                    self.push_screen(Screen::NowPlaying, host, ui.as_deref_mut());
                }
            }

            Screen::Albums { mut sel } => {
                let albums = host.library_albums(None);
                if self.nav_list(
                    pressed,
                    &mut sel,
                    albums.len().max(1),
                    host,
                    ui.as_deref_mut(),
                ) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::MENU) != 0 {
                    let _ = self.open_context_menu_for_top(host, ui.as_deref_mut());
                } else if (pressed & btn::A) != 0 {
                    if let Some(album) = albums.get(sel).cloned() {
                        self.emit_click(host);
                        self.push_screen(
                            Screen::AlbumSongs {
                                artist: None,
                                album,
                                sel: 0,
                            },
                            host,
                            ui.as_deref_mut(),
                        );
                    }
                }
            }

            Screen::AlbumSongs {
                artist,
                album,
                mut sel,
            } => {
                let songs = host.library_songs(&LibrarySongFilter {
                    artist,
                    album: Some(album.clone()),
                    ..Default::default()
                });
                if self.nav_list(pressed, &mut sel, songs.len().max(1), host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::MENU) != 0 {
                    let _ = self.open_context_menu_for_top(host, ui.as_deref_mut());
                } else if (pressed & btn::A) != 0 && sel < songs.len() {
                    self.emit_click(host);
                    let disp = if album.is_empty() {
                        self.ts(StrKey::UnknownAlbum).to_string()
                    } else {
                        album
                    };
                    self.start_playback_from_source(&songs, sel, 0, false, Some(disp), host);
                    self.push_screen(Screen::NowPlaying, host, ui.as_deref_mut());
                }
            }

            Screen::Genres { mut sel } => {
                let genres = host.library_genres();
                if self.nav_list(
                    pressed,
                    &mut sel,
                    genres.len().max(1),
                    host,
                    ui.as_deref_mut(),
                ) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::MENU) != 0 {
                    let _ = self.open_context_menu_for_top(host, ui.as_deref_mut());
                } else if (pressed & btn::A) != 0 {
                    if let Some(genre) = genres.get(sel).cloned() {
                        self.emit_click(host);
                        self.push_screen(
                            Screen::GenreSongs { genre, sel: 0 },
                            host,
                            ui.as_deref_mut(),
                        );
                    }
                }
            }

            Screen::GenreSongs { genre, mut sel } => {
                let songs = host.library_songs(&LibrarySongFilter {
                    genre: Some(genre.clone()),
                    ..Default::default()
                });
                if self.nav_list(pressed, &mut sel, songs.len().max(1), host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::MENU) != 0 {
                    let _ = self.open_context_menu_for_top(host, ui.as_deref_mut());
                } else if (pressed & btn::A) != 0 && sel < songs.len() {
                    self.emit_click(host);
                    self.start_playback_from_source(&songs, sel, 0, false, Some(genre), host);
                    self.push_screen(Screen::NowPlaying, host, ui.as_deref_mut());
                }
            }

            Screen::AllSongs { mut sel } => {
                let songs = host.library_songs(&LibrarySongFilter::default());
                if self.nav_list(pressed, &mut sel, songs.len().max(1), host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::MENU) != 0 {
                    let _ = self.open_context_menu_for_top(host, ui.as_deref_mut());
                } else if (pressed & btn::A) != 0 && sel < songs.len() {
                    self.emit_click(host);
                    let ctx = Some(self.ts(StrKey::AllSongs).to_string());
                    self.start_playback_from_source(&songs, sel, 0, false, ctx, host);
                    self.push_screen(Screen::NowPlaying, host, ui.as_deref_mut());
                }
            }

            Screen::Podcasts { mut sel } => {
                let items = host.podcasts_list();
                if self.nav_list(pressed, &mut sel, items.len().max(1), host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::MENU) != 0 {
                    let _ = self.open_context_menu_for_top(host, ui.as_deref_mut());
                } else if (pressed & btn::A) != 0 && sel < items.len() {
                    self.emit_click(host);
                    let resume = host.get_resume_bookmark_ms(&items[sel].uri).unwrap_or(0);
                    let ctx = Some(self.ts(StrKey::Podcasts).to_string());
                    self.start_playback_from_source(&items, sel, resume, false, ctx, host);
                    self.push_screen(Screen::NowPlaying, host, ui.as_deref_mut());
                }
            }

            Screen::Audiobooks { mut sel } => {
                let items = host.audiobooks_list();
                if self.nav_list(pressed, &mut sel, items.len().max(1), host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::MENU) != 0 {
                    let _ = self.open_context_menu_for_top(host, ui.as_deref_mut());
                } else if (pressed & btn::A) != 0 && sel < items.len() {
                    self.emit_click(host);
                    let resume = host.get_resume_bookmark_ms(&items[sel].uri).unwrap_or(0);
                    let ctx = Some(self.ts(StrKey::Audiobooks).to_string());
                    self.start_playback_from_source(&items, sel, resume, false, ctx, host);
                    self.push_screen(Screen::NowPlaying, host, ui.as_deref_mut());
                }
            }

            Screen::Playlists { mut sel } => {
                let pls = host.list_playlists();
                let count = 2 + pls.len(); // `Queue` + `+ Add Playlist` + user playlists
                if self.nav_list(pressed, &mut sel, count, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::MENU) != 0 {
                    let _ = self.open_context_menu_for_top(host, ui.as_deref_mut());
                } else if (pressed & btn::A) != 0 {
                    self.emit_click(host);
                    if sel == 0 {
                        let q_sel = self.queue.current_index();
                        self.push_screen(Screen::Queue { sel: q_sel }, host, ui.as_deref_mut());
                    } else if sel == 1 {
                        let init_lang = if self.is_uk() {
                            KbdLang::Uk
                        } else {
                            KbdLang::En
                        };
                        self.push_screen(
                            Screen::Keyboard {
                                target: KbdTarget::NewPlaylistName,
                                text: String::new(),
                                row: 1,
                                col: 0,
                                caps: false,
                                sym_mode: false,
                                allow_symbols: true,
                                kbd_lang: init_lang,
                            },
                            host,
                            ui.as_deref_mut(),
                        );
                    } else if let Some(pl) = pls.get(sel - 2) {
                        self.push_screen(
                            Screen::PlaylistTracks {
                                playlist_id: pl.id.clone(),
                                title: pl.name.clone(),
                                is_remote: pl.is_remote,
                                sel: 0,
                            },
                            host,
                            ui.as_deref_mut(),
                        );
                    }
                }
            }

            Screen::Queue { mut sel } => {
                let len = self.queue.len();
                if self.nav_list(pressed, &mut sel, len.max(1), host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::MENU) != 0 {
                    let _ = self.open_context_menu_for_top(host, ui.as_deref_mut());
                } else if (pressed & btn::A) != 0 && sel < len {
                    self.emit_click(host);
                    self.jump_in_queue(sel, host);
                }
            }

            Screen::QueueContextMenu {
                target_idx,
                mut sel,
            } => {
                let actions = self.queue_context_actions(target_idx);
                if actions.is_empty() {
                    self.pop_screen(host, ui.as_deref_mut());
                    return;
                }
                if self.nav_list(pressed, &mut sel, actions.len(), host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::A) != 0 {
                    self.emit_click(host);
                    let Some(&act) = actions.get(sel) else {
                        return;
                    };
                    match act {
                        QueueCtxAction::PlayNow => {
                            self.pop_screen(host, ui.as_deref_mut());
                            self.set_top_sel(target_idx);
                            self.jump_in_queue(target_idx, host);
                        }
                        QueueCtxAction::PlayNext => {
                            if self.queue.move_to_play_next(target_idx) {
                                let ordered = self.queue.to_track_items();
                                let cur = self.queue.current_index();
                                host.sync_queue_state(
                                    &ordered,
                                    cur,
                                    self.queue.context().to_saved_label().as_deref(),
                                    true,
                                );
                                self.last_telemetry.queue_index = cur;
                                self.last_telemetry.queue_len = ordered.len();
                                let new_focus = (cur + 1).min(ordered.len().saturating_sub(1));
                                self.pop_screen(host, ui.as_deref_mut());
                                self.set_top_sel(new_focus);
                                let msg = self.ts(StrKey::PlayingNext);
                                self.hud_toast("play_next", msg, 1600, ui.as_deref_mut());
                                self.state_dirty = true;
                            } else {
                                self.pop_screen(host, ui.as_deref_mut());
                            }
                        }
                        QueueCtxAction::RemoveFromQueue => {
                            let outcome = self.queue.remove_at(target_idx);
                            self.pop_screen(host, ui.as_deref_mut());
                            if let Some(Screen::Queue { sel: qsel }) = self.stack.last_mut() {
                                let rem_len = self.queue.len();
                                if *qsel >= rem_len {
                                    *qsel = rem_len.saturating_sub(1);
                                }
                            }
                            match outcome {
                                QueueRemoveOutcome::NoOp => {}
                                QueueRemoveOutcome::EmptiedStop => {
                                    self.clear_playback_queue(host);
                                }
                                QueueRemoveOutcome::RemovedLastActiveStop => {
                                    host.stop();
                                    let ordered = self.queue.to_track_items();
                                    let cur = self.queue.current_index();
                                    host.sync_queue_state(
                                        &ordered,
                                        cur,
                                        self.queue.context().to_saved_label().as_deref(),
                                        true,
                                    );
                                    self.audio_playing = false;
                                    self.has_resumable = !ordered.is_empty();
                                    self.play_mode = PlayMode::Stop;
                                    self.pos_ms = 0;
                                    self.last_telemetry.playing = false;
                                    self.last_telemetry.paused = false;
                                    self.last_telemetry.queue_index = cur;
                                    self.last_telemetry.queue_len = ordered.len();
                                }
                                QueueRemoveOutcome::AdvanceToNewCurrent { new_index } => {
                                    let ordered = self.queue.to_track_items();
                                    host.play_queue(&ordered, new_index, 0);
                                    host.sync_queue_state(
                                        &ordered,
                                        new_index,
                                        self.queue.context().to_saved_label().as_deref(),
                                        false,
                                    );
                                    self.audio_playing = true;
                                    self.has_resumable = true;
                                    self.play_mode = PlayMode::Play;
                                    self.pos_ms = 0;
                                    self.dur_ms = ordered[new_index].duration_ms;
                                    self.last_telemetry.playing = true;
                                    self.last_telemetry.paused = false;
                                    self.last_telemetry.current_uri =
                                        ordered[new_index].uri.clone();
                                    self.last_telemetry.title = ordered[new_index].title.clone();
                                    self.last_telemetry.queue_index = new_index;
                                    self.last_telemetry.queue_len = ordered.len();
                                }
                                QueueRemoveOutcome::SyncKeepPlaying {
                                    invalidate_lookahead,
                                } => {
                                    let ordered = self.queue.to_track_items();
                                    let cur = self.queue.current_index();
                                    host.sync_queue_state(
                                        &ordered,
                                        cur,
                                        self.queue.context().to_saved_label().as_deref(),
                                        invalidate_lookahead,
                                    );
                                    self.last_telemetry.queue_index = cur;
                                    self.last_telemetry.queue_len = ordered.len();
                                }
                            }
                            self.state_dirty = true;
                        }
                        QueueCtxAction::ClearUpcoming => {
                            let removed = self.queue.clear_upcoming();
                            self.pop_screen(host, ui.as_deref_mut());
                            if removed > 0 {
                                let ordered = self.queue.to_track_items();
                                let cur = self.queue.current_index();
                                host.sync_queue_state(
                                    &ordered,
                                    cur,
                                    self.queue.context().to_saved_label().as_deref(),
                                    true,
                                );
                                self.last_telemetry.queue_index = cur;
                                self.last_telemetry.queue_len = ordered.len();
                                if let Some(Screen::Queue { sel: qsel }) = self.stack.last_mut() {
                                    if *qsel >= ordered.len() {
                                        *qsel = ordered.len().saturating_sub(1);
                                    }
                                }
                            }
                            self.state_dirty = true;
                        }
                        QueueCtxAction::ClearQueue => {
                            self.pop_screen(host, ui.as_deref_mut());
                            self.clear_playback_queue(host);
                            self.set_top_sel(0);
                        }
                        QueueCtxAction::SaveAsPlaylist => {
                            self.pop_screen(host, ui.as_deref_mut());
                            self.open_save_queue_as_playlist_keyboard(host, ui.as_deref_mut());
                        }
                    }
                }
            }

            Screen::PlaylistTracks {
                playlist_id,
                title,
                mut sel,
                ..
            } => {
                let tracks = host.playlist_tracks(&playlist_id);
                if self.nav_list(
                    pressed,
                    &mut sel,
                    tracks.len().max(1),
                    host,
                    ui.as_deref_mut(),
                ) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::MENU) != 0 {
                    let _ = self.open_context_menu_for_top(host, ui.as_deref_mut());
                } else if (pressed & btn::A) != 0 && sel < tracks.len() {
                    self.emit_click(host);
                    self.start_playback_from_source(&tracks, sel, 0, false, Some(title), host);
                    self.push_screen(Screen::NowPlaying, host, ui.as_deref_mut());
                }
            }

            Screen::PlaylistContextMenu {
                playlist_id,
                title,
                is_remote,
                mut sel,
            } => {
                let tracks = host.playlist_tracks(&playlist_id);
                let actions = Self::playlist_context_actions(&tracks, is_remote);
                let row_count = actions.len().max(1);
                if self.nav_list(pressed, &mut sel, row_count, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::A) != 0 {
                    self.emit_click(host);
                    let Some(&act) = actions.get(sel) else {
                        return;
                    };
                    let ctx_lbl = title.clone();
                    match act {
                        PlaylistCtxAction::Play => {
                            self.pop_screen(host, ui.as_deref_mut());
                            if !tracks.is_empty() {
                                self.start_playback_from_source(
                                    &tracks,
                                    0,
                                    0,
                                    false,
                                    Some(ctx_lbl),
                                    host,
                                );
                                self.push_screen(Screen::NowPlaying, host, ui.as_deref_mut());
                            }
                        }
                        PlaylistCtxAction::Shuffle => {
                            self.pop_screen(host, ui.as_deref_mut());
                            if !tracks.is_empty() {
                                self.start_playback_from_source(
                                    &tracks,
                                    0,
                                    0,
                                    true,
                                    Some(ctx_lbl),
                                    host,
                                );
                                self.push_screen(Screen::NowPlaying, host, ui.as_deref_mut());
                            }
                        }
                        PlaylistCtxAction::PlayNext => {
                            self.pop_screen(host, ui.as_deref_mut());
                            self.queue_play_next_slice(&tracks, host, ui.as_deref_mut());
                        }
                        PlaylistCtxAction::AddToQueue => {
                            self.pop_screen(host, ui.as_deref_mut());
                            self.queue_add_slice(&tracks, host, ui.as_deref_mut());
                        }
                        PlaylistCtxAction::DownloadOffline => {
                            self.pop_screen(host, ui.as_deref_mut());
                            self.enqueue_offline_batch_with_toast(
                                &tracks,
                                host,
                                ui.as_deref_mut(),
                            );
                        }
                        PlaylistCtxAction::RemoveOfflineCopy => {
                            self.pop_screen(host, ui.as_deref_mut());
                            self.remove_offline_copies_with_toast(
                                &tracks,
                                host,
                                ui.as_deref_mut(),
                            );
                        }
                        PlaylistCtxAction::Rename => {
                            let init_lang = if self.is_uk() {
                                KbdLang::Uk
                            } else {
                                KbdLang::En
                            };
                            self.push_screen(
                                Screen::Keyboard {
                                    target: KbdTarget::RenamePlaylist { playlist_id },
                                    text: title,
                                    row: 1,
                                    col: 0,
                                    caps: false,
                                    sym_mode: false,
                                    allow_symbols: true,
                                    kbd_lang: init_lang,
                                },
                                host,
                                ui.as_deref_mut(),
                            );
                        }
                        PlaylistCtxAction::Delete => {
                            let q = self.ts(StrKey::DeletePlaylistConfirm);
                            self.spawn_confirm(
                                q,
                                &title,
                                PendingConfirm::DeletePlaylist { playlist_id },
                                ui.as_deref_mut(),
                            );
                        }
                    }
                }
            }

            Screen::PlaylistTrackContextMenu {
                playlist_id,
                playlist_title,
                is_remote,
                track_idx,
                track,
                mut sel,
            } => {
                let actions = Self::playlist_track_context_actions(&track, is_remote);
                let row_count = actions.len().max(1);
                if self.nav_list(pressed, &mut sel, row_count, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::A) != 0 {
                    self.emit_click(host);
                    let Some(&act) = actions.get(sel) else {
                        return;
                    };
                    match act {
                        PlaylistTrackCtxAction::Play => {
                            self.pop_screen(host, ui.as_deref_mut());
                            let tracks = host.playlist_tracks(&playlist_id);
                            if !tracks.is_empty() {
                                self.start_playback_from_source(
                                    &tracks,
                                    track_idx.min(tracks.len() - 1),
                                    0,
                                    false,
                                    Some(playlist_title),
                                    host,
                                );
                                self.push_screen(Screen::NowPlaying, host, ui.as_deref_mut());
                            }
                        }
                        PlaylistTrackCtxAction::PlayNext => {
                            self.pop_screen(host, ui.as_deref_mut());
                            self.queue_play_next_slice(&[track], host, ui.as_deref_mut());
                        }
                        PlaylistTrackCtxAction::AddToQueue => {
                            self.pop_screen(host, ui.as_deref_mut());
                            self.queue_add_slice(&[track], host, ui.as_deref_mut());
                        }
                        PlaylistTrackCtxAction::AddToPlaylist => {
                            self.pop_screen(host, ui.as_deref_mut());
                            self.push_screen(
                                Screen::AddToPlaylistPicker {
                                    tracks: vec![track],
                                    sel: 0,
                                },
                                host,
                                ui.as_deref_mut(),
                            );
                        }
                        PlaylistTrackCtxAction::DownloadOffline => {
                            self.pop_screen(host, ui.as_deref_mut());
                            self.enqueue_offline_batch_with_toast(
                                &[track],
                                host,
                                ui.as_deref_mut(),
                            );
                        }
                        PlaylistTrackCtxAction::RemoveOfflineCopy => {
                            self.pop_screen(host, ui.as_deref_mut());
                            self.remove_offline_copies_with_toast(
                                &[track],
                                host,
                                ui.as_deref_mut(),
                            );
                        }
                        PlaylistTrackCtxAction::RemoveFromPlaylist => {
                            let _ = host.remove_track_from_playlist(&playlist_id, track_idx);
                            self.pop_screen(host, ui.as_deref_mut());
                            if let Some(Screen::PlaylistTracks { sel: psel, .. }) =
                                self.stack.last_mut()
                            {
                                let len = host.playlist_tracks(&playlist_id).len();
                                if *psel >= len && len > 0 {
                                    *psel = len - 1;
                                }
                            }
                            self.state_dirty = true;
                        }
                    }
                }
            }

            Screen::AddToPlaylistPicker { tracks, mut sel } => {
                let pls: Vec<_> = host
                    .list_playlists()
                    .into_iter()
                    .filter(|p| !p.is_remote)
                    .collect();
                let count = pls.len() + 1;
                if self.nav_list(pressed, &mut sel, count, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::A) != 0 {
                    self.emit_click(host);
                    if let Some(pl) = pls.get(sel) {
                        for t in &tracks {
                            let _ = host.add_track_to_playlist(&pl.id, t);
                        }
                        let msg = self.ts(StrKey::AddedToPlaylist);
                        self.hud_toast("added_playlist", msg, 1800, ui.as_deref_mut());
                        self.state_dirty = true;
                        self.pop_screen(host, ui.as_deref_mut());
                    } else {
                        let init_lang = if self.is_uk() {
                            KbdLang::Uk
                        } else {
                            KbdLang::En
                        };
                        self.push_screen(
                            Screen::Keyboard {
                                target: KbdTarget::NewPlaylistName,
                                text: String::new(),
                                row: 1,
                                col: 0,
                                caps: false,
                                sym_mode: false,
                                allow_symbols: true,
                                kbd_lang: init_lang,
                            },
                            host,
                            ui.as_deref_mut(),
                        );
                    }
                }
            }

            Screen::NowPlaying => {
                if (pressed & btn::B) != 0 {
                    self.emit_click(host);
                    self.pop_screen(host, ui.as_deref_mut());
                } else if (pressed & btn::A) != 0 {
                    self.emit_click(host);
                    self.toggle_play_pause(host);
                } else if (pressed & btn::X) != 0 {
                    self.emit_click(host);
                    self.settings.alt_now_playing = !self.settings.alt_now_playing;
                    self.persist_settings(host);
                } else if (pressed & btn::Y) != 0 {
                    self.emit_click(host);
                    self.viz_custom = false;
                    if let Some(v) = viz.as_deref_mut() {
                        v.set_preset(self.viz_preset);
                    }
                    self.viz_fade = 0.0;
                    self.push_screen(Screen::VisualizerActive, host, ui.as_deref_mut());
                } else if (pressed & btn::MENU) != 0 {
                    self.emit_click(host);
                    self.push_screen(
                        Screen::NowPlayingContext { sel: 0 },
                        host,
                        ui.as_deref_mut(),
                    );
                } else if (pressed & btn::R1) != 0 {
                    self.emit_click(host);
                    self.skip_next_or_chapter(host);
                } else if (pressed & btn::L1) != 0 {
                    self.emit_click(host);
                    self.skip_prev_or_chapter(false, host);
                } else if (pressed & btn::R2) != 0 {
                    let target = (self.pos_ms + 15_000).min(self.dur_ms);
                    self.commit_seek_ms(target, host);
                } else if (pressed & btn::L2) != 0 {
                    let target = self.pos_ms.saturating_sub(15_000);
                    self.commit_seek_ms(target, host);
                } else if (pressed & btn::UP) != 0 {
                    self.adjust_volume(2, host, ui.as_deref_mut());
                } else if (pressed & btn::DOWN) != 0 {
                    self.adjust_volume(-2, host, ui.as_deref_mut());
                }
            }

            Screen::NowPlayingContext { mut sel } => {
                let actions = self.now_playing_context_actions(host);
                let row_count = actions.len().max(1);
                if self.nav_list(pressed, &mut sel, row_count, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & (btn::A | btn::LEFT | btn::RIGHT)) != 0 {
                    let left = (pressed & btn::LEFT) != 0;
                    let is_dir = (pressed & (btn::LEFT | btn::RIGHT)) != 0;
                    self.emit_click(host);
                    if let Some(&act) = actions.get(sel) {
                        match act {
                            NpCtxAction::Queue => {
                                if !is_dir {
                                    let q_sel = self.queue.current_index();
                                    self.pop_screen(host, ui.as_deref_mut());
                                    self.push_screen(
                                        Screen::Queue { sel: q_sel },
                                        host,
                                        ui.as_deref_mut(),
                                    );
                                }
                            }
                            NpCtxAction::AddToPlaylist => {
                                if !is_dir {
                                    if let Some(trk) = self
                                        .queue
                                        .current_entry()
                                        .map(|e| e.to_track_item())
                                        .or_else(|| self.current_playing_track_item())
                                    {
                                        self.pop_screen(host, ui.as_deref_mut());
                                        self.push_screen(
                                            Screen::AddToPlaylistPicker {
                                                tracks: vec![trk],
                                                sel: 0,
                                            },
                                            host,
                                            ui.as_deref_mut(),
                                        );
                                    }
                                }
                            }
                            NpCtxAction::NsfChannels => {
                                if !is_dir {
                                    self.pop_screen(host, ui.as_deref_mut());
                                    self.push_screen(
                                        Screen::NsfChannels { sel: 0 },
                                        host,
                                        ui.as_deref_mut(),
                                    );
                                }
                            }
                            NpCtxAction::NsfEndlessLoop => {
                                host.set_nsf_endless_loop(!host.get_nsf_endless_loop());
                                self.state_dirty = true;
                            }
                            NpCtxAction::SoundFont => {
                                if !is_dir {
                                    let sfs = host.list_soundfonts();
                                    let active_idx =
                                        sfs.iter().position(|s| s.active).unwrap_or(0);
                                    self.pop_screen(host, ui.as_deref_mut());
                                    self.push_screen(
                                        Screen::SoundFontPicker { sel: active_idx },
                                        host,
                                        ui.as_deref_mut(),
                                    );
                                }
                            }
                            NpCtxAction::Effects => {
                                if !is_dir {
                                    self.pop_screen(host, ui.as_deref_mut());
                                    self.push_screen(
                                        Screen::EffectsMenu { sel: 0 },
                                        host,
                                        ui.as_deref_mut(),
                                    );
                                }
                            }
                            NpCtxAction::Shuffle => {
                                let next_shuf = !self.queue.is_shuffled();
                                let seed = self.clock_ms.wrapping_add(self.pos_ms as u64);
                                if self.queue.set_shuffle(next_shuf, seed) {
                                    let ordered = self.queue.to_track_items();
                                    let cur = self.queue.current_index();
                                    host.sync_queue_state(
                                        &ordered,
                                        cur,
                                        self.queue.context().to_saved_label().as_deref(),
                                        true,
                                    );
                                    self.last_telemetry.queue_index = cur;
                                    self.last_telemetry.queue_len = ordered.len();
                                }
                                self.state_dirty = true;
                            }
                            NpCtxAction::Repeat => {
                                let n = REPEAT_MODES_EN.len();
                                let cur = (self.settings.repeat_mode as usize) % n;
                                let next = if left {
                                    (cur + n - 1) % n
                                } else {
                                    (cur + 1) % n
                                };
                                self.settings.repeat_mode = next as u8;
                                host.apply_dsp(&self.settings);
                                self.persist_settings(host);
                            }
                            NpCtxAction::SleepTimer => {
                                let n = SLEEP_TIMERS.len();
                                self.sleep_idx = if left {
                                    (self.sleep_idx + n - 1) % n
                                } else {
                                    (self.sleep_idx + 1) % n
                                };
                                let (lbl, mins) = SLEEP_TIMERS[self.sleep_idx];
                                self.settings.sleeptimer_duration_min =
                                    if mins == 0 { 30 } else { mins };
                                host.arm_sleep_timer_min(mins);
                                let val_lbl = if mins == 0 { self.ts(StrKey::Off) } else { lbl };
                                let msg = format!("{}: {}", self.ts(StrKey::SleepTimer), val_lbl);
                                self.hud_toast("sleep_timer", &msg, 1800, ui.as_deref_mut());
                                self.state_dirty = true;
                            }
                        }
                    }
                }
            }

            Screen::ChaptersList { mut sel } => {
                let chapters = host.current_chapters().to_vec();
                if chapters.is_empty() {
                    self.pop_screen(host, ui.as_deref_mut());
                    return;
                }
                if self.nav_list(pressed, &mut sel, chapters.len(), host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::A) != 0 {
                    if let Some(ch) = chapters.get(sel) {
                        self.emit_click(host);
                        let target = (ch.start_ms as u32).min(self.dur_ms);
                        self.commit_seek_ms(target, host);
                        self.pop_screen(host, ui.as_deref_mut());
                    }
                }
            }

            Screen::SoundFontPicker { mut sel } => {
                let sfs = host.list_soundfonts();
                if self.nav_list(pressed, &mut sel, sfs.len().max(1), host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::A) != 0 {
                    if let Some(sf) = sfs.get(sel) {
                        self.emit_click(host);
                        match host.apply_soundfont(sf.path.as_deref()) {
                            Ok(()) => {
                                let msg = self.ts(StrKey::SoundFontApplied);
                                self.hud_toast("sf2_ok", msg, 1800, ui.as_deref_mut());
                                self.pop_screen(host, ui.as_deref_mut());
                            }
                            Err(err) => {
                                self.hud_toast("sf2_err", &err, 2200, ui.as_deref_mut());
                            }
                        }
                    }
                }
            }

            Screen::NsfChannels { mut sel } => {
                let Some(cflags) = self.active_nsf_chip_flags_for_ui(host) else {
                    self.pop_screen(host, ui.as_deref_mut());
                    return;
                };
                let ch_count = cflags.channel_descriptors().len();
                let total_rows = ch_count + 1;
                if (pressed & btn::B) != 0 {
                    self.emit_click(host);
                    self.pop_screen(host, ui.as_deref_mut());
                } else if (pressed & btn::X) != 0 {
                    host.set_nsf_mute_mask(0);
                    self.emit_click(host);
                    self.state_dirty = true;
                } else if (pressed & btn::MENU) != 0 {
                    if sel < ch_count {
                        Self::solo_or_restore_nsf_channel(host, cflags, sel);
                        self.emit_click(host);
                        self.state_dirty = true;
                    }
                } else if (pressed & btn::UP) != 0 {
                    sel = (sel + total_rows - 1) % total_rows;
                    self.emit_click(host);
                    self.set_top_sel(sel);
                } else if (pressed & btn::DOWN) != 0 {
                    sel = (sel + 1) % total_rows;
                    self.emit_click(host);
                    self.set_top_sel(sel);
                } else if (pressed & (btn::A | btn::LEFT | btn::RIGHT)) != 0 {
                    let is_dir = (pressed & (btn::LEFT | btn::RIGHT)) != 0;
                    if !is_dir || sel < ch_count {
                        Self::toggle_nsf_channel_row(host, cflags, sel);
                        self.emit_click(host);
                        self.state_dirty = true;
                    }
                }
            }

            Screen::SettingsMenu { mut sel } => {
                let has_minimize = host.is_linux_brick();
                let row_count = if has_minimize { 10 } else { 9 };
                if self.nav_list(pressed, &mut sel, row_count, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & (btn::A | btn::LEFT | btn::RIGHT)) != 0 {
                    let is_dir = (pressed & (btn::LEFT | btn::RIGHT)) != 0;
                    self.emit_click(host);
                    match sel {
                        0 if !is_dir => {
                            self.push_screen(Screen::DisplayMenu { sel: 0 }, host, ui.as_deref_mut())
                        }
                        1 if !is_dir => {
                            self.push_screen(Screen::SoundMenu { sel: 0 }, host, ui.as_deref_mut())
                        }
                        2 if !is_dir => {
                            self.push_screen(Screen::SourcesMenu { sel: 0 }, host, ui.as_deref_mut())
                        }
                        3 if !is_dir => self.push_screen(
                            Screen::AccountsMenu { sel: 0 },
                            host,
                            ui.as_deref_mut(),
                        ),
                        4 if !is_dir => {
                            self.push_screen(Screen::LibraryMenu { sel: 0 }, host, ui.as_deref_mut())
                        }
                        5 if !is_dir => self.push_screen(
                            Screen::VisualizersMenu { sel: 0 },
                            host,
                            ui.as_deref_mut(),
                        ),
                        6 if !is_dir => {
                            self.push_screen(Screen::PowerMenu { sel: 0 }, host, ui.as_deref_mut())
                        }
                        7 if !is_dir => {
                            if host.uses_in_process_plugins() {
                                if host.wasm_plugin_launch_about(self.is_uk()) {
                                    self.push_screen(
                                        Screen::PluginActive,
                                        host,
                                        ui.as_deref_mut(),
                                    );
                                }
                            } else {
                                self.emit_modal(
                                    HostModalRequest::OpenFileWithViewer {
                                        file_path: "/tmp/uipod/about.txt".to_string(),
                                    },
                                    host,
                                );
                            }
                        }
                        8 if has_minimize && !is_dir => {
                            self.emit_modal(HostModalRequest::MinimizeToBackground, host);
                        }
                        _ if !is_dir => {
                            if host.is_native_device() {
                                self.emit_modal(
                                    HostModalRequest::QuitApp { poweroff: false },
                                    host,
                                );
                            } else {
                                self.pop_screen(host, ui.as_deref_mut());
                            }
                        }
                        _ => {}
                    }
                }
            }

            Screen::DisplayMenu { mut sel } => {
                if self.nav_list(pressed, &mut sel, 9, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & (btn::A | btn::LEFT | btn::RIGHT)) != 0 {
                    let left = (pressed & btn::LEFT) != 0;
                    let is_dir = (pressed & (btn::LEFT | btn::RIGHT)) != 0;
                    self.emit_click(host);
                    match sel {
                        0 => {
                            if is_dir {
                                let cur = self.settings.theme_idx.unwrap_or(0);
                                let next = if left {
                                    cur.saturating_sub(1)
                                } else {
                                    (cur + 1).min(THEME_PRESETS.len() - 1)
                                };
                                self.set_theme_preset(next, host);
                            } else {
                                self.push_screen(
                                    Screen::ThemeList {
                                        sel: self.settings.theme_idx.unwrap_or(0),
                                    },
                                    host,
                                    ui.as_deref_mut(),
                                );
                            }
                        }
                        1 if !is_dir => self.push_screen(
                            Screen::CustomizeThemeMenu { sel: 0 },
                            host,
                            ui.as_deref_mut(),
                        ),
                        2 => {
                            let d = if left { -10i32 } else { 10i32 };
                            self.brightness_pct =
                                (self.brightness_pct as i32 + d).clamp(10, 100) as u8;
                            self.settings.brightness = self.brightness_pct;
                            host.set_brightness_pct(self.brightness_pct);
                            self.persist_settings(host);
                        }
                        3 => {
                            let n = DISPLAY_OFF_TIMES.len();
                            self.disp_off_idx = if left {
                                (self.disp_off_idx + n - 1) % n
                            } else {
                                (self.disp_off_idx + 1) % n
                            };
                            self.settings.backlight_timeout_sec =
                                DISPLAY_OFF_TIMES[self.disp_off_idx].1;
                            self.persist_settings(host);
                        }
                        4 => {
                            let next = if left {
                                (self.settings.transition_kind + 5) % 6
                            } else {
                                (self.settings.transition_kind + 1) % 6
                            };
                            self.set_transition(next, host);
                        }
                        5 => {
                            self.settings.lang = Lang::from_is_uk(!self.is_uk());
                            self.persist_settings(host);
                        }
                        6 => {
                            self.settings.mono_album_art = !self.settings.mono_album_art;
                            self.persist_settings(host);
                        }
                        7 => {
                            let inv = !self.settings.invert_visualizer;
                            self.set_viz_invert(inv, viz.as_deref_mut(), host);
                        }
                        8 if !is_dir => self.push_screen(
                            Screen::MainMenuSettings { sel: 0 },
                            host,
                            ui.as_deref_mut(),
                        ),
                        _ => {}
                    }
                }
            }

            Screen::ThemeList { mut sel } => {
                let count = THEME_PRESETS.len();
                if self.nav_list(pressed, &mut sel, count, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                    self.set_theme_preset(sel, host);
                } else if (pressed & btn::A) != 0 {
                    self.emit_click(host);
                    self.set_theme_preset(sel, host);
                    self.pop_screen(host, ui.as_deref_mut());
                }
            }

            Screen::CustomizeThemeMenu { mut sel } => {
                if self.nav_list(pressed, &mut sel, 4, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::A) != 0 {
                    self.emit_click(host);
                    let (target, rgb) = match sel {
                        0 => (KbdTarget::HexBackground, self.theme.bg_rgb),
                        1 => (KbdTarget::HexForeground, self.theme.fg_rgb),
                        2 => (KbdTarget::HexShade1, self.theme.fg1_rgb),
                        _ => (KbdTarget::HexShade2, self.theme.fg2_rgb),
                    };
                    self.push_screen(
                        Screen::Keyboard {
                            target,
                            text: format!("{rgb:06X}"),
                            row: 0,
                            col: 0,
                            caps: true,
                            sym_mode: false,
                            allow_symbols: false,
                            kbd_lang: KbdLang::En,
                        },
                        host,
                        ui.as_deref_mut(),
                    );
                }
            }

            Screen::MainMenuSettings { mut sel } => {
                if self.nav_list(pressed, &mut sel, 12, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & (btn::A | btn::LEFT | btn::RIGHT)) != 0 {
                    self.emit_click(host);
                    self.settings.main_menu_enabled[sel] = !self.settings.main_menu_enabled[sel];
                    self.persist_settings(host);
                }
            }

            Screen::Keyboard {
                target,
                mut text,
                mut row,
                mut col,
                mut caps,
                mut sym_mode,
                allow_symbols,
                mut kbd_lang,
            } => {
                if (pressed & btn::B) != 0 {
                    self.emit_click(host);
                    self.pop_screen(host, ui.as_deref_mut());
                    return;
                }
                if allow_symbols && (pressed & btn::SELECT) != 0 {
                    kbd_lang = kbd_lang.toggle();
                    sym_mode = false;
                    let n = kbd_row_len(allow_symbols, sym_mode, kbd_lang, row);
                    col = col.min(n.saturating_sub(1));
                    self.emit_click(host);
                } else if (pressed & btn::Y) != 0 {
                    text.pop();
                    self.emit_click(host);
                } else if (pressed & btn::UP) != 0 {
                    let next_row = (row + 4) % 5;
                    col = kbd_remap_col(allow_symbols, sym_mode, kbd_lang, row, col, next_row);
                    row = next_row;
                    self.emit_click(host);
                } else if (pressed & btn::DOWN) != 0 {
                    let next_row = (row + 1) % 5;
                    col = kbd_remap_col(allow_symbols, sym_mode, kbd_lang, row, col, next_row);
                    row = next_row;
                    self.emit_click(host);
                } else if (pressed & btn::LEFT) != 0 {
                    let n = kbd_row_len(allow_symbols, sym_mode, kbd_lang, row);
                    col = (col + n - 1) % n;
                    self.emit_click(host);
                } else if (pressed & btn::RIGHT) != 0 {
                    let n = kbd_row_len(allow_symbols, sym_mode, kbd_lang, row);
                    col = (col + 1) % n;
                    self.emit_click(host);
                } else if (pressed & btn::A) != 0 {
                    self.emit_click(host);
                    let k = kbd_key_label(allow_symbols, caps, sym_mode, kbd_lang, row, col);
                    match k.as_str() {
                        "caps" | "CAPS" => caps = !caps,
                        "en" | "укр" => {
                            kbd_lang = kbd_lang.toggle();
                            sym_mode = false;
                            let n = kbd_row_len(allow_symbols, sym_mode, kbd_lang, row);
                            col = col.min(n.saturating_sub(1));
                        }
                        "sym" | "abc" => {
                            sym_mode = !sym_mode;
                            let n = kbd_row_len(allow_symbols, sym_mode, kbd_lang, row);
                            col = col.min(n.saturating_sub(1));
                        }
                        "space" => {
                            let max_chars = if allow_symbols { 128 } else { 6 };
                            if allow_symbols && text.chars().count() < max_chars {
                                text.push(' ');
                            }
                        }
                        "del" => {
                            text.pop();
                        }
                        "enter" => {
                            self.commit_keyboard_enter(target, text, host, ui.as_deref_mut());
                            return;
                        }
                        ch => {
                            let max_chars = if allow_symbols { 128 } else { 6 };
                            if text.chars().count() < max_chars {
                                text.push_str(ch);
                            }
                        }
                    }
                }
                if let Some(last) = self.stack.last_mut() {
                    *last = Screen::Keyboard {
                        target,
                        text,
                        row,
                        col,
                        caps,
                        sym_mode,
                        allow_symbols,
                        kbd_lang,
                    };
                }
            }

            Screen::SoundMenu { mut sel } => {
                let rows = self.sound_menu_rows();
                if self.nav_list(pressed, &mut sel, rows.len(), host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & (btn::A | btn::LEFT | btn::RIGHT)) != 0 {
                    let left = (pressed & btn::LEFT) != 0;
                    let is_dir = (pressed & (btn::LEFT | btn::RIGHT)) != 0;
                    if let Some(&act) = rows.get(sel) {
                        self.emit_click(host);
                        match act {
                            SoundRowAction::Equalizer if !is_dir => self.push_screen(
                                Screen::EqualizerMenu { sel: 0 },
                                host,
                                ui.as_deref_mut(),
                            ),
                            SoundRowAction::Effects if !is_dir => self.push_screen(
                                Screen::EffectsMenu { sel: 0 },
                                host,
                                ui.as_deref_mut(),
                            ),
                            SoundRowAction::DjCrossfade if !is_dir => self.push_screen(
                                Screen::DjCrossfadeMenu { sel: 0 },
                                host,
                                ui.as_deref_mut(),
                            ),
                            SoundRowAction::ReplayGain if !is_dir => self.push_screen(
                                Screen::ReplayGainMenu { sel: 0 },
                                host,
                                ui.as_deref_mut(),
                            ),
                            SoundRowAction::SoundFont if !is_dir => {
                                let sfs = host.list_soundfonts();
                                let active_idx = sfs.iter().position(|s| s.active).unwrap_or(0);
                                self.push_screen(
                                    Screen::SoundFontPicker { sel: active_idx },
                                    host,
                                    ui.as_deref_mut(),
                                );
                            }
                            SoundRowAction::HeadphoneWarmth => {
                                self.settings.dsp.hp35_low_shelf = if left {
                                    (self.settings.dsp.hp35_low_shelf + 3) % 4
                                } else {
                                    (self.settings.dsp.hp35_low_shelf + 1) % 4
                                };
                                self.sync_and_apply_dsp(host);
                            }
                            SoundRowAction::DirectDac => {
                                self.settings.dsp.direct_dac_hw0 = !self.settings.dsp.direct_dac_hw0;
                                self.sync_and_apply_dsp(host);
                            }
                            SoundRowAction::Balance => {
                                let d = if left { -5i8 } else { 5i8 };
                                self.settings.dsp.balance_pct =
                                    (self.settings.dsp.balance_pct + d).clamp(-100, 100);
                                self.sync_and_apply_dsp(host);
                            }
                            SoundRowAction::MenuClick => {
                                self.settings.dsp.menu_click = !self.settings.dsp.menu_click;
                                self.persist_settings(host);
                            }
                            _ => {}
                        }
                    }
                }
            }

            Screen::DjCrossfadeMenu { mut sel } => {
                if self.nav_list(pressed, &mut sel, 5, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & (btn::A | btn::LEFT | btn::RIGHT)) != 0 {
                    let left = (pressed & btn::LEFT) != 0;
                    self.emit_click(host);
                    match sel {
                        0 => {
                            self.settings.dsp.dj_mode = if left {
                                (self.settings.dsp.dj_mode + 3) % 4
                            } else {
                                (self.settings.dsp.dj_mode + 1) % 4
                            };
                        }
                        1 => {
                            self.settings.dsp.dj_length = if left {
                                (self.settings.dsp.dj_length + 2) % 3
                            } else {
                                (self.settings.dsp.dj_length + 1) % 3
                            };
                        }
                        2 => {
                            self.settings.dsp.dj_max_stretch = if left {
                                (self.settings.dsp.dj_max_stretch + 2) % 3
                            } else {
                                (self.settings.dsp.dj_max_stretch + 1) % 3
                            };
                        }
                        3 => {
                            self.settings.dsp.dj_keep_gapless = !self.settings.dsp.dj_keep_gapless;
                        }
                        _ => {
                            self.settings.dsp.dj_quick_cut = !self.settings.dsp.dj_quick_cut;
                        }
                    }
                    self.sync_and_apply_dsp(host);
                }
            }

            Screen::EqualizerMenu { mut sel } => {
                if self.nav_list(pressed, &mut sel, 5, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & (btn::A | btn::LEFT | btn::RIGHT)) != 0 {
                    let is_dir = (pressed & (btn::LEFT | btn::RIGHT)) != 0;
                    self.emit_click(host);
                    match sel {
                        0 => {
                            self.settings.dsp.eq_enabled = !self.settings.dsp.eq_enabled;
                            self.sync_and_apply_dsp(host);
                        }
                        1 if !is_dir => {
                            self.push_screen(
                                Screen::GraphicEq { sel: 1 },
                                host,
                                ui.as_deref_mut(),
                            );
                        }
                        2 if !is_dir => {
                            self.autoeq_cache = None;
                            let active = self.settings.autoeq_profile.clone();
                            let init_sel = if active.is_empty() {
                                0
                            } else {
                                self.ensure_autoeq_cache("", host)
                                    .iter()
                                    .position(|e| e.name.eq_ignore_ascii_case(&active))
                                    .map(|i| i + 1)
                                    .unwrap_or(0)
                            };
                            self.push_screen(
                                Screen::AutoEqList {
                                    query: String::new(),
                                    sel: init_sel,
                                },
                                host,
                                ui.as_deref_mut(),
                            );
                        }
                        3 if !is_dir => {
                            self.push_screen(
                                Screen::EqPresetsList { sel: 0 },
                                host,
                                ui.as_deref_mut(),
                            );
                        }
                        4 if !is_dir => {
                            self.reset_eq();
                            self.sync_and_apply_dsp(host);
                        }
                        _ => {}
                    }
                }
            }

            Screen::GraphicEq { mut sel } => {
                let a_held = (self.held_buttons & btn::A) != 0;
                if (pressed & (btn::B | btn::MENU)) != 0 {
                    self.settings.dsp.eq_bypass = false;
                    self.sync_and_apply_dsp(host);
                    self.emit_click(host);
                    self.pop_screen(host, ui.as_deref_mut());
                } else if (pressed & btn::LEFT) != 0 {
                    sel = (sel + 10) % 11;
                    self.emit_click(host);
                    self.set_top_sel(sel);
                } else if (pressed & btn::RIGHT) != 0 {
                    sel = (sel + 1) % 11;
                    self.emit_click(host);
                    self.set_top_sel(sel);
                } else if a_held && (pressed & (btn::UP | btn::DOWN)) != 0 {
                    let dir = if (pressed & btn::UP) != 0 { 5i16 } else { -5i16 };
                    if sel == 0 {
                        let cur = self.settings.dsp.eq_preamp_tenths_db;
                        let snapped = ((cur as f32 / 5.0).round() as i16) * 5;
                        self.settings.dsp.eq_preamp_tenths_db = (snapped + dir).clamp(-120, 120);
                    } else {
                        let b = sel - 1;
                        let cur = self.settings.dsp.eq_bands_tenths_db[b];
                        let snapped = ((cur as f32 / 5.0).round() as i16) * 5;
                        self.settings.dsp.eq_bands_tenths_db[b] = (snapped + dir).clamp(-120, 120);
                    }
                    self.settings.dsp.eq_enabled = true;
                    self.emit_click(host);
                    self.sync_and_apply_dsp(host);
                }
            }

            Screen::EqPresetsList { mut sel } => {
                let presets = host.list_eq_presets();
                if self.nav_list(
                    pressed,
                    &mut sel,
                    presets.len().max(1),
                    host,
                    ui.as_deref_mut(),
                ) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::A) != 0 {
                    if let Some(p) = presets.get(sel) {
                        self.emit_click(host);
                        if let Some((bands, preamp)) = host.load_eq_preset(&p.id) {
                            self.settings.eq_bands = bands;
                            for (dst, src) in self
                                .settings
                                .dsp
                                .eq_bands_tenths_db
                                .iter_mut()
                                .zip(bands.iter())
                            {
                                *dst = src.gain_tenths_db;
                            }
                            self.settings.dsp.eq_preamp_tenths_db = preamp;
                            self.settings.dsp.eq_enabled = true;
                            self.settings.autoeq_profile = p.name.clone();
                            self.sync_and_apply_dsp(host);
                            self.pop_screen(host, ui.as_deref_mut());
                        }
                    }
                }
            }

            Screen::AutoEqList { query, mut sel } => {
                let count = 1 + self.ensure_autoeq_cache(&query, host).len();
                if self.nav_list(pressed, &mut sel, count, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::A) != 0 {
                    self.emit_click(host);
                    if sel == 0 {
                        self.push_screen(
                            Screen::Keyboard {
                                target: KbdTarget::AutoEqSearchQuery,
                                text: query,
                                row: 1,
                                col: 0,
                                caps: false,
                                sym_mode: false,
                                allow_symbols: true,
                                kbd_lang: KbdLang::En,
                            },
                            host,
                            ui.as_deref_mut(),
                        );
                    } else if let Some(entry_id) = self
                        .ensure_autoeq_cache(&query, host)
                        .get(sel - 1)
                        .map(|e| e.id.clone())
                    {
                        match host.apply_autoeq_entry(&entry_id) {
                            Ok((bands, preamp, name)) => {
                                self.settings.eq_bands = bands;
                                for (dst, src) in self
                                    .settings
                                    .dsp
                                    .eq_bands_tenths_db
                                    .iter_mut()
                                    .zip(bands.iter())
                                {
                                    *dst = src.gain_tenths_db;
                                }
                                self.settings.dsp.eq_preamp_tenths_db = preamp;
                                if !name.is_empty() {
                                    self.settings.dsp.eq_enabled = true;
                                    let _ = host.save_eq_preset(&name, &bands, preamp);
                                }
                                self.settings.autoeq_profile = name;
                                self.autoeq_cache = None;
                                self.sync_and_apply_dsp(host);
                                let msg = self.ts(StrKey::AutoEqApplied);
                                self.hud_toast("autoeq_ok", msg, 1800, ui.as_deref_mut());
                                self.pop_screen(host, ui.as_deref_mut());
                            }
                            Err(err) => {
                                self.hud_toast("autoeq_err", &err, 2200, ui.as_deref_mut());
                            }
                        }
                    }
                }
            }

            Screen::EffectsMenu { mut sel } => {
                if self.nav_list(pressed, &mut sel, 7, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & (btn::A | btn::LEFT | btn::RIGHT)) != 0 {
                    let left = (pressed & btn::LEFT) != 0;
                    let is_dir = (pressed & (btn::LEFT | btn::RIGHT)) != 0;
                    self.emit_click(host);
                    match sel {
                        0 => {
                            self.settings.dsp.fx_enabled = !self.settings.dsp.fx_enabled;
                            self.sync_and_apply_dsp(host);
                        }
                        1 => {
                            let next_pm = step_fx_speed(
                                self.settings.dsp.speed_permille,
                                left,
                                !is_dir,
                            );
                            self.settings.dsp.set_speed_permille(next_pm);
                            self.settings.speed_permille = next_pm;
                            if next_pm != 1000 {
                                self.settings.dsp.fx_enabled = true;
                            }
                            self.sync_and_apply_dsp(host);
                        }
                        2 if !is_dir => self.push_screen(
                            Screen::TapeModeMenu { sel: 0 },
                            host,
                            ui.as_deref_mut(),
                        ),
                        3 if !is_dir => self.push_screen(
                            Screen::ReverbMenu { sel: 0 },
                            host,
                            ui.as_deref_mut(),
                        ),
                        4 if !is_dir => self.push_screen(
                            Screen::DelayMenu { sel: 0 },
                            host,
                            ui.as_deref_mut(),
                        ),
                        5 if !is_dir => self.push_screen(
                            Screen::ChorusMenu { sel: 0 },
                            host,
                            ui.as_deref_mut(),
                        ),
                        6 if !is_dir => self.push_screen(
                            Screen::FlangerMenu { sel: 0 },
                            host,
                            ui.as_deref_mut(),
                        ),
                        _ => {}
                    }
                }
            }

            Screen::TapeModeMenu { mut sel } => {
                if self.nav_list(pressed, &mut sel, 8, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & (btn::A | btn::LEFT | btn::RIGHT)) != 0 {
                    let delta = if (pressed & btn::LEFT) != 0 { -10i32 } else { 10i32 };
                    self.emit_click(host);
                    match sel {
                        0 => {
                            self.settings.dsp.tape_enabled = !self.settings.dsp.tape_enabled;
                            if self.settings.dsp.tape_enabled {
                                self.settings.dsp.fx_enabled = true;
                            }
                        }
                        1 => {
                            self.settings.dsp.tape_wow =
                                (self.settings.dsp.tape_wow as i32 + delta).clamp(0, 100) as u8;
                        }
                        2 => {
                            self.settings.dsp.tape_hiss =
                                (self.settings.dsp.tape_hiss as i32 + delta).clamp(0, 100) as u8;
                        }
                        3 => {
                            self.settings.dsp.tape_crinkle =
                                (self.settings.dsp.tape_crinkle as i32 + delta).clamp(0, 100)
                                    as u8;
                        }
                        4 => {
                            self.settings.dsp.tape_sat =
                                (self.settings.dsp.tape_sat as i32 + delta).clamp(0, 100) as u8;
                        }
                        5 => {
                            self.settings.dsp.tape_hf_rolloff =
                                (self.settings.dsp.tape_hf_rolloff as i32 + delta).clamp(0, 100)
                                    as u8;
                        }
                        6 => self.settings.dsp.tape_stop_start = !self.settings.dsp.tape_stop_start,
                        _ => self.settings.dsp.tape_ff_sound = !self.settings.dsp.tape_ff_sound,
                    }
                    self.sync_and_apply_dsp(host);
                }
            }

            Screen::ReverbMenu { mut sel } => {
                if self.nav_list(pressed, &mut sel, 6, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & (btn::A | btn::LEFT | btn::RIGHT)) != 0 {
                    let left = (pressed & btn::LEFT) != 0;
                    let d5 = if left { -5i32 } else { 5i32 };
                    let d10 = if left { -10i32 } else { 10i32 };
                    self.emit_click(host);
                    match sel {
                        0 => {
                            self.settings.dsp.reverb_enabled = !self.settings.dsp.reverb_enabled;
                            if self.settings.dsp.reverb_enabled {
                                self.settings.dsp.fx_enabled = true;
                            }
                        }
                        1 => {
                            self.settings.dsp.reverb_size =
                                (self.settings.dsp.reverb_size as i32 + d5).clamp(0, 100) as u8;
                        }
                        2 => {
                            self.settings.dsp.reverb_damp =
                                (self.settings.dsp.reverb_damp as i32 + d5).clamp(0, 100) as u8;
                        }
                        3 => {
                            self.settings.dsp.reverb_predelay_ms =
                                (self.settings.dsp.reverb_predelay_ms as i32 + d5).clamp(0, 120)
                                    as u8;
                        }
                        4 => {
                            self.settings.dsp.reverb_width =
                                (self.settings.dsp.reverb_width as i32 + d10).clamp(0, 100) as u8;
                        }
                        _ => {
                            self.settings.dsp.reverb_mix =
                                (self.settings.dsp.reverb_mix as i32 + d5).clamp(0, 100) as u8;
                        }
                    }
                    self.sync_and_apply_dsp(host);
                }
            }

            Screen::DelayMenu { mut sel } => {
                if self.nav_list(pressed, &mut sel, 6, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & (btn::A | btn::LEFT | btn::RIGHT)) != 0 {
                    let left = (pressed & btn::LEFT) != 0;
                    let d5 = if left { -5i32 } else { 5i32 };
                    let d20 = if left { -20i32 } else { 20i32 };
                    self.emit_click(host);
                    match sel {
                        0 => {
                            self.settings.dsp.delay_enabled = !self.settings.dsp.delay_enabled;
                            if self.settings.dsp.delay_enabled {
                                self.settings.dsp.fx_enabled = true;
                            }
                        }
                        1 => {
                            self.settings.dsp.delay_time_ms =
                                (self.settings.dsp.delay_time_ms as i32 + d20).clamp(40, 1000)
                                    as u16;
                        }
                        2 => {
                            self.settings.dsp.delay_feedback =
                                (self.settings.dsp.delay_feedback as i32 + d5).clamp(0, 90) as u8;
                        }
                        3 => {
                            self.settings.dsp.delay_tone =
                                (self.settings.dsp.delay_tone as i32 + d5).clamp(0, 100) as u8;
                        }
                        4 => self.settings.dsp.delay_pingpong = !self.settings.dsp.delay_pingpong,
                        _ => {
                            self.settings.dsp.delay_mix =
                                (self.settings.dsp.delay_mix as i32 + d5).clamp(0, 100) as u8;
                        }
                    }
                    self.sync_and_apply_dsp(host);
                }
            }

            Screen::ChorusMenu { mut sel } => {
                if self.nav_list(pressed, &mut sel, 4, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & (btn::A | btn::LEFT | btn::RIGHT)) != 0 {
                    let d5 = if (pressed & btn::LEFT) != 0 { -5i32 } else { 5i32 };
                    self.emit_click(host);
                    match sel {
                        0 => {
                            self.settings.dsp.chorus_enabled = !self.settings.dsp.chorus_enabled;
                            if self.settings.dsp.chorus_enabled {
                                self.settings.dsp.fx_enabled = true;
                            }
                        }
                        1 => {
                            self.settings.dsp.chorus_rate =
                                (self.settings.dsp.chorus_rate as i32 + d5).clamp(0, 100) as u8;
                        }
                        2 => {
                            self.settings.dsp.chorus_depth =
                                (self.settings.dsp.chorus_depth as i32 + d5).clamp(0, 100) as u8;
                        }
                        _ => {
                            self.settings.dsp.chorus_mix =
                                (self.settings.dsp.chorus_mix as i32 + d5).clamp(0, 100) as u8;
                        }
                    }
                    self.sync_and_apply_dsp(host);
                }
            }

            Screen::FlangerMenu { mut sel } => {
                if self.nav_list(pressed, &mut sel, 5, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & (btn::A | btn::LEFT | btn::RIGHT)) != 0 {
                    let d5 = if (pressed & btn::LEFT) != 0 { -5i32 } else { 5i32 };
                    self.emit_click(host);
                    match sel {
                        0 => {
                            self.settings.dsp.flanger_enabled = !self.settings.dsp.flanger_enabled;
                            if self.settings.dsp.flanger_enabled {
                                self.settings.dsp.fx_enabled = true;
                            }
                        }
                        1 => {
                            self.settings.dsp.flanger_rate =
                                (self.settings.dsp.flanger_rate as i32 + d5).clamp(0, 100) as u8;
                        }
                        2 => {
                            self.settings.dsp.flanger_depth =
                                (self.settings.dsp.flanger_depth as i32 + d5).clamp(0, 100) as u8;
                        }
                        3 => {
                            self.settings.dsp.flanger_feedback =
                                (self.settings.dsp.flanger_feedback as i32 + d5).clamp(-90, 90)
                                    as i8;
                        }
                        _ => {
                            self.settings.dsp.flanger_mix =
                                (self.settings.dsp.flanger_mix as i32 + d5).clamp(0, 100) as u8;
                        }
                    }
                    self.sync_and_apply_dsp(host);
                }
            }

            Screen::ReplayGainMenu { mut sel } => {
                if self.nav_list(pressed, &mut sel, 3, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & (btn::A | btn::LEFT | btn::RIGHT)) != 0 {
                    let left = (pressed & btn::LEFT) != 0;
                    self.emit_click(host);
                    match sel {
                        0 => {
                            let n = RG_TYPES.len();
                            self.settings.dsp.rg_type = if left {
                                (self.settings.dsp.rg_type + n - 1) % n
                            } else {
                                (self.settings.dsp.rg_type + 1) % n
                            };
                        }
                        1 => self.settings.dsp.rg_noclip = !self.settings.dsp.rg_noclip,
                        _ => {
                            let d = if left { -1 } else { 1 };
                            self.settings.dsp.rg_preamp_db =
                                (self.settings.dsp.rg_preamp_db + d).clamp(-12, 12);
                        }
                    }
                    self.sync_and_apply_dsp(host);
                }
            }

            Screen::SourcesMenu { mut sel } => {
                let rows = self.sources_menu_rows(host);
                sel = sel.min(rows.len().saturating_sub(1));
                if self.nav_list(pressed, &mut sel, rows.len(), host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & (btn::A | btn::LEFT | btn::RIGHT)) != 0 {
                    let is_dir = (pressed & (btn::LEFT | btn::RIGHT)) != 0;
                    let Some(&act) = rows.get(sel) else {
                        return;
                    };
                    match act {
                        SourcesRowAction::OfflineMode => {
                            self.emit_click(host);
                            host.set_offline_mode(!host.offline_mode());
                            self.state_dirty = true;
                        }
                        SourcesRowAction::DownloadingProgress { .. } if !is_dir => {
                            host.cancel_all_downloads();
                            self.emit_click(host);
                            let new_len = self.sources_menu_rows(host).len();
                            self.set_top_sel(sel.min(new_len.saturating_sub(1)));
                            let msg = self.ts(StrKey::DownloadsCancelled);
                            self.hud_toast("dl_cancelled", msg, 1800, ui.as_deref_mut());
                            self.state_dirty = true;
                        }
                        SourcesRowAction::Navidrome if !is_dir => {
                            self.emit_click(host);
                            host.set_media_source(MediaSource::Navidrome);
                            self.push_screen(
                                Screen::SourceServerInfo {
                                    is_jellyfin: false,
                                    sel: 0,
                                },
                                host,
                                ui.as_deref_mut(),
                            );
                        }
                        SourcesRowAction::Jellyfin if !is_dir => {
                            self.emit_click(host);
                            host.set_media_source(MediaSource::Jellyfin);
                            self.push_screen(
                                Screen::SourceServerInfo {
                                    is_jellyfin: true,
                                    sel: 0,
                                },
                                host,
                                ui.as_deref_mut(),
                            );
                        }
                        _ => {}
                    }
                }
            }

            Screen::SourceServerInfo {
                is_jellyfin,
                mut sel,
            } => {
                // Navidrome (6 rows): Server URL, Username, Password, Audio Quality, Allow Self-Signed, Sync Now
                // Jellyfin (7 rows): Server URL, Username, Password, Audio Quality, Video Quality, Allow Self-Signed, Sync Now
                let row_count = if is_jellyfin { 7 } else { 6 };
                if self.nav_list(pressed, &mut sel, row_count, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & (btn::A | btn::LEFT | btn::RIGHT)) != 0 {
                    let left = (pressed & btn::LEFT) != 0;
                    let is_dir = (pressed & (btn::LEFT | btn::RIGHT)) != 0;
                    self.emit_click(host);
                    let mut cfg = host.get_server_config(is_jellyfin);

                    if sel == 0 && !is_dir {
                        let cur = if cfg.url.is_empty() {
                            "https://".to_string()
                        } else {
                            cfg.url
                        };
                        self.push_screen(
                            Screen::Keyboard {
                                target: KbdTarget::ServerUrl(is_jellyfin),
                                text: cur,
                                row: 1,
                                col: 0,
                                caps: false,
                                sym_mode: false,
                                allow_symbols: true,
                                kbd_lang: KbdLang::En,
                            },
                            host,
                            ui.as_deref_mut(),
                        );
                    } else if sel == 1 && !is_dir {
                        self.push_screen(
                            Screen::Keyboard {
                                target: KbdTarget::ServerUser(is_jellyfin),
                                text: cfg.username,
                                row: 1,
                                col: 0,
                                caps: false,
                                sym_mode: false,
                                allow_symbols: true,
                                kbd_lang: KbdLang::En,
                            },
                            host,
                            ui.as_deref_mut(),
                        );
                    } else if sel == 2 && !is_dir {
                        self.push_screen(
                            Screen::Keyboard {
                                target: KbdTarget::ServerPassword(is_jellyfin),
                                text: cfg.password,
                                row: 1,
                                col: 0,
                                caps: false,
                                sym_mode: false,
                                allow_symbols: true,
                                kbd_lang: KbdLang::En,
                            },
                            host,
                            ui.as_deref_mut(),
                        );
                    } else if sel == 3 {
                        let n = AUDIO_QUALITY_EN.len() as u8;
                        cfg.audio_quality = if left {
                            (cfg.audio_quality + n - 1) % n
                        } else {
                            (cfg.audio_quality + 1) % n
                        };
                        host.set_server_config(is_jellyfin, cfg);
                        self.state_dirty = true;
                    } else if is_jellyfin && sel == 4 {
                        let n = VIDEO_QUALITY_EN.len() as u8;
                        cfg.video_quality = if left {
                            (cfg.video_quality + n - 1) % n
                        } else {
                            (cfg.video_quality + 1) % n
                        };
                        host.set_server_config(is_jellyfin, cfg);
                        self.state_dirty = true;
                    } else if sel == row_count - 2 {
                        cfg.allow_self_signed = !cfg.allow_self_signed;
                        host.set_server_config(is_jellyfin, cfg);
                        self.state_dirty = true;
                    } else if sel == row_count - 1 && !is_dir {
                        if host.offline_mode() {
                            self.hud_toast(
                                "offline_mode",
                                self.ts(StrKey::OfflineModeEnabled),
                                1800,
                                ui.as_deref_mut(),
                            );
                        } else if cfg.url.trim().is_empty() {
                            self.hud_toast(
                                "server_cfg_needed",
                                self.ts(StrKey::ConfigureServerFirst),
                                2000,
                                ui.as_deref_mut(),
                            );
                        } else {
                            host.sync_server(is_jellyfin);
                        }
                    }
                }
            }

            Screen::AccountsMenu { mut sel } => {
                if self.nav_list(pressed, &mut sel, 2, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::A) != 0 {
                    self.emit_click(host);
                    if sel == 0 {
                        self.push_screen(Screen::LastFmMenu { sel: 0 }, host, ui.as_deref_mut());
                    } else {
                        self.push_screen(
                            Screen::ListenBrainzMenu { sel: 0 },
                            host,
                            ui.as_deref_mut(),
                        );
                    }
                }
            }

            Screen::LastFmMenu { mut sel } => {
                if self.nav_list(pressed, &mut sel, 9, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & (btn::A | btn::LEFT | btn::RIGHT)) != 0 {
                    let is_dir = (pressed & (btn::LEFT | btn::RIGHT)) != 0;
                    self.emit_click(host);
                    let st = host.lastfm_state();
                    match sel {
                        0 => {
                            host.set_lastfm_enabled(!st.enabled);
                            self.state_dirty = true;
                        }
                        1 if !is_dir => {
                            if !st.username.is_empty() || st.api_key_set {
                                let q = self.ts(StrKey::SignOutLastFmConfirm);
                                self.spawn_confirm(
                                    q,
                                    &st.username,
                                    PendingConfirm::SignOutLastFm,
                                    ui.as_deref_mut(),
                                );
                            } else {
                                let _ = host.start_lastfm_qr_auth();
                                self.push_screen(Screen::LastFmQrAuth, host, ui.as_deref_mut());
                            }
                        }
                        2 if !is_dir => {
                            let _ = host.start_lastfm_qr_auth();
                            self.push_screen(Screen::LastFmQrAuth, host, ui.as_deref_mut());
                        }
                        3 if !is_dir => {
                            self.push_screen(
                                Screen::Keyboard {
                                    target: KbdTarget::LastFmUsername,
                                    text: st.username,
                                    row: 1,
                                    col: 0,
                                    caps: false,
                                    sym_mode: false,
                                    allow_symbols: true,
                                    kbd_lang: KbdLang::En,
                                },
                                host,
                                ui.as_deref_mut(),
                            );
                        }
                        4 => {
                            host.set_lastfm_scrobble_streaming(!st.scrobble_streaming);
                            self.state_dirty = true;
                        }
                        5 if !is_dir => {
                            if host.offline_mode() {
                                self.hud_toast(
                                    "offline_mode",
                                    self.ts(StrKey::OfflineModeEnabled),
                                    1800,
                                    ui.as_deref_mut(),
                                );
                            } else if st.pending_count == 0 {
                                self.hud_toast(
                                    "scrobble_empty",
                                    self.ts(StrKey::NoCachedScrobbles),
                                    1800,
                                    ui.as_deref_mut(),
                                );
                            } else {
                                host.sync_lastfm_queue();
                            }
                        }
                        6 if !is_dir => {
                            if st.pending_count == 0 {
                                self.hud_toast(
                                    "scrobble_empty",
                                    self.ts(StrKey::NoCachedScrobbles),
                                    1800,
                                    ui.as_deref_mut(),
                                );
                            } else {
                                let q = self.ts(StrKey::ClearScrobblesConfirm);
                                self.spawn_confirm(
                                    q,
                                    "",
                                    PendingConfirm::ClearLastFmCache,
                                    ui.as_deref_mut(),
                                );
                            }
                        }
                        7 if !is_dir => {
                            self.push_screen(
                                Screen::Keyboard {
                                    target: KbdTarget::LastFmApiKey,
                                    text: st.api_key,
                                    row: 0,
                                    col: 0,
                                    caps: false,
                                    sym_mode: false,
                                    allow_symbols: true,
                                    kbd_lang: KbdLang::En,
                                },
                                host,
                                ui.as_deref_mut(),
                            );
                        }
                        8 if !is_dir => {
                            self.push_screen(
                                Screen::Keyboard {
                                    target: KbdTarget::LastFmApiSecret,
                                    text: String::new(),
                                    row: 0,
                                    col: 0,
                                    caps: false,
                                    sym_mode: false,
                                    allow_symbols: true,
                                    kbd_lang: KbdLang::En,
                                },
                                host,
                                ui.as_deref_mut(),
                            );
                        }
                        _ => {}
                    }
                }
            }

            Screen::LastFmQrAuth => {
                if (pressed & (btn::B | btn::A)) != 0 {
                    self.emit_click(host);
                    self.pop_screen(host, ui.as_deref_mut());
                }
            }

            Screen::ListenBrainzMenu { mut sel } => {
                if self.nav_list(pressed, &mut sel, 9, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & (btn::A | btn::LEFT | btn::RIGHT)) != 0 {
                    let is_dir = (pressed & (btn::LEFT | btn::RIGHT)) != 0;
                    self.emit_click(host);
                    let st = host.listenbrainz_state();
                    match sel {
                        0 => {
                            host.set_listenbrainz_enabled(!st.enabled);
                            self.state_dirty = true;
                        }
                        1 if !is_dir && st.token_set => {
                            let q = self.ts(StrKey::SignOutListenBrainzConfirm);
                            self.spawn_confirm(
                                q,
                                "",
                                PendingConfirm::SignOutListenBrainz,
                                ui.as_deref_mut(),
                            );
                        }
                        1 | 2 | 7 if !is_dir => {
                            self.push_screen(
                                Screen::Keyboard {
                                    target: KbdTarget::ListenBrainzToken,
                                    text: String::new(),
                                    row: 0,
                                    col: 0,
                                    caps: false,
                                    sym_mode: false,
                                    allow_symbols: true,
                                    kbd_lang: KbdLang::En,
                                },
                                host,
                                ui.as_deref_mut(),
                            );
                        }
                        3 => {
                            host.set_listenbrainz_now_playing(!st.now_playing);
                            self.state_dirty = true;
                        }
                        4 => {
                            host.set_listenbrainz_scrobble_streaming(!st.scrobble_streaming);
                            self.state_dirty = true;
                        }
                        5 if !is_dir => {
                            if host.offline_mode() {
                                self.hud_toast(
                                    "offline_mode",
                                    self.ts(StrKey::OfflineModeEnabled),
                                    1800,
                                    ui.as_deref_mut(),
                                );
                            } else if st.pending_count == 0 {
                                self.hud_toast(
                                    "scrobble_empty",
                                    self.ts(StrKey::NoCachedScrobbles),
                                    1800,
                                    ui.as_deref_mut(),
                                );
                            } else {
                                host.sync_listenbrainz_queue();
                            }
                        }
                        6 if !is_dir => {
                            if st.pending_count == 0 {
                                self.hud_toast(
                                    "scrobble_empty",
                                    self.ts(StrKey::NoCachedScrobbles),
                                    1800,
                                    ui.as_deref_mut(),
                                );
                            } else {
                                let q = self.ts(StrKey::ClearScrobblesConfirm);
                                self.spawn_confirm(
                                    q,
                                    "",
                                    PendingConfirm::ClearListenBrainzCache,
                                    ui.as_deref_mut(),
                                );
                            }
                        }
                        8 if !is_dir => {
                            self.push_screen(
                                Screen::Keyboard {
                                    target: KbdTarget::ListenBrainzUrl,
                                    text: st.api_url,
                                    row: 0,
                                    col: 0,
                                    caps: false,
                                    sym_mode: false,
                                    allow_symbols: true,
                                    kbd_lang: KbdLang::En,
                                },
                                host,
                                ui.as_deref_mut(),
                            );
                        }
                        _ => {}
                    }
                }
            }

            Screen::LibraryMenu { mut sel } => {
                if self.nav_list(pressed, &mut sel, 7, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::A) != 0 {
                    self.emit_click(host);
                    if sel < 6 {
                        self.push_screen(
                            Screen::LibraryFolderList {
                                kind: sel as u8,
                                sel: 0,
                            },
                            host,
                            ui.as_deref_mut(),
                        );
                    } else {
                        host.start_library_rescan();
                    }
                }
            }

            Screen::LibraryFolderList { kind, mut sel } => {
                let folders = host.list_library_folders(kind);
                let row_count = folders.len() + 1;
                if self.nav_list(pressed, &mut sel, row_count, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::A) != 0 {
                    self.emit_click(host);
                    if let Some(folder_path) = folders.get(sel) {
                        let q = self.tr("Remove this folder?", "Видалити цю теку?");
                        self.spawn_confirm(
                            q,
                            folder_path,
                            PendingConfirm::RemoveLibraryFolder { kind, idx: sel },
                            ui.as_deref_mut(),
                        );
                    } else {
                        let start_root = host.folder_picker_root();
                        self.push_screen(
                            Screen::FolderPicker {
                                kind,
                                path: start_root,
                                sel: 0,
                            },
                            host,
                            ui.as_deref_mut(),
                        );
                    }
                }
            }

            Screen::FolderPicker {
                kind,
                path,
                mut sel,
            } => {
                let subdirs: Vec<FsEntry> = host
                    .list_dir(&path)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|e| e.kind == FsEntryKind::Dir && e.path != "@plugins_hub")
                    .collect();
                let count = subdirs.len().max(1);
                sel = sel.min(count.saturating_sub(1));

                let picker_root = host.folder_picker_root();
                if (pressed & btn::B) != 0 {
                    self.emit_click(host);
                    if let Some((parent, child_name)) = parent_dir_of(&path, &picker_root) {
                        let parent_dirs: Vec<FsEntry> = host
                            .list_dir(&parent)
                            .unwrap_or_default()
                            .into_iter()
                            .filter(|e| e.kind == FsEntryKind::Dir && e.path != "@plugins_hub")
                            .collect();
                        let p_sel = parent_dirs
                            .iter()
                            .position(|e| e.name == child_name)
                            .unwrap_or(0);
                        if let Some(u) = ui.as_deref_mut() {
                            u.snapshot_fbo_for_transition();
                        }
                        if let Some(last) = self.stack.last_mut() {
                            *last = Screen::FolderPicker {
                                kind,
                                path: parent,
                                sel: p_sel,
                            };
                        }
                        self.start_transition(-1);
                        self.state_dirty = true;
                    } else {
                        self.pop_screen(host, ui.as_deref_mut());
                    }
                } else if self.nav_list(pressed, &mut sel, count, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::A) != 0 {
                    if let Some(dir_entry) = subdirs.get(sel) {
                        self.emit_click(host);
                        if let Some(u) = ui.as_deref_mut() {
                            u.snapshot_fbo_for_transition();
                        }
                        if let Some(last) = self.stack.last_mut() {
                            *last = Screen::FolderPicker {
                                kind,
                                path: dir_entry.path.clone(),
                                sel: 0,
                            };
                        }
                        self.start_transition(1);
                        self.state_dirty = true;
                    }
                }
            }

            Screen::VisualizersMenu { mut sel } => {
                if self.nav_list(pressed, &mut sel, 4, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & (btn::A | btn::LEFT | btn::RIGHT)) != 0 {
                    let left = (pressed & btn::LEFT) != 0;
                    let is_dir = (pressed & (btn::LEFT | btn::RIGHT)) != 0;
                    self.emit_click(host);
                    match sel {
                        0 if !is_dir => self.push_screen(
                            Screen::VisualizerPresets {
                                sel: self.viz_preset,
                            },
                            host,
                            ui.as_deref_mut(),
                        ),
                        1 => {
                            let inv = !self.settings.invert_visualizer;
                            self.set_viz_invert(inv, viz.as_deref_mut(), host);
                        }
                        2 => {
                            let n = VIZ_DELAYS.len();
                            self.viz_delay_idx = if left {
                                (self.viz_delay_idx + n - 1) % n
                            } else {
                                (self.viz_delay_idx + 1) % n
                            };
                            self.settings.viz_start_delay_sec = VIZ_DELAYS[self.viz_delay_idx].1;
                            self.persist_settings(host);
                        }
                        3 => {
                            let n = VIZ_TRANSITIONS.len();
                            self.viz_trans_idx = if left {
                                (self.viz_trans_idx + n - 1) % n
                            } else {
                                (self.viz_trans_idx + 1) % n
                            };
                            self.settings.viz_transition_sec =
                                VIZ_TRANSITIONS[self.viz_trans_idx].1;
                            self.persist_settings(host);
                        }
                        _ => {}
                    }
                }
            }

            Screen::VisualizerContextMenu { mut sel } => {
                if self.nav_list(pressed, &mut sel, 3, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & (btn::A | btn::LEFT | btn::RIGHT)) != 0 {
                    let left = (pressed & btn::LEFT) != 0;
                    let is_dir = (pressed & (btn::LEFT | btn::RIGHT)) != 0;
                    self.emit_click(host);
                    match sel {
                        0 => {
                            let inv = !self.settings.invert_visualizer;
                            self.set_viz_invert(inv, viz.as_deref_mut(), host);
                        }
                        1 => {
                            let n = VIZ_PRESETS.len();
                            let next = if left {
                                (self.viz_preset + n - 1) % n
                            } else {
                                (self.viz_preset + 1) % n
                            };
                            self.set_viz_preset(next, viz.as_deref_mut(), host);
                        }
                        2 if !is_dir => {
                            self.pop_screen(host, ui.as_deref_mut());
                            if matches!(self.stack.last(), Some(Screen::VisualizerActive)) {
                                self.pop_screen(host, ui.as_deref_mut());
                            }
                        }
                        _ => {}
                    }
                }
            }

            Screen::VisualizerPresets { mut sel } => {
                let count = VIZ_PRESETS.len();
                if self.nav_list(pressed, &mut sel, count, host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & btn::A) != 0 {
                    self.emit_click(host);
                    self.set_viz_preset(sel, viz.as_deref_mut(), host);
                    self.viz_fade = 0.0;
                    self.push_screen(Screen::VisualizerActive, host, ui.as_deref_mut());
                }
            }

            Screen::PowerMenu { mut sel } => {
                let rows = self.power_menu_rows(host);
                if self.nav_list(pressed, &mut sel, rows.len(), host, ui.as_deref_mut()) {
                    self.set_top_sel(sel);
                } else if (pressed & (btn::A | btn::LEFT | btn::RIGHT)) != 0 {
                    let left = (pressed & btn::LEFT) != 0;
                    if let Some(&act) = rows.get(sel) {
                        if act == PowerRowAction::UsbMtp {
                            return;
                        }
                        self.emit_click(host);
                        match act {
                            PowerRowAction::IdlePoweroff => {
                                let n = IDLE_OFF_TIMES.len();
                                self.idle_off_idx = if left {
                                    (self.idle_off_idx + n - 1) % n
                                } else {
                                    (self.idle_off_idx + 1) % n
                                };
                                self.settings.idle_poweroff_sec = IDLE_OFF_TIMES[self.idle_off_idx].1;
                                self.persist_settings(host);
                            }
                            PowerRowAction::SleepTimer => {
                                let n = SLEEP_TIMERS.len();
                                self.sleep_idx = if left {
                                    (self.sleep_idx + n - 1) % n
                                } else {
                                    (self.sleep_idx + 1) % n
                                };
                                let (_, mins) = SLEEP_TIMERS[self.sleep_idx];
                                host.arm_sleep_timer_min(mins);
                                self.state_dirty = true;
                            }
                            PowerRowAction::CpuFrequency => {
                                let n = CPU_FREQS.len();
                                self.cpu_idx = if left {
                                    (self.cpu_idx + n - 1) % n
                                } else {
                                    (self.cpu_idx + 1) % n
                                };
                                host.set_cpu_freq_khz(CPU_FREQS[self.cpu_idx].1);
                                self.state_dirty = true;
                            }
                            PowerRowAction::ChargeLimit => {
                                host.cycle_charge_limit(if left { -1 } else { 1 });
                                self.state_dirty = true;
                            }
                            PowerRowAction::UsbMtp => {}
                        }
                    }
                }
            }

            Screen::VisualizerActive | Screen::PluginActive => {}
        }
    }
}
