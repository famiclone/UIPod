//! First-class user-inspectable and editable `PlaybackQueue` (`Now Playing`, `Playlists -> Queue`,
//! universal `Play Next` / `Add to Queue`, and `Music Quiz` snapshot source).

use crate::host::TrackItem;
use crate::i18n::{t, Lang, StrKey};

/// Single entry inside [`PlaybackQueue`], caching essential display metadata alongside the full
/// [`TrackItem`] payload so codec badges, `.nsf` subtrack flags, and streaming state survive
/// queue reorders, `.resume.cfg` persistence, and `Save as Playlist`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueEntry {
    pub uri: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u32,
    pub track: TrackItem,
}

impl QueueEntry {
    pub fn from_track(mut track: TrackItem) -> Self {
        if track.title.trim().is_empty() && !track.uri.is_empty() {
            track.title = fallback_stem_from_uri(&track.uri);
        }
        if track.id.is_empty() {
            track.id = track.uri.clone();
        }
        Self {
            uri: track.uri.clone(),
            title: track.title.clone(),
            artist: track.artist.clone(),
            album: track.album.clone(),
            duration_ms: track.duration_ms,
            track,
        }
    }

    pub fn to_track_item(&self) -> TrackItem {
        let mut item = self.track.clone();
        item.uri = self.uri.clone();
        if item.id.is_empty() {
            item.id = self.uri.clone();
        }
        item.title = self.title.clone();
        item.artist = self.artist.clone();
        item.album = self.album.clone();
        item.duration_ms = self.duration_ms;
        item
    }

    pub fn refresh_missing_tags(&mut self, title: &str, artist: &str, album: &str, dur_ms: u32) {
        if !title.trim().is_empty() && (self.title.is_empty() || self.title == fallback_stem_from_uri(&self.uri)) {
            self.title = title.to_string();
            self.track.title = self.title.clone();
        }
        if self.artist.trim().is_empty() && !artist.trim().is_empty() {
            self.artist = artist.to_string();
            self.track.artist = self.artist.clone();
        }
        if self.album.trim().is_empty() && !album.trim().is_empty() {
            self.album = album.to_string();
            self.track.album = self.album.clone();
        }
        if self.duration_ms == 0 && dur_ms > 0 {
            self.duration_ms = dur_ms;
            self.track.duration_ms = dur_ms;
        }
    }
}

/// Origin context of the active queue (`Artist`, `Album`, `Playlist`, `Folder`, etc., switching
/// automatically to `Custom` / `Власна` as soon as the user manually edits the queue).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum QueueContext {
    #[default]
    Empty,
    Source(String),
    Custom,
}

impl QueueContext {
    pub fn from_saved_label(raw: Option<String>) -> Self {
        match raw {
            None => Self::Empty,
            Some(s) if s.trim().is_empty() => Self::Empty,
            Some(s) if s == "@custom" || s.eq_ignore_ascii_case("Custom") || s == "Власна" => {
                Self::Custom
            }
            Some(s) => Self::Source(s),
        }
    }

    pub fn to_saved_label(&self) -> Option<String> {
        match self {
            Self::Empty => None,
            Self::Source(s) if !s.trim().is_empty() => Some(s.clone()),
            Self::Source(_) => None,
            Self::Custom => Some("@custom".to_string()),
        }
    }

