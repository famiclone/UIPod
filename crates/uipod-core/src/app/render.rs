//! GPU screen rendering (`ListScreenState`, `NowPlayingState`, `GraphicEqState`, `NsfChannelsState`,
//! `Keyboard`, `LastFmQrAuth`, `VideoPlayer`, `VisualizerActive`, and `PluginActive`).

use uipod_nsf::ChipFlags;
use uipod_ui::layout::LIST_VISIBLE_ROWS;
use uipod_ui::{
    FileIconKind, GraphicEqState, ListRow, ListScreenState, NowPlayingState, NsfApuPill,
    NsfChannelRow, NsfChannelsState, PlayMode, UiEngine, VizEngine, VIZ_PRESETS,
};

use super::keyboard::render_keyboard;
use super::{
    fmt_ms, has_leading_track_num, BrowseCtxAction, MainRowAction, NpCtxAction, OwnedRight,
    PlaylistCtxAction, PlaylistTrackCtxAction, PowerRowAction, QueueCtxAction, Screen,
    SoundRowAction, SourcesRowAction, TrackCtxAction, UIPodApp, CPU_FREQS, DISPLAY_OFF_TIMES,
    IDLE_OFF_TIMES, RG_TYPES, SLEEP_TIMERS, VIZ_DELAYS, VIZ_TRANSITIONS,
};
use crate::config::format_fx_speed;
use crate::host::{
    btn, DownloadItemState, FsEntryKind, LibrarySongFilter, PlatformHost,
};
use crate::i18n::{
    StrKey, ALL_MAIN_TOGGLES, AUDIO_QUALITY_EN, AUDIO_QUALITY_UK, REPEAT_MODES_EN,
    REPEAT_MODES_UK, TRANSITION_NAMES_EN, TRANSITION_NAMES_UK, VIDEO_QUALITY_EN, VIDEO_QUALITY_UK,
};
use crate::themes::THEME_PRESETS;

impl UIPodApp {
    pub fn now_playing_context_items_summary(
        &self,
        host: &mut dyn PlatformHost,
    ) -> Vec<(String, String)> {
        self.now_playing_context_items(host)
            .into_iter()
            .map(|(lbl, _, right)| {
                let r_str = match right {
                    OwnedRight::None => String::new(),
                    OwnedRight::Chevron => ">".to_string(),
                    OwnedRight::Toggle(b) => if b { "ON" } else { "OFF" }.to_string(),
                    OwnedRight::CycleValue(s)
                    | OwnedRight::Value(s)
                    | OwnedRight::ValueChevron(s) => s,
                };
                (lbl, r_str)
            })
            .collect()
    }

    pub(crate) fn now_playing_context_items(
        &self,
        host: &mut dyn PlatformHost,
    ) -> Vec<(String, FileIconKind, OwnedRight)> {
        let r_idx = (self.settings.repeat_mode as usize) % REPEAT_MODES_EN.len();
        let rep = if self.is_uk() {
            REPEAT_MODES_UK[r_idx]
        } else {
            REPEAT_MODES_EN[r_idx]
        };
        let sleep_lbl = if let Some(rem_sec) = host.remaining_sleep_timer_sec() {
            format!("{}:{:02}", rem_sec / 60, rem_sec % 60)
        } else if self.sleep_idx == 0 {
            self.ts(StrKey::Off).to_string()
        } else {
            SLEEP_TIMERS[self.sleep_idx].0.to_string()
        };
        let actions = self.now_playing_context_actions(host);
        let mut items = Vec::with_capacity(actions.len());
        for act in actions {
            match act {
                NpCtxAction::Queue => {
                    items.push((
                        format!("{} ({})", self.ts(StrKey::Queue), self.queue.len()),
                        FileIconKind::None,
                        OwnedRight::Chevron,
                    ));
                }
                NpCtxAction::AddToPlaylist => {
                    items.push((
                        self.ts(StrKey::AddToPlaylist).to_string(),
                        FileIconKind::None,
                        OwnedRight::Chevron,
                    ));
                }
                NpCtxAction::NsfChannels => {
                    let cflags = self.active_nsf_chip_flags_for_ui(host).unwrap_or(ChipFlags(0));
                    let descs = cflags.channel_descriptors();
                    let mask = host.get_nsf_mute_mask();
                    let enabled = descs
                        .iter()
                        .filter(|d| (mask & (1u16 << d.bit_index)) == 0)
                        .count();
                    let summary = if enabled == descs.len() {
                        self.tr("All ON", "Усі УВІМК").to_string()
                    } else {
                        format!("{}/{} {}", enabled, descs.len(), self.tr("ON", "УВІМК"))
                    };
                    items.push((
                        self.ts(StrKey::ApuChannels).to_string(),
                        FileIconKind::None,
                        OwnedRight::ValueChevron(summary),
                    ));
                }
                NpCtxAction::NsfEndlessLoop => {
                    items.push((
                        self.ts(StrKey::EndlessLoop).to_string(),
                        FileIconKind::None,
                        OwnedRight::Toggle(host.get_nsf_endless_loop()),
                    ));
                }
                NpCtxAction::SoundFont => {
                    items.push((
                        self.ts(StrKey::SoundFont).to_string(),
                        FileIconKind::None,
                        OwnedRight::Chevron,
                    ));
                }
                NpCtxAction::Effects => {
                    items.push((
                        self.ts(StrKey::Effects).to_string(),
                        FileIconKind::None,
                        OwnedRight::Chevron,
                    ));
                }
                NpCtxAction::Shuffle => {
                    items.push((
                        self.ts(StrKey::Shuffle).to_string(),
                        FileIconKind::None,
                        OwnedRight::Toggle(self.queue.is_shuffled()),
                    ));
                }
                NpCtxAction::Repeat => {
                    items.push((
                        self.tr("Repeat", "Повтор").to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(rep.to_string()),
                    ));
                }
                NpCtxAction::SleepTimer => {
                    items.push((
                        self.ts(StrKey::SleepTimer).to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(sleep_lbl.clone()),
                    ));
                }
            }
        }
        items
    }

    pub fn playlists_items_summary(&self, host: &mut dyn PlatformHost) -> Vec<(String, String)> {
        self.playlists_items(host)
            .into_iter()
            .map(|(lbl, _, right)| {
                let r_str = match right {
                    OwnedRight::ValueChevron(s) | OwnedRight::Value(s) => s,
                    _ => String::new(),
                };
                (lbl, r_str)
            })
            .collect()
    }

    pub fn add_to_playlist_items_summary(
        &self,
        host: &mut dyn PlatformHost,
    ) -> Vec<(String, String)> {
        self.add_to_playlist_items(host)
            .into_iter()
            .map(|(lbl, _, right)| {
                let r_str = match right {
                    OwnedRight::ValueChevron(s) | OwnedRight::Value(s) => s,
                    _ => String::new(),
                };
                (lbl, r_str)
            })
            .collect()
    }

    pub(crate) fn add_to_playlist_items(
        &self,
        host: &mut dyn PlatformHost,
    ) -> Vec<(String, FileIconKind, OwnedRight)> {
        let mut items: Vec<_> = host
            .list_playlists()
            .into_iter()
            .filter(|p| !p.is_remote)
            .map(|pl| {
                (
                    pl.name,
                    FileIconKind::Audio("M3U".into()),
                    OwnedRight::Value(pl.track_count.to_string()),
                )
            })
            .collect();
        items.push((
            self.ts(StrKey::AddPlaylistRow).to_string(),
            FileIconKind::AddFolder,
            OwnedRight::None,
        ));
        items
    }

    pub(crate) fn playlists_items(
        &self,
        host: &mut dyn PlatformHost,
    ) -> Vec<(String, FileIconKind, OwnedRight)> {
        let mut items = Vec::new();
        items.push((
            self.ts(StrKey::Queue).to_string(),
            FileIconKind::Audio("M3U".into()),
            OwnedRight::ValueChevron(self.queue.len().to_string()),
        ));
        items.push((
            self.ts(StrKey::AddPlaylistRow).to_string(),
            FileIconKind::AddFolder,
            OwnedRight::None,
        ));
        items.extend(host.list_playlists().into_iter().map(|pl| {
            (
                pl.name,
                FileIconKind::Audio("M3U".into()),
                OwnedRight::ValueChevron(pl.track_count.to_string()),
            )
        }));
        items
    }

    pub fn sound_menu_items_summary(&self) -> Vec<(String, String)> {
        self.sound_menu_items()
            .into_iter()
            .map(|(lbl, _, right)| (lbl, Self::right_summary_str(right)))
            .collect()
    }

    pub fn equalizer_menu_items_summary(&self) -> Vec<(String, String)> {
        self.equalizer_menu_items()
            .into_iter()
            .map(|(lbl, _, right)| (lbl, Self::right_summary_str(right)))
            .collect()
    }

    pub fn eq_presets_items_summary(&self, host: &mut dyn PlatformHost) -> Vec<String> {
        host.list_eq_presets().into_iter().map(|p| p.name).collect()
    }

    pub fn autoeq_items_summary(
        &mut self,
        query: &str,
        host: &mut dyn PlatformHost,
    ) -> Vec<(String, String)> {
        let search_lbl = self.autoeq_search_row_label(query);
        let profile = self.settings.autoeq_profile.clone();
        let active_txt = self.ts(StrKey::Active).to_string();
        let entries = self.ensure_autoeq_cache(query, host);
        let mut out = Vec::with_capacity(1 + entries.len());
        out.push((search_lbl, ">".to_string()));
        for entry in entries {
            let is_active = entry.active
                || (!profile.is_empty() && entry.name.eq_ignore_ascii_case(&profile));
            let r = if is_active {
                active_txt.clone()
            } else {
                entry.source.clone()
            };
            out.push((entry.name.clone(), r));
        }
        out
    }

    pub fn effects_menu_items_summary(&self) -> Vec<(String, String)> {
        self.effects_menu_items()
            .into_iter()
            .map(|(lbl, _, right)| (lbl, Self::right_summary_str(right)))
            .collect()
    }

    pub fn settings_menu_items_summary(&self, host: &dyn PlatformHost) -> Vec<(String, String)> {
        self.settings_menu_items(host)
            .into_iter()
            .map(|(lbl, _, right)| (lbl, Self::right_summary_str(right)))
            .collect()
    }

    pub fn sources_menu_items_summary(&self, host: &dyn PlatformHost) -> Vec<(String, String)> {
        self.sources_menu_items(host)
            .into_iter()
            .map(|(lbl, _, right)| (lbl, Self::right_summary_str(right)))
            .collect()
    }

    pub fn display_menu_items_summary(&self) -> Vec<(String, String)> {
        self.display_menu_items()
            .into_iter()
            .map(|(lbl, _, right)| (lbl, Self::right_summary_str(right)))
            .collect()
    }

    pub fn power_menu_items_summary(&self, host: &dyn PlatformHost) -> Vec<(String, String)> {
        self.power_menu_items(host)
            .into_iter()
            .map(|(lbl, _, right)| (lbl, Self::right_summary_str(right)))
            .collect()
    }

    pub fn artist_albums_items_summary(
        &self,
        artist: &str,
        host: &mut dyn PlatformHost,
    ) -> Vec<(String, String)> {
        self.artist_albums_items(artist, host)
            .into_iter()
            .map(|(lbl, _, right)| (lbl, Self::right_summary_str(right)))
            .collect()
    }

    pub fn top_context_menu_items_summary(
        &self,
        host: &mut dyn PlatformHost,
    ) -> Vec<(String, String)> {
        match self.stack.last() {
            Some(Screen::TrackContextMenu {
                tracks,
                start_idx,
                is_container,
                ..
            }) => self
                .track_context_items(tracks, *start_idx, *is_container)
                .into_iter()
                .map(|(lbl, _, right)| (lbl, Self::right_summary_str(right)))
                .collect(),
            Some(Screen::PlaylistContextMenu {
                playlist_id,
                is_remote,
                ..
            }) => {
                let tracks = host.playlist_tracks(playlist_id);
                self.playlist_context_items(&tracks, *is_remote)
                    .into_iter()
                    .map(|(lbl, _, right)| (lbl, Self::right_summary_str(right)))
                    .collect()
            }
            Some(Screen::PlaylistTrackContextMenu {
                track, is_remote, ..
            }) => self
                .playlist_track_context_items(track, *is_remote)
                .into_iter()
                .map(|(lbl, _, right)| (lbl, Self::right_summary_str(right)))
                .collect(),
            _ => Vec::new(),
        }
    }

    pub fn now_playing_status_summary(&self) -> (String, String, String, bool, String) {
        let tel = &self.last_telemetry;
        let is_buf = tel.is_buffering && !self.seek_active;
        let status = if is_buf {
            self.ts(StrKey::Buffering).to_string()
        } else {
            String::new()
        };
        (
            tel.title.clone(),
            tel.artist.clone(),
            tel.album.clone(),
            is_buf,
            status,
        )
    }

