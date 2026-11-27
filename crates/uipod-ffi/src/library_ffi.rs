//! C-ABI FFI surface for `crates/uipod-library` (local SD index + preemptive scanner +
//! Navidrome/Jellyfin binary catalogs + deduplicated `MergedCatalogView`).

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use uipod_codecs::nsf_bridge::{UipodRsNsfContainerHeader, UipodRsNsfSubtrackInfo};
use uipod_jellyfin::{
    tp_jellyfin_resolve_downloaded_video, TpJfAudioSongC, TpJfVideoItemC, TpJfViewC,
};
use uipod_library::{
    cmp_natural_nocase, rewrite_playlists_with_map, ConfiguredRoot, JellyfinCatalog, JfVideoInput,
    JfVideoRec, JfViewInput, LibraryCoordinator, MergedCatalogView, NavidromeCatalog,
    RemoteTrackInput, RemoteTrackRec, StringArena, CAT_COUNT, CAT_MUSIC,
};
use uipod_navidrome::{
    tp_navidrome_disambiguate_track_path, tp_navidrome_track_path_for, TpNavSongC,
};

const TP_JF_ITEM_MOVIE: u8 = 1;
const TP_JF_ITEM_SERIES: u8 = 2;
const TP_JF_ITEM_SEASON: u8 = 3;
const TP_JF_ITEM_EPISODE: u8 = 4;
const TP_JF_ITEM_VIDEO: u8 = 5;

const JF_MODE_VIDEOS: c_int = 0;

const JF_LVL_VIEWS: c_int = 0;
const JF_LVL_ALL_SERIES: c_int = 1;
const JF_LVL_VIEW_ITEMS: c_int = 2;
const JF_LVL_SERIES_SEASONS: c_int = 3;
const JF_LVL_SEASON_EPISODES: c_int = 4;
const JF_LVL_AUDIO_ARTISTS: c_int = 5;
const JF_LVL_AUDIO_ALBUMS: c_int = 6;
const JF_LVL_AUDIO_TRACKS: c_int = 7;

const JF_ENT_VIEW: u8 = 0;
const JF_ENT_SERIES: u8 = 1;
const JF_ENT_SEASON: u8 = 2;
const JF_ENT_VIDEO: u8 = 3;
const JF_ENT_AUDIO_ARTIST: u8 = 4;
const JF_ENT_AUDIO_ALBUM: u8 = 5;
const JF_ENT_AUDIO_TRACK: u8 = 6;

#[repr(C)]
pub struct UipodRsScanRoot {
    pub path: *const c_char,
    pub category: u8,
}

#[repr(C)]
pub struct UipodRsRemoteSongMeta {
    pub song_id: [c_char; 128],
    pub cover_id: [c_char; 128],
    pub suffix: [c_char; 32],
    pub title: [c_char; 256],
    pub artist: [c_char; 256],
    pub album_artist: [c_char; 256],
    pub album: [c_char; 256],
    pub genre: [c_char; 128],
    pub year: i32,
    pub track_num: i32,
    pub disc_num: i32,
    pub duration_ms: u32,
    pub bitrate_kbps: u32,
    pub sample_rate: u32,
    pub file_size: u64,
    pub bit_depth: i32,
}

#[repr(C)]
pub struct UipodRsJfVideoRow {
    pub id: [c_char; 96],
    pub name: [c_char; 256],
    pub duration_ms: u32,
    pub resume_ms: u32,
    pub media_source_id: [c_char; 96],
    pub container: [c_char; 32],
    pub video_codec: [c_char; 32],
    pub audio_codec: [c_char; 32],
    pub width: u32,
    pub height: u32,
    pub ratio_num: u32,
    pub ratio_den: u32,
    pub bit_depth: u32,
    pub bitrate: u32,
    pub chapters_csv: [c_char; 768],
    pub local_path: [c_char; 512],
}

#[derive(Default)]
struct NavState {
    db_path: Option<PathBuf>,
    catalog: NavidromeCatalog,
}

#[derive(Default)]
struct JfState {
    db_path: Option<PathBuf>,
    catalog: JellyfinCatalog,
}

static LIB_COORD: OnceLock<LibraryCoordinator> = OnceLock::new();
static NAV_STATE: OnceLock<Mutex<NavState>> = OnceLock::new();
static JF_STATE: OnceLock<Mutex<JfState>> = OnceLock::new();
static MERGED_CACHE: OnceLock<Mutex<Option<Arc<MergedCatalogView>>>> = OnceLock::new();
static REMOTE_GEN: AtomicU32 = AtomicU32::new(1);

#[inline]
fn coord() -> &'static LibraryCoordinator {
    LIB_COORD.get_or_init(LibraryCoordinator::new)
}

#[inline]
fn nav_state() -> &'static Mutex<NavState> {
    NAV_STATE.get_or_init(|| Mutex::new(NavState::default()))
}

#[inline]
fn jf_state() -> &'static Mutex<JfState> {
    JF_STATE.get_or_init(|| Mutex::new(JfState::default()))
}

#[inline]
fn merged_cache() -> &'static Mutex<Option<Arc<MergedCatalogView>>> {
    MERGED_CACHE.get_or_init(|| Mutex::new(None))
}

unsafe fn opt_cstr_to_str<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(p) }.to_str().ok()
}

unsafe fn cstr_lossy(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

unsafe fn write_c_buf(dst: *mut c_char, cap: usize, s: &str) {
    if dst.is_null() || cap == 0 {
        return;
    }
    let bytes = s.as_bytes();
    let n = bytes.len().min(cap - 1);
    if n > 0 {
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst.cast::<u8>(), n);
        }
    }
    unsafe {
        *dst.add(n) = 0;
    }
}

fn write_c_arr<const N: usize>(dst: &mut [c_char; N], s: &str) {
    dst.fill(0);
    let bytes = s.as_bytes();
    let n = bytes.len().min(N.saturating_sub(1));
    for i in 0..n {
        dst[i] = bytes[i] as c_char;
    }
}

fn to_cstring_sanitized(s: &str) -> CString {
    if !s.as_bytes().contains(&0) {
        CString::new(s).unwrap_or_default()
    } else {
        let cleaned: Vec<u8> = s.bytes().filter(|&b| b != 0).collect();
        CString::new(cleaned).unwrap_or_default()
    }
}

fn ensure_merged_snapshot(offline: bool) -> Arc<MergedCatalogView> {
    let l_gen = coord().generation();
    let r_gen = REMOTE_GEN.load(Ordering::Acquire);

    if let Ok(guard) = merged_cache().lock() {
        if let Some(ref existing) = *guard {
            if existing.local_gen == l_gen
                && existing.remote_gen == r_gen
                && existing.offline_mode == offline
            {
                return Arc::clone(existing);
            }
        }
    }

    let local_snap = coord().snapshot();
    let built = {
        let nav_guard = nav_state().lock().unwrap_or_else(|e| e.into_inner());
        let jf_guard = jf_state().lock().unwrap_or_else(|e| e.into_inner());
        Arc::new(MergedCatalogView::build(
            &local_snap,
            &nav_guard.catalog,
            &jf_guard.catalog,
            offline,
            l_gen,
            r_gen,
        ))
    };

    if let Ok(mut guard) = merged_cache().lock() {
        *guard = Some(Arc::clone(&built));
    }
    built
}