    pub fn display_label(&self, lang: Lang) -> Option<String> {
        match self {
            Self::Empty => None,
            Self::Source(s) if !s.trim().is_empty() => Some(s.clone()),
            Self::Source(_) => None,
            Self::Custom => Some(t(lang, StrKey::Custom).to_string()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueInsertOutcome {
    EmptyInput,
    StartedPlayback { count: usize },
    InsertedNext { count: usize, invalidate_lookahead: bool },
    Appended { count: usize, invalidate_lookahead: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueRemoveOutcome {
    NoOp,
    EmptiedStop,
    RemovedLastActiveStop,
    AdvanceToNewCurrent { new_index: usize },
    SyncKeepPlaying { invalidate_lookahead: bool },
}

#[derive(Debug, Clone, Default)]
pub struct PlaybackQueue {
    entries: Vec<QueueEntry>,
    current_index: usize,
    unshuffled_backup: Option<Vec<QueueEntry>>,
    shuffled: bool,
    context: QueueContext,
}

impl PlaybackQueue {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[inline]
    pub fn entries(&self) -> &[QueueEntry] {
        &self.entries
    }

    #[inline]
    pub fn entries_mut(&mut self) -> &mut [QueueEntry] {
        &mut self.entries
    }

    #[inline]
    pub fn current_index(&self) -> usize {
        self.current_index
    }

    #[inline]
    pub fn current_entry(&self) -> Option<&QueueEntry> {
        self.entries.get(self.current_index)
    }

    #[inline]
    pub fn is_shuffled(&self) -> bool {
        self.shuffled
    }

    #[inline]
    pub fn context(&self) -> &QueueContext {
        &self.context
    }

    pub fn set_context(&mut self, ctx: QueueContext) {
        self.context = ctx;
    }

    pub fn set_current_index(&mut self, idx: usize) {
        if self.entries.is_empty() {
            self.current_index = 0;
        } else {
            self.current_index = idx.min(self.entries.len() - 1);
        }
    }

    pub fn to_track_items(&self) -> Vec<TrackItem> {
        self.entries.iter().map(QueueEntry::to_track_item).collect()
    }

    /// Sets the queue from an ordered source list.
    /// When `shuffle == true`, keeps `entries[start_idx]` pinned at index `0` and Fisher-Yates
    /// shuffles `1..len`, saving an unshuffled backup for clean `Shuffle` ON/OFF toggling.
    pub fn set_from_source(&mut self, entries: Vec<QueueEntry>, start_idx: usize, shuffle: bool) {
        self.set_from_source_seeded(entries, start_idx, shuffle, 0x9E37_79B9_7F4A_7C15, None);
    }

    pub fn set_from_source_seeded(
        &mut self,
        mut entries: Vec<QueueEntry>,
        start_idx: usize,
        shuffle: bool,
        seed: u64,
        source_subtitle: Option<String>,
    ) {
        if entries.is_empty() {
            self.clear();
            return;
        }
        let idx = start_idx.min(entries.len() - 1);
        self.context = match source_subtitle {
            Some(s) if !s.trim().is_empty() => QueueContext::Source(s),
            _ => QueueContext::Empty,
        };
        if shuffle {
            self.unshuffled_backup = Some(entries.clone());
            if idx != 0 {
                entries.swap(0, idx);
            }
            fisher_yates_tail(&mut entries[1..], seed);
            self.entries = entries;
            self.current_index = 0;
            self.shuffled = true;
        } else {
            self.entries = entries;
            self.current_index = idx;
            self.unshuffled_backup = None;
            self.shuffled = false;
        }
    }

    /// Restores a persisted / host-snapshotted queue without re-shuffling.
    pub fn restore_snapshot(
        &mut self,
        tracks: Vec<TrackItem>,
        current_idx: usize,
        shuffled: bool,
        saved_context: Option<String>,
    ) {
        if tracks.is_empty() {
            self.clear();
            return;
        }
        let entries: Vec<QueueEntry> = tracks.into_iter().map(QueueEntry::from_track).collect();
        self.current_index = current_idx.min(entries.len() - 1);
        self.entries = entries;
        self.shuffled = shuffled;
        self.unshuffled_backup = None;
        self.context = QueueContext::from_saved_label(saved_context);
    }

    /// Toggles `Shuffle` ON/OFF on the active queue while keeping the currently playing track
    /// active without restarting it. Returns `true` if queue order changed.
    pub fn set_shuffle(&mut self, enable: bool, seed: u64) -> bool {
        if self.entries.len() <= 1 || self.shuffled == enable {
            self.shuffled = enable && !self.entries.is_empty();
            return false;
        }
        if enable {
            self.unshuffled_backup = Some(self.entries.clone());
            let cur = self.current_index.min(self.entries.len() - 1);
            if cur != 0 {
                self.entries.swap(0, cur);
            }
            fisher_yates_tail(&mut self.entries[1..], seed);
            self.current_index = 0;
            self.shuffled = true;
            true
        } else {
            let active_uri = self
                .entries
                .get(self.current_index)
                .map(|e| e.uri.clone())
                .unwrap_or_default();
            if let Some(backup) = self.unshuffled_backup.take() {
                if !backup.is_empty() {
                    let pos = backup
                        .iter()
                        .position(|e| e.uri == active_uri)
                        .unwrap_or(0);
                    self.entries = backup;
                    self.current_index = pos;
                }
            }
            self.shuffled = false;
            true
        }
    }

    /// Inserts `new_entries` immediately after `current_index` (`current_index + 1 ..= current_index + N`),
    /// or loads and starts playback at `0` if the queue is empty / stopped with no active track.
    pub fn play_next(
        &mut self,
        new_entries: Vec<QueueEntry>,
        stopped_with_no_active_track: bool,
    ) -> QueueInsertOutcome {
        if new_entries.is_empty() {
            return QueueInsertOutcome::EmptyInput;
        }
        let count = new_entries.len();
        if self.entries.is_empty() || stopped_with_no_active_track {
            self.entries = new_entries;
            self.current_index = 0;
            self.unshuffled_backup = None;
            self.shuffled = false;
            self.context = QueueContext::Custom;
            return QueueInsertOutcome::StartedPlayback { count };
        }

        let insert_at = (self.current_index + 1).min(self.entries.len());
        if let Some(ref mut backup) = self.unshuffled_backup {
            backup.extend(new_entries.iter().cloned());
        }
        self.entries.splice(insert_at..insert_at, new_entries);
        self.context = QueueContext::Custom;
        QueueInsertOutcome::InsertedNext {
            count,
            invalidate_lookahead: true,
        }
    }

    /// Appends `new_entries` to the end of the active queue, or loads and starts playback at `0`
    /// if the queue is empty / stopped with no active track.
    pub fn add_to_queue(
        &mut self,
        new_entries: Vec<QueueEntry>,
        stopped_with_no_active_track: bool,
    ) -> QueueInsertOutcome {
        if new_entries.is_empty() {
            return QueueInsertOutcome::EmptyInput;
        }
        let count = new_entries.len();
        if self.entries.is_empty() || stopped_with_no_active_track {
            self.entries = new_entries;
            self.current_index = 0;
            self.unshuffled_backup = None;
            self.shuffled = false;
            self.context = QueueContext::Custom;
            return QueueInsertOutcome::StartedPlayback { count };
        }

        let was_at_last = self.current_index + 1 >= self.entries.len();
        if let Some(ref mut backup) = self.unshuffled_backup {
            backup.extend(new_entries.iter().cloned());
        }
        self.entries.extend(new_entries);
        self.context = QueueContext::Custom;
        QueueInsertOutcome::Appended {
            count,
            invalidate_lookahead: was_at_last,
        }
    }

    /// Jumps to `idx` inside `Screen::Queue` without clearing or rebuilding the rest of the queue.
    pub fn jump_to(&mut self, idx: usize) -> bool {
        if idx >= self.entries.len() {
            return false;
        }
        self.current_index = idx;
        true
    }

    /// Returns `true` if `Play Next` reorder action should be offered for `idx` in `Screen::Queue`
    /// (hidden if `idx == current_index` or `idx == current_index + 1`).
    #[inline]
    pub fn can_move_to_play_next(&self, idx: usize) -> bool {
        idx < self.entries.len() && idx != self.current_index && idx != self.current_index + 1
    }

    /// Moves entry at `idx` to `current_index + 1`, adjusting `current_index` when `idx < current_index`
    /// so the currently playing track never shifts out from under `current_index`.
    pub fn move_to_play_next(&mut self, idx: usize) -> bool {
        if !self.can_move_to_play_next(idx) {
            return false;
        }
        let item = self.entries.remove(idx);
        if idx < self.current_index {
            self.current_index -= 1;
        }
        let dst = (self.current_index + 1).min(self.entries.len());
        self.entries.insert(dst, item);
        self.context = QueueContext::Custom;
        true
    }

    /// Removes entry at `idx`, maintaining `current_index` invariants and signaling whether
    /// playback should keep running, advance to the next track, or stop.
    pub fn remove_at(&mut self, idx: usize) -> QueueRemoveOutcome {
        if idx >= self.entries.len() {
            return QueueRemoveOutcome::NoOp;
        }
        let removed = self.entries.remove(idx);
        if let Some(ref mut backup) = self.unshuffled_backup {
            if let Some(bpos) = backup.iter().position(|e| e.uri == removed.uri) {
                backup.remove(bpos);
            }
        }
        self.context = QueueContext::Custom;

        if self.entries.is_empty() {
            self.current_index = 0;
            self.unshuffled_backup = None;
            self.shuffled = false;
            return QueueRemoveOutcome::EmptiedStop;
        }

        if idx < self.current_index {
            self.current_index -= 1;
            QueueRemoveOutcome::SyncKeepPlaying {
                invalidate_lookahead: false,
            }
        } else if idx > self.current_index {
            let was_immediate_next = idx == self.current_index + 1;
            QueueRemoveOutcome::SyncKeepPlaying {
                invalidate_lookahead: was_immediate_next,
            }
        } else if idx < self.entries.len() {
            // `idx == current_index` and there is a next track now sitting at `idx`
            self.current_index = idx;
            QueueRemoveOutcome::AdvanceToNewCurrent { new_index: idx }
        } else {
            // `idx == current_index` was the last track in the queue -> stop cleanly!
            self.current_index = self.entries.len() - 1;
            QueueRemoveOutcome::RemovedLastActiveStop
        }
    }

    /// Truncates `current_index + 1 ..` (`Clear Upcoming`). Returns number of removed tracks.
    pub fn clear_upcoming(&mut self) -> usize {
        if self.entries.is_empty() || self.current_index + 1 >= self.entries.len() {
            return 0;
        }
        let keep = self.current_index + 1;
        let removed = self.entries.len() - keep;
        self.entries.truncate(keep);
        self.context = QueueContext::Custom;
        removed
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.current_index = 0;
        self.unshuffled_backup = None;
        self.shuffled = false;
        self.context = QueueContext::Empty;
    }
}

pub(crate) fn fallback_stem_from_uri(uri: &str) -> String {
    let base = uri.split('#').next().unwrap_or(uri);
    let leaf = base.rsplit(['/', '\\']).next().unwrap_or(base);
    leaf.rsplit_once('.')
        .map(|(stem, _)| stem)
        .filter(|s| !s.is_empty())
        .unwrap_or(leaf)
        .to_string()
}

fn fisher_yates_tail<T>(slice: &mut [T], seed: u64) {
    if slice.len() <= 1 {
        return;
    }
    let mut s = seed ^ 0x9E37_79B9_7F4A_7C15;
    if s == 0 {
        s = 0xDEAD_BEEF_CAFE_BABE;
    }
    for i in (1..slice.len()).rev() {
        s = s
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let j = ((s >> 32) as usize) % (i + 1);
        slice.swap(i, j);
    }
}