    pub(crate) fn settings_menu_items(
        &self,
        host: &dyn PlatformHost,
    ) -> Vec<(String, FileIconKind, OwnedRight)> {
        let mut items = vec![
            (
                self.tr("Display", "Вигляд").to_string(),
                FileIconKind::None,
                OwnedRight::Chevron,
            ),
            (
                self.ts(StrKey::Sound).to_string(),
                FileIconKind::None,
                OwnedRight::Chevron,
            ),
            (
                self.ts(StrKey::Sources).to_string(),
                FileIconKind::None,
                OwnedRight::Chevron,
            ),
            (
                self.ts(StrKey::Accounts).to_string(),
                FileIconKind::None,
                OwnedRight::Chevron,
            ),
            (
                self.tr("Library", "Бібліотека").to_string(),
                FileIconKind::None,
                OwnedRight::Chevron,
            ),
            (
                self.tr("Visualizers", "Візуалізатори").to_string(),
                FileIconKind::None,
                OwnedRight::Chevron,
            ),
            (
                self.ts(StrKey::Power).to_string(),
                FileIconKind::None,
                OwnedRight::Chevron,
            ),
            (
                self.tr("About", "Про програму").to_string(),
                FileIconKind::None,
                OwnedRight::Chevron,
            ),
        ];
        if host.is_linux_brick() {
            items.push((
                self.ts(StrKey::MinimizeToBackground).to_string(),
                FileIconKind::None,
                OwnedRight::None,
            ));
        }
        let quit_lbl = if host.is_native_device() {
            self.ts(StrKey::QuitUipod)
        } else {
            self.ts(StrKey::Exit)
        };
        items.push((quit_lbl.to_string(), FileIconKind::None, OwnedRight::None));
        items
    }

    pub(crate) fn sources_menu_items(
        &self,
        host: &dyn PlatformHost,
    ) -> Vec<(String, FileIconKind, OwnedRight)> {
        self.sources_menu_rows(host)
            .into_iter()
            .map(|act| match act {
                SourcesRowAction::OfflineMode => (
                    self.ts(StrKey::OfflineMode).to_string(),
                    FileIconKind::None,
                    OwnedRight::Toggle(host.offline_mode()),
                ),
                SourcesRowAction::DownloadingProgress { done, total } => (
                    self.ts(StrKey::Downloading).to_string(),
                    FileIconKind::None,
                    OwnedRight::Value(format!("{done} / {total}")),
                ),
                SourcesRowAction::Navidrome => (
                    "Navidrome".to_string(),
                    FileIconKind::None,
                    OwnedRight::Chevron,
                ),
                SourcesRowAction::Jellyfin => (
                    "Jellyfin".to_string(),
                    FileIconKind::None,
                    OwnedRight::Chevron,
                ),
            })
            .collect()
    }

    pub(crate) fn display_menu_items(&self) -> Vec<(String, FileIconKind, OwnedRight)> {
        let theme_name = self
            .settings
            .theme_idx
            .and_then(|i| THEME_PRESETS.get(i))
            .map(|p| p.name.to_string())
            .unwrap_or_else(|| self.ts(StrKey::Custom).to_string());
        let tk = (self.settings.transition_kind as usize) % 6;
        let tr_name = if self.is_uk() {
            TRANSITION_NAMES_UK[tk]
        } else {
            TRANSITION_NAMES_EN[tk]
        };
        vec![
            (
                self.tr("Theme", "Тема").to_string(),
                FileIconKind::None,
                OwnedRight::CycleValue(theme_name),
            ),
            (
                self.tr("Customize Theme", "Кастомізація теми").to_string(),
                FileIconKind::None,
                OwnedRight::Chevron,
            ),
            (
                self.ts(StrKey::Brightness).to_string(),
                FileIconKind::None,
                OwnedRight::CycleValue(format!("{}%", self.brightness_pct)),
            ),
            (
                self.ts(StrKey::DisplayPoweroff).to_string(),
                FileIconKind::None,
                OwnedRight::CycleValue(DISPLAY_OFF_TIMES[self.disp_off_idx].0.to_string()),
            ),
            (
                self.tr("Screen Transition", "Анімація переходу").to_string(),
                FileIconKind::None,
                OwnedRight::CycleValue(tr_name.to_string()),
            ),
            (
                self.tr("Language", "Мова").to_string(),
                FileIconKind::None,
                OwnedRight::CycleValue(
                    if self.is_uk() {
                        "Українська"
                    } else {
                        "English"
                    }
                    .to_string(),
                ),
            ),
            (
                self.tr("Monochrome album art", "Монохромна обкладинка")
                    .to_string(),
                FileIconKind::None,
                OwnedRight::Toggle(self.settings.mono_album_art),
            ),
            (
                self.tr("Invert Visualizer", "Інвертувати візуалізацію")
                    .to_string(),
                FileIconKind::None,
                OwnedRight::Toggle(self.settings.invert_visualizer),
            ),
            (
                self.tr("Main menu", "Головне меню").to_string(),
                FileIconKind::None,
                OwnedRight::Chevron,
            ),
        ]
    }

    pub(crate) fn power_menu_items(
        &self,
        host: &dyn PlatformHost,
    ) -> Vec<(String, FileIconKind, OwnedRight)> {
        let sleep_lbl = if let Some(rem_sec) = host.remaining_sleep_timer_sec() {
            format!("{}:{:02}", rem_sec / 60, rem_sec % 60)
        } else if self.sleep_idx == 0 {
            self.ts(StrKey::Off).to_string()
        } else {
            SLEEP_TIMERS[self.sleep_idx].0.to_string()
        };
        let chg_pct = host.charge_limit_pct().unwrap_or(80);
        let mtp_lbl = if host.usb_mtp_active() {
            self.ts(StrKey::UsbMtpActive)
        } else {
            self.ts(StrKey::UsbMtpIdle)
        };
        self.power_menu_rows(host)
            .into_iter()
            .map(|act| match act {
                PowerRowAction::IdlePoweroff => (
                    self.ts(StrKey::IdlePoweroff).to_string(),
                    FileIconKind::None,
                    OwnedRight::CycleValue(IDLE_OFF_TIMES[self.idle_off_idx].0.to_string()),
                ),
                PowerRowAction::SleepTimer => (
                    self.ts(StrKey::SleepTimer).to_string(),
                    FileIconKind::None,
                    OwnedRight::CycleValue(sleep_lbl.clone()),
                ),
                PowerRowAction::CpuFrequency => (
                    self.ts(StrKey::CpuFrequency).to_string(),
                    FileIconKind::None,
                    OwnedRight::CycleValue(CPU_FREQS[self.cpu_idx].0.to_string()),
                ),
                PowerRowAction::ChargeLimit => (
                    self.ts(StrKey::ChargeLimit).to_string(),
                    FileIconKind::None,
                    OwnedRight::CycleValue(format!("{chg_pct}%")),
                ),
                PowerRowAction::UsbMtp => (
                    self.ts(StrKey::UsbMtp).to_string(),
                    FileIconKind::None,
                    OwnedRight::Value(mtp_lbl.to_string()),
                ),
            })
            .collect()
    }

    pub(crate) fn artist_albums_items(
        &self,
        artist: &str,
        host: &mut dyn PlatformHost,
    ) -> Vec<(String, FileIconKind, OwnedRight)> {
        let albums = host.library_artist_albums(artist);
        let total_songs: u32 = albums.iter().map(|a| a.track_count).sum();
        let mut items = Vec::with_capacity(1 + albums.len());
        let all_right = if total_songs > 0 {
            OwnedRight::ValueChevron(total_songs.to_string())
        } else {
            OwnedRight::Chevron
        };
        items.push((
            self.ts(StrKey::AllSongs).to_string(),
            FileIconKind::None,
            all_right,
        ));
        for alb in albums {
            let disp = if alb.title.is_empty() {
                self.ts(StrKey::UnknownAlbum).to_string()
            } else {
                alb.title
            };
            let right = if alb.year > 0 && alb.track_count > 0 {
                OwnedRight::ValueChevron(format!("{} · {}", alb.year, alb.track_count))
            } else if alb.year > 0 {
                OwnedRight::ValueChevron(alb.year.to_string())
            } else if alb.track_count > 0 {
                OwnedRight::ValueChevron(alb.track_count.to_string())
            } else {
                OwnedRight::Chevron
            };
            items.push((disp, FileIconKind::None, right));
        }
        items
    }

    pub(crate) fn track_context_items(
        &self,
        tracks: &[crate::host::TrackItem],
        start_idx: usize,
        is_container: bool,
    ) -> Vec<(String, FileIconKind, OwnedRight)> {
        Self::track_context_actions(tracks, start_idx, is_container)
            .into_iter()
            .map(|act| match act {
                TrackCtxAction::Play => (
                    self.ts(StrKey::Play).to_string(),
                    FileIconKind::None,
                    OwnedRight::None,
                ),
                TrackCtxAction::Shuffle => (
                    self.ts(StrKey::Shuffle).to_string(),
                    FileIconKind::None,
                    OwnedRight::None,
                ),
                TrackCtxAction::PlayNext => (
                    self.ts(StrKey::PlayNext).to_string(),
                    FileIconKind::None,
                    OwnedRight::None,
                ),
                TrackCtxAction::AddToQueue => (
                    self.ts(StrKey::AddToQueue).to_string(),
                    FileIconKind::None,
                    OwnedRight::None,
                ),
                TrackCtxAction::AddToPlaylist => (
                    self.ts(StrKey::AddToPlaylist).to_string(),
                    FileIconKind::None,
                    OwnedRight::None,
                ),
                TrackCtxAction::DownloadOffline => (
                    self.ts(StrKey::Download).to_string(),
                    FileIconKind::None,
                    OwnedRight::None,
                ),
                TrackCtxAction::RemoveOfflineCopy => (
                    self.ts(StrKey::RemoveOfflineCopy).to_string(),
                    FileIconKind::None,
                    OwnedRight::None,
                ),
                TrackCtxAction::NowPlaying => (
                    self.ts(StrKey::NowPlaying).to_string(),
                    FileIconKind::None,
                    OwnedRight::Chevron,
                ),
            })
            .collect()
    }

    pub(crate) fn playlist_context_items(
        &self,
        tracks: &[crate::host::TrackItem],
        is_remote: bool,
    ) -> Vec<(String, FileIconKind, OwnedRight)> {
        Self::playlist_context_actions(tracks, is_remote)
            .into_iter()
            .map(|act| match act {
                PlaylistCtxAction::Play => (
                    self.ts(StrKey::Play).to_string(),
                    FileIconKind::None,
                    OwnedRight::None,
                ),
                PlaylistCtxAction::Shuffle => (
                    self.ts(StrKey::Shuffle).to_string(),
                    FileIconKind::None,
                    OwnedRight::None,
                ),
                PlaylistCtxAction::PlayNext => (
                    self.ts(StrKey::PlayNext).to_string(),
                    FileIconKind::None,
                    OwnedRight::None,
                ),
                PlaylistCtxAction::AddToQueue => (
                    self.ts(StrKey::AddToQueue).to_string(),
                    FileIconKind::None,
                    OwnedRight::None,
                ),
                PlaylistCtxAction::DownloadOffline => (
                    self.ts(StrKey::Download).to_string(),
                    FileIconKind::None,
                    OwnedRight::None,
                ),
                PlaylistCtxAction::RemoveOfflineCopy => (
                    self.ts(StrKey::RemoveOfflineCopy).to_string(),
                    FileIconKind::None,
                    OwnedRight::None,
                ),
                PlaylistCtxAction::Rename => (
                    self.ts(StrKey::RenamePlaylist).to_string(),
                    FileIconKind::None,
                    OwnedRight::None,
                ),
                PlaylistCtxAction::Delete => (
                    self.ts(StrKey::DeletePlaylist).to_string(),
                    FileIconKind::None,
                    OwnedRight::None,
                ),
            })
            .collect()
    }

    pub(crate) fn playlist_track_context_items(
        &self,
        track: &crate::host::TrackItem,
        is_remote: bool,
    ) -> Vec<(String, FileIconKind, OwnedRight)> {
        Self::playlist_track_context_actions(track, is_remote)
            .into_iter()
            .map(|act| match act {
                PlaylistTrackCtxAction::Play => (
                    self.ts(StrKey::Play).to_string(),
                    FileIconKind::None,
                    OwnedRight::None,
                ),
                PlaylistTrackCtxAction::PlayNext => (
                    self.ts(StrKey::PlayNext).to_string(),
                    FileIconKind::None,
                    OwnedRight::None,
                ),
                PlaylistTrackCtxAction::AddToQueue => (
                    self.ts(StrKey::AddToQueue).to_string(),
                    FileIconKind::None,
                    OwnedRight::None,
                ),
                PlaylistTrackCtxAction::AddToPlaylist => (
                    self.ts(StrKey::AddToPlaylist).to_string(),
                    FileIconKind::None,
                    OwnedRight::None,
                ),
                PlaylistTrackCtxAction::DownloadOffline => (
                    self.ts(StrKey::Download).to_string(),
                    FileIconKind::None,
                    OwnedRight::None,
                ),
                PlaylistTrackCtxAction::RemoveOfflineCopy => (
                    self.ts(StrKey::RemoveOfflineCopy).to_string(),
                    FileIconKind::None,
                    OwnedRight::None,
                ),
                PlaylistTrackCtxAction::RemoveFromPlaylist => (
                    self.ts(StrKey::RemoveFromPlaylist).to_string(),
                    FileIconKind::None,
                    OwnedRight::None,
                ),
            })
            .collect()
    }