fn fill_remote_song_meta(
    arena: &StringArena,
    r: &RemoteTrackRec,
    out: &mut UipodRsRemoteSongMeta,
) {
    write_c_arr(&mut out.song_id, arena.get(r.song_id));
    write_c_arr(&mut out.cover_id, arena.get(r.cover_id));
    write_c_arr(&mut out.suffix, arena.get(r.suffix));
    write_c_arr(&mut out.title, arena.get(r.title));
    write_c_arr(&mut out.artist, arena.get(r.artist));
    write_c_arr(&mut out.album_artist, arena.get(r.album_artist));
    write_c_arr(&mut out.album, arena.get(r.album));
    write_c_arr(&mut out.genre, arena.get(r.genre));
    out.year = r.year as i32;
    out.track_num = r.track_num as i32;
    out.disc_num = r.disc_num as i32;
    out.duration_ms = r.duration_ms;
    out.bitrate_kbps = r.bitrate_kbps as u32;
    out.sample_rate = r.sample_rate;
    out.file_size = r.size;
    out.bit_depth = r.bit_depth as i32;
}

// ============================================================================
// 1. Local Library Index & Preemptive Background Scanner
// ============================================================================

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_library_init(index_path_utf8: *const c_char) -> bool {
    let p = unsafe { cstr_lossy(index_path_utf8) };
    if p.is_empty() {
        return false;
    }
    if let Ok(mut m) = merged_cache().lock() {
        *m = None;
    }
    coord().open(PathBuf::from(p))
}

#[no_mangle]
pub extern "C" fn uipod_rs_library_close() {
    coord().close();
    if let Ok(mut m) = merged_cache().lock() {
        *m = None;
    }
}

#[no_mangle]
pub extern "C" fn uipod_rs_library_generation() -> u32 {
    coord().generation()
}

