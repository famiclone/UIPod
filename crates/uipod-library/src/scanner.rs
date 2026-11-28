//! Preemptive incremental background scanner (`std::thread`, atomic progress, zero UI/audio stalls).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::UNIX_EPOCH;

use crate::arena::StringArenaBuilder;
use crate::index::{
    cleanup_legacy_sqlite_files, make_sort_artist, DirRecord, LibraryIndex, RawTrackInput,
    RootRecord,
};
use crate::prober::{is_indexable_audio_path, probe_audio_file};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScanProgress {
    pub is_scanning: bool,
    pub scanned_files: u32,
    pub total_files: u32,
    pub indexed_tracks: u32,
    pub touched_rows: u32,
}

#[derive(Default)]
pub struct ScanAtomics {
    pub is_scanning: AtomicBool,
    pub cancel: AtomicBool,
    pub scanned_files: AtomicU32,
    pub total_files: AtomicU32,
    pub indexed_tracks: AtomicU32,
    pub touched_rows: AtomicU32,
}

impl ScanAtomics {
    pub fn snapshot(&self) -> ScanProgress {
        ScanProgress {
            is_scanning: self.is_scanning.load(Ordering::Acquire),
            scanned_files: self.scanned_files.load(Ordering::Relaxed),
            total_files: self.total_files.load(Ordering::Relaxed),
            indexed_tracks: self.indexed_tracks.load(Ordering::Relaxed),
            touched_rows: self.touched_rows.load(Ordering::Relaxed),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ConfiguredRoot {
    pub path: String,
    pub category: u8,
}

fn stat_mtime_and_size(meta: &std::fs::Metadata) -> (i64, u64) {
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    (mtime, meta.len())
}

struct PendingFile {
    file_path: PathBuf,
    file_str: String,
    dir_str: String,
    category: u8,
    mtime_sec: i64,
    file_size: u64,
}

const MAX_SCAN_DEPTH: usize = 24;

#[cfg(unix)]
fn dir_identity(_path: &str, meta: &std::fs::Metadata) -> (u64, u64, String) {
    use std::os::unix::fs::MetadataExt;
    (meta.dev(), meta.ino(), String::new())
}

#[cfg(not(unix))]
fn dir_identity(path: &str, _meta: &std::fs::Metadata) -> (u64, u64, String) {
    let canon = std::fs::canonicalize(path)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| path.to_string());
    (0, 0, canon)
}

#[inline]
fn is_skipped_dir_or_file_name(fname: &str) -> bool {
    fname.is_empty()
        || fname.starts_with('.')
        || fname.eq_ignore_ascii_case("System Volume Information")
        || fname.eq_ignore_ascii_case("$RECYCLE.BIN")
        || fname.eq_ignore_ascii_case("FOUND.000")
}

struct WalkContext<'a> {
    prev: &'a LibraryIndex,
    prev_dirs: HashMap<&'a str, i64>,
    prev_kids: HashMap<&'a str, Vec<&'a str>>,
    prev_files_by_dir: HashMap<&'a str, Vec<&'a str>>,
    visited_dirs: HashSet<(u64, u64, String)>,
    force_full: bool,
    cancel: &'a AtomicBool,
    out_dirs: Vec<(String, String, u16, i64)>,
    reused_files: Vec<(String, String, u8)>,
    pending_parse: Vec<PendingFile>,
    pruned_count: u32,
}

impl<'a> WalkContext<'a> {
    fn walk_dir(
        &mut self,
        dir_path: &str,
        parent_path: &str,
        root_idx: u16,
        category: u8,
        depth: usize,
    ) {
        if depth > MAX_SCAN_DEPTH || self.cancel.load(Ordering::Relaxed) {
            return;
        }
        if let Some(leaf) = std::path::Path::new(dir_path)
            .file_name()
            .and_then(|n| n.to_str())
        {
            if depth > 0 && is_skipped_dir_or_file_name(leaf) {
                return;
            }
        }
        let Ok(dir_meta) = std::fs::metadata(dir_path) else {
            return;
        };
        if !dir_meta.is_dir() {
            return;
        }
        // Guard against symlink loops via `(dev, ino)` (Unix) / canonical path identity
        let _ = dir_path;
        let ident = dir_identity(dir_path, &dir_meta);
        if !self.visited_dirs.insert(ident) {
            return;
        }
        let (cur_dir_mtime, _) = stat_mtime_and_size(&dir_meta);

        // Stat-gated fast path: if directory mtime matches previous index, skip `read_dir`
        // completely and reuse all direct tracks in this directory in O(1)!
        if !self.force_full {
            if let Some(&stored_mtime) = self.prev_dirs.get(dir_path) {
                if stored_mtime == cur_dir_mtime && stored_mtime != 0 {
                    self.out_dirs.push((
                        dir_path.to_string(),
                        parent_path.to_string(),
                        root_idx,
                        cur_dir_mtime,
                    ));
                    if let Some(files) = self.prev_files_by_dir.get(dir_path) {
                        for &fp in files {
                            self.reused_files.push((
                                fp.to_string(),
                                dir_path.to_string(),
                                category,
                            ));
                        }
                    }
                    if let Some(kids) = self.prev_kids.get(dir_path).cloned() {
                        for kid in kids {
                            self.walk_dir(kid, dir_path, root_idx, category, depth + 1);
                        }
                    }
                    return;
                }
            }
        }

        let Ok(rd) = std::fs::read_dir(dir_path) else {
            return;
        };

        let mut seen_files = HashSet::new();
        let mut seen_subdirs = HashSet::new();
        let mut child_dirs = Vec::new();

        for entry_res in rd {
            if self.cancel.load(Ordering::Relaxed) {
                return;
            }
            let Ok(entry) = entry_res else {
                continue;
            };
            let fname_os = entry.file_name();
            let fname = fname_os.to_string_lossy();
            if is_skipped_dir_or_file_name(&fname) {
                continue;
            }
            let full_path = entry.path();
            // Follow symlinks (`std::fs::metadata`) just like hosted VFS (cycle-guarded above)
            let Ok(meta) = std::fs::metadata(&full_path) else {
                continue;
            };
            let full_str = if dir_path == "/" {
                format!("/{fname}")
            } else {
                format!("{}/{fname}", dir_path.trim_end_matches('/'))
            };

            if meta.is_dir() {
                seen_subdirs.insert(full_str.clone());
                child_dirs.push(full_str);
            } else if meta.is_file() && is_indexable_audio_path(&full_path) {
                let (f_mtime, f_size) = stat_mtime_and_size(&meta);
                seen_files.insert(full_str.clone());
                if !self.force_full && self.prev.is_file_unchanged(&full_str, f_size, f_mtime) {
                    self.reused_files
                        .push((full_str, dir_path.to_string(), category));
                } else {
                    self.pending_parse.push(PendingFile {
                        file_path: full_path,
                        file_str: full_str,
                        dir_str: dir_path.to_string(),
                        category,
                        mtime_sec: f_mtime,
                        file_size: f_size,
                    });
                }
            }
        }

        if let Some(old_files) = self.prev_files_by_dir.get(dir_path) {
            for &of in old_files {
                if !seen_files.contains(of) {
                    self.pruned_count += 1;
                }
            }
        }
        if let Some(old_kids) = self.prev_kids.get(dir_path) {
            for &ok in old_kids {
                if !seen_subdirs.contains(ok) {
                    self.pruned_count += 1;
                }
            }
        }

        self.out_dirs.push((
            dir_path.to_string(),
            parent_path.to_string(),
            root_idx,
            cur_dir_mtime,
        ));

        child_dirs.sort_unstable();
        for sub in child_dirs {
            self.walk_dir(&sub, dir_path, root_idx, category, depth + 1);
        }
    }
}

/// Runs a complete incremental (`force_full == false`) or full (`force_full == true`) scan
/// against `prev`, returning `(Option<NewLibraryIndex>, touched_rows, changed_on_disk)`.
/// Returns `(None, 0, false)` if cancelled via `atomics.cancel`.
pub fn execute_scan(
    prev: &LibraryIndex,
    roots: &[ConfiguredRoot],
    force_full: bool,
    atomics: &ScanAtomics,
) -> (Option<LibraryIndex>, u32, bool) {
    atomics.scanned_files.store(0, Ordering::Relaxed);
    atomics.total_files.store(0, Ordering::Relaxed);
    atomics
        .indexed_tracks
        .store(prev.tracks.len() as u32, Ordering::Relaxed);
    atomics.touched_rows.store(0, Ordering::Relaxed);

    // Deduplicate configured roots while preserving order
    let mut clean_roots: Vec<ConfiguredRoot> = Vec::with_capacity(roots.len());
    for r in roots {
        let p = if r.path.len() > 1 {
            r.path.trim_end_matches('/').to_string()
        } else {
            r.path.clone()
        };
        if p.is_empty() {
            continue;
        }
        if !clean_roots
            .iter()
            .any(|existing| existing.path == p && existing.category == r.category)
        {
            clean_roots.push(ConfiguredRoot {
                path: p,
                category: r.category,
            });
        }
    }

    let prev_roots_same = clean_roots.len() == prev.roots.len()
        && clean_roots.iter().zip(prev.roots.iter()).all(|(cr, pr)| {
            cr.category == pr.category && prev.arena.get(pr.path) == cr.path
        });

    let mut prev_dirs = HashMap::with_capacity(prev.dirs.len());
    let mut prev_kids: HashMap<&str, Vec<&str>> = HashMap::new();
    for d in &prev.dirs {
        let dp = prev.arena.get(d.path);
        let pp = prev.arena.get(d.parent);
        prev_dirs.insert(dp, d.mtime_sec);
        if !pp.is_empty() {
            prev_kids.entry(pp).or_default().push(dp);
        }
    }

    let mut prev_files_by_dir: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut seen_fp = HashSet::with_capacity(prev.tracks.len());
    for t in &prev.tracks {
        let fp = t.file_path(&prev.arena);
        if seen_fp.insert(fp) {
            let dp = prev.arena.get(t.dir_path);
            prev_files_by_dir.entry(dp).or_default().push(fp);
        }
    }

    let mut wctx = WalkContext {
        prev,
        prev_dirs,
        prev_kids,
        prev_files_by_dir,
        visited_dirs: HashSet::with_capacity(prev.dirs.len().max(16)),
        force_full,
        cancel: &atomics.cancel,
        out_dirs: Vec::with_capacity(prev.dirs.len().max(16)),
        reused_files: Vec::with_capacity(prev.tracks.len()),
        pending_parse: Vec::new(),
        pruned_count: 0,
    };

    for (r_idx, r) in clean_roots.iter().enumerate() {
        wctx.walk_dir(&r.path, "", r_idx as u16, r.category, 0);
    }

    if atomics.cancel.load(Ordering::Relaxed) {
        return (None, 0, false);
    }

    let total_to_parse = wctx.pending_parse.len() as u32;
    atomics.total_files.store(total_to_parse, Ordering::Release);

    // Ultra-fast zero-change short circuit: if roots match, nothing pruned, nothing to parse,
    // and dir count/mtimes are identical, reuse `prev` without rebuilding or touching SD card!
    let dirs_identical = !force_full
        && prev_roots_same
        && wctx.pruned_count == 0
        && total_to_parse == 0
        && wctx.out_dirs.len() == prev.dirs.len();
    if dirs_identical {
        return (None, 0, false);
    }

    let est_tracks = wctx.reused_files.len() + wctx.pending_parse.len() * 2;
    let mut arena_b = StringArenaBuilder::with_capacity(est_tracks * 32 + 4096, est_tracks + 256);

    let mut root_recs = Vec::with_capacity(clean_roots.len());
    for r in &clean_roots {
        root_recs.push(RootRecord {
            path: arena_b.intern(&r.path),
            category: r.category,
        });
    }

    let mut dir_recs = Vec::with_capacity(wctx.out_dirs.len());
    for (dp, pp, r_idx, mtime) in &wctx.out_dirs {
        dir_recs.push(DirRecord {
            path: arena_b.intern(dp),
            parent: arena_b.intern(pp),
            mtime_sec: *mtime,
            root_idx: *r_idx,
        });
    }

    let mut raw_tracks: Vec<RawTrackInput> = Vec::with_capacity(est_tracks);
    let mut seen_uris: HashSet<String> = HashSet::with_capacity(est_tracks);

    // 1. Copy unchanged files straight from `prev` (zero disk opens!)
    for (fp, dp, cat) in &wctx.reused_files {
        for old_t in prev.tracks_for_file(fp) {
            let uri = prev.arena.get(old_t.uri_path);
            if !seen_uris.insert(uri.to_string()) {
                continue;
            }
            raw_tracks.push(RawTrackInput {
                uri_path: uri.to_string(),
                file_path: fp.clone(),
                dir_path: dp.clone(),
                category: *cat,
                mtime_sec: old_t.mtime_sec(),
                file_size: old_t.file_size(),
                title: prev.arena.get(old_t.title).to_string(),
                artist: prev.arena.get(old_t.artist).to_string(),
                album_artist: prev.arena.get(old_t.album_artist).to_string(),
                album: prev.arena.get(old_t.album).to_string(),
                genre: prev.arena.get(old_t.genre).to_string(),
                composer: prev.arena.get(old_t.composer).to_string(),
                year: old_t.year,
                track_num: old_t.track_num,
                disc_num: old_t.disc_num as u16,
                duration_ms: old_t.duration_ms,
                bitrate_kbps: old_t.bitrate_kbps,
                sample_rate: old_t.sample_rate(),
                subtrack_index: (old_t.subtrack_index >= 0)
                    .then_some(old_t.subtrack_index as u16),
                track_kind: old_t.track_kind,
                chip_flags: old_t.chip_flags,
                loop_point_ms: (old_t.loop_point_ms >= 0).then_some(old_t.loop_point_ms as u32),
            });
        }
    }

    // 2. Parse new / modified files
    let mut parsed_rows = 0u32;
    for (idx, item) in wctx.pending_parse.iter().enumerate() {
        if atomics.cancel.load(Ordering::Relaxed) {
            return (None, 0, false);
        }
        let probed_list = probe_audio_file(&item.file_path);
        for p in probed_list {
            if !seen_uris.insert(p.uri_path.clone()) {
                continue;
            }
            let _ = make_sort_artist(&p.artist);
            raw_tracks.push(RawTrackInput {
                uri_path: p.uri_path,
                file_path: item.file_str.clone(),
                dir_path: item.dir_str.clone(),
                category: item.category,
                mtime_sec: item.mtime_sec,
                file_size: item.file_size,
                title: p.title,
                artist: p.artist,
                album_artist: p.album_artist,
                album: p.album,
                genre: p.genre,
                composer: p.composer,
                year: p.year,
                track_num: p.track_num,
                disc_num: p.disc_num,
                duration_ms: p.duration_ms,
                bitrate_kbps: p.bitrate_kbps,
                sample_rate: p.sample_rate,
                subtrack_index: p.subtrack_index,
                track_kind: p.track_kind,
                chip_flags: p.chip_flags,
                loop_point_ms: p.loop_point_ms,
            });
            parsed_rows += 1;
        }
        atomics
            .scanned_files
            .store((idx + 1) as u32, Ordering::Release);
        atomics
            .indexed_tracks
            .store(raw_tracks.len() as u32, Ordering::Relaxed);
        // Yield 1 ms every 50 probed files so SD I/O never starves audio/UI pacing
        if (idx + 1) % 50 == 0 && !atomics.cancel.load(Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    let new_idx = LibraryIndex::from_parts(arena_b, root_recs, dir_recs, raw_tracks);
    let touched = parsed_rows + wctx.pruned_count;
    atomics.touched_rows.store(touched, Ordering::Release);
    atomics
        .indexed_tracks
        .store(new_idx.tracks.len() as u32, Ordering::Release);

    let changed = touched > 0
        || !prev_roots_same
        || new_idx.tracks.len() != prev.tracks.len()
        || new_idx.dirs.len() != prev.dirs.len();
    (Some(new_idx), touched, changed)
}

/// Thread-safe coordinator owning the active `Arc<LibraryIndex>` and background scan worker.
pub struct LibraryCoordinator {
    db_path: Mutex<Option<PathBuf>>,
    active: Arc<RwLock<Arc<LibraryIndex>>>,
    generation: Arc<AtomicU32>,
    atomics: Arc<ScanAtomics>,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Default for LibraryCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

impl LibraryCoordinator {
    pub fn new() -> Self {
        Self {
            db_path: Mutex::new(None),
            active: Arc::new(RwLock::new(Arc::new(LibraryIndex::empty()))),
            generation: Arc::new(AtomicU32::new(1)),
            atomics: Arc::new(ScanAtomics::default()),
            worker: Mutex::new(None),
        }
    }

    pub fn open(&self, index_file_path: PathBuf) -> bool {
        self.cancel_and_join();
        cleanup_legacy_sqlite_files(&index_file_path);

        let loaded = match LibraryIndex::load_from_file(&index_file_path) {
            Ok(idx) => {
                *self.active.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(idx);
                true
            }
            Err(_) => {
                // Corrupt, missing, or mismatched version: remove corrupt file and start clean
                let _ = std::fs::remove_file(&index_file_path);
                *self.active.write().unwrap_or_else(|e| e.into_inner()) =
                    Arc::new(LibraryIndex::empty());
                false
            }
        };

        *self.db_path.lock().unwrap_or_else(|e| e.into_inner()) = Some(index_file_path);
        self.generation.fetch_add(1, Ordering::Release);
        loaded
    }

    pub fn close(&self) {
        self.cancel_and_join();
        *self.active.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(LibraryIndex::empty());
        *self.db_path.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.generation.fetch_add(1, Ordering::Release);
    }

    /// Clears the in-memory index and persisted `library_v*.uipod` immediately in `< 50 µs`
    /// without spawning a background thread or touching any SD media directories.
    pub fn clear_empty(&self) {
        self.cancel_and_join();
        let prev = self.snapshot();
        if prev.roots.is_empty() && prev.tracks.is_empty() && prev.dirs.is_empty() {
            return;
        }
        if let Some(p) = self
            .db_path
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            let _ = std::fs::remove_file(p);
        }
        *self.active.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(LibraryIndex::empty());
        self.atomics.scanned_files.store(0, Ordering::Relaxed);
        self.atomics.total_files.store(0, Ordering::Relaxed);
        self.atomics.indexed_tracks.store(0, Ordering::Release);
        self.atomics.touched_rows.store(0, Ordering::Release);
        self.generation.fetch_add(1, Ordering::Release);
    }

    #[inline]
    pub fn snapshot(&self) -> Arc<LibraryIndex> {
        Arc::clone(&self.active.read().unwrap_or_else(|e| e.into_inner()))
    }

    #[inline]
    pub fn generation(&self) -> u32 {
        self.generation.load(Ordering::Acquire)
    }

    #[inline]
    pub fn progress(&self) -> ScanProgress {
        self.atomics.snapshot()
    }

    pub fn request_cancel(&self) {
        self.atomics.cancel.store(true, Ordering::Release);
    }

    pub fn cancel_and_join(&self) {
        self.atomics.cancel.store(true, Ordering::Release);
        let handle_opt = self
            .worker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(handle) = handle_opt {
            let _ = handle.join();
        }
        self.atomics.is_scanning.store(false, Ordering::Release);
    }

    /// Launches a preemptive background scan on a dedicated `std::thread`.
    pub fn start_scan(&self, roots: Vec<ConfiguredRoot>, force_full: bool) {
        self.cancel_and_join();

        if roots.iter().all(|r| r.path.trim().is_empty()) {
            self.clear_empty();
            return;
        }

        self.atomics.cancel.store(false, Ordering::Release);
        self.atomics.scanned_files.store(0, Ordering::Relaxed);
        self.atomics.total_files.store(0, Ordering::Relaxed);
        self.atomics.touched_rows.store(0, Ordering::Relaxed);
        self.atomics.is_scanning.store(true, Ordering::Release);

        let prev_snap = self.snapshot();
        let active_ref = Arc::clone(&self.active);
        let gen_ref = Arc::clone(&self.generation);
        let atomics_ref = Arc::clone(&self.atomics);
        let save_path = self
            .db_path
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();

        let prev_snap_bg = Arc::clone(&prev_snap);
        let roots_bg = roots.clone();
        let save_path_bg = save_path.clone();
        let spawn_res = std::thread::Builder::new()
            .name("uipod-lib-scan".to_string())
            .spawn(move || {
                struct ScanDoneGuard<'a>(&'a AtomicBool);
                impl Drop for ScanDoneGuard<'_> {
                    fn drop(&mut self) {
                        self.0.store(false, Ordering::Release);
                    }
                }
                let _done_guard = ScanDoneGuard(&atomics_ref.is_scanning);

                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    execute_scan(&prev_snap_bg, &roots_bg, force_full, &atomics_ref)
                }));
                if let Ok((Some(new_idx), _touched, changed)) = outcome {
                    if changed {
                        if let Some(ref p) = save_path_bg {
                            let _ = new_idx.save_atomic(p);
                        }
                    }
                    let new_arc = Arc::new(new_idx);
                    *active_ref.write().unwrap_or_else(|e| e.into_inner()) = new_arc;
                    gen_ref.fetch_add(1, Ordering::Release);
                }
            });

        match spawn_res {
            Ok(h) => {
                *self.worker.lock().unwrap_or_else(|e| e.into_inner()) = Some(h);
            }
            Err(_) => {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    execute_scan(&prev_snap, &roots, force_full, &self.atomics)
                }));
                if let Ok((Some(new_idx), _, changed)) = outcome {
                    if changed {
                        if let Some(ref p) = save_path {
                            let _ = new_idx.save_atomic(p);
                        }
                    }
                    let new_arc = Arc::new(new_idx);
                    *self.active.write().unwrap_or_else(|e| e.into_inner()) = new_arc;
                    self.generation.fetch_add(1, Ordering::Release);
                }
                self.atomics.is_scanning.store(false, Ordering::Release);
            }
        }
    }

    /// Synchronous convenience wrapper for tests and CLI tools.
    pub fn scan_blocking(&self, roots: &[ConfiguredRoot], force_full: bool) -> u32 {
        self.start_scan(roots.to_vec(), force_full);
        let handle_opt = self
            .worker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(h) = handle_opt {
            let _ = h.join();
        }
        self.atomics.touched_rows.load(Ordering::Acquire)
    }

    pub fn mutate_in_place<F>(&self, f: F)
    where
        F: FnOnce(&LibraryIndex) -> Option<LibraryIndex>,
    {
        self.cancel_and_join();
        let cur = self.snapshot();
        if let Some(updated) = f(&cur) {
            if let Some(p) = self
                .db_path
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            {
                let _ = updated.save_atomic(&p);
            }
            let updated_arc = Arc::new(updated);
            *self.active.write().unwrap_or_else(|e| e.into_inner()) = updated_arc;
            self.generation.fetch_add(1, Ordering::Release);
        }
    }
}