    fn right_summary_str(right: OwnedRight) -> String {
        match right {
            OwnedRight::None => String::new(),
            OwnedRight::Chevron => ">".to_string(),
            OwnedRight::Toggle(b) => if b { "ON" } else { "OFF" }.to_string(),
            OwnedRight::CycleValue(s) | OwnedRight::Value(s) | OwnedRight::ValueChevron(s) => s,
        }
    }

    pub(crate) fn autoeq_search_row_label(&self, query: &str) -> String {
        if query.is_empty() {
            self.ts(StrKey::AutoEqSearch).to_string()
        } else {
            format!("{}: {query}", self.ts(StrKey::AutoEqSearch))
        }
    }

    pub(crate) fn sound_menu_items(&self) -> Vec<(String, FileIconKind, OwnedRight)> {
        let hp35_lbl = match self.settings.dsp.hp35_low_shelf {
            1 => self.ts(StrKey::WarmthSubtle),
            2 => self.ts(StrKey::WarmthWarm),
            3 => self.ts(StrKey::WarmthDeep),
            _ => self.ts(StrKey::Off),
        };
        self.sound_menu_rows()
            .into_iter()
            .map(|act| match act {
                SoundRowAction::Equalizer => (
                    self.ts(StrKey::Equalizer).to_string(),
                    FileIconKind::None,
                    OwnedRight::Chevron,
                ),
                SoundRowAction::Effects => (
                    self.ts(StrKey::Effects).to_string(),
                    FileIconKind::None,
                    OwnedRight::Chevron,
                ),
                SoundRowAction::DjCrossfade => (
                    self.ts(StrKey::CrossfadeAutoDj).to_string(),
                    FileIconKind::None,
                    OwnedRight::Chevron,
                ),
                SoundRowAction::ReplayGain => (
                    "ReplayGain".to_string(),
                    FileIconKind::None,
                    OwnedRight::Chevron,
                ),
                SoundRowAction::SoundFont => (
                    self.ts(StrKey::SoundFont).to_string(),
                    FileIconKind::None,
                    OwnedRight::Chevron,
                ),
                SoundRowAction::HeadphoneWarmth => (
                    self.ts(StrKey::HeadphoneWarmth).to_string(),
                    FileIconKind::None,
                    OwnedRight::CycleValue(hp35_lbl.to_string()),
                ),
                SoundRowAction::DirectDac => (
                    self.ts(StrKey::DirectDac).to_string(),
                    FileIconKind::None,
                    OwnedRight::Toggle(self.settings.dsp.direct_dac_hw0),
                ),
                SoundRowAction::Balance => (
                    self.ts(StrKey::Balance).to_string(),
                    FileIconKind::None,
                    OwnedRight::CycleValue(format!("{}%", self.settings.dsp.balance_pct)),
                ),
                SoundRowAction::MenuClick => (
                    self.ts(StrKey::MenuClick).to_string(),
                    FileIconKind::None,
                    OwnedRight::Toggle(self.settings.dsp.menu_click),
                ),
            })
            .collect()
    }

    pub(crate) fn equalizer_menu_items(&self) -> Vec<(String, FileIconKind, OwnedRight)> {
        vec![
            (
                self.tr("Enable EQ", "Увімкнути EQ").to_string(),
                FileIconKind::None,
                OwnedRight::Toggle(self.settings.dsp.eq_enabled),
            ),
            (
                self.ts(StrKey::GraphicEqualizer).to_string(),
                FileIconKind::None,
                OwnedRight::Chevron,
            ),
            (
                self.ts(StrKey::AutoEq).to_string(),
                FileIconKind::None,
                OwnedRight::Chevron,
            ),
            (
                self.ts(StrKey::BrowseEqPresets).to_string(),
                FileIconKind::None,
                OwnedRight::Chevron,
            ),
            (
                self.ts(StrKey::ResetEq).to_string(),
                FileIconKind::None,
                OwnedRight::None,
            ),
        ]
    }

    pub(crate) fn effects_menu_items(&self) -> Vec<(String, FileIconKind, OwnedRight)> {
        vec![
            (
                self.tr("Enable", "Увімкнути").to_string(),
                FileIconKind::None,
                OwnedRight::Toggle(self.settings.dsp.fx_enabled),
            ),
            (
                self.tr("Speed", "Швидкість").to_string(),
                FileIconKind::None,
                OwnedRight::CycleValue(format_fx_speed(self.settings.dsp.speed_permille)),
            ),
            (
                self.tr("Tape Mode", "Режим касети").to_string(),
                FileIconKind::None,
                OwnedRight::Chevron,
            ),
            (
                self.tr("Reverb", "Реверберація").to_string(),
                FileIconKind::None,
                OwnedRight::Chevron,
            ),
            (
                self.tr("Delay", "Ділей").to_string(),
                FileIconKind::None,
                OwnedRight::Chevron,
            ),
            (
                self.tr("Chorus", "Хорус").to_string(),
                FileIconKind::None,
                OwnedRight::Chevron,
            ),
            (
                self.tr("Flanger", "Фленжер").to_string(),
                FileIconKind::None,
                OwnedRight::Chevron,
            ),
        ]
    }

    pub fn queue_view_summary(&self, sel: usize) -> (String, String, Vec<(String, String)>) {
        let (title, legend, rows) = self.build_queue_view(sel);
        let mapped = rows
            .into_iter()
            .map(|(lbl, _, right)| {
                let r = match right {
                    OwnedRight::Value(s) | OwnedRight::ValueChevron(s) => s,
                    _ => String::new(),
                };
                (lbl, r)
            })
            .collect();
        (title, legend, mapped)
    }

    pub(crate) fn build_queue_view(
        &self,
        sel: usize,
    ) -> (String, String, Vec<(String, FileIconKind, OwnedRight)>) {
        let base_title = self.ts(StrKey::Queue);
        let title = match self.queue.context().display_label(self.lang()) {
            Some(ctx) => format!("{base_title} · {ctx}"),
            None => base_title.to_string(),
        };
        if self.queue.is_empty() {
            return (
                title,
                String::new(),
                vec![(
                    self.ts(StrKey::QueueEmpty).to_string(),
                    FileIconKind::None,
                    OwnedRight::None,
                )],
            );
        }
        let len = self.queue.len();
        let clamped_sel = sel.min(len - 1);
        let legend = format!("{} / {}", clamped_sel + 1, len);
        let cur_idx = self.queue.current_index();
        let is_playing = self.play_mode == PlayMode::Play || self.audio_playing;
        let items = self
            .queue
            .entries()
            .iter()
            .enumerate()
            .map(|(idx, entry)| {
                let prefix = if idx == cur_idx {
                    if is_playing {
                        "» "
                    } else {
                        "|| "
                    }
                } else {
                    ""
                };
                let label = if !entry.artist.trim().is_empty() {
                    format!("{prefix}{} — {}", entry.title, entry.artist)
                } else {
                    format!("{prefix}{}", entry.title)
                };
                (
                    label,
                    FileIconKind::from_tag(&entry.track.codec),
                    OwnedRight::Value(fmt_ms(entry.duration_ms)),
                )
            })
            .collect();
        (title, legend, items)
    }

    fn render_list(
        &self,
        ui: &mut UiEngine,
        host: &dyn PlatformHost,
        title: &str,
        items: &[(String, FileIconKind, OwnedRight)],
        sel: usize,
    ) {
        self.render_list_with_legend(ui, host, title, "", items, sel);
    }