#[no_mangle]
pub extern "C" fn uipod_rs_library_bump_remote_gen() {
    REMOTE_GEN.fetch_add(1, Ordering::Release);
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_library_start_scan(
    roots_ptr: *const UipodRsScanRoot,
    roots_len: usize,
    force_full: bool,
) {
    let mut roots = Vec::with_capacity(roots_len);
    if !roots_ptr.is_null() && roots_len > 0 {
        let slice = unsafe { std::slice::from_raw_parts(roots_ptr, roots_len) };
        for r in slice {
            let p = unsafe { cstr_lossy(r.path) };
            if !p.is_empty() {
                roots.push(ConfiguredRoot {
                    path: p,
                    category: r.category.min((CAT_COUNT - 1) as u8),
                });
            }
        }
    }
    coord().start_scan(roots, force_full);
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_library_scan_progress(
    out_scanning: *mut bool,
    out_scanned: *mut u32,
    out_total: *mut u32,
    out_indexed: *mut u32,
    out_touched: *mut u32,
) {
    let pr = coord().progress();
    unsafe {
        if !out_scanning.is_null() {
            *out_scanning = pr.is_scanning;
        }
        if !out_scanned.is_null() {
            *out_scanned = pr.scanned_files;
        }
        if !out_total.is_null() {
            *out_total = pr.total_files;
        }
        if !out_indexed.is_null() {
            *out_indexed = pr.indexed_tracks;
        }
        if !out_touched.is_null() {
            *out_touched = pr.touched_rows;
        }
    }
}

#[no_mangle]
pub extern "C" fn uipod_rs_library_cancel_scan() {
    coord().request_cancel();
}

// ============================================================================
// 2. Unified Local + Navidrome + Jellyfin Browse Enumerators
// ============================================================================

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_library_music_paths(
    offline: bool,
    max_limit: usize,
    seed: u64,
    cb: Option<unsafe extern "C" fn(*const c_char, *mut c_void) -> bool>,
    ctx: *mut c_void,
) {
    let Some(cb_fn) = cb else {
        return;
    };
    let merged = ensure_merged_snapshot(offline);
    for p in merged.music_paths_shuffled_sample(max_limit, seed) {
        let cp = to_cstring_sanitized(p);
        if !unsafe { cb_fn(cp.as_ptr(), ctx) } {
            break;
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_library_artists(
    category: c_int,
    offline: bool,
    cb: Option<unsafe extern "C" fn(*const c_char, c_int, *mut c_void)>,
    ctx: *mut c_void,
) {
    let Some(cb_fn) = cb else {
        return;
    };
    let cat = category.clamp(0, (CAT_COUNT - 1) as c_int) as u8;
    let merged = ensure_merged_snapshot(offline);
    for (ba, cnt) in merged.artists(cat) {
        let c_ba = to_cstring_sanitized(ba);
        unsafe { cb_fn(c_ba.as_ptr(), cnt as c_int, ctx) };
    }
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_library_albums(
    category: c_int,
    browse_artist: *const c_char,
    offline: bool,
    cb: Option<unsafe extern "C" fn(*const c_char, c_int, *mut c_void)>,
    ctx: *mut c_void,
) {
    let Some(cb_fn) = cb else {
        return;
    };
    let cat = category.clamp(0, (CAT_COUNT - 1) as c_int) as u8;
    let ba_opt = unsafe { opt_cstr_to_str(browse_artist) };
    let merged = ensure_merged_snapshot(offline);
    for (alb, yr) in merged.albums(cat, ba_opt) {
        let c_alb = to_cstring_sanitized(alb);
        unsafe { cb_fn(c_alb.as_ptr(), yr as c_int, ctx) };
    }
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_library_tracks(
    category: c_int,
    browse_artist: *const c_char,
    album: *const c_char,
    offline: bool,
    cb: Option<unsafe extern "C" fn(*const c_char, *const c_char, *mut c_void)>,
    ctx: *mut c_void,
) {
    let Some(cb_fn) = cb else {
        return;
    };
    let cat = category.clamp(0, (CAT_COUNT - 1) as c_int) as u8;
    let ba_opt = unsafe { opt_cstr_to_str(browse_artist) };
    let alb_opt = unsafe { opt_cstr_to_str(album) };
    let merged = ensure_merged_snapshot(offline);
    for (tit, path) in merged.tracks(cat, ba_opt, alb_opt) {
        let c_tit = to_cstring_sanitized(tit);
        let c_path = to_cstring_sanitized(path);
        unsafe { cb_fn(c_tit.as_ptr(), c_path.as_ptr(), ctx) };
    }
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_library_genres(
    category: c_int,
    offline: bool,
    cb: Option<unsafe extern "C" fn(*const c_char, c_int, *mut c_void)>,
    ctx: *mut c_void,
) {
    let Some(cb_fn) = cb else {
        return;
    };
    let cat = category.clamp(0, (CAT_COUNT - 1) as c_int) as u8;
    let merged = ensure_merged_snapshot(offline);
    for (g, cnt) in merged.genres(cat) {
        let c_g = to_cstring_sanitized(g);
        unsafe { cb_fn(c_g.as_ptr(), cnt as c_int, ctx) };
    }
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_library_genre_tracks(
    category: c_int,
    genre: *const c_char,
    offline: bool,
    cb: Option<unsafe extern "C" fn(*const c_char, *const c_char, *mut c_void)>,
    ctx: *mut c_void,
) {
    let Some(cb_fn) = cb else {
        return;
    };
    let cat = category.clamp(0, (CAT_COUNT - 1) as c_int) as u8;
    let g_str = unsafe { opt_cstr_to_str(genre) }.unwrap_or("");
    let merged = ensure_merged_snapshot(offline);
    for (tit, path) in merged.genre_tracks(cat, g_str) {
        let c_tit = to_cstring_sanitized(tit);
        let c_path = to_cstring_sanitized(path);
        unsafe { cb_fn(c_tit.as_ptr(), c_path.as_ptr(), ctx) };
    }
}

// ============================================================================
// 3. O(1) Local Music Access (`music-quiz` / Plugin SDK) & `.nsf` Helpers
// ============================================================================

#[no_mangle]
pub extern "C" fn uipod_rs_library_music_count() -> c_int {
    coord().snapshot().music_count() as c_int
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_library_music_at(
    index: c_int,
    path_out: *mut c_char,
    path_cap: usize,
    artist_out: *mut c_char,
    artist_cap: usize,
    title_out: *mut c_char,
    title_cap: usize,
    duration_ms_out: *mut u32,
) -> bool {
    if index < 0 {
        return false;
    }
    let snap = coord().snapshot();
    let Some((path, artist, title, dur)) = snap.music_at(index as usize) else {
        return false;
    };
    unsafe {
        write_c_buf(path_out, path_cap, path);
        write_c_buf(artist_out, artist_cap, artist);
        write_c_buf(title_out, title_cap, title);
        if !duration_ms_out.is_null() {
            *duration_ms_out = dur;
        }
    }
    true
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_library_nsf_music_count_indexed(
    file_path: *const c_char,
    out_music_count: *mut c_int,
) -> bool {
    let Some(fp) = (unsafe { opt_cstr_to_str(file_path) }) else {
        return false;
    };
    let snap = coord().snapshot();
    let Some(cnt) = snap.nsf_music_count(fp) else {
        return false;
    };
    if !out_music_count.is_null() {
        unsafe { *out_music_count = cnt as c_int };
    }
    true
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_library_nsf_expand_indexed(
    query_file_path: *const c_char,
    emit_base_path: *const c_char,
    fallback_if_empty: bool,
    out_emitted: *mut c_int,
    cb: Option<unsafe extern "C" fn(*const c_char, *mut c_void) -> bool>,
    ctx: *mut c_void,
) -> bool {
    let Some(qfp) = (unsafe { opt_cstr_to_str(query_file_path) }) else {
        return false;
    };
    let Some(base) = (unsafe { opt_cstr_to_str(emit_base_path) }) else {
        return false;
    };
    let Some(cb_fn) = cb else {
        return false;
    };

    let snap = coord().snapshot();
    let rows = snap.tracks_for_file(qfp);
    if rows.is_empty() {
        return false;
    }

    let mut emitted: c_int = 0;
    for r in rows {
        if r.track_kind == 0 && r.subtrack_index >= 0 {
            let uri = to_cstring_sanitized(&format!("{base}#{}", r.subtrack_index));
            emitted += 1;
            if !unsafe { cb_fn(uri.as_ptr(), ctx) } {
                break;
            }
        }
    }

    if emitted == 0 && fallback_if_empty {
        let fallback_uri = to_cstring_sanitized(&format!("{base}#0"));
        if unsafe { cb_fn(fallback_uri.as_ptr(), ctx) } {
            emitted = 1;
        }
    }

    if !out_emitted.is_null() {
        unsafe { *out_emitted = emitted };
    }
    true
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_library_get_loop_point_ms(track_uri: *const c_char) -> c_int {
    let Some(u) = (unsafe { opt_cstr_to_str(track_uri) }) else {
        return -1;
    };
    coord().snapshot().get_loop_point_ms(u).unwrap_or(-1)
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_library_load_nsf_indexed(
    query_file_path: *const c_char,
    out_header: *mut UipodRsNsfContainerHeader,
    out_subtracks: *mut UipodRsNsfSubtrackInfo,
    max_subtracks: usize,
) -> usize {
    if out_header.is_null() || out_subtracks.is_null() || max_subtracks == 0 {
        return 0;
    }
    let Some(qfp) = (unsafe { opt_cstr_to_str(query_file_path) }) else {
        return 0;
    };
    let snap = coord().snapshot();
    let rows = snap.tracks_for_file(qfp);
    if rows.is_empty() {
        return 0;
    }

    let hdr = unsafe { &mut *out_header };
    let subs = unsafe { std::slice::from_raw_parts_mut(out_subtracks, max_subtracks) };

    let mut n = 0usize;
    for r in rows {
        if n >= max_subtracks {
            break;
        }
        subs[n].subtrack_index = r.subtrack_index.max(0) as u16;
        subs[n].track_kind = if r.track_kind != 0 { 1 } else { 0 };
        subs[n].chip_flags = r.chip_flags;
        subs[n].duration_ms = r.duration_ms;
        subs[n].fade_ms = 0;
        subs[n].loop_point_ms = r.loop_point_ms;

        subs[n].title.fill(0);
        let tit = snap.arena.get(r.title).as_bytes();
        let tn = tit.len().min(subs[n].title.len() - 1);
        subs[n].title[..tn].copy_from_slice(&tit[..tn]);

        if n == 0 {
            hdr.game_title.fill(0);
            let alb = snap.arena.get(r.album).as_bytes();
            let an = alb.len().min(hdr.game_title.len() - 1);
            hdr.game_title[..an].copy_from_slice(&alb[..an]);

            hdr.artist.fill(0);
            let art = snap.arena.get(r.artist).as_bytes();
            let arn = art.len().min(hdr.artist.len() - 1);
            hdr.artist[..arn].copy_from_slice(&art[..arn]);

            hdr.chip_flags = r.chip_flags;
        }
        n += 1;
    }

    hdr.total_subtracks = n as u16;
    n
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_library_folder_music_paths(
    dir_path: *const c_char,
    shuffle: bool,
    max_limit: usize,
    seed: u64,
    cb: Option<unsafe extern "C" fn(*const c_char, *mut c_void) -> bool>,
    ctx: *mut c_void,
) -> bool {
    let Some(dp) = (unsafe { opt_cstr_to_str(dir_path) }) else {
        return false;
    };
    let Some(cb_fn) = cb else {
        return false;
    };
    let snap = coord().snapshot();
    let Some(paths) = snap.folder_music_paths(dp, shuffle, max_limit, seed) else {
        return false;
    };
    for p in paths {
        let cp = to_cstring_sanitized(p);
        if !unsafe { cb_fn(cp.as_ptr(), ctx) } {
            break;
        }
    }
    true
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_library_on_path_deleted(path: *const c_char, is_dir: bool) {
    let Some(p) = (unsafe { opt_cstr_to_str(path) }) else {
        return;
    };
    if p.is_empty() {
        return;
    }
    coord().mutate_in_place(|idx| idx.with_path_deleted(p, is_dir));
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_library_on_path_renamed(
    old_path: *const c_char,
    new_path: *const c_char,
    is_dir: bool,
) {
    let Some(op) = (unsafe { opt_cstr_to_str(old_path) }) else {
        return;
    };
    let Some(np) = (unsafe { opt_cstr_to_str(new_path) }) else {
        return;
    };
    if op.is_empty() || np.is_empty() || op == np {
        return;
    }
    coord().mutate_in_place(|idx| idx.with_path_renamed(op, np, is_dir));
}

// ============================================================================
// 4. Navidrome Binary Catalog (`navidrome_v1.uipod`)
// ============================================================================

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_nav_db_open(index_path_utf8: *const c_char) {
    let p_str = unsafe { cstr_lossy(index_path_utf8) };
    if p_str.is_empty() {
        return;
    }
    let path = PathBuf::from(p_str);
    NavidromeCatalog::cleanup_legacy_sqlite(&path);

    let mut guard = nav_state().lock().unwrap_or_else(|e| e.into_inner());
    guard.catalog = match NavidromeCatalog::load_from_file(&path) {
        Ok(cat) => cat,
        Err(_) => {
            let _ = std::fs::remove_file(&path);
            NavidromeCatalog::empty()
        }
    };
    guard.db_path = Some(path);
    REMOTE_GEN.fetch_add(1, Ordering::Release);
}

#[no_mangle]
pub extern "C" fn uipod_rs_nav_db_close() {
    let mut guard = nav_state().lock().unwrap_or_else(|e| e.into_inner());
    guard.catalog = NavidromeCatalog::empty();
    guard.db_path = None;
}

#[no_mangle]
pub extern "C" fn uipod_rs_nav_db_has_tracks() -> bool {
    let guard = nav_state().lock().unwrap_or_else(|e| e.into_inner());
    !guard.catalog.tracks.is_empty()
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_nav_db_first_path(out_buf: *mut c_char, out_cap: usize) -> bool {
    let guard = nav_state().lock().unwrap_or_else(|e| e.into_inner());
    let Some(first) = guard.catalog.tracks.first() else {
        return false;
    };
    let p = guard.catalog.arena.get(first.path);
    if p.is_empty() {
        return false;
    }
    unsafe { write_c_buf(out_buf, out_cap, p) };
    true
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_nav_db_iter_tree(
    cb: Option<unsafe extern "C" fn(*const c_char, *const c_char, *const c_char, *mut c_void)>,
    ctx: *mut c_void,
) {
    let Some(cb_fn) = cb else {
        return;
    };
    let rows: Vec<(CString, CString, CString)> = {
        let guard = nav_state().lock().unwrap_or_else(|e| e.into_inner());
        let a = &guard.catalog.arena;
        guard
            .catalog
            .tracks
            .iter()
            .filter_map(|t| {
                let p = a.get(t.path);
                if p.is_empty() {
                    return None;
                }
                Some((
                    to_cstring_sanitized(a.get(t.server_path)),
                    to_cstring_sanitized(p),
                    to_cstring_sanitized(a.get(t.title)),
                ))
            })
            .collect()
    };
    for (sp, path, tit) in rows {
        unsafe { cb_fn(sp.as_ptr(), path.as_ptr(), tit.as_ptr(), ctx) };
    }
}

#[no_mangle]
pub extern "C" fn uipod_rs_nav_db_sync_begin(replace_all: bool) {
    let mut guard = nav_state().lock().unwrap_or_else(|e| e.into_inner());
    guard.catalog.begin_sync(replace_all);
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_nav_db_sync_stage_song(song: *const TpNavSongC) {
    if song.is_null() {
        return;
    }
    let s = unsafe { &*song };
    let id = unsafe { cstr_lossy(s.id) };
    let path = unsafe { cstr_lossy(s.local_track_path) };
    if id.is_empty() || path.is_empty() {
        return;
    }
    let input = RemoteTrackInput {
        song_id: id,
        path,
        cover_id: unsafe { cstr_lossy(s.cover_id) },
        server_path: unsafe { cstr_lossy(s.server_path) },
        suffix: unsafe { cstr_lossy(s.suffix) },
        bit_depth: s.bit_depth.min(255) as u8,
        category: CAT_MUSIC,
        size: s.size,
        title: unsafe { cstr_lossy(s.title) },
        artist: unsafe { cstr_lossy(s.artist) },
        album_artist: unsafe { cstr_lossy(s.album_artist) },
        album: unsafe { cstr_lossy(s.album) },
        genre: unsafe { cstr_lossy(s.genre) },
        year: s.year.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
        track_num: s.track.max(0).min(u16::MAX as i32) as u16,
        disc_num: s.disc_number.max(1).min(u16::MAX as i32) as u16,
        duration_ms: s.duration_secs.saturating_mul(1000),
        bitrate_kbps: s.bit_rate.min(u16::MAX as u32) as u16,
        sample_rate: s.sampling_rate,
    };
    let mut guard = nav_state().lock().unwrap_or_else(|e| e.into_inner());
    guard.catalog.stage_song(input);
}

#[no_mangle]
pub extern "C" fn uipod_rs_nav_db_sync_commit() -> bool {
    let mut guard = nav_state().lock().unwrap_or_else(|e| e.into_inner());
    let changed = guard.catalog.commit_sync();
    if changed {
        if let Some(ref p) = guard.db_path {
            let _ = guard.catalog.save_atomic(p);
        }
        REMOTE_GEN.fetch_add(1, Ordering::Release);
    }
    changed
}

#[no_mangle]
pub extern "C" fn uipod_rs_nav_db_sync_rollback() {
    let mut guard = nav_state().lock().unwrap_or_else(|e| e.into_inner());
    guard.catalog.rollback_sync();
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_nav_db_repath_quality(
    new_quality: u8,
    playlists_dir: *const c_char,
    fav_file: *const c_char,
) {
    let pl_dir_str = unsafe { cstr_lossy(playlists_dir) };
    let fav_str = unsafe { cstr_lossy(fav_file) };

    let path_map = {
        let mut guard = nav_state().lock().unwrap_or_else(|e| e.into_inner());
        let map = guard.catalog.repath_all(
            |sid, sp, bart, alb, trk, tit, sfx, _oldp, used_new| {
                let use_sfx = if sfx.is_empty() { "mp3" } else { sfx };
                let c_sp = to_cstring_sanitized(sp);
                let c_bart = to_cstring_sanitized(bart);
                let c_alb = to_cstring_sanitized(alb);
                let c_tit = to_cstring_sanitized(tit);
                let c_sid = to_cstring_sanitized(sid);
                let c_sfx = to_cstring_sanitized(use_sfx);

                let mut out_buf = [0 as c_char; 512];
                let n = unsafe {
                    tp_navidrome_track_path_for(
                        c_sp.as_ptr(),
                        c_bart.as_ptr(),
                        c_alb.as_ptr(),
                        trk as i32,
                        c_tit.as_ptr(),
                        c_sid.as_ptr(),
                        c_sfx.as_ptr(),
                        new_quality,
                        out_buf.as_mut_ptr(),
                        out_buf.len(),
                    )
                };
                if n == 0 {
                    return None;
                }
                let mut candidate = unsafe { CStr::from_ptr(out_buf.as_ptr()) }
                    .to_string_lossy()
                    .into_owned();
                if used_new.contains(&candidate) {
                    let c_base = to_cstring_sanitized(&candidate);
                    let mut disamb_buf = [0 as c_char; 512];
                    let dn = unsafe {
                        tp_navidrome_disambiguate_track_path(
                            c_base.as_ptr(),
                            c_sid.as_ptr(),
                            c_sfx.as_ptr(),
                            new_quality,
                            disamb_buf.as_mut_ptr(),
                            disamb_buf.len(),
                        )
                    };
                    if dn > 0 {
                        candidate = unsafe { CStr::from_ptr(disamb_buf.as_ptr()) }
                            .to_string_lossy()
                            .into_owned();
                    }
                }
                Some(candidate)
            },
        );
        if !map.is_empty() {
            if let Some(ref p) = guard.db_path {
                let _ = guard.catalog.save_atomic(p);
            }
        }
        map
    };

    if !path_map.is_empty() {
        let dp = (!pl_dir_str.is_empty()).then(|| Path::new(pl_dir_str.as_str()));
        let sf = (!fav_str.is_empty()).then(|| Path::new(fav_str.as_str()));
        rewrite_playlists_with_map(dp, sf, &path_map);
        REMOTE_GEN.fetch_add(1, Ordering::Release);
    }
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_nav_db_lookup_song(
    path: *const c_char,
    out_meta: *mut UipodRsRemoteSongMeta,
) -> bool {
    if out_meta.is_null() {
        return false;
    }
    let Some(p) = (unsafe { opt_cstr_to_str(path) }) else {
        return false;
    };
    let guard = nav_state().lock().unwrap_or_else(|e| e.into_inner());
    let Some(rec) = guard.catalog.lookup_by_path(p) else {
        return false;
    };
    if rec.song_id.is_empty() {
        return false;
    }
    fill_remote_song_meta(&guard.catalog.arena, rec, unsafe { &mut *out_meta });
    true
}

// ============================================================================
// 5. Jellyfin Binary Catalog (`jellyfin_v1.uipod`)
// ============================================================================

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_jf_db_open(index_path_utf8: *const c_char) {
    let p_str = unsafe { cstr_lossy(index_path_utf8) };
    if p_str.is_empty() {
        return;
    }
    let path = PathBuf::from(p_str);
    JellyfinCatalog::cleanup_legacy_sqlite(&path);

    let mut guard = jf_state().lock().unwrap_or_else(|e| e.into_inner());
    guard.catalog = match JellyfinCatalog::load_from_file(&path) {
        Ok(cat) => cat,
        Err(_) => {
            let _ = std::fs::remove_file(&path);
            JellyfinCatalog::empty()
        }
    };
    guard.db_path = Some(path);
    REMOTE_GEN.fetch_add(1, Ordering::Release);
}

#[no_mangle]
pub extern "C" fn uipod_rs_jf_db_close() {
    let mut guard = jf_state().lock().unwrap_or_else(|e| e.into_inner());
    guard.catalog = JellyfinCatalog::empty();
    guard.db_path = None;
}

#[no_mangle]
pub extern "C" fn uipod_rs_jf_db_has_tracks() -> bool {
    let guard = jf_state().lock().unwrap_or_else(|e| e.into_inner());
    guard.catalog.has_tracks()
}

#[no_mangle]
pub extern "C" fn uipod_rs_jf_db_has_media() -> bool {
    let guard = jf_state().lock().unwrap_or_else(|e| e.into_inner());
    guard.catalog.has_media()
}

#[no_mangle]
pub extern "C" fn uipod_rs_jf_db_sync_begin() {
    let mut guard = jf_state().lock().unwrap_or_else(|e| e.into_inner());
    guard.catalog.begin_sync();
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_jf_db_sync_stage_view(view: *const TpJfViewC) {
    if view.is_null() {
        return;
    }
    let v = unsafe { &*view };
    let id = unsafe { cstr_lossy(v.id) };
    let name = unsafe { cstr_lossy(v.name) };
    if id.is_empty() || name.is_empty() {
        return;
    }
    let mut guard = jf_state().lock().unwrap_or_else(|e| e.into_inner());
    guard.catalog.stage_view(JfViewInput {
        id,
        name,
        collection_type: unsafe { cstr_lossy(v.collection_type) },
        view_kind: v.view_kind,
    });
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_jf_db_sync_stage_video(vid: *const TpJfVideoItemC) {
    if vid.is_null() {
        return;
    }
    let it = unsafe { &*vid };
    let id = unsafe { cstr_lossy(it.id) };
    let view_id = unsafe { cstr_lossy(it.view_id) };
    let name = unsafe { cstr_lossy(it.name) };
    if id.is_empty() || view_id.is_empty() || name.is_empty() {
        return;
    }
    let mut guard = jf_state().lock().unwrap_or_else(|e| e.into_inner());
    guard.catalog.stage_video(JfVideoInput {
        id,
        view_id,
        item_type: it.item_type,
        played: it.played,
        name,
        series_id: unsafe { cstr_lossy(it.series_id) },
        series_name: unsafe { cstr_lossy(it.series_name) },
        season_id: unsafe { cstr_lossy(it.season_id) },
        season_name: unsafe { cstr_lossy(it.season_name) },
        season_number: it.season_number,
        episode_number: it.episode_number,
        year: it.year.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
        duration_ms: it.duration_ms,
        resume_ms: it.resume_ms,
        media_source_id: unsafe { cstr_lossy(it.media_source_id) },
        container: unsafe { cstr_lossy(it.container) },
        video_codec: unsafe { cstr_lossy(it.video_codec) },
        audio_codec: unsafe { cstr_lossy(it.audio_codec) },
        width: it.width.min(u16::MAX as u32) as u16,
        height: it.height.min(u16::MAX as u32) as u16,
        ratio_num: it.ratio_num.min(u16::MAX as u32) as u16,
        ratio_den: it.ratio_den.min(u16::MAX as u32) as u16,
        bit_depth: it.bit_depth.min(255) as u8,
        bitrate: it.bitrate,
        chapters_csv: unsafe { cstr_lossy(it.chapters_csv) },
        local_path: unsafe { cstr_lossy(it.local_path) },
    });
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_jf_db_sync_stage_song(song: *const TpJfAudioSongC) {
    if song.is_null() {
        return;
    }
    let s = unsafe { &*song };
    let id = unsafe { cstr_lossy(s.id) };
    let path = unsafe { cstr_lossy(s.local_track_path) };
    if id.is_empty() || path.is_empty() {
        return;
    }
    let mut guard = jf_state().lock().unwrap_or_else(|e| e.into_inner());
    guard.catalog.stage_song(RemoteTrackInput {
        song_id: id,
        path,
        cover_id: unsafe { cstr_lossy(s.cover_id) },
        server_path: unsafe { cstr_lossy(s.server_path) },
        suffix: unsafe { cstr_lossy(s.suffix) },
        bit_depth: s.bit_depth.min(255) as u8,
        category: CAT_MUSIC,
        size: s.size,
        title: unsafe { cstr_lossy(s.title) },
        artist: unsafe { cstr_lossy(s.artist) },
        album_artist: unsafe { cstr_lossy(s.album_artist) },
        album: unsafe { cstr_lossy(s.album) },
        genre: unsafe { cstr_lossy(s.genre) },
        year: s.year.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
        track_num: s.track.max(0).min(u16::MAX as i32) as u16,
        disc_num: s.disc_number.max(1).min(u16::MAX as i32) as u16,
        duration_ms: s.duration_secs.saturating_mul(1000),
        bitrate_kbps: s.bit_rate.min(u16::MAX as u32) as u16,
        sample_rate: s.sampling_rate,
    });
}

#[no_mangle]
pub extern "C" fn uipod_rs_jf_db_sync_commit() {
    let mut guard = jf_state().lock().unwrap_or_else(|e| e.into_inner());
    guard.catalog.commit_sync();
    if let Some(ref p) = guard.db_path {
        let _ = guard.catalog.save_atomic(p);
    }
    REMOTE_GEN.fetch_add(1, Ordering::Release);
}

#[no_mangle]
pub extern "C" fn uipod_rs_jf_db_sync_rollback() {
    let mut guard = jf_state().lock().unwrap_or_else(|e| e.into_inner());
    guard.catalog.rollback_sync();
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_jf_db_repath_audio_quality(
    new_quality: u8,
    playlists_dir: *const c_char,
) {
    let pl_dir = unsafe { cstr_lossy(playlists_dir) };
    let path_map = {
        let mut guard = jf_state().lock().unwrap_or_else(|e| e.into_inner());
        let map = guard.catalog.repath_audio_for_quality(new_quality);
        if !map.is_empty() {
            if let Some(ref p) = guard.db_path {
                let _ = guard.catalog.save_atomic(p);
            }
        }
        map
    };
    if !path_map.is_empty() {
        let dp = (!pl_dir.is_empty()).then(|| Path::new(pl_dir.as_str()));
        rewrite_playlists_with_map(dp, None, &path_map);
        REMOTE_GEN.fetch_add(1, Ordering::Release);
    }
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_jf_db_repath_roots(
    old_vroot: *const c_char,
    new_vroot: *const c_char,
    old_aroot: *const c_char,
    new_aroot: *const c_char,
    playlists_dir: *const c_char,
) -> bool {
    let ov = unsafe { cstr_lossy(old_vroot) };
    let nv = unsafe { cstr_lossy(new_vroot) };
    let oa = unsafe { cstr_lossy(old_aroot) };
    let na = unsafe { cstr_lossy(new_aroot) };
    let pl_dir = unsafe { cstr_lossy(playlists_dir) };

    let (any_updated, audio_map) = {
        let mut guard = jf_state().lock().unwrap_or_else(|e| e.into_inner());
        let (upd, map) = guard.catalog.repath_roots(&ov, &nv, &oa, &na);
        if upd {
            if let Some(ref p) = guard.db_path {
                let _ = guard.catalog.save_atomic(p);
            }
        }
        (upd, map)
    };

    if any_updated {
        if !audio_map.is_empty() && !pl_dir.is_empty() {
            rewrite_playlists_with_map(Some(Path::new(&pl_dir)), None, &audio_map);
        }
        REMOTE_GEN.fetch_add(1, Ordering::Release);
    }
    any_updated
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_jf_db_lookup_song(
    path: *const c_char,
    out_meta: *mut UipodRsRemoteSongMeta,
) -> bool {
    if out_meta.is_null() {
        return false;
    }
    let Some(p) = (unsafe { opt_cstr_to_str(path) }) else {
        return false;
    };
    let guard = jf_state().lock().unwrap_or_else(|e| e.into_inner());
    let Some(rec) = guard.catalog.lookup_track_by_path(p) else {
        return false;
    };
    if rec.song_id.is_empty() {
        return false;
    }
    fill_remote_song_meta(&guard.catalog.arena, rec, unsafe { &mut *out_meta });
    true
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_jf_db_lookup_video(
    item_id: *const c_char,
    out_row: *mut UipodRsJfVideoRow,
) -> bool {
    if out_row.is_null() {
        return false;
    }
    let Some(id) = (unsafe { opt_cstr_to_str(item_id) }) else {
        return false;
    };
    if id.is_empty() {
        return false;
    }
    let guard = jf_state().lock().unwrap_or_else(|e| e.into_inner());
    let Some(v) = guard.catalog.lookup_video_by_id(id) else {
        return false;
    };
    let a = &guard.catalog.arena;
    let out = unsafe { &mut *out_row };
    write_c_arr(&mut out.id, a.get(v.id));
    write_c_arr(&mut out.name, a.get(v.name));
    out.duration_ms = v.duration_ms;
    out.resume_ms = v.resume_ms;
    write_c_arr(&mut out.media_source_id, a.get(v.media_source_id));
    write_c_arr(&mut out.container, a.get(v.container));
    write_c_arr(&mut out.video_codec, a.get(v.video_codec));
    write_c_arr(&mut out.audio_codec, a.get(v.audio_codec));
    out.width = v.width as u32;
    out.height = v.height as u32;
    out.ratio_num = v.ratio_num as u32;
    out.ratio_den = v.ratio_den as u32;
    out.bit_depth = v.bit_depth as u32;
    out.bitrate = v.bitrate;
    write_c_arr(&mut out.chapters_csv, a.get(v.chapters_csv));
    write_c_arr(&mut out.local_path, a.get(v.local_path));
    true
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_jf_db_update_video_resume(
    item_id: *const c_char,
    resume_ms: u32,
) {
    let Some(id) = (unsafe { opt_cstr_to_str(item_id) }) else {
        return;
    };
    if id.is_empty() {
        return;
    }
    let mut guard = jf_state().lock().unwrap_or_else(|e| e.into_inner());
    guard.catalog.update_video_resume_ms(id, resume_ms);
    if let Some(ref p) = guard.db_path {
        let _ = guard.catalog.save_atomic(p);
    }
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_jf_db_single_video_view(
    id_out: *mut c_char,
    id_cap: usize,
    name_out: *mut c_char,
    name_cap: usize,
) -> c_int {
    let guard = jf_state().lock().unwrap_or_else(|e| e.into_inner());
    let a = &guard.catalog.arena;
    let mut count: c_int = 0;
    for v in &guard.catalog.views {
        if v.view_kind != 2 {
            if count == 0 {
                unsafe {
                    write_c_buf(id_out, id_cap, a.get(v.id));
                    write_c_buf(name_out, name_cap, a.get(v.name));
                }
            }
            count += 1;
            if count >= 2 {
                break;
            }
        }
    }
    count
}

struct JfEntryEmit {
    kind: u8,
    view_kind: u8,
    num: i32,
    label: String,
    id: String,
    aux: String,
}

fn is_jf_video_downloaded(local_path: &str) -> bool {
    if local_path.is_empty() {
        return false;
    }
    let c_lp = to_cstring_sanitized(local_path);
    let mut dl_buf = [0 as c_char; 512];
    unsafe { tp_jellyfin_resolve_downloaded_video(c_lp.as_ptr(), dl_buf.as_mut_ptr(), dl_buf.len()) > 0 }
}

fn container_aux(a: &StringArena, v: &JfVideoRec) -> String {
    let cnt = a.get(v.container);
    format!("v.{}", if cnt.is_empty() { "mp4" } else { cnt })
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_jf_db_browse_level(
    mode: c_int,
    level_kind: c_int,
    lvl_id: *const c_char,
    lvl_aux: *const c_char,
    lvl_num: i32,
    offline: bool,
    cb: Option<
        unsafe extern "C" fn(
            u8,
            u8,
            i32,
            *const c_char,
            *const c_char,
            *const c_char,
            *mut c_void,
        ),
    >,
    ctx: *mut c_void,
) {
    let Some(cb_fn) = cb else {
        return;
    };
    let id_arg = unsafe { opt_cstr_to_str(lvl_id) }.unwrap_or("");
    let aux_arg = unsafe { opt_cstr_to_str(lvl_aux) }.unwrap_or("");

    let mut entries: Vec<JfEntryEmit> = Vec::new();
    {
        let guard = jf_state().lock().unwrap_or_else(|e| e.into_inner());
        let cat = &guard.catalog;
        let a = &cat.arena;

        match level_kind {
            JF_LVL_VIEWS => {
                if mode == JF_MODE_VIDEOS && offline {
                    let mut seen = HashSet::new();
                    let mut vids: Vec<&JfVideoRec> = cat
                        .videos
                        .iter()
                        .filter(|v| {
                            matches!(
                                v.item_type,
                                TP_JF_ITEM_MOVIE | TP_JF_ITEM_EPISODE | TP_JF_ITEM_VIDEO
                            ) && seen.insert(a.get(v.id))
                                && is_jf_video_downloaded(a.get(v.local_path))
                        })
                        .collect();
                    vids.sort_by(|va, vb| {
                        a.get(va.series_name)
                            .cmp(a.get(vb.series_name))
                            .then_with(|| va.season_number.cmp(&vb.season_number))
                            .then_with(|| va.episode_number.cmp(&vb.episode_number))
                            .then_with(|| cmp_natural_nocase(a.get(va.name), a.get(vb.name)))
                    });
                    for v in vids {
                        let nm = a.get(v.name);
                        let snm = a.get(v.series_name);
                        let label = if !snm.is_empty() && v.season_number > 0 && v.episode_number > 0
                        {
                            format!(
                                "{snm} S{:02}E{:02} - {nm}",
                                v.season_number, v.episode_number
                            )
                        } else if v.year > 0 {
                            format!("{nm} ({})", v.year)
                        } else {
                            nm.to_string()
                        };
                        entries.push(JfEntryEmit {
                            kind: JF_ENT_VIDEO,
                            view_kind: 0,
                            num: 0,
                            label,
                            id: a.get(v.id).to_string(),
                            aux: container_aux(a, v),
                        });
                    }
                } else {
                    for vw in &cat.views {
                        if mode == JF_MODE_VIDEOS && vw.view_kind == 2 {
                            continue;
                        }
                        entries.push(JfEntryEmit {
                            kind: JF_ENT_VIEW,
                            view_kind: vw.view_kind,
                            num: 0,
                            label: a.get(vw.name).to_string(),
                            id: a.get(vw.id).to_string(),
                            aux: String::new(),
                        });
                    }
                }
            }
            JF_LVL_ALL_SERIES => {
                let mut seen = HashSet::new();
                for v in &cat.videos {
                    if v.item_type != TP_JF_ITEM_SERIES || !seen.insert(a.get(v.id)) {
                        continue;
                    }
                    let nm = a.get(v.name);
                    let label = if v.year > 0 {
                        format!("{nm} ({})", v.year)
                    } else {
                        nm.to_string()
                    };
                    entries.push(JfEntryEmit {
                        kind: JF_ENT_SERIES,
                        view_kind: 0,
                        num: 0,
                        label,
                        id: a.get(v.id).to_string(),
                        aux: String::new(),
                    });
                }
                entries.sort_by(|ea, eb| cmp_natural_nocase(&ea.label, &eb.label));
            }
            JF_LVL_VIEW_ITEMS => {
                for v in &cat.videos {
                    if a.get(v.view_id) != id_arg
                        || !matches!(
                            v.item_type,
                            TP_JF_ITEM_SERIES | TP_JF_ITEM_MOVIE | TP_JF_ITEM_VIDEO
                        )
                    {
                        continue;
                    }
                    let nm = a.get(v.name);
                    let label = if v.year > 0 {
                        format!("{nm} ({})", v.year)
                    } else {
                        nm.to_string()
                    };
                    entries.push(JfEntryEmit {
                        kind: if v.item_type == TP_JF_ITEM_SERIES {
                            JF_ENT_SERIES
                        } else {
                            JF_ENT_VIDEO
                        },
                        view_kind: 0,
                        num: 0,
                        label,
                        id: a.get(v.id).to_string(),
                        aux: container_aux(a, v),
                    });
                }
                entries.sort_by(|ea, eb| {
                    let da = ea.kind != JF_ENT_VIDEO && ea.kind != JF_ENT_AUDIO_TRACK;
                    let db = eb.kind != JF_ENT_VIDEO && eb.kind != JF_ENT_AUDIO_TRACK;
                    db.cmp(&da)
                        .then_with(|| cmp_natural_nocase(&ea.label, &eb.label))
                });
            }
            JF_LVL_SERIES_SEASONS => {
                let mut seen = HashSet::new();
                let mut seasons: Vec<&JfVideoRec> = cat
                    .videos
                    .iter()
                    .filter(|v| {
                        v.item_type == TP_JF_ITEM_SEASON
                            && a.get(v.series_id) == id_arg
                            && seen.insert(a.get(v.id))
                    })
                    .collect();
                seasons.sort_by(|sa, sb| {
                    sa.season_number
                        .cmp(&sb.season_number)
                        .then_with(|| cmp_natural_nocase(a.get(sa.name), a.get(sb.name)))
                });
                for s in seasons {
                    entries.push(JfEntryEmit {
                        kind: JF_ENT_SEASON,
                        view_kind: 0,
                        num: s.season_number,
                        label: a.get(s.name).to_string(),
                        id: a.get(s.id).to_string(),
                        aux: id_arg.to_string(),
                    });
                }

                if entries.is_empty() {
                    let mut seen_ep = HashSet::new();
                    let mut eps: Vec<&JfVideoRec> = cat
                        .videos
                        .iter()
                        .filter(|v| {
                            v.item_type == TP_JF_ITEM_EPISODE
                                && a.get(v.series_id) == id_arg
                                && seen_ep.insert(a.get(v.id))
                        })
                        .collect();
                    eps.sort_by(|ea, eb| {
                        ea.season_number
                            .cmp(&eb.season_number)
                            .then_with(|| ea.episode_number.cmp(&eb.episode_number))
                            .then_with(|| cmp_natural_nocase(a.get(ea.name), a.get(eb.name)))
                    });
                    for ep in eps {
                        let nm = a.get(ep.name);
                        let label = if ep.season_number > 0 && ep.episode_number > 0 {
                            format!("S{:02}E{:02} - {nm}", ep.season_number, ep.episode_number)
                        } else if ep.episode_number > 0 {
                            format!("{:02}. {nm}", ep.episode_number)
                        } else {
                            nm.to_string()
                        };
                        entries.push(JfEntryEmit {
                            kind: JF_ENT_VIDEO,
                            view_kind: 0,
                            num: 0,
                            label,
                            id: a.get(ep.id).to_string(),
                            aux: container_aux(a, ep),
                        });
                    }
                }
            }
            JF_LVL_SEASON_EPISODES => {
                let mut seen = HashSet::new();
                let mut eps: Vec<&JfVideoRec> = cat
                    .videos
                    .iter()
                    .filter(|v| {
                        if v.item_type != TP_JF_ITEM_EPISODE {
                            return false;
                        }
                        let sid = a.get(v.season_id);
                        let matches_season = sid == id_arg
                            || (sid.is_empty()
                                && a.get(v.series_id) == aux_arg
                                && v.season_number == lvl_num);
                        matches_season && seen.insert(a.get(v.id))
                    })
                    .collect();
                eps.sort_by(|ea, eb| {
                    ea.episode_number
                        .cmp(&eb.episode_number)
                        .then_with(|| cmp_natural_nocase(a.get(ea.name), a.get(eb.name)))
                });
                for ep in eps {
                    let nm = a.get(ep.name);
                    let label = if ep.episode_number > 0 {
                        format!("{:02}. {nm}", ep.episode_number)
                    } else {
                        nm.to_string()
                    };
                    entries.push(JfEntryEmit {
                        kind: JF_ENT_VIDEO,
                        view_kind: 0,
                        num: 0,
                        label,
                        id: a.get(ep.id).to_string(),
                        aux: container_aux(a, ep),
                    });
                }
            }
            JF_LVL_AUDIO_ARTISTS => {
                let mut seen_ba: HashMap<&str, &str> = HashMap::new();
                for t in &cat.tracks {
                    let ba_raw = a.get(t.browse_artist);
                    let disp_ba = if ba_raw.is_empty() {
                        "Unknown Artist"
                    } else {
                        ba_raw
                    };
                    seen_ba
                        .entry(disp_ba)
                        .or_insert_with(|| a.get(t.sort_artist));
                }
                let mut list: Vec<(&str, &str)> = seen_ba.into_iter().collect();
                list.sort_by(|(ba_a, sa_a), (ba_b, sa_b)| {
                    sa_a.cmp(sa_b).then_with(|| ba_a.cmp(ba_b))
                });
                for (disp_ba, _) in list {
                    entries.push(JfEntryEmit {
                        kind: JF_ENT_AUDIO_ARTIST,
                        view_kind: 0,
                        num: 0,
                        label: disp_ba.to_string(),
                        id: String::new(),
                        aux: disp_ba.to_string(),
                    });
                }
            }
            JF_LVL_AUDIO_ALBUMS => {
                let mut seen_alb: HashSet<(&str, i16)> = HashSet::new();
                for t in &cat.tracks {
                    let ba_raw = a.get(t.browse_artist);
                    let disp_ba = if ba_raw.is_empty() {
                        "Unknown Artist"
                    } else {
                        ba_raw
                    };
                    if disp_ba != aux_arg {
                        continue;
                    }
                    let alb_raw = a.get(t.album);
                    let disp_alb = if alb_raw.is_empty() {
                        "Unknown Album"
                    } else {
                        alb_raw
                    };
                    seen_alb.insert((disp_alb, t.year));
                }
                let mut list: Vec<(&str, i16)> = seen_alb.into_iter().collect();
                list.sort_by(|(alb_a, yr_a), (alb_b, yr_b)| {
                    yr_a.cmp(yr_b)
                        .then_with(|| cmp_natural_nocase(alb_a, alb_b))
                });
                for (disp_alb, _) in list {
                    entries.push(JfEntryEmit {
                        kind: JF_ENT_AUDIO_ALBUM,
                        view_kind: 0,
                        num: 0,
                        label: disp_alb.to_string(),
                        id: disp_alb.to_string(),
                        aux: aux_arg.to_string(),
                    });
                }
            }
            JF_LVL_AUDIO_TRACKS => {
                let mut matching: Vec<&RemoteTrackRec> = cat
                    .tracks
                    .iter()
                    .filter(|t| {
                        let ba_raw = a.get(t.browse_artist);
                        let disp_ba = if ba_raw.is_empty() {
                            "Unknown Artist"
                        } else {
                            ba_raw
                        };
                        let alb_raw = a.get(t.album);
                        let disp_alb = if alb_raw.is_empty() {
                            "Unknown Album"
                        } else {
                            alb_raw
                        };
                        disp_ba == aux_arg && disp_alb == id_arg
                    })
                    .collect();
                matching.sort_by(|ta, tb| {
                    ta.disc_num
                        .cmp(&tb.disc_num)
                        .then_with(|| ta.track_num.cmp(&tb.track_num))
                        .then_with(|| cmp_natural_nocase(a.get(ta.title), a.get(tb.title)))
                });
                for t in matching {
                    let tit_raw = a.get(t.title);
                    let tit = if tit_raw.is_empty() {
                        a.get(t.song_id)
                    } else {
                        tit_raw
                    };
                    let label = if t.track_num > 0 {
                        format!("{:02}. {tit}", t.track_num)
                    } else {
                        tit.to_string()
                    };
                    entries.push(JfEntryEmit {
                        kind: JF_ENT_AUDIO_TRACK,
                        view_kind: 0,
                        num: 0,
                        label,
                        id: String::new(),
                        aux: a.get(t.path).to_string(),
                    });
                }
            }
            _ => {}
        }
    }

    for e in entries {
        let c_lbl = to_cstring_sanitized(&e.label);
        let c_id = to_cstring_sanitized(&e.id);
        let c_aux = to_cstring_sanitized(&e.aux);
        unsafe {
            cb_fn(
                e.kind,
                e.view_kind,
                e.num,
                c_lbl.as_ptr(),
                c_id.as_ptr(),
                c_aux.as_ptr(),
                ctx,
            );
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_jf_db_collect_video_ids(
    entry_kind: u8,
    id: *const c_char,
    aux: *const c_char,
    num: i32,
    cb: Option<unsafe extern "C" fn(*const c_char, *mut c_void)>,
    ctx: *mut c_void,
) {
    let Some(cb_fn) = cb else {
        return;
    };
    let id_str = unsafe { opt_cstr_to_str(id) }.unwrap_or("");
    let aux_str = unsafe { opt_cstr_to_str(aux) }.unwrap_or("");

    let ids: Vec<CString> = {
        let guard = jf_state().lock().unwrap_or_else(|e| e.into_inner());
        let cat = &guard.catalog;
        let a = &cat.arena;
        let mut vids: Vec<&JfVideoRec> = Vec::new();
        let mut seen = HashSet::new();

        match entry_kind {
            JF_ENT_VIEW => {
                for v in &cat.videos {
                    if a.get(v.view_id) == id_str
                        && matches!(
                            v.item_type,
                            TP_JF_ITEM_MOVIE | TP_JF_ITEM_EPISODE | TP_JF_ITEM_VIDEO
                        )
                    {
                        vids.push(v);
                    }
                }
                vids.sort_by(|va, vb| {
                    a.get(va.series_name)
                        .cmp(a.get(vb.series_name))
                        .then_with(|| va.season_number.cmp(&vb.season_number))
                        .then_with(|| va.episode_number.cmp(&vb.episode_number))
                        .then_with(|| a.get(va.name).cmp(a.get(vb.name)))
                });
            }
            JF_ENT_SERIES => {
                for v in &cat.videos {
                    if a.get(v.series_id) == id_str
                        && v.item_type == TP_JF_ITEM_EPISODE
                        && seen.insert(a.get(v.id))
                    {
                        vids.push(v);
                    }
                }
                vids.sort_by(|va, vb| {
                    va.season_number
                        .cmp(&vb.season_number)
                        .then_with(|| va.episode_number.cmp(&vb.episode_number))
                        .then_with(|| a.get(va.name).cmp(a.get(vb.name)))
                });
            }
            JF_ENT_SEASON => {
                for v in &cat.videos {
                    if v.item_type != TP_JF_ITEM_EPISODE {
                        continue;
                    }
                    let sid = a.get(v.season_id);
                    let ok = sid == id_str
                        || (sid.is_empty()
                            && a.get(v.series_id) == aux_str
                            && v.season_number == num);
                    if ok && seen.insert(a.get(v.id)) {
                        vids.push(v);
                    }
                }
                vids.sort_by(|va, vb| {
                    va.episode_number
                        .cmp(&vb.episode_number)
                        .then_with(|| a.get(va.name).cmp(a.get(vb.name)))
                });
            }
            _ => {}
        }

        vids.into_iter()
            .map(|v| to_cstring_sanitized(a.get(v.id)))
            .collect()
    };

    for cid in ids {
        unsafe { cb_fn(cid.as_ptr(), ctx) };
    }
}

#[no_mangle]
pub unsafe extern "C" fn uipod_rs_jf_db_collect_audio_paths(
    entry_kind: u8,
    id: *const c_char,
    aux: *const c_char,
    cb: Option<unsafe extern "C" fn(*const c_char, *mut c_void)>,
    ctx: *mut c_void,
) {
    let Some(cb_fn) = cb else {
        return;
    };
    let id_str = unsafe { opt_cstr_to_str(id) }.unwrap_or("");
    let aux_str = unsafe { opt_cstr_to_str(aux) }.unwrap_or("");

    let paths: Vec<CString> = {
        let guard = jf_state().lock().unwrap_or_else(|e| e.into_inner());
        let cat = &guard.catalog;
        let a = &cat.arena;
        let mut trks: Vec<&RemoteTrackRec> = Vec::new();

        match entry_kind {
            JF_ENT_VIEW => {
                trks.extend(cat.tracks.iter());
                trks.sort_by(|ta, tb| {
                    a.get(ta.sort_artist)
                        .cmp(a.get(tb.sort_artist))
                        .then_with(|| a.get(ta.album).cmp(a.get(tb.album)))
                        .then_with(|| ta.disc_num.cmp(&tb.disc_num))
                        .then_with(|| ta.track_num.cmp(&tb.track_num))
                });
            }
            JF_ENT_AUDIO_ARTIST => {
                for t in &cat.tracks {
                    let ba_raw = a.get(t.browse_artist);
                    let disp_ba = if ba_raw.is_empty() {
                        "Unknown Artist"
                    } else {
                        ba_raw
                    };
                    if disp_ba == aux_str {
                        trks.push(t);
                    }
                }
                trks.sort_by(|ta, tb| {
                    ta.year
                        .cmp(&tb.year)
                        .then_with(|| a.get(ta.album).cmp(a.get(tb.album)))
                        .then_with(|| ta.disc_num.cmp(&tb.disc_num))
                        .then_with(|| ta.track_num.cmp(&tb.track_num))
                });
            }
            JF_ENT_AUDIO_ALBUM => {
                for t in &cat.tracks {
                    let ba_raw = a.get(t.browse_artist);
                    let disp_ba = if ba_raw.is_empty() {
                        "Unknown Artist"
                    } else {
                        ba_raw
                    };
                    let alb_raw = a.get(t.album);
                    let disp_alb = if alb_raw.is_empty() {
                        "Unknown Album"
                    } else {
                        alb_raw
                    };
                    if disp_ba == aux_str && disp_alb == id_str {
                        trks.push(t);
                    }
                }
                trks.sort_by(|ta, tb| {
                    ta.disc_num
                        .cmp(&tb.disc_num)
                        .then_with(|| ta.track_num.cmp(&tb.track_num))
                        .then_with(|| a.get(ta.title).cmp(a.get(tb.title)))
                });
            }
            _ => {}
        }

        trks.into_iter()
            .map(|t| to_cstring_sanitized(a.get(t.path)))
            .collect()
    };

    for cp in paths {
        unsafe { cb_fn(cp.as_ptr(), ctx) };
    }
}