    fn render_list_with_legend(
        &self,
        ui: &mut UiEngine,
        host: &dyn PlatformHost,
        title: &str,
        legend: &str,
        items: &[(String, FileIconKind, OwnedRight)],
        sel: usize,
    ) {
        let total = items.len();
        let vis = LIST_VISIBLE_ROWS;
        let sel = sel.min(total.saturating_sub(1));
        let start = if total <= vis {
            0
        } else if sel >= vis {
            (sel + 1 - vis).min(total - vis)
        } else {
            0
        };
        let end = (start + vis).min(total);
        let rows: Vec<ListRow<'_>> = items[start..end]
            .iter()
            .enumerate()
            .map(|(i, (lbl, icon, right))| ListRow {
                label: lbl.as_str(),
                selected: start + i == sel,
                file_icon: icon.clone(),
                right: right.as_ref(),
            })
            .collect();

        let state = ListScreenState {
            theme: self.theme,
            header: self.header_state_with_legend(title, legend, host),
            rows,
            total_items: total,
            start_item: start,
            visible_items: vis,
        };
        ui.render_list_to_fbo(&state);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_frame(
        &mut self,
        pcm_interleaved: &[i16],
        sample_rate: u32,
        dt: f32,
        win_w: u32,
        win_h: u32,
        host: &mut dyn PlatformHost,
        ui: &mut UiEngine,
        viz: &mut VizEngine,
    ) {
        let Some(top) = self.stack.last().cloned() else {
            return;
        };

        if matches!(top, Screen::VisualizerActive) {
            self.viz_fade = (self.viz_fade + dt * 2.8).min(1.0);
            let is_dvd_bounce = !self.viz_custom
                && VIZ_PRESETS
                    .get(self.viz_preset)
                    .is_some_and(|p| p.id == "dvd_bounce");
            if is_dvd_bounce {
                let eff_theme = if self.settings.invert_visualizer {
                    uipod_ui::ThemeColors {
                        bg_rgb: self.theme.fg_rgb,
                        fg_rgb: self.theme.bg_rgb,
                        fg1_rgb: self.theme.fg2_rgb,
                        fg2_rgb: self.theme.fg1_rgb,
                    }
                } else {
                    self.theme
                };
                let effective_pos_ms = if self.seek_active {
                    self.scrub_pos_ms.round() as u32
                } else {
                    self.pos_ms
                };
                self.bounce_viz.step_and_render_ui(
                    ui,
                    eff_theme,
                    dt,
                    self.play_mode == PlayMode::Play,
                    effective_pos_ms,
                    pcm_interleaved,
                    sample_rate,
                    win_w,
                    win_h,
                    self.viz_fade,
                    self.theme.bg_rgb,
                );
                ui.render_volume_popup_over_screen(win_w, win_h, self.theme, self.clock_ms);
                return;
            }

            let prog = if self.dur_ms > 0 {
                if self.seek_active {
                    (self.scrub_pos_ms / self.dur_ms as f64).clamp(0.0, 1.0) as f32
                } else {
                    (self.pos_ms as f32 / self.dur_ms as f32).clamp(0.0, 1.0)
                }
            } else {
                0.0
            };
            let transport_speed = match self.play_mode {
                PlayMode::FastForward => 6.5,
                PlayMode::Rewind => -6.5,
                PlayMode::Play => {
                    if self.settings.dsp.fx_enabled {
                        self.settings.dsp.speed_pct as f32 / 100.0
                    } else {
                        1.0
                    }
                }
                _ => 0.0,
            };
            viz.set_invert(self.settings.invert_visualizer);
            unsafe {
                viz.render_frame(
                    pcm_interleaved,
                    sample_rate,
                    dt,
                    win_w as i32,
                    win_h as i32,
                    self.theme,
                    self.viz_fade,
                    prog,
                    transport_speed,
                );
            }
            ui.render_volume_popup_over_screen(win_w, win_h, self.theme, self.clock_ms);
            return;
        }

        if matches!(top, Screen::PluginActive) && host.uses_in_process_plugins() {
            let title_s = host.wasm_plugin_title(self.is_uk());
            let hdr = self.header_state(&title_s, host);
            host.wasm_plugin_render(ui, self.theme, &hdr, self.is_uk(), win_w, win_h);
            ui.present_fbo_transition(
                win_w,
                win_h,
                self.settings.transition_kind,
                self.trans_t,
                self.trans_dir,
            );
            return;
        }

        if let Screen::VideoPlayer { ref title, .. } = top {
            let st = host.video_poll_state(0.0);
            let sub_line = host.video_current_subtitle_line(self.is_uk());
            if st.uses_hw_underlay {
                ui.plugin_begin(self.theme, self.theme.bg_rgb, None);
                if let Some(ref cue) = sub_line {
                    ui.plugin_draw_text(512.0, 620.0, cue, 28.0, 2, 1, self.theme.fg_rgb);
                }
                let prog = (st.pos_ms as f32 / st.dur_ms.max(1) as f32).clamp(0.0, 1.0);
                ui.plugin_draw_progress_bar(self.theme, 48.0, 656.0, 928.0, 22.0, prog);
                let elapsed = fmt_ms(st.pos_ms);
                let rem = format!("-{}", fmt_ms(st.dur_ms.saturating_sub(st.pos_ms)));
                ui.plugin_draw_text(48.0, 708.0, &elapsed, 28.0, 2, 0, self.theme.fg_rgb);
                ui.plugin_draw_text(976.0, 708.0, &rem, 28.0, 2, 2, self.theme.fg_rgb);
                ui.present_video_overlay_gpu(win_w, win_h, 176);
                ui.render_volume_popup_over_screen(win_w, win_h, self.theme, self.clock_ms);
                return;
            }

            let mut hdr = self.header_state(title, host);
            hdr.play_mode = if st.paused {
                PlayMode::Pause
            } else {
                PlayMode::Play
            };
            ui.plugin_begin(self.theme, self.theme.bg_rgb, Some(&hdr));

            let aspect_w = if st.aspect_stretch { 960.0f32 } else { 768.0f32 };
            let vx = (1024.0 - aspect_w) * 0.5;
            let vy = 148.0f32;
            let vh = 460.0f32;
            ui.plugin_stroke_rect(vx, vy, aspect_w, vh, 12.0, 4.0, self.theme.fg1_rgb);
            let phase = (st.pos_ms as f32 / 1000.0) * 1.4;
            for i in 0..5 {
                let r = 34.0 + ((phase + i as f32 * 0.6).fract()) * 160.0;
                ui.plugin_stroke_rect(
                    512.0 - r * 1.3,
                    vy + vh * 0.5 - r * 0.72,
                    r * 2.6,
                    r * 1.44,
                    16.0,
                    3.0,
                    if i % 2 == 0 {
                        self.theme.fg2_rgb
                    } else {
                        self.theme.fg1_rgb
                    },
                );
            }
            ui.plugin_draw_text(
                512.0,
                vy + vh * 0.5,
                "CYBERIA // 4:3 VIDEO",
                34.0,
                3,
                1,
                self.theme.fg_rgb,
            );
            if let Some(ref cue) = sub_line {
                ui.plugin_draw_text(512.0, vy + vh - 38.0, cue, 28.0, 2, 1, self.theme.fg_rgb);
            }

            let prog = (st.pos_ms as f32 / st.dur_ms.max(1) as f32).clamp(0.0, 1.0);
            ui.plugin_draw_progress_bar(self.theme, 48.0, 646.0, 928.0, 22.0, prog);
            let elapsed = fmt_ms(st.pos_ms);
            let rem = format!("-{}", fmt_ms(st.dur_ms.saturating_sub(st.pos_ms)));
            ui.plugin_draw_text(48.0, 698.0, &elapsed, 28.0, 2, 0, self.theme.fg_rgb);
            ui.plugin_draw_text(
                512.0,
                698.0,
                self.tr(
                    "Hold A / Menu: Video Settings",
                    "Утрим. A / Menu: Налаштування Відео",
                ),
                24.0,
                1,
                1,
                self.theme.fg2_rgb,
            );
            ui.plugin_draw_text(976.0, 698.0, &rem, 28.0, 2, 2, self.theme.fg_rgb);
            ui.present_fbo_transition(
                win_w,
                win_h,
                self.settings.transition_kind,
                self.trans_t,
                self.trans_dir,
            );
            return;
        }

        match top {
            Screen::MainMenu { sel } => {
                let rows = self.visible_main_rows();
                let items: Vec<_> = rows
                    .iter()
                    .map(|r| match *r {
                        MainRowAction::Toggleable(id) => {
                            let right = if id == crate::i18n::MainMenuId::Shuffle {
                                OwnedRight::None
                            } else {
                                OwnedRight::Chevron
                            };
                            (
                                self.main_menu_label(id).to_string(),
                                FileIconKind::None,
                                right,
                            )
                        }
                        MainRowAction::Settings => (
                            self.ts(StrKey::Settings).to_string(),
                            FileIconKind::None,
                            OwnedRight::Chevron,
                        ),
                        MainRowAction::NowPlaying => (
                            self.ts(StrKey::NowPlaying).to_string(),
                            FileIconKind::None,
                            OwnedRight::None,
                        ),
                    })
                    .collect();
                self.render_list(ui, host, "UIPod", &items, sel);
            }

            Screen::Browse { path, sel } => {
                let entries = Self::browse_visible_entries(host, &path);
                let items: Vec<_> = if entries.is_empty() {
                    vec![(
                        self.ts(StrKey::EmptyFolder).to_string(),
                        FileIconKind::None,
                        OwnedRight::None,
                    )]
                } else {
                    entries
                        .into_iter()
                        .map(|e| {
                            let kind = crate::filetypes::resolve_fs_entry_kind(&e);
                            let icon = crate::filetypes::file_icon_for_fs_entry(&e);
                            let right = if kind == FsEntryKind::Dir {
                                OwnedRight::Chevron
                            } else {
                                let s = e.format_size_label();
                                if s.is_empty() {
                                    OwnedRight::None
                                } else {
                                    OwnedRight::Value(s)
                                }
                            };
                            (e.name, icon, right)
                        })
                        .collect()
                };
                self.render_list(ui, host, &path, &items, sel);
            }

            Screen::BrowseContextMenu { entry, sel, .. } => {
                let items: Vec<_> = Self::browse_context_actions(&entry)
                    .into_iter()
                    .map(|act| {
                        let lbl = match act {
                            BrowseCtxAction::Open => self.ts(StrKey::Open),
                            BrowseCtxAction::Play => self.ts(StrKey::Play),
                            BrowseCtxAction::Shuffle => self.ts(StrKey::Shuffle),
                            BrowseCtxAction::PlayNext => self.ts(StrKey::PlayNext),
                            BrowseCtxAction::AddToQueue => self.ts(StrKey::AddToQueue),
                            BrowseCtxAction::AddToPlaylist => self.ts(StrKey::AddToPlaylist),
                            BrowseCtxAction::Rename => self.ts(StrKey::Rename),
                            BrowseCtxAction::Delete => self.ts(StrKey::Delete),
                        };
                        (lbl.to_string(), FileIconKind::None, OwnedRight::None)
                    })
                    .collect();
                self.render_list(ui, host, &entry.name, &items, sel);
            }

            Screen::NsfContainer { container_uri, sel } => {
                let (music, sfx, game_title) = Self::nsf_split_subtracks(host, &container_uri);
                let mut items = Vec::with_capacity(music.len() + 2);
                if !music.is_empty() {
                    items.push((
                        self.tr("Shuffle Game Music", "Перемішати музику гри")
                            .to_string(),
                        FileIconKind::None,
                        OwnedRight::None,
                    ));
                    for (pos, t) in music.iter().enumerate() {
                        let label = if has_leading_track_num(&t.title) {
                            t.title.clone()
                        } else {
                            format!("{:02}. {}", pos + 1, t.title)
                        };
                        items.push((
                            label,
                            FileIconKind::from_tag("NSF"),
                            OwnedRight::Value(fmt_ms(t.duration_ms)),
                        ));
                    }
                }
                if !sfx.is_empty() {
                    let sfx_lbl = if self.is_uk() {
                        format!("Звукові ефекти ({})", sfx.len())
                    } else {
                        format!("Sound Effects ({})", sfx.len())
                    };
                    items.push((sfx_lbl, FileIconKind::Folder, OwnedRight::Chevron));
                }
                self.render_list(ui, host, &game_title, &items, sel);
            }

            Screen::NsfSfx { container_uri, sel } => {
                let (_, sfx, _) = Self::nsf_split_subtracks(host, &container_uri);
                let title = if self.is_uk() {
                    format!("Звукові ефекти ({})", sfx.len())
                } else {
                    format!("Sound Effects ({})", sfx.len())
                };
                let items: Vec<_> = sfx
                    .iter()
                    .enumerate()
                    .map(|(pos, t)| {
                        let def_name =
                            format!("Track {:02}", t.nsf_subtrack.unwrap_or(pos as u16) + 1);
                        let lbl = if t.title.eq_ignore_ascii_case(&def_name) {
                            format!("SFX {:02}", pos + 1)
                        } else {
                            format!("SFX {:02} - {}", pos + 1, t.title)
                        };
                        (
                            lbl,
                            FileIconKind::from_tag("NSF"),
                            OwnedRight::Value(fmt_ms(t.duration_ms)),
                        )
                    })
                    .collect();
                self.render_list(ui, host, &title, &items, sel);
            }

            Screen::ExtrasMenu { sel } => {
                let items = vec![
                    (
                        self.tr("Plugins", "Плагіни").to_string(),
                        FileIconKind::None,
                        OwnedRight::Chevron,
                    ),
                    (
                        self.ts(StrKey::Downloads).to_string(),
                        FileIconKind::None,
                        OwnedRight::Chevron,
                    ),
                ];
                self.render_list(ui, host, self.tr("Extras", "Екстра"), &items, sel);
            }

            Screen::PluginsHub { sel } => {
                let c0 = host.list_plugins_by_category(0).len();
                let c1 = host.list_plugins_by_category(1).len();
                let c2 = host.list_plugins_by_category(2).len();
                let c3 = host.list_plugins_by_category(3).len();
                let items = vec![
                    (
                        self.tr("Games", "Ігри").to_string(),
                        FileIconKind::None,
                        OwnedRight::Value(c0.to_string()),
                    ),
                    (
                        self.tr("Apps", "Програми").to_string(),
                        FileIconKind::None,
                        OwnedRight::Value(c1.to_string()),
                    ),
                    (
                        self.tr("Demos", "Демо").to_string(),
                        FileIconKind::None,
                        OwnedRight::Value(c2.to_string()),
                    ),
                    (
                        self.tr("Viewers", "Переглядачі").to_string(),
                        FileIconKind::None,
                        OwnedRight::Value(c3.to_string()),
                    ),
                    (
                        self.tr("Rescan Plugins", "Оновити плагіни").to_string(),
                        FileIconKind::None,
                        OwnedRight::None,
                    ),
                ];
                self.render_list(ui, host, self.tr("Plugins", "Плагіни"), &items, sel);
            }

            Screen::PluginCategory { cat, sel } => {
                let title = match cat {
                    0 => self.tr("Games", "Ігри"),
                    1 => self.tr("Apps", "Програми"),
                    2 => self.tr("Demos", "Демо"),
                    _ => self.tr("Viewers", "Переглядачі"),
                };
                let entries = host.list_plugins_by_category(cat);
                let items: Vec<_> = entries
                    .into_iter()
                    .map(|p| {
                        let lbl = if self.is_uk() && !p.name_uk.is_empty() {
                            p.name_uk
                        } else {
                            p.name_en
                        };
                        (lbl, FileIconKind::Text("PLG".into()), OwnedRight::None)
                    })
                    .collect();
                self.render_list(ui, host, title, &items, sel);
            }

            Screen::Downloads { sel } => {
                let (done, total, rows) = host.list_downloads();
                let title = if total > 0 {
                    format!("{} ({done}/{total})", self.ts(StrKey::Downloads))
                } else {
                    self.ts(StrKey::Downloads).to_string()
                };
                let mut items: Vec<_> = if rows.is_empty() {
                    vec![(
                        self.ts(StrKey::NoDownloads).to_string(),
                        FileIconKind::None,
                        OwnedRight::None,
                    )]
                } else {
                    rows.into_iter()
                        .map(|r| {
                            let st_lbl = match r.state {
                                DownloadItemState::Queued => {
                                    self.tr("Queued", "У черзі").to_string()
                                }
                                DownloadItemState::Downloading { pct } => format!("{pct}%"),
                                DownloadItemState::Done => self.tr("Done", "Готово").to_string(),
                                DownloadItemState::Failed(_) => {
                                    self.tr("Failed", "Помилка").to_string()
                                }
                            };
                            (r.title, FileIconKind::None, OwnedRight::Value(st_lbl))
                        })
                        .collect()
                };
                if total > 0 || items.len() > 1 || items[0].0 != self.ts(StrKey::NoDownloads) {
                    items.push((
                        self.ts(StrKey::ClearFinishedDownloads).to_string(),
                        FileIconKind::None,
                        OwnedRight::None,
                    ));
                }
                self.render_list(ui, host, &title, &items, sel);
            }

            Screen::DownloadContextMenu { title, sel, .. } => {
                let items = vec![
                    (
                        self.ts(StrKey::CancelDownload).to_string(),
                        FileIconKind::None,
                        OwnedRight::None,
                    ),
                    (
                        self.ts(StrKey::ClearFinishedDownloads).to_string(),
                        FileIconKind::None,
                        OwnedRight::None,
                    ),
                ];
                self.render_list(ui, host, &title, &items, sel);
            }

            Screen::VideosList { sel } => {
                let movies = host.list_movies();
                let items: Vec<_> = movies
                    .into_iter()
                    .map(|m| {
                        (
                            m.title,
                            FileIconKind::Video("MP4".into()),
                            OwnedRight::Value(fmt_ms(m.duration_ms)),
                        )
                    })
                    .collect();
                self.render_list(ui, host, self.tr("Videos", "Відео"), &items, sel);
            }

            Screen::TvShows { sel } => {
                let shows = host.list_tv_shows();
                let items: Vec<_> = shows
                    .into_iter()
                    .map(|s| {
                        (
                            s.title,
                            FileIconKind::Folder,
                            OwnedRight::ValueChevron(format!("{}", s.season_count)),
                        )
                    })
                    .collect();
                self.render_list(ui, host, self.ts(StrKey::Series), &items, sel);
            }

            Screen::TvSeasons {
                show_id,
                show_title,
                sel,
            } => {
                let seasons = host.list_tv_seasons(&show_id);
                let items: Vec<_> = seasons
                    .into_iter()
                    .map(|sn| {
                        (
                            sn.title,
                            FileIconKind::Folder,
                            OwnedRight::ValueChevron(format!("{}", sn.episode_count)),
                        )
                    })
                    .collect();
                self.render_list(ui, host, &show_title, &items, sel);
            }

            Screen::TvEpisodes {
                season_id,
                season_title,
                sel,
            } => {
                let eps = host.list_tv_episodes(&season_id);
                let items: Vec<_> = eps
                    .into_iter()
                    .map(|ep| {
                        let lbl = if ep.episode_number > 0 {
                            format!("{:02}. {}", ep.episode_number, ep.title)
                        } else {
                            ep.title
                        };
                        (
                            lbl,
                            FileIconKind::Video("MP4".into()),
                            OwnedRight::Value(fmt_ms(ep.duration_ms)),
                        )
                    })
                    .collect();
                self.render_list(ui, host, &season_title, &items, sel);
            }

            Screen::VideoContextMenu { sel } => {
                let st = host.video_poll_state(0.0);
                let aspect_lbl = if st.aspect_stretch {
                    self.tr("Stretch", "Розтягнути")
                } else {
                    self.tr("Fit", "Пропорційно")
                };
                let audio_lbl = if st.audio_track_label.is_empty() {
                    "Track 1".to_string()
                } else {
                    st.audio_track_label
                };
                let sub_lbl = if st.subtitle_track_label.is_empty() {
                    self.ts(StrKey::Off).to_string()
                } else {
                    st.subtitle_track_label
                };
                let items = vec![
                    (
                        self.tr("Aspect Fit", "Формат кадру").to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(aspect_lbl.to_string()),
                    ),
                    (
                        self.tr("Audio Track", "Аудіодоріжка").to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(audio_lbl),
                    ),
                    (
                        self.tr("Subtitles", "Субтитри").to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(sub_lbl),
                    ),
                ];
                self.render_list(
                    ui,
                    host,
                    self.tr("Video Settings", "Налаштування Відео"),
                    &items,
                    sel,
                );
            }

            Screen::TrackContextMenu {
                title,
                tracks,
                start_idx,
                is_container,
                sel,
                ..
            } => {
                let items = self.track_context_items(&tracks, start_idx, is_container);
                self.render_list(ui, host, &title, &items, sel);
            }

            Screen::EmptySection {
                title_en,
                title_uk,
                hint_en,
                hint_uk,
            } => {
                let title = self.tr(title_en, title_uk);
                let hint = self.tr(hint_en, hint_uk);
                let hdr = self.header_state(title, host);
                ui.plugin_begin(self.theme, self.theme.bg_rgb, Some(&hdr));
                ui.plugin_draw_text(512.0, 420.0, hint, 34.0, 1, 1, self.theme.fg2_rgb);
            }

            Screen::Artists { sel } => {
                let items: Vec<_> = host
                    .library_artists()
                    .into_iter()
                    .map(|a| (a, FileIconKind::None, OwnedRight::Chevron))
                    .collect();
                self.render_list(ui, host, self.tr("Artists", "Артисти"), &items, sel);
            }

            Screen::ArtistAlbums { artist, sel } => {
                let items = self.artist_albums_items(&artist, host);
                let hdr = if artist.is_empty() {
                    self.ts(StrKey::UnknownArtist)
                } else {
                    artist.as_str()
                };
                self.render_list(ui, host, hdr, &items, sel);
            }

            Screen::ArtistSongs { artist, sel } => {
                let songs = host.library_songs(&LibrarySongFilter {
                    artist: Some(artist.clone()),
                    ..Default::default()
                });
                let items: Vec<_> = songs
                    .into_iter()
                    .map(|t| {
                        (
                            t.title,
                            FileIconKind::from_tag(&t.codec),
                            OwnedRight::Value(fmt_ms(t.duration_ms)),
                        )
                    })
                    .collect();
                self.render_list(ui, host, &artist, &items, sel);
            }

            Screen::Albums { sel } => {
                let items: Vec<_> = host
                    .library_albums(None)
                    .into_iter()
                    .map(|a| (a, FileIconKind::None, OwnedRight::Chevron))
                    .collect();
                self.render_list(ui, host, self.tr("Albums", "Альбоми"), &items, sel);
            }

            Screen::AlbumSongs {
                artist,
                album,
                sel,
            } => {
                let songs = host.library_songs(&LibrarySongFilter {
                    artist,
                    album: Some(album.clone()),
                    ..Default::default()
                });
                let items: Vec<_> = songs
                    .into_iter()
                    .map(|t| {
                        (
                            t.title,
                            FileIconKind::from_tag(&t.codec),
                            OwnedRight::Value(fmt_ms(t.duration_ms)),
                        )
                    })
                    .collect();
                let hdr = if album.is_empty() {
                    self.ts(StrKey::UnknownAlbum)
                } else {
                    album.as_str()
                };
                self.render_list(ui, host, hdr, &items, sel);
            }

            Screen::Genres { sel } => {
                let items: Vec<_> = host
                    .library_genres()
                    .into_iter()
                    .map(|g| (g, FileIconKind::None, OwnedRight::Chevron))
                    .collect();
                self.render_list(ui, host, self.tr("Genres", "Жанри"), &items, sel);
            }

            Screen::GenreSongs { genre, sel } => {
                let songs = host.library_songs(&LibrarySongFilter {
                    genre: Some(genre.clone()),
                    ..Default::default()
                });
                let items: Vec<_> = songs
                    .into_iter()
                    .map(|t| {
                        (
                            t.title,
                            FileIconKind::from_tag(&t.codec),
                            OwnedRight::Value(fmt_ms(t.duration_ms)),
                        )
                    })
                    .collect();
                self.render_list(ui, host, &genre, &items, sel);
            }

            Screen::AllSongs { sel } => {
                let songs = host.library_songs(&LibrarySongFilter::default());
                let items: Vec<_> = songs
                    .into_iter()
                    .map(|t| {
                        (
                            format!("{} — {}", t.title, t.artist),
                            FileIconKind::from_tag(&t.codec),
                            OwnedRight::Value(fmt_ms(t.duration_ms)),
                        )
                    })
                    .collect();
                self.render_list(ui, host, self.tr("Songs", "Пісні"), &items, sel);
            }

            Screen::Podcasts { sel } => {
                let list = host.podcasts_list();
                let items: Vec<_> = list
                    .into_iter()
                    .map(|t| {
                        let right_str = if let Some(bm) = host.get_resume_bookmark_ms(&t.uri) {
                            format!("{}/{}", fmt_ms(bm), fmt_ms(t.duration_ms))
                        } else {
                            fmt_ms(t.duration_ms)
                        };
                        (
                            t.title,
                            FileIconKind::from_tag(&t.codec),
                            OwnedRight::Value(right_str),
                        )
                    })
                    .collect();
                self.render_list(ui, host, self.ts(StrKey::Podcasts), &items, sel);
            }

            Screen::Audiobooks { sel } => {
                let list = host.audiobooks_list();
                let items: Vec<_> = list
                    .into_iter()
                    .map(|t| {
                        let right_str = if let Some(bm) = host.get_resume_bookmark_ms(&t.uri) {
                            format!("{}/{}", fmt_ms(bm), fmt_ms(t.duration_ms))
                        } else {
                            fmt_ms(t.duration_ms)
                        };
                        (
                            t.title,
                            FileIconKind::from_tag(&t.codec),
                            OwnedRight::Value(right_str),
                        )
                    })
                    .collect();
                self.render_list(ui, host, self.ts(StrKey::Audiobooks), &items, sel);
            }

            Screen::Playlists { sel } => {
                let items = self.playlists_items(host);
                self.render_list(ui, host, self.tr("Playlists", "Плейлисти"), &items, sel);
            }

            Screen::Queue { sel } => {
                let (title, legend, items) = self.build_queue_view(sel);
                self.render_list_with_legend(ui, host, &title, &legend, &items, sel);
            }

            Screen::QueueContextMenu { target_idx, sel } => {
                let hdr = self
                    .queue
                    .entries()
                    .get(target_idx)
                    .map(|e| e.title.clone())
                    .unwrap_or_else(|| self.ts(StrKey::Queue).to_string());
                let items: Vec<_> = self
                    .queue_context_actions(target_idx)
                    .into_iter()
                    .map(|act| {
                        let lbl = match act {
                            QueueCtxAction::PlayNow => self.ts(StrKey::PlayNow),
                            QueueCtxAction::PlayNext => self.ts(StrKey::PlayNext),
                            QueueCtxAction::RemoveFromQueue => self.ts(StrKey::RemoveFromQueue),
                            QueueCtxAction::ClearUpcoming => self.ts(StrKey::ClearUpcoming),
                            QueueCtxAction::ClearQueue => self.ts(StrKey::ClearQueue),
                            QueueCtxAction::SaveAsPlaylist => self.ts(StrKey::SaveAsPlaylist),
                        };
                        (lbl.to_string(), FileIconKind::None, OwnedRight::None)
                    })
                    .collect();
                self.render_list(ui, host, &hdr, &items, sel);
            }

            Screen::PlaylistTracks {
                playlist_id,
                title,
                sel,
                ..
            } => {
                let tracks = host.playlist_tracks(&playlist_id);
                let items: Vec<_> = if tracks.is_empty() {
                    vec![(
                        self.ts(StrKey::EmptyPlaylist).to_string(),
                        FileIconKind::None,
                        OwnedRight::None,
                    )]
                } else {
                    tracks
                        .into_iter()
                        .map(|t| {
                            (
                                t.title,
                                FileIconKind::from_tag(&t.codec),
                                OwnedRight::Value(fmt_ms(t.duration_ms)),
                            )
                        })
                        .collect()
                };
                self.render_list(ui, host, &title, &items, sel);
            }

            Screen::PlaylistContextMenu {
                playlist_id,
                title,
                is_remote,
                sel,
            } => {
                let tracks = host.playlist_tracks(&playlist_id);
                let items = self.playlist_context_items(&tracks, is_remote);
                self.render_list(ui, host, &title, &items, sel);
            }

            Screen::PlaylistTrackContextMenu {
                track,
                is_remote,
                sel,
                ..
            } => {
                let items = self.playlist_track_context_items(&track, is_remote);
                self.render_list(ui, host, &track.title, &items, sel);
            }

            Screen::AddToPlaylistPicker { sel, .. } => {
                let items = self.add_to_playlist_items(host);
                self.render_list(ui, host, self.ts(StrKey::SelectPlaylist), &items, sel);
            }

            Screen::NowPlaying => {
                let tel = self.last_telemetry.clone();
                let render_pos_ms = if self.seek_active {
                    (self.scrub_pos_ms as u32).min(self.dur_ms)
                } else {
                    self.pos_ms
                };
                let (disp_pos, disp_total) = if !self.queue.is_empty() {
                    (self.queue.current_index() + 1, self.queue.len())
                } else {
                    ((tel.queue_index + 1).max(1), tel.queue_len.max(1))
                };
                let scrub_ch_title = if self.seek_active {
                    let chs = host.current_chapters();
                    super::find_chapter_in_slice(chs, render_pos_ms as u64)
                        .and_then(|idx| chs.get(idx))
                        .map(|ch| ch.title.as_str())
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                } else {
                    None
                };
                let eff_ch_title = scrub_ch_title.as_ref().or(tel.chapter_title.as_ref());
                let ctx_sub = self
                    .queue
                    .context()
                    .display_label(self.lang())
                    .filter(|c| !c.is_empty() && c != &tel.album);
                let track_pos = if let Some(ch_title) = eff_ch_title {
                    format!(
                        "{} {} {} · {}",
                        disp_pos,
                        self.tr("of", "з"),
                        disp_total,
                        ch_title
                    )
                } else if let Some(ctx) = ctx_sub {
                    format!("{} {} {} · {}", disp_pos, self.tr("of", "з"), disp_total, ctx)
                } else {
                    format!("{} {} {}", disp_pos, self.tr("of", "з"), disp_total)
                };
                let elapsed = fmt_ms(render_pos_ms);
                let rem_ms = self.dur_ms.saturating_sub(render_pos_ms);
                let remaining = format!("-{}", fmt_ms(rem_ms));
                let progress = if self.dur_ms > 0 {
                    if self.seek_active {
                        (self.scrub_pos_ms / self.dur_ms as f64).clamp(0.0, 1.0) as f32
                    } else {
                        (render_pos_ms as f32 / self.dur_ms as f32).clamp(0.0, 1.0)
                    }
                } else {
                    0.0
                };

                let is_nsf = tel.is_nsf
                    || tel.codec.eq_ignore_ascii_case("NSF")
                    || host.get_nsf_chip_flags().is_some();
                let cflags = self
                    .active_nsf_chip_flags_for_ui(host)
                    .unwrap_or(ChipFlags(tel.nsf_chip_flags));
                let nsf_badge = if is_nsf {
                    cflags.primary_badge_label()
                } else {
                    ""
                };
                let nsf_loop_progress = if is_nsf {
                    tel.nsf_loop_ms
                        .filter(|&lp| lp > 0 && self.dur_ms > lp)
                        .map(|lp| (lp as f32 / self.dur_ms as f32).clamp(0.02, 0.98))
                } else {
                    None
                };
                let descs: &[uipod_nsf::ChannelDescriptor] = if is_nsf {
                    cflags.channel_descriptors()
                } else {
                    &[]
                };
                let mute_mask = host.get_nsf_mute_mask();
                let apu_tel = tel.nsf_apu.unwrap_or_default();
                let playing_now = self.play_mode == PlayMode::Play;
                let pills: Vec<NsfApuPill<'_>> = descs
                    .iter()
                    .enumerate()
                    .map(|(i, d)| {
                        let muted = (mute_mask & (1u16 << d.bit_index)) != 0;
                        let volume = if !muted && playing_now && i < apu_tel.channel_count as usize
                        {
                            apu_tel.channels[i].volume.clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        let active = !muted
                            && playing_now
                            && i < apu_tel.channel_count as usize
                            && apu_tel.channels[i].active != 0
                            && volume > 0.02;
                        NsfApuPill {
                            short_code: d.short_code,
                            active,
                            muted,
                            volume,
                        }
                    })
                    .collect();

                let dj_label = tel.dj_status_pill.as_deref().unwrap_or("");
                let endless = is_nsf && host.get_nsf_endless_loop();
                let samplerate_str = if !tel.samplerate_label.is_empty() {
                    tel.samplerate_label.clone()
                } else if tel.sample_rate_hz > 0 {
                    format!("{:.1}kHz", tel.sample_rate_hz as f32 / 1000.0)
                } else {
                    String::new()
                };

                let hdr = self.header_state(self.ts(StrKey::NowPlaying), host);
                let host_art = if tel.album_art_rgb.is_none() {
                    host.get_current_album_art_rgb().map(|(_, _, b)| b)
                } else {
                    None
                };
                let art_slice = tel.album_art_rgb.as_deref().or(host_art);

                let is_buffering = tel.is_buffering && !self.seek_active;
                let center_status = if is_buffering {
                    self.ts(StrKey::Buffering)
                } else {
                    ""
                };
                let period = uipod_ui::layout::seekbar_buffering_spec::PERIOD_MS;
                let buffering_phase = ((self.clock_ms % period) as f32) / (period as f32);

                let state = NowPlayingState {
                    theme: self.theme,
                    header: hdr,
                    track_pos_label: &track_pos,
                    eq_enabled: self.settings.dsp.eq_enabled,
                    title: &tel.title,
                    artist: &tel.artist,
                    album: &tel.album,
                    codec_label: &tel.codec,
                    bitdepth_label: &tel.bitdepth,
                    samplerate_label: &samplerate_str,
                    progress,
                    elapsed_label: &elapsed,
                    remaining_label: &remaining,
                    center_status_label: center_status,
                    art_rgb24: art_slice,
                    mono_album_art: self.settings.mono_album_art,
                    alt_layout: self.settings.alt_now_playing,
                    is_nsf,
                    nsf_chip_badge: nsf_badge,
                    nsf_loop_progress,
                    nsf_endless_loop: endless,
                    nsf_channels: &pills,
                    dj_status_label: dj_label,
                    dj_progress: tel.dj_progress,
                    dj_bass_swap_flash: tel.dj_bass_swap_flash,
                    is_buffering,
                    buffering_phase,
                };
                ui.render_now_playing_to_fbo(&state);
            }

            Screen::NowPlayingContext { sel } => {
                let items = self.now_playing_context_items(host);
                self.render_list(ui, host, self.ts(StrKey::NowPlaying), &items, sel);
            }

            Screen::ChaptersList { sel } => {
                let active_idx = self.last_telemetry.active_chapter_idx;
                let chapters = host.current_chapters().to_vec();
                let items: Vec<_> = chapters
                    .iter()
                    .enumerate()
                    .map(|(i, ch)| {
                        let num = if ch.number > 0 {
                            ch.number as usize
                        } else {
                            i + 1
                        };
                        let prefix = if active_idx == Some(i) { "▶ " } else { "" };
                        (
                            format!("{prefix}{num:02}. {}", ch.title),
                            FileIconKind::None,
                            OwnedRight::Value(fmt_ms(ch.start_ms as u32)),
                        )
                    })
                    .collect();
                self.render_list(ui, host, self.ts(StrKey::Chapters), &items, sel);
            }

            Screen::SoundFontPicker { sel } => {
                let sfs = host.list_soundfonts();
                let items: Vec<_> = sfs
                    .into_iter()
                    .map(|sf| {
                        let name = if sf.path.is_none() {
                            self.ts(StrKey::DefaultSoundFont).to_string()
                        } else {
                            sf.name
                        };
                        let right = if sf.active {
                            OwnedRight::Value(self.ts(StrKey::Active).to_string())
                        } else {
                            OwnedRight::None
                        };
                        let icon = if sf.path.is_some() {
                            FileIconKind::from_tag("SF2")
                        } else {
                            FileIconKind::None
                        };
                        (name, icon, right)
                    })
                    .collect();
                self.render_list(ui, host, self.ts(StrKey::SoundFont), &items, sel);
            }

            Screen::NsfChannels { sel } => {
                let cflags = self.active_nsf_chip_flags_for_ui(host).unwrap_or(ChipFlags(0));
                let descs = cflags.channel_descriptors();
                let mute_mask = host.get_nsf_mute_mask();
                let mut valid_mask = 0u16;
                for d in descs {
                    valid_mask |= 1u16 << d.bit_index;
                }
                let apu_tel = self.last_telemetry.nsf_apu.unwrap_or_default();
                let playing_now = self.play_mode == PlayMode::Play;
                let total_items = descs.len() + 1;
                let vis = LIST_VISIBLE_ROWS;
                let sel = sel.min(total_items.saturating_sub(1));
                let start = if total_items <= vis {
                    0
                } else if sel >= vis {
                    (sel + 1 - vis).min(total_items - vis)
                } else {
                    0
                };
                let enable_all_lbl = self.ts(StrKey::EnableAllChannels);
                let footer_hint = self.tr(
                    "A: Toggle  ·  Hold A: Solo  ·  X: Enable All",
                    "A: Перемкнути  ·  Утрим. A: Соло  ·  X: Усі УВІМК",
                );

                let rows: Vec<NsfChannelRow<'_>> = descs
                    .iter()
                    .enumerate()
                    .map(|(idx, d)| {
                        let bit = 1u16 << d.bit_index;
                        let enabled = (mute_mask & bit) == 0;
                        let soloed =
                            descs.len() > 1 && (mute_mask & valid_mask) == (valid_mask & !bit);
                        let volume =
                            if enabled && playing_now && idx < apu_tel.channel_count as usize {
                                apu_tel.channels[idx].volume.clamp(0.0, 1.0)
                            } else {
                                0.0
                            };
                        let active = enabled && volume > 0.02;
                        NsfChannelRow {
                            short_code: d.short_code,
                            display_name: d.display_name,
                            enabled,
                            soloed,
                            active,
                            volume,
                            selected: idx == sel,
                        }
                    })
                    .collect();

                let state = NsfChannelsState {
                    theme: self.theme,
                    header: self.header_state(self.ts(StrKey::Channels), host),
                    channels: &rows,
                    enable_all_label: enable_all_lbl,
                    enable_all_selected: sel == descs.len(),
                    footer_hint,
                    start_item: start,
                    visible_items: vis,
                };
                ui.render_nsf_channels_to_fbo(&state);
            }

            Screen::SettingsMenu { sel } => {
                let items = self.settings_menu_items(host);
                self.render_list(ui, host, self.ts(StrKey::Settings), &items, sel);
            }

            Screen::DisplayMenu { sel } => {
                let items = self.display_menu_items();
                self.render_list(ui, host, self.tr("Display", "Вигляд"), &items, sel);
            }

            Screen::ThemeList { sel } => {
                let items: Vec<_> = THEME_PRESETS
                    .iter()
                    .enumerate()
                    .map(|(i, t)| {
                        let right = if Some(i) == self.settings.theme_idx {
                            OwnedRight::Value(format!("#{:06X}", t.bg_rgb))
                        } else {
                            OwnedRight::None
                        };
                        (t.name.to_string(), FileIconKind::None, right)
                    })
                    .collect();
                self.render_list(ui, host, self.tr("Theme", "Тема"), &items, sel);
            }

            Screen::CustomizeThemeMenu { sel } => {
                let items = vec![
                    (
                        self.tr("Background", "Колір фону").to_string(),
                        FileIconKind::None,
                        OwnedRight::Value(format!("#{:06X}", self.theme.bg_rgb)),
                    ),
                    (
                        self.tr("Foreground", "Основний колір").to_string(),
                        FileIconKind::None,
                        OwnedRight::Value(format!("#{:06X}", self.theme.fg_rgb)),
                    ),
                    (
                        self.tr("Secondary color 1", "Допоміжний колір 1")
                            .to_string(),
                        FileIconKind::None,
                        OwnedRight::Value(format!("#{:06X}", self.theme.fg1_rgb)),
                    ),
                    (
                        self.tr("Secondary color 2", "Допоміжний колір 2")
                            .to_string(),
                        FileIconKind::None,
                        OwnedRight::Value(format!("#{:06X}", self.theme.fg2_rgb)),
                    ),
                ];
                self.render_list(
                    ui,
                    host,
                    self.tr("Customize Theme", "Кастомізація теми"),
                    &items,
                    sel,
                );
            }

            Screen::MainMenuSettings { sel } => {
                let items: Vec<_> = ALL_MAIN_TOGGLES
                    .iter()
                    .map(|&id| {
                        (
                            self.main_menu_label(id).to_string(),
                            FileIconKind::None,
                            OwnedRight::Toggle(self.settings.main_menu_enabled[id as usize]),
                        )
                    })
                    .collect();
                self.render_list(
                    ui,
                    host,
                    self.tr("Main menu", "Головне меню"),
                    &items,
                    sel,
                );
            }

            Screen::Keyboard {
                target,
                text,
                row,
                col,
                caps,
                sym_mode,
                allow_symbols,
                kbd_lang,
            } => {
                render_keyboard(
                    ui,
                    self.theme,
                    &target,
                    &text,
                    row,
                    col,
                    caps,
                    sym_mode,
                    allow_symbols,
                    kbd_lang,
                );
            }

            Screen::SoundMenu { sel } => {
                let items = self.sound_menu_items();
                self.render_list(ui, host, self.ts(StrKey::Sound), &items, sel);
            }

            Screen::DjCrossfadeMenu { sel } => {
                let mode_lbl = match self.settings.dsp.dj_mode {
                    1 => self.tr("Classic", "Класичний"),
                    2 => self.tr("DJ Vinyl", "DJ Вініл"),
                    3 => self.tr("DJ Master Tempo", "DJ Майстер-темп"),
                    _ => self.ts(StrKey::Off),
                };
                let len_lbl = match self.settings.dsp.dj_length {
                    0 => self.tr("4 Bars (Short)", "4 такти (Короткий)"),
                    2 => self.tr("12s (Long)", "12 с (Довгий)"),
                    _ => self.tr("8 Bars (Club)", "8 тактів (Клубний)"),
                };
                let stretch_lbl = match self.settings.dsp.dj_max_stretch {
                    0 => "±6%",
                    2 => "±12%",
                    _ => "±10%",
                };
                let items = vec![
                    (
                        self.tr("Crossfade Mode", "Режим кросфейду").to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(mode_lbl.to_string()),
                    ),
                    (
                        self.tr("Transition Length", "Тривалість переходу")
                            .to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(len_lbl.to_string()),
                    ),
                    (
                        self.tr("Max Tempo Stretch", "Макс. зсув темпу").to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(stretch_lbl.to_string()),
                    ),
                    (
                        self.tr("Keep Album Gapless", "Безшовний альбом").to_string(),
                        FileIconKind::None,
                        OwnedRight::Toggle(self.settings.dsp.dj_keep_gapless),
                    ),
                    (
                        self.tr("Quick Cut on Next", "Плавний скіп (R1)").to_string(),
                        FileIconKind::None,
                        OwnedRight::Toggle(self.settings.dsp.dj_quick_cut),
                    ),
                ];
                self.render_list(ui, host, self.ts(StrKey::CrossfadeAutoDj), &items, sel);
            }

            Screen::EqualizerMenu { sel } => {
                let items = self.equalizer_menu_items();
                self.render_list(ui, host, self.ts(StrKey::Equalizer), &items, sel);
            }

            Screen::GraphicEq { sel } => {
                let a_held = (self.held_buttons & btn::A) != 0;
                let x_held = (self.held_buttons & btn::X) != 0;
                let title = if x_held {
                    self.tr("Bypass", "Байпас")
                } else {
                    self.ts(StrKey::GraphicEqualizer)
                };
                let state = GraphicEqState {
                    theme: self.theme,
                    header: self.header_state(title, host),
                    preamp_tenths_db: self.settings.dsp.eq_preamp_tenths_db,
                    band_gains_tenths_db: self.settings.dsp.eq_bands_tenths_db,
                    selected_col: sel,
                    adjusting: a_held,
                    bypassed: x_held,
                };
                ui.render_graphic_eq_to_fbo(&state);
            }

            Screen::EqPresetsList { sel } => {
                let presets = host.list_eq_presets();
                let items: Vec<_> = if presets.is_empty() {
                    vec![(
                        self.ts(StrKey::NoPresetsFound).to_string(),
                        FileIconKind::None,
                        OwnedRight::None,
                    )]
                } else {
                    presets
                        .into_iter()
                        .map(|p| {
                            (
                                p.name,
                                FileIconKind::from_tag("CFG"),
                                OwnedRight::None,
                            )
                        })
                        .collect()
                };
                self.render_list(ui, host, self.ts(StrKey::BrowseEqPresets), &items, sel);
            }

            Screen::AutoEqList { query, sel } => {
                let search_lbl = self.autoeq_search_row_label(&query);
                let active_profile = self.settings.autoeq_profile.clone();
                let active_lbl = self.ts(StrKey::Active).to_string();
                let title_lbl = self.ts(StrKey::AutoEq);
                let header = self.header_state(title_lbl, host);
                let theme = self.theme;
                let entries = self.ensure_autoeq_cache(&query, host);
                let total = 1 + entries.len();
                let vis = LIST_VISIBLE_ROWS;
                let sel = sel.min(total.saturating_sub(1));
                let start = if total <= vis {
                    0
                } else if sel >= vis {
                    (sel + 1 - vis).min(total - vis)
                } else {
                    0
                };
                let end = (start + vis).min(total);
                let mut slice_items = Vec::with_capacity(end - start);
                for idx in start..end {
                    if idx == 0 {
                        slice_items.push((search_lbl.clone(), FileIconKind::None, OwnedRight::Chevron));
                    } else if let Some(entry) = entries.get(idx - 1) {
                        let is_active = entry.active
                            || (!active_profile.is_empty()
                                && entry.name.eq_ignore_ascii_case(&active_profile));
                        let right = if is_active {
                            OwnedRight::Value(active_lbl.clone())
                        } else if !entry.source.is_empty() {
                            OwnedRight::Value(entry.source.clone())
                        } else {
                            OwnedRight::None
                        };
                        slice_items.push((entry.name.clone(), FileIconKind::None, right));
                    }
                }
                let rows: Vec<ListRow<'_>> = slice_items
                    .iter()
                    .enumerate()
                    .map(|(i, (lbl, icon, right))| ListRow {
                        label: lbl.as_str(),
                        selected: start + i == sel,
                        file_icon: icon.clone(),
                        right: right.as_ref(),
                    })
                    .collect();
                let state = ListScreenState {
                    theme,
                    header,
                    rows,
                    total_items: total,
                    start_item: start,
                    visible_items: vis,
                };
                ui.render_list_to_fbo(&state);
            }

            Screen::EffectsMenu { sel } => {
                let items = self.effects_menu_items();
                self.render_list(ui, host, self.ts(StrKey::Effects), &items, sel);
            }

            Screen::TapeModeMenu { sel } => {
                let d = &self.settings.dsp;
                let items = vec![
                    (
                        self.tr("Enable", "Увімкнути").to_string(),
                        FileIconKind::None,
                        OwnedRight::Toggle(d.tape_enabled),
                    ),
                    (
                        self.tr("Wow & Flutter", "Плавання швидкості").to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(format!("{}%", d.tape_wow)),
                    ),
                    (
                        self.tr("Tape Hiss", "Шум стрічки").to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(format!("{}%", d.tape_hiss)),
                    ),
                    (
                        self.tr("Tape Crinkles", "Заломи стрічки").to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(format!("{}%", d.tape_crinkle)),
                    ),
                    (
                        self.tr("Saturation", "Сатурація").to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(format!("{}%", d.tape_sat)),
                    ),
                    (
                        self.tr("HF Roll-Off", "Зріз ВЧ").to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(format!("{}%", d.tape_hf_rolloff)),
                    ),
                    (
                        self.tr("Stop / Start FX", "Старт / Стоп мотора")
                            .to_string(),
                        FileIconKind::None,
                        OwnedRight::Toggle(d.tape_stop_start),
                    ),
                    (
                        self.tr("Seek Motor Sound", "Звук перемотки").to_string(),
                        FileIconKind::None,
                        OwnedRight::Toggle(d.tape_ff_sound),
                    ),
                ];
                self.render_list(
                    ui,
                    host,
                    self.tr("Tape Mode", "Режим касети"),
                    &items,
                    sel,
                );
            }

            Screen::ReverbMenu { sel } => {
                let d = &self.settings.dsp;
                let items = vec![
                    (
                        self.tr("Reverb", "Реверберація").to_string(),
                        FileIconKind::None,
                        OwnedRight::Toggle(d.reverb_enabled),
                    ),
                    (
                        self.tr("Room Size", "Розмір кімнати").to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(format!("{}%", d.reverb_size)),
                    ),
                    (
                        self.tr("Damping", "Демпфування").to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(format!("{}%", d.reverb_damp)),
                    ),
                    (
                        self.tr("Pre-Delay", "Передзатримка").to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(format!("{} ms", d.reverb_predelay_ms)),
                    ),
                    (
                        self.tr("Stereo Width", "Ширина стерео").to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(format!("{}%", d.reverb_width)),
                    ),
                    (
                        self.tr("Mix", "Мікс").to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(format!("{}%", d.reverb_mix)),
                    ),
                ];
                self.render_list(ui, host, self.tr("Reverb", "Реверберація"), &items, sel);
            }

            Screen::DelayMenu { sel } => {
                let d = &self.settings.dsp;
                let items = vec![
                    (
                        self.tr("Delay", "Ділей").to_string(),
                        FileIconKind::None,
                        OwnedRight::Toggle(d.delay_enabled),
                    ),
                    (
                        self.tr("Delay Time", "Час затримки").to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(format!("{} ms", d.delay_time_ms)),
                    ),
                    (
                        self.tr("Feedback", "Зворотний зв'язок").to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(format!("{}%", d.delay_feedback)),
                    ),
                    (
                        self.tr("Tape Tone", "Тон повторів").to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(format!("{}%", d.delay_tone)),
                    ),
                    (
                        self.tr("Ping-Pong", "Пінг-понг").to_string(),
                        FileIconKind::None,
                        OwnedRight::Toggle(d.delay_pingpong),
                    ),
                    (
                        self.tr("Mix", "Мікс").to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(format!("{}%", d.delay_mix)),
                    ),
                ];
                self.render_list(ui, host, self.tr("Delay", "Ділей"), &items, sel);
            }

            Screen::ChorusMenu { sel } => {
                let d = &self.settings.dsp;
                let items = vec![
                    (
                        self.tr("Chorus", "Хорус").to_string(),
                        FileIconKind::None,
                        OwnedRight::Toggle(d.chorus_enabled),
                    ),
                    (
                        self.tr("Rate", "Частота").to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(format!("{}%", d.chorus_rate)),
                    ),
                    (
                        self.tr("Depth", "Глибина").to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(format!("{}%", d.chorus_depth)),
                    ),
                    (
                        self.tr("Mix", "Мікс").to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(format!("{}%", d.chorus_mix)),
                    ),
                ];
                self.render_list(ui, host, self.tr("Chorus", "Хорус"), &items, sel);
            }

            Screen::FlangerMenu { sel } => {
                let d = &self.settings.dsp;
                let items = vec![
                    (
                        self.tr("Flanger", "Фленжер").to_string(),
                        FileIconKind::None,
                        OwnedRight::Toggle(d.flanger_enabled),
                    ),
                    (
                        self.tr("Rate", "Частота").to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(format!("{}%", d.flanger_rate)),
                    ),
                    (
                        self.tr("Depth", "Глибина").to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(format!("{}%", d.flanger_depth)),
                    ),
                    (
                        self.tr("Feedback", "Зворотний зв'язок").to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(format!("{}%", d.flanger_feedback)),
                    ),
                    (
                        self.tr("Mix", "Мікс").to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(format!("{}%", d.flanger_mix)),
                    ),
                ];
                self.render_list(ui, host, self.tr("Flanger", "Фленжер"), &items, sel);
            }

            Screen::ReplayGainMenu { sel } => {
                let d = &self.settings.dsp;
                let items = vec![
                    (
                        "Replaygain Type".to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(RG_TYPES[d.rg_type % RG_TYPES.len()].to_string()),
                    ),
                    (
                        "Prevent Clipping".to_string(),
                        FileIconKind::None,
                        OwnedRight::Toggle(d.rg_noclip),
                    ),
                    (
                        "Pre-amp".to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(format!("{} dB", d.rg_preamp_db)),
                    ),
                ];
                self.render_list(ui, host, "Replaygain", &items, sel);
            }

            Screen::SourcesMenu { sel } => {
                let items = self.sources_menu_items(host);
                self.render_list(ui, host, self.ts(StrKey::Sources), &items, sel);
            }

            Screen::SourceServerInfo { is_jellyfin, sel } => {
                let title = if is_jellyfin { "Jellyfin" } else { "Navidrome" };
                let cfg = host.get_server_config(is_jellyfin);
                let not_set = self.ts(StrKey::NotSet).to_string();
                let aq_idx = (cfg.audio_quality as usize) % AUDIO_QUALITY_EN.len();
                let aq_lbl = if self.is_uk() {
                    AUDIO_QUALITY_UK[aq_idx]
                } else {
                    AUDIO_QUALITY_EN[aq_idx]
                };
                let mut items = vec![
                    (
                        self.ts(StrKey::ServerUrl).to_string(),
                        FileIconKind::None,
                        OwnedRight::Value(if cfg.url.is_empty() {
                            not_set.clone()
                        } else {
                            cfg.url
                        }),
                    ),
                    (
                        self.ts(StrKey::Username).to_string(),
                        FileIconKind::None,
                        OwnedRight::Value(if cfg.username.is_empty() {
                            not_set.clone()
                        } else {
                            cfg.username
                        }),
                    ),
                    (
                        self.ts(StrKey::Password).to_string(),
                        FileIconKind::None,
                        OwnedRight::Value(if cfg.password.is_empty() {
                            not_set
                        } else {
                            "••••••••".to_string()
                        }),
                    ),
                    (
                        self.ts(StrKey::AudioQuality).to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(aq_lbl.to_string()),
                    ),
                ];
                if is_jellyfin {
                    let vq_idx = (cfg.video_quality as usize) % VIDEO_QUALITY_EN.len();
                    let vq_lbl = if self.is_uk() {
                        VIDEO_QUALITY_UK[vq_idx]
                    } else {
                        VIDEO_QUALITY_EN[vq_idx]
                    };
                    items.push((
                        self.ts(StrKey::VideoQuality).to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(vq_lbl.to_string()),
                    ));
                }
                items.push((
                    self.ts(StrKey::AllowSelfSigned).to_string(),
                    FileIconKind::None,
                    OwnedRight::Toggle(cfg.allow_self_signed),
                ));
                let sync_right = if cfg.track_count > 0 {
                    OwnedRight::Value(cfg.track_count.to_string())
                } else {
                    OwnedRight::None
                };
                items.push((
                    self.ts(StrKey::SyncNow).to_string(),
                    FileIconKind::None,
                    sync_right,
                ));
                self.render_list(ui, host, title, &items, sel);
            }

            Screen::AccountsMenu { sel } => {
                let lfm = host.lastfm_state();
                let lb = host.listenbrainz_state();
                let off_lbl = self.ts(StrKey::Off).to_string();
                let not_signed = self.ts(StrKey::NotSignedIn).to_string();

                let lfm_st = if !lfm.enabled {
                    off_lbl.clone()
                } else if !lfm.username.is_empty() {
                    lfm.username
                } else {
                    not_signed.clone()
                };
                let lb_st = if !lb.enabled {
                    off_lbl
                } else if lb.token_set {
                    if !lb.username.is_empty() {
                        lb.username
                    } else {
                        self.ts(StrKey::SignedIn).to_string()
                    }
                } else {
                    not_signed
                };
                let items = vec![
                    (
                        "Last.fm".to_string(),
                        FileIconKind::None,
                        OwnedRight::ValueChevron(lfm_st),
                    ),
                    (
                        "ListenBrainz".to_string(),
                        FileIconKind::None,
                        OwnedRight::ValueChevron(lb_st),
                    ),
                ];
                self.render_list(ui, host, self.ts(StrKey::Accounts), &items, sel);
            }

            Screen::LastFmMenu { sel } => {
                let st = host.lastfm_state();
                let not_set = self.ts(StrKey::NotSet).to_string();
                let acc_lbl = if !st.username.is_empty() {
                    st.username
                } else {
                    self.ts(StrKey::NotSignedIn).to_string()
                };
                let key_lbl = if !st.api_key.is_empty() {
                    st.api_key
                } else if st.api_key_set {
                    "••••••••".to_string()
                } else {
                    not_set.clone()
                };
                let sec_lbl = if st.api_secret_set {
                    "••••••••".to_string()
                } else {
                    not_set
                };
                let items = vec![
                    (
                        self.ts(StrKey::Scrobbling).to_string(),
                        FileIconKind::None,
                        OwnedRight::Toggle(st.enabled),
                    ),
                    (
                        self.ts(StrKey::Account).to_string(),
                        FileIconKind::None,
                        OwnedRight::Value(acc_lbl),
                    ),
                    (
                        self.ts(StrKey::SignInQr).to_string(),
                        FileIconKind::None,
                        OwnedRight::Chevron,
                    ),
                    (
                        self.ts(StrKey::SignInPassword).to_string(),
                        FileIconKind::None,
                        OwnedRight::Chevron,
                    ),
                    (
                        self.ts(StrKey::ScrobbleStreaming).to_string(),
                        FileIconKind::None,
                        OwnedRight::Toggle(st.scrobble_streaming),
                    ),
                    (
                        self.ts(StrKey::SyncCachedScrobbles).to_string(),
                        FileIconKind::None,
                        OwnedRight::Value(st.pending_count.to_string()),
                    ),
                    (
                        self.ts(StrKey::ClearCachedScrobbles).to_string(),
                        FileIconKind::None,
                        OwnedRight::Value(st.pending_count.to_string()),
                    ),
                    (
                        "API Key".to_string(),
                        FileIconKind::None,
                        OwnedRight::Value(key_lbl),
                    ),
                    (
                        "API Secret".to_string(),
                        FileIconKind::None,
                        OwnedRight::Value(sec_lbl),
                    ),
                ];
                self.render_list(ui, host, "Last.fm", &items, sel);
            }

            Screen::LastFmQrAuth => {
                let st = host.lastfm_state();
                let hdr = self.header_state(self.ts(StrKey::LastFmSignIn), host);
                ui.plugin_begin(self.theme, self.theme.bg_rgb, Some(&hdr));

                let qx = 96.0f32;
                let qy = 196.0f32;
                let qs = 360.0f32;
                ui.plugin_stroke_rect(qx, qy, qs, qs, 18.0, 4.0, self.theme.fg1_rgb);
                let pad = 24.0f32;

                if let Some((n, ref matrix)) = st.qr_matrix {
                    let n = n.max(1);
                    let m_sz = (qs - pad * 2.0) / (n as f32);
                    for r in 0..n {
                        for c in 0..n {
                            if matrix.get(r * n + c).copied().unwrap_or(false) {
                                ui.plugin_fill_rect(
                                    qx + pad + (c as f32) * m_sz,
                                    qy + pad + (r as f32) * m_sz,
                                    (m_sz - 0.8).max(1.0),
                                    (m_sz - 0.8).max(1.0),
                                    1.0,
                                    self.theme.fg_rgb,
                                );
                            }
                        }
                    }
                } else {
                    let n = 21usize;
                    let m_sz = (qs - pad * 2.0) / (n as f32);
                    for r in 0..n {
                        for c in 0..n {
                            let finder = (r < 7 && c < 7)
                                || (r < 7 && c + 7 >= n)
                                || (r + 7 >= n && c < 7);
                            let on = if finder {
                                let lr = if r + 7 >= n { r - (n - 7) } else { r };
                                let lc = if c + 7 >= n { c - (n - 7) } else { c };
                                lr == 0
                                    || lr == 6
                                    || lc == 0
                                    || lc == 6
                                    || ((2..=4).contains(&lr) && (2..=4).contains(&lc))
                            } else {
                                ((r * 17 + c * 31 + (r ^ c) * 7) % 5) < 2
                            };
                            if on {
                                ui.plugin_fill_rect(
                                    qx + pad + (c as f32) * m_sz,
                                    qy + pad + (r as f32) * m_sz,
                                    m_sz - 1.0,
                                    m_sz - 1.0,
                                    1.5,
                                    self.theme.fg_rgb,
                                );
                            }
                        }
                    }
                }

                let tx = 500.0f32;
                let url_disp = st.qr_url.as_deref().unwrap_or("last.fm/api/auth");
                ui.plugin_draw_text(
                    tx,
                    244.0,
                    self.tr("Scan with your phone", "Зіскануйте телефоном"),
                    34.0,
                    3,
                    0,
                    self.theme.fg_rgb,
                );
                ui.plugin_draw_text(tx, 308.0, url_disp, 26.0, 2, 0, self.theme.fg2_rgb);
                ui.plugin_draw_text(
                    tx,
                    382.0,
                    self.tr("Approve UIPod in browser,", "Підтвердіть UIPod у браузері,"),
                    24.0,
                    1,
                    0,
                    self.theme.fg2_rgb,
                );
                ui.plugin_draw_text(
                    tx,
                    420.0,
                    self.tr("then press A to finish.", "потім натисніть A."),
                    24.0,
                    1,
                    0,
                    self.theme.fg2_rgb,
                );
                ui.plugin_fill_rect(tx, 488.0, 428.0, 68.0, 14.0, self.theme.fg_rgb);
                ui.plugin_draw_text(
                    tx + 214.0,
                    522.0,
                    self.tr("A: Complete   •   B: Cancel", "A: Завершити   •   B: Скасувати"),
                    24.0,
                    2,
                    1,
                    self.theme.bg_rgb,
                );
            }

            Screen::ListenBrainzMenu { sel } => {
                let st = host.listenbrainz_state();
                let not_set = self.ts(StrKey::NotSet).to_string();
                let tok_lbl = if !st.token_preview.is_empty() {
                    st.token_preview
                } else if st.token_set {
                    "••••••••".to_string()
                } else {
                    not_set
                };
                let acc_lbl = if st.token_set {
                    if !st.username.is_empty() {
                        st.username
                    } else {
                        self.ts(StrKey::SignedIn).to_string()
                    }
                } else {
                    self.ts(StrKey::NotSignedIn).to_string()
                };
                let url_disp = st
                    .api_url
                    .trim()
                    .strip_prefix("https://")
                    .or_else(|| st.api_url.trim().strip_prefix("http://"))
                    .unwrap_or(st.api_url.trim())
                    .to_string();
                let items = vec![
                    (
                        self.ts(StrKey::Scrobbling).to_string(),
                        FileIconKind::None,
                        OwnedRight::Toggle(st.enabled),
                    ),
                    (
                        self.ts(StrKey::Account).to_string(),
                        FileIconKind::None,
                        OwnedRight::Value(acc_lbl),
                    ),
                    (
                        self.ts(StrKey::SignInToken).to_string(),
                        FileIconKind::None,
                        OwnedRight::Chevron,
                    ),
                    (
                        self.tr("Now Playing", "Статус відтворення").to_string(),
                        FileIconKind::None,
                        OwnedRight::Toggle(st.now_playing),
                    ),
                    (
                        self.ts(StrKey::ScrobbleStreaming).to_string(),
                        FileIconKind::None,
                        OwnedRight::Toggle(st.scrobble_streaming),
                    ),
                    (
                        self.ts(StrKey::SyncCachedScrobbles).to_string(),
                        FileIconKind::None,
                        OwnedRight::Value(st.pending_count.to_string()),
                    ),
                    (
                        self.ts(StrKey::ClearCachedScrobbles).to_string(),
                        FileIconKind::None,
                        OwnedRight::Value(st.pending_count.to_string()),
                    ),
                    (
                        self.ts(StrKey::UserToken).to_string(),
                        FileIconKind::None,
                        OwnedRight::Value(tok_lbl),
                    ),
                    (
                        self.ts(StrKey::ServerUrl).to_string(),
                        FileIconKind::None,
                        OwnedRight::Value(url_disp),
                    ),
                ];
                self.render_list(ui, host, "ListenBrainz", &items, sel);
            }

            Screen::LibraryMenu { sel } => {
                let items = vec![
                    (
                        self.tr("Music Folders", "Теки музики").to_string(),
                        FileIconKind::None,
                        OwnedRight::Chevron,
                    ),
                    (
                        self.tr("Podcast Folders", "Теки подкастів").to_string(),
                        FileIconKind::None,
                        OwnedRight::Chevron,
                    ),
                    (
                        self.tr("Audiobook Folders", "Теки аудіокниг").to_string(),
                        FileIconKind::None,
                        OwnedRight::Chevron,
                    ),
                    (
                        self.tr("Movie Folders", "Теки відео").to_string(),
                        FileIconKind::None,
                        OwnedRight::Chevron,
                    ),
                    (
                        self.tr("Television Folders", "Теки серіалів").to_string(),
                        FileIconKind::None,
                        OwnedRight::Chevron,
                    ),
                    (
                        self.tr("SoundFont Folders", "Теки саундфонтів").to_string(),
                        FileIconKind::None,
                        OwnedRight::Chevron,
                    ),
                    (
                        self.ts(StrKey::RescanLibrary).to_string(),
                        FileIconKind::None,
                        OwnedRight::None,
                    ),
                ];
                self.render_list(ui, host, self.tr("Library", "Бібліотека"), &items, sel);
            }

            Screen::LibraryFolderList { kind, sel } => {
                let title = match kind {
                    0 => self.tr("Music Folders", "Теки музики"),
                    1 => self.tr("Podcast Folders", "Теки подкастів"),
                    2 => self.tr("Audiobook Folders", "Теки аудіокниг"),
                    3 => self.tr("Movie Folders", "Теки відео"),
                    4 => self.tr("Television Folders", "Теки серіалів"),
                    _ => self.tr("SoundFont Folders", "Теки саундфонтів"),
                };
                let mut items: Vec<(String, FileIconKind, OwnedRight)> = host
                    .list_library_folders(kind)
                    .into_iter()
                    .map(|p| (p, FileIconKind::Folder, OwnedRight::None))
                    .collect();
                items.push((
                    self.tr("+ Add Folder", "+ Додати теку").to_string(),
                    FileIconKind::AddFolder,
                    OwnedRight::Chevron,
                ));
                self.render_list(ui, host, title, &items, sel);
            }

            Screen::FolderPicker { path, sel, .. } => {
                let mut items: Vec<(String, FileIconKind, OwnedRight)> = Vec::new();
                if let Ok(entries) = host.list_dir(&path) {
                    for e in entries {
                        if e.kind == FsEntryKind::Dir && e.path != "@plugins_hub" {
                            items.push((e.name, FileIconKind::Folder, OwnedRight::Chevron));
                        }
                    }
                }
                if items.is_empty() {
                    items.push((
                        self.tr(
                            "(No subfolders — Hold A to add)",
                            "(Немає підтек — Утримуйте A)",
                        )
                        .to_string(),
                        FileIconKind::None,
                        OwnedRight::None,
                    ));
                }
                self.render_list(ui, host, &path, &items, sel);
            }

            Screen::VisualizersMenu { sel } => {
                let items = vec![
                    (
                        self.tr("Visualization Presets", "Пресети візуалізації")
                            .to_string(),
                        FileIconKind::None,
                        OwnedRight::Chevron,
                    ),
                    (
                        self.tr("Invert Visualizer", "Інвертувати візуалізацію")
                            .to_string(),
                        FileIconKind::None,
                        OwnedRight::Toggle(self.settings.invert_visualizer),
                    ),
                    (
                        self.tr("Start Visualizer After", "Запуск візуалізатора")
                            .to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(VIZ_DELAYS[self.viz_delay_idx].0.to_string()),
                    ),
                    (
                        self.tr("Visualization Transition", "Зміна пресету")
                            .to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(VIZ_TRANSITIONS[self.viz_trans_idx].0.to_string()),
                    ),
                ];
                self.render_list(
                    ui,
                    host,
                    self.tr("Visualizers", "Візуалізатори"),
                    &items,
                    sel,
                );
            }

            Screen::VisualizerContextMenu { sel } => {
                let p = &VIZ_PRESETS[self.viz_preset % VIZ_PRESETS.len()];
                let p_name = if self.is_uk() { p.name_uk } else { p.name_en };
                let items = vec![
                    (
                        self.tr("Invert Visualizer", "Інвертувати візуалізацію")
                            .to_string(),
                        FileIconKind::None,
                        OwnedRight::Toggle(self.settings.invert_visualizer),
                    ),
                    (
                        self.tr("Visualizers", "Візуалізатори").to_string(),
                        FileIconKind::None,
                        OwnedRight::CycleValue(p_name.to_string()),
                    ),
                    (
                        self.ts(StrKey::Exit).to_string(),
                        FileIconKind::None,
                        OwnedRight::None,
                    ),
                ];
                self.render_list(
                    ui,
                    host,
                    self.tr("Visualizers", "Візуалізатори"),
                    &items,
                    sel,
                );
            }

            Screen::VisualizerPresets { sel } => {
                let items: Vec<_> = VIZ_PRESETS
                    .iter()
                    .map(|p| {
                        (
                            if self.is_uk() { p.name_uk } else { p.name_en }.to_string(),
                            FileIconKind::None,
                            OwnedRight::None,
                        )
                    })
                    .collect();
                self.render_list(
                    ui,
                    host,
                    self.tr("Visualization Presets", "Пресети візуалізації"),
                    &items,
                    sel,
                );
            }

            Screen::PowerMenu { sel } => {
                let items = self.power_menu_items(host);
                self.render_list(ui, host, self.ts(StrKey::Power), &items, sel);
            }

            Screen::VisualizerActive | Screen::PluginActive | Screen::VideoPlayer { .. } => {}
        }

        ui.present_fbo_transition(
            win_w,
            win_h,
            self.settings.transition_kind,
            self.trans_t,
            self.trans_dir,
        );
    }
}
