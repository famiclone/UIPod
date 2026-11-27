//! Persistent host storage, path resolution (Brick & Android), `config.cfg` / `.resume.cfg` /
//! LRU bookmark files, POSIX File Manager, `.nsf` / `.sf2` scanners, `.m3u8` Playlists,
//! and LRU Album Art decoding (`embedded lofty` + Navidrome/Jellyfin cover cache + folder art).

use std::collections::{HashMap, VecDeque};
use std::ffi::CString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use uipod_core::config::UipodSettings;
use uipod_core::host::{
    FsEntry, FsEntryKind, MediaSource, PlaylistSummary, SoundFontEntry, TrackItem,
};
use uipod_jellyfin::tp_jellyfin_cover_path_for;
use uipod_library::{
    display_title_for, extract_embedded_cover_bytes, rewrite_playlists_with_map, LibraryCoordinator,
};
use uipod_navidrome::{tp_navidrome_ensure_cover_cached, FAVOURITES_SENTINEL_NAME};
use uipod_nsf::{
    format_subtrack_uri, is_nsf_path, parse_subtrack_uri, scan_nsf_container, TrackKind,
};
use uipod_plugins::find_viewer_plugin_for_path;
use uipod_ui::image_decode::decode_image_rgb24;

use crate::c_bridge::with_bridge;

const LRU_BOOKMARK_CAP: usize = 256;
const ART_CACHE_CAP: usize = 24;
const ART_MAX_DIM: u32 = 320;
const FAVOURITES_FILENAME: &str = "Favourites.m3u8";

#[derive(Clone, Debug)]
pub struct HostPaths {
    /// Bundled read-only/bind-mounted assets (`/tmp/uipod` on Brick, `/data/data/dev.famiclone.uipod/files/uipod` on Android).
    pub rb_dir: PathBuf,
    /// Persistent writable user config/DB directory (`$USERDATA_PATH` on Brick, `$HOME` on Android).
    pub data_dir: PathBuf,
    /// SD card / external storage root (`/mnt/SDCARD` on Brick, `/storage/emulated/0` on Android).
    pub sdcard_root: PathBuf,
    /// Writable local `.m3u8` playlists directory (`<sdcard_root>/Playlists` or `<data_dir>/Playlists`).
    pub playlists_dir: PathBuf,
    /// Writable user EQ presets directory (`<data_dir>/eqs`).
    pub eqs_dir: PathBuf,
    /// Writable AutoEQ profile cache directory (`<data_dir>/autoeq_cache`).
    pub autoeq_cache_dir: PathBuf,
    /// Writable remote audio/video/cover cache directory.
    pub remote_cache_dir: PathBuf,
    /// Legacy config fallback locations checked during migration.
    pub legacy_cfg_fallbacks: Vec<PathBuf>,
}

impl HostPaths {
    pub fn detect() -> Self {
        let env_nonempty = |k: &str| -> Option<PathBuf> {
            std::env::var_os(k)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };

        let home = env_nonempty("HOME").unwrap_or_else(|| PathBuf::from("/tmp"));

        #[cfg(target_os = "android")]
        let rb_dir = {
            let pkg_uipod = PathBuf::from("/data/data/dev.famiclone.uipod/files/uipod");
            if pkg_uipod.exists() {
                pkg_uipod
            } else if let Some(rb) = env_nonempty("RBROOT") {
                let sub = rb.join("uipod");
                if sub.exists() { sub } else { rb }
            } else {
                home.join("uipod")
            }
        };

        #[cfg(not(target_os = "android"))]
        let rb_dir = {
            let tmp_uipod = PathBuf::from("/tmp/uipod");
            if tmp_uipod.exists() {
                tmp_uipod
            } else if Path::new("pak/uipod").exists() {
                PathBuf::from("pak/uipod")
            } else {
                PathBuf::from("/tmp/uipod")
            }
        };

        #[cfg(target_os = "android")]
        let data_dir = {
            let pkg_files = PathBuf::from("/data/data/dev.famiclone.uipod/files/uipod");
            if pkg_files.exists() || Path::new("/data/data/dev.famiclone.uipod/files").exists() {
                pkg_files
            } else {
                home.join("uipod")
            }
        };

        #[cfg(not(target_os = "android"))]
        let data_dir = if let Some(ud) = env_nonempty("USERDATA_PATH") {
            let sub = ud.join("UIPod");
            if ud.ends_with("UIPod") || ud.ends_with("uipod") {
                ud
            } else if sub.exists() {
                sub
            } else {
                ud
            }
        } else if Path::new("/mnt/SDCARD/.userdata/tg5040").exists() {
            PathBuf::from("/mnt/SDCARD/.userdata/tg5040/UIPod")
        } else if Path::new("/mnt/SDCARD/.userdata").exists() {
            PathBuf::from("/mnt/SDCARD/.userdata/uipod")
        } else {
            home.join(".config").join("uipod")
        };

        let sdcard_root = if let Some(sd) = env_nonempty("UIPOD_SDCARD_DIR") {
            sd
        } else if cfg!(target_os = "android") && Path::new("/storage/emulated/0").exists() {
            PathBuf::from("/storage/emulated/0")
        } else if Path::new("/mnt/SDCARD").exists() {
            PathBuf::from("/mnt/SDCARD")
        } else {
            home.clone()
        };

        let _ = fs::create_dir_all(&data_dir);

        let sd_playlists = sdcard_root.join("Playlists");
        let playlists_dir = if fs::create_dir_all(&sd_playlists).is_ok() {
            sd_playlists
        } else {
            let fallback = data_dir.join("Playlists");
            let _ = fs::create_dir_all(&fallback);
            fallback
        };

        let eqs_dir = data_dir.join("eqs");
        let _ = fs::create_dir_all(&eqs_dir);

        let autoeq_cache_dir = data_dir.join("autoeq_cache");
        let _ = fs::create_dir_all(&autoeq_cache_dir);

        let sd_cache = sdcard_root.join(".uipod_cache");
        let remote_cache_dir = if !cfg!(target_os = "android") && fs::create_dir_all(&sd_cache).is_ok()
        {
            sd_cache
        } else {
            let fallback = data_dir.join("cache");
            let _ = fs::create_dir_all(&fallback);
            fallback
        };

        let legacy_cfg_fallbacks = vec![
            rb_dir.join("config.cfg"),
            home.join(".config").join("rockbox.org").join("config.cfg"),
            home.join(".rockbox").join("config.cfg"),
        ];

        Self {
            rb_dir,
            data_dir,
            sdcard_root,
            playlists_dir,
            eqs_dir,
            autoeq_cache_dir,
            remote_cache_dir,
            legacy_cfg_fallbacks,
        }
    }

    pub fn for_root(root: &Path) -> Self {
        let rb_dir = root.join("rb");
        let data_dir = root.join("data");
        let sdcard_root = root.join("sdcard");
        let playlists_dir = sdcard_root.join("Playlists");
        let eqs_dir = data_dir.join("eqs");
        let autoeq_cache_dir = data_dir.join("autoeq_cache");
        let remote_cache_dir = data_dir.join("cache");
        for d in [
            &rb_dir,
            &data_dir,
            &sdcard_root,
            &playlists_dir,
            &eqs_dir,
            &autoeq_cache_dir,
            &remote_cache_dir,
        ] {
            let _ = fs::create_dir_all(d);
        }
        Self {
            legacy_cfg_fallbacks: vec![rb_dir.join("config.cfg")],
            rb_dir,
            data_dir,
            sdcard_root,
            playlists_dir,
            eqs_dir,
            autoeq_cache_dir,
            remote_cache_dir,
        }
    }

    #[inline]
    pub fn config_cfg_path(&self) -> PathBuf {
        self.data_dir.join("config.cfg")
    }

    #[inline]
    pub fn resume_cfg_path(&self) -> PathBuf {
        self.data_dir.join(".resume.cfg")
    }

    #[inline]
    pub fn library_db_path(&self) -> PathBuf {
        let v2 = self.data_dir.join("library_v2.uipod");
        let v1 = self.data_dir.join("library_v1.uipod");
        if !v2.exists() && v1.exists() {
            let _ = fs::rename(&v1, &v2);
        }
        v2
    }

    #[inline]
    pub fn navidrome_db_path(&self) -> PathBuf {
        self.data_dir.join("navidrome_v1.uipod")
    }

    #[inline]
    pub fn jellyfin_db_path(&self) -> PathBuf {
        self.data_dir.join("jellyfin_v1.uipod")
    }

    #[inline]
    pub fn remote_playlists_dir(&self, is_jellyfin: bool) -> PathBuf {
        let sub = if is_jellyfin { "jellyfin" } else { "navidrome" };
        let p = self.data_dir.join("remote_playlists").join(sub);
        let _ = fs::create_dir_all(&p);
        p
    }

    #[inline]
    pub fn about_txt_path(&self) -> PathBuf {
        let bundled = self.rb_dir.join("about.txt");
        if bundled.exists() {
            bundled
        } else if Path::new("pak/uipod/about.txt").exists() {
            PathBuf::from("pak/uipod/about.txt")
        } else {
            bundled
        }
    }
}

// ============================================================================
// Atomic File Write Helper
// ============================================================================

pub fn write_atomic(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = path.with_extension("tmp_uipod");
    fs::write(&tmp, contents)?;
    fs::rename(&tmp, path)
}

pub fn ext_uppercase_tag(uri: &str) -> String {
    let base = parse_subtrack_uri(uri).file_path;
    Path::new(base)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_uppercase())
        .unwrap_or_default()
}

// ============================================================================
// Settings (`config.cfg` + legacy `mainmenu.cfg`) & `.resume.cfg`
// ============================================================================

const MAIN_MENU_CFG_KEYS: [&str; 12] = [
    "browse",
    "extras",
    "artists",
    "albums",
    "genres",
    "videos",
    "songs",
    "playlists",
    "podcasts",
    "audiobooks",
    "television",
    "shuffle",
];

pub fn load_persisted_settings(paths: &HostPaths) -> UipodSettings {
    let primary = paths.config_cfg_path();
    let mut raw_cfg = fs::read_to_string(&primary).ok();
    if raw_cfg.is_none() {
        for cand in &paths.legacy_cfg_fallbacks {
            if let Ok(txt) = fs::read_to_string(cand) {
                raw_cfg = Some(txt);
                break;
            }
        }
    }

    let mut settings = match raw_cfg {
        Some(ref txt) => UipodSettings::parse_rockbox_cfg(txt),
        None => UipodSettings::default(),
    };

    // Load `mainmenu.cfg` (`key=0/1` or `key: on/off` per row)
    for cand in [
        paths.data_dir.join("mainmenu.cfg"),
        paths.rb_dir.join("mainmenu.cfg"),
    ] {
        if let Ok(txt) = fs::read_to_string(&cand) {
            for line in txt.lines() {
                let l = line.trim();
                if l.is_empty() || l.starts_with('#') {
                    continue;
                }
                if let Some((k, v)) = l.split_once('=').or_else(|| l.split_once(':')) {
                    let key = k.trim().to_ascii_lowercase();
                    let val = v.trim().to_ascii_lowercase();
                    if let Some(pos) = MAIN_MENU_CFG_KEYS.iter().position(|&mk| mk == key) {
                        settings.main_menu_enabled[pos] =
                            matches!(val.as_str(), "1" | "on" | "true" | "yes");
                    }
                }
            }
            break;
        }
    }

    settings
}

pub fn save_persisted_settings(paths: &HostPaths, settings: &UipodSettings) {
    let txt = settings.to_rockbox_cfg();
    let _ = write_atomic(&paths.config_cfg_path(), txt.as_bytes());
    let mut mm = String::with_capacity(200);
    for (i, &key) in MAIN_MENU_CFG_KEYS.iter().enumerate() {
        mm.push_str(&format!(
            "{key}={}\n",
            if settings.main_menu_enabled[i] { 1 } else { 0 }
        ));
    }
    let _ = write_atomic(&paths.data_dir.join("mainmenu.cfg"), mm.as_bytes());
}

#[derive(Clone, Debug, Default)]
pub struct SavedResumeQueue {
    pub tracks: Vec<TrackItem>,
    pub index: usize,
    pub elapsed_ms: u32,
    pub repeat_mode: u8,
    pub shuffle: bool,
}

pub fn save_resume_queue(paths: &HostPaths, state: &SavedResumeQueue) {
    if state.tracks.is_empty() {
        let _ = fs::remove_file(paths.resume_cfg_path());
        return;
    }
    let mut out = String::with_capacity(256 + state.tracks.len() * 96);
    out.push_str("#UIPOD_RESUME_V1\n");
    out.push_str(&format!("index={}\n", state.index));
    out.push_str(&format!("elapsed_ms={}\n", state.elapsed_ms));
    out.push_str(&format!("repeat_mode={}\n", state.repeat_mode));
    out.push_str(&format!("shuffle={}\n", if state.shuffle { 1 } else { 0 }));
    for t in &state.tracks {
        let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
        out.push_str(&format!(
            "track\t{}\t{}\t{}\t{}\t{}\n",
            clean(&t.uri),
            clean(&t.title),
            clean(&t.artist),
            clean(&t.album),
            t.duration_ms
        ));
    }
    let _ = write_atomic(&paths.resume_cfg_path(), out.as_bytes());
}

pub fn load_resume_queue(paths: &HostPaths) -> Option<SavedResumeQueue> {
    let txt = fs::read_to_string(paths.resume_cfg_path()).ok()?;
    if !txt.starts_with("#UIPOD_RESUME_V1") {
        return None;
    }
    let mut state = SavedResumeQueue::default();
    for line in txt.lines().skip(1) {
        if let Some(rest) = line.strip_prefix("index=") {
            state.index = rest.trim().parse().unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("elapsed_ms=") {
            state.elapsed_ms = rest.trim().parse().unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("repeat_mode=") {
            state.repeat_mode = rest.trim().parse().unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("shuffle=") {
            state.shuffle = rest.trim() == "1" || rest.trim().eq_ignore_ascii_case("true");
        } else if let Some(rest) = line.strip_prefix("track\t") {
            let parts: Vec<&str> = rest.splitn(5, '\t').collect();
            if parts.len() == 5 && !parts[0].is_empty() {
                let uri = parts[0].to_string();
                let is_remote = uri.starts_with("uipod-nd://") || uri.starts_with("uipod-jf://");
                let nsf = is_nsf_path(&uri);
                let (base_file_exists, sub_idx) = {
                    let parsed_nsf = parse_subtrack_uri(&uri);
                    (
                        Path::new(parsed_nsf.file_path).is_file(),
                        parsed_nsf.subtrack_index,
                    )
                };
                let codec = ext_uppercase_tag(&uri);
                state.tracks.push(TrackItem {
                    id: uri.clone(),
                    uri,
                    title: parts[1].to_string(),
                    artist: parts[2].to_string(),
                    album: parts[3].to_string(),
                    codec,
                    duration_ms: parts[4].parse().unwrap_or(0),
                    is_nsf: nsf,
                    nsf_subtrack: sub_idx,
                    is_remote,
                    is_cached: base_file_exists,
                    ..Default::default()
                });
            }
        }
    }
    if state.tracks.is_empty() {
        None
    } else {
        state.index = state.index.min(state.tracks.len() - 1);
        Some(state)
    }
}

// ============================================================================
// Source, Offline Mode, Folder Lists (`{folders,podcasts,...}.txt`), Bookmarks
// ============================================================================

pub fn load_media_source(paths: &HostPaths) -> MediaSource {
    let p = paths.data_dir.join("source.txt");
    match fs::read_to_string(p)
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "navidrome" | "1" => MediaSource::Navidrome,
        "jellyfin" | "2" => MediaSource::Jellyfin,
        _ => MediaSource::Local,
    }
}

pub fn save_media_source(paths: &HostPaths, src: MediaSource) {
    let val = match src {
        MediaSource::Local => "local\n",
        MediaSource::Navidrome => "navidrome\n",
        MediaSource::Jellyfin => "jellyfin\n",
    };
    let _ = write_atomic(&paths.data_dir.join("source.txt"), val.as_bytes());
}

pub fn load_offline_mode(paths: &HostPaths) -> bool {
    let p = paths.data_dir.join("offline_mode.txt");
    matches!(
        fs::read_to_string(p).unwrap_or_default().trim(),
        "1" | "true" | "yes"
    )
}

pub fn save_offline_mode(paths: &HostPaths, enabled: bool) {
    let val = if enabled { "1\n" } else { "0\n" };
    let _ = write_atomic(&paths.data_dir.join("offline_mode.txt"), val.as_bytes());
}

pub fn load_browse_last_dir(paths: &HostPaths) -> Option<(String, String)> {
    let p = paths.data_dir.join("browse_last_dir.txt");
    let txt = fs::read_to_string(p).ok()?;
    let mut lines = txt.lines();
    let dir = lines.next()?.trim();
    if dir.is_empty() || !Path::new(dir).is_dir() {
        return None;
    }
    let sel = lines.next().unwrap_or("").trim().to_string();
    Some((dir.to_string(), sel))
}

pub fn save_browse_last_dir(paths: &HostPaths, dir: &str, selected_name: &str) {
    if !dir.trim().is_empty() {
        let body = format!("{}\n{}\n", dir.trim(), selected_name.trim());
        let _ = write_atomic(&paths.data_dir.join("browse_last_dir.txt"), body.as_bytes());
    }
}

pub fn load_active_soundfont(paths: &HostPaths) -> Option<String> {
    let s = fs::read_to_string(paths.data_dir.join("soundfont.cfg"))
        .unwrap_or_default()
        .trim()
        .to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

pub fn save_active_soundfont(paths: &HostPaths, sf2_path: Option<&str>) {
    let val = sf2_path.unwrap_or("").trim();
    let _ = write_atomic(
        &paths.data_dir.join("soundfont.cfg"),
        format!("{val}\n").as_bytes(),
    );
}

fn folder_list_filename(kind: u8) -> &'static str {
    match kind {
        0 => "folders.txt",
        1 => "podcasts.txt",
        2 => "audiobooks.txt",
        3 => "movies.txt",
        4 => "television.txt",
        _ => "soundfonts.txt",
    }
}

fn default_seeded_folders(paths: &HostPaths, kind: u8) -> Vec<String> {
    let sd = &paths.sdcard_root;
    let cands: Vec<PathBuf> = match kind {
        0 => vec![sd.join("Music"), sd.join("Roms").join("MUSIC")],
        1 => vec![sd.join("Podcasts")],
        2 => vec![sd.join("Audiobooks")],
        3 => vec![sd.join("Videos"), sd.join("Movies")],
        4 => vec![sd.join("TV"), sd.join("Series")],
        _ => vec![sd.join("SoundFonts"), paths.rb_dir.join("soundfonts")],
    };
    let mut out = Vec::new();
    for c in &cands {
        if c.exists() {
            out.push(c.to_string_lossy().into_owned());
        }
    }
    if out.is_empty() {
        if let Some(first) = cands.into_iter().next() {
            out.push(first.to_string_lossy().into_owned());
        }
    }
    out
}

pub fn load_library_folders(paths: &HostPaths, kind: u8) -> Vec<String> {
    let file = paths.data_dir.join(folder_list_filename(kind));
    let fallback = paths.rb_dir.join(folder_list_filename(kind));
    let raw = fs::read_to_string(&file).or_else(|_| fs::read_to_string(&fallback));
    match raw {
        Ok(txt) => txt
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(String::from)
            .collect(),
        Err(_) => {
            let seeded = default_seeded_folders(paths, kind);
            save_library_folders(paths, kind, &seeded);
            seeded
        }
    }
}

pub fn save_library_folders(paths: &HostPaths, kind: u8, list: &[String]) {
    let mut body = String::new();
    for item in list {
        let t = item.trim();
        if !t.is_empty() {
            body.push_str(t);
            body.push('\n');
        }
    }
    let _ = write_atomic(&paths.data_dir.join(folder_list_filename(kind)), body.as_bytes());
}

// 256-entry TSV LRU bookmark store (`m4b_resume.tsv`, `video_resume.tsv`)
#[derive(Clone, Debug, Default)]
pub struct BookmarkLru {
    entries: VecDeque<(String, u64)>,
}

impl BookmarkLru {
    pub fn load_from(path: &Path) -> Self {
        let mut entries = VecDeque::new();
        if let Ok(txt) = fs::read_to_string(path) {
            for line in txt.lines() {
                let Some((uri, pos_str)) = line.split_once('\t') else {
                    continue;
                };
                let pos_tok = pos_str.split('\t').next().unwrap_or(pos_str).trim();
                if let Ok(ms) = pos_tok.parse::<u64>() {
                    if !uri.is_empty() && ms > 0 {
                        entries.push_back((uri.to_string(), ms));
                    }
                }
            }
        }
        while entries.len() > LRU_BOOKMARK_CAP {
            entries.pop_front();
        }
        Self { entries }
    }

    pub fn save_to(&self, path: &Path) {
        let mut out = String::with_capacity(self.entries.len() * 64);
        for (uri, ms) in &self.entries {
            out.push_str(uri);
            out.push('\t');
            out.push_str(&ms.to_string());
            out.push('\n');
        }
        let _ = write_atomic(path, out.as_bytes());
    }

    pub fn get(&self, uri: &str) -> Option<u64> {
        self.entries
            .iter()
            .rev()
            .find(|(u, _)| u == uri)
            .map(|(_, ms)| *ms)
    }

    pub fn insert(&mut self, uri: &str, pos_ms: u64) {
        if uri.is_empty() {
            return;
        }
        self.entries.retain(|(u, _)| u != uri);
        if pos_ms > 0 {
            if self.entries.len() >= LRU_BOOKMARK_CAP {
                self.entries.pop_front();
            }
            self.entries.push_back((uri.to_string(), pos_ms));
        }
    }
}

// ============================================================================
// POSIX File Classification, Directory Listing, Rename/Delete Cascade, NSF/SF2
// ============================================================================

pub fn is_audio_ext(ext_lower: &str) -> bool {
    matches!(
        ext_lower,
        "mp3" | "flac" | "ogg" | "oga" | "opus" | "m4a" | "m4b" | "mp4a" | "aac" | "wav"
            | "wave" | "aif" | "aiff" | "wv" | "ape" | "mpc" | "spx" | "wma" | "alac" | "dsf"
            | "dff" | "mod" | "s3m" | "xm" | "it" | "nsf" | "nsfe" | "spc" | "vgm" | "vgz"
            | "gbs" | "hes" | "ay" | "sap" | "sid" | "kss" | "mid" | "midi" | "rmi" | "kar"
    )
}

pub fn is_video_ext(ext_lower: &str) -> bool {
    matches!(
        ext_lower,
        "mp4" | "mkv" | "avi" | "mov" | "webm" | "m4v" | "mpg" | "mpeg" | "ts"
    )
}

pub fn is_midi_path(uri: &str) -> bool {
    let base = uri.split('#').next().unwrap_or(uri);
    Path::new(base)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| matches!(e.to_ascii_lowercase().as_str(), "mid" | "midi" | "rmi" | "kar"))
        .unwrap_or(false)
}

pub fn classify_fs_entry(path: &Path, is_dir: bool) -> (FsEntryKind, String) {
    if is_dir {
        return (FsEntryKind::Dir, "DIR".to_string());
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    let tag = ext.to_ascii_uppercase();

    let kind = if matches!(ext.as_str(), "nsf" | "nsfe") {
        FsEntryKind::NsfContainer
    } else if is_audio_ext(&ext) || ext == "cue" {
        FsEntryKind::Audio
    } else if is_video_ext(&ext) {
        FsEntryKind::Video
    } else if matches!(ext.as_str(), "m3u" | "m3u8") {
        FsEntryKind::Playlist
    } else if matches!(ext.as_str(), "sf2" | "sf3") {
        FsEntryKind::SoundFont
    } else if ext == "uipod" || ext == "so" {
        FsEntryKind::Plugin
    } else if matches!(
        ext.as_str(),
        "txt" | "md" | "cfg" | "ini" | "log" | "json" | "toml" | "nfo" | "lrc" | "srt" | "epub"
    ) || find_viewer_plugin_for_path(path).is_some()
    {
        FsEntryKind::EbookOrText
    } else {
        FsEntryKind::Other
    };

    (kind, tag)
}

pub fn list_directory(dir_path: &str, lib_coord: &LibraryCoordinator) -> Result<Vec<FsEntry>, String> {
    let rd = fs::read_dir(dir_path).map_err(|e| format!("{dir_path}: {e}"))?;
    let snap = lib_coord.snapshot();
    let mut entries = Vec::new();
    for item in rd.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        if name.is_empty() || name == "." || name == ".." || name.starts_with('.') {
            continue;
        }
        let full = item.path();
        let meta = fs::metadata(&full).ok();
        let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
        let size_bytes = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        let (kind, icon_tag) = classify_fs_entry(&full, is_dir);
        let full_str = full.to_string_lossy().into_owned();
        let right_hint = if kind == FsEntryKind::NsfContainer {
            snap.nsf_music_count(&full_str)
                .map(|cnt| format!("[{cnt} \u{266A}]"))
        } else {
            None
        };
        entries.push(FsEntry {
            name,
            path: full_str,
            kind,
            size_bytes,
            icon_tag,
            right_hint,
        });
    }

    entries.sort_by(|a, b| {
        let a_dir = a.kind == FsEntryKind::Dir;
        let b_dir = b.kind == FsEntryKind::Dir;
        b_dir
            .cmp(&a_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(entries)
}

pub fn track_item_from_local_path(path: &Path, lib_coord: &LibraryCoordinator) -> TrackItem {
    let full_str = path.to_string_lossy().into_owned();
    let snap = lib_coord.snapshot();
    if let Some(rec) = snap.tracks_for_file(&full_str).into_iter().next() {
        let uri = snap.arena.get(rec.uri_path).to_string();
        let sr_hz = rec.sample_rate();
        return TrackItem {
            id: uri.clone(),
            uri,
            title: display_title_for(&snap.arena, rec).to_string(),
            artist: snap.arena.get(rec.artist).to_string(),
            album: snap.arena.get(rec.album).to_string(),
            genre: snap.arena.get(rec.genre).to_string(),
            codec: ext_uppercase_tag(&full_str),
            bitdepth: String::new(),
            samplerate: if sr_hz > 0 {
                format!("{:.1} kHz", sr_hz as f32 / 1000.0)
            } else {
                String::new()
            },
            duration_ms: rec.duration_ms,
            track_num: rec.track_num as u32,
            disc_num: rec.disc_num as u32,
            is_nsf: is_nsf_path(&full_str),
            nsf_subtrack: (rec.subtrack_index >= 0).then_some(rec.subtrack_index as u16),
            nsf_is_sfx: rec.track_kind != 0,
            nsf_chip_flags: rec.chip_flags,
            nsf_loop_ms: (rec.loop_point_ms >= 0).then_some(rec.loop_point_ms as u32),
            is_remote: false,
            is_cached: true,
        };
    }

    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Unknown")
        .to_string();
    let folder = path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();

    TrackItem {
        id: full_str.clone(),
        uri: full_str.clone(),
        title: stem,
        album: folder,
        codec: ext_uppercase_tag(&full_str),
        is_nsf: is_nsf_path(&full_str),
        is_remote: false,
        is_cached: true,
        ..Default::default()
    }
}

pub fn collect_folder_tracks_recursive(
    dir_path: &str,
    lib_coord: &LibraryCoordinator,
) -> Vec<TrackItem> {
    let mut paths = Vec::new();
    collect_audio_paths_inner(Path::new(dir_path), 0, &mut paths);
    paths.sort_by(|a, b| {
        a.to_string_lossy()
            .to_lowercase()
            .cmp(&b.to_string_lossy().to_lowercase())
    });
    paths
        .into_iter()
        .map(|p| track_item_from_local_path(&p, lib_coord))
        .collect()
}

fn collect_audio_paths_inner(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 12 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<PathBuf> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name();
            let s = name.to_string_lossy();
            if s.starts_with('.') {
                None
            } else {
                Some(e.path())
            }
        })
        .collect();
    children.sort_by(|a, b| {
        a.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase()
            .cmp(
                &b.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_lowercase(),
            )
    });
    for child in children {
        if child.is_dir() {
            collect_audio_paths_inner(&child, depth + 1, out);
        } else if let Some(ext) = child.extension().and_then(|e| e.to_str()) {
            if is_audio_ext(&ext.to_ascii_lowercase()) {
                out.push(child);
            }
        }
    }
}

pub fn collect_local_videos(folders: &[String]) -> Vec<(String, String)> {
    let mut found = Vec::new();
    for root in folders {
        collect_video_paths_inner(Path::new(root), 0, &mut found);
    }
    found.sort_by(|a, b| a.1.to_lowercase().cmp(&b.1.to_lowercase()));
    found
}

fn collect_video_paths_inner(dir: &Path, depth: usize, out: &mut Vec<(String, String)>) {
    if depth > 8 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        if p.is_dir() {
            collect_video_paths_inner(&p, depth + 1, out);
        } else if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
            if is_video_ext(&ext.to_ascii_lowercase()) {
                let stem = p
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or(&name)
                    .to_string();
                out.push((p.to_string_lossy().into_owned(), stem));
            }
        }
    }
}

pub fn rename_fs_path_with_cascade(
    paths: &HostPaths,
    lib_coord: &LibraryCoordinator,
    old_path: &str,
    new_name: &str,
) -> Result<String, String> {
    let trimmed = new_name.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
    {
        return Err("Invalid file name".to_string());
    }
    let old_p = Path::new(old_path);
    let parent = old_p
        .parent()
        .ok_or_else(|| "Cannot rename root path".to_string())?;
    let new_p = parent.join(trimmed);
    if new_p == old_p {
        return Ok(old_path.to_string());
    }
    if new_p.exists() {
        return Err("Target already exists".to_string());
    }
    let is_dir = old_p.is_dir();

    // Build path map for `.m3u8` playlist cascade before mutating index
    let new_str = new_p.to_string_lossy().into_owned();
    let mut path_map = HashMap::new();
    if !is_dir {
        path_map.insert(old_path.to_string(), new_str.clone());
    } else {
        let snap = lib_coord.snapshot();
        let prefix = format!("{}/", old_path.trim_end_matches('/'));
        for t in &snap.tracks {
            let up = snap.arena.get(t.uri_path);
            if let Some(rel) = up.strip_prefix(&prefix) {
                path_map.insert(
                    up.to_string(),
                    format!("{}/{}", new_str.trim_end_matches('/'), rel),
                );
            }
        }
    }

    fs::rename(old_p, &new_p).map_err(|e| e.to_string())?;
    lib_coord.mutate_in_place(|idx| idx.with_path_renamed(old_path, &new_str, is_dir));

    if !path_map.is_empty() {
        rewrite_playlists_with_map(Some(&paths.playlists_dir), None, &path_map);
    }

    Ok(new_str)
}

pub fn delete_fs_path_with_cascade(
    lib_coord: &LibraryCoordinator,
    target_path: &str,
) -> Result<(), String> {
    let p = Path::new(target_path);
    if !p.exists() {
        return Err("File not found".to_string());
    }
    let is_dir = p.is_dir();
    if is_dir {
        fs::remove_dir_all(p).map_err(|e| e.to_string())?;
    } else {
        fs::remove_file(p).map_err(|e| e.to_string())?;
    }

    lib_coord.mutate_in_place(|idx| idx.with_path_deleted(target_path, is_dir));
    Ok(())
}

/// Returns all subtracks (both `Music` and `Sfx`, distinguished by `nsf_is_sfx`).
pub fn scan_nsf_subtracks_for_ui(container_uri: &str) -> Vec<TrackItem> {
    let base_path = parse_subtrack_uri(container_uri).file_path;
    let Ok(bytes) = fs::read(base_path) else {
        return Vec::new();
    };
    let Ok(meta) = scan_nsf_container(&bytes) else {
        return Vec::new();
    };

    let album = if meta.game_title.trim().is_empty() {
        Path::new(base_path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("NSF")
            .to_string()
    } else {
        meta.game_title.clone()
    };
    let artist = meta.artist.clone();
    let chip_bits = meta.chip_flags.0;

    let mut out = Vec::with_capacity(meta.subtracks.len());
    for sub in &meta.subtracks {
        let is_sfx = sub.kind == TrackKind::Sfx;
        let num_1based = (sub.index as u32) + 1;
        let title = match &sub.title {
            Some(t) if !t.trim().is_empty() => t.clone(),
            _ if is_sfx => format!("SFX {num_1based:02}"),
            _ => format!("Track {num_1based:02}"),
        };
        let uri = format_subtrack_uri(base_path, sub.index);
        out.push(TrackItem {
            id: uri.clone(),
            uri,
            title,
            artist: artist.clone(),
            album: album.clone(),
            genre: "Chiptune".to_string(),
            codec: "NSF".to_string(),
            bitdepth: String::new(),
            samplerate: if meta.is_pal { "50 Hz" } else { "60 Hz" }.to_string(),
            duration_ms: sub.duration_ms.saturating_add(sub.fade_ms),
            track_num: num_1based,
            disc_num: 1,
            is_nsf: true,
            nsf_subtrack: Some(sub.index),
            nsf_is_sfx: is_sfx,
            nsf_chip_flags: chip_bits,
            nsf_loop_ms: sub.loop_point_ms,
            is_remote: false,
            is_cached: true,
        });
    }
    out
}

pub fn scan_soundfonts(paths: &HostPaths, current_sf2: Option<&str>) -> Vec<SoundFontEntry> {
    let mut entries = vec![SoundFontEntry {
        name: "Default (Mobile_0100_base.sf2)".to_string(),
        path: None,
        active: current_sf2.map(|s| s.is_empty()).unwrap_or(true),
    }];
    let mut seen = std::collections::HashSet::new();
    let mut dirs: Vec<PathBuf> = load_library_folders(paths, 5)
        .into_iter()
        .map(PathBuf::from)
        .collect();
    for extra in [
        paths.rb_dir.join("soundfonts"),
        paths.data_dir.join("soundfonts"),
        paths.sdcard_root.join("SoundFonts"),
    ] {
        if !dirs.contains(&extra) {
            dirs.push(extra);
        }
    }

    for dir in dirs {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for item in rd.flatten() {
            let p = item.path();
            let is_sf2 = p
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| matches!(e.to_ascii_lowercase().as_str(), "sf2" | "sf3"))
                .unwrap_or(false);
            if !is_sf2 {
                continue;
            }
            let full = p.to_string_lossy().into_owned();
            if !seen.insert(full.clone()) {
                continue;
            }
            let name = p
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("SoundFont")
                .to_string();
            let active = current_sf2 == Some(full.as_str());
            entries.push(SoundFontEntry {
                name,
                path: Some(full),
                active,
            });
        }
    }
    entries[1..].sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    entries
}

// ============================================================================
// Playlists (`Favourites.m3u8` + `<playlists_dir>/*.m3u8` + Server Synced `.m3u8`)
// ============================================================================

fn ensure_favourites_playlist(paths: &HostPaths) -> PathBuf {
    let fav = paths.playlists_dir.join(FAVOURITES_FILENAME);
    if !fav.exists() {
        let _ = write_atomic(&fav, b"#EXTM3U\n");
    }
    fav
}

fn resolve_any_track_uri(uri: &str, lib_coord: &LibraryCoordinator) -> TrackItem {
    // Check remote catalogs first
    let (nav_arc, jf_arc) = with_bridge(|b| (Arc::clone(&b.nav_catalog), Arc::clone(&b.jf_catalog)));
    if let Ok(nav) = nav_arc.lock() {
        if let Some(r) = nav.lookup_by_path(uri) {
            return TrackItem {
                id: uri.to_string(),
                uri: uri.to_string(),
                title: nav.arena.get(r.title).to_string(),
                artist: nav.arena.get(r.artist).to_string(),
                album: nav.arena.get(r.album).to_string(),
                genre: nav.arena.get(r.genre).to_string(),
                codec: nav.arena.get(r.suffix).to_ascii_uppercase(),
                duration_ms: r.duration_ms,
                track_num: r.track_num as u32,
                disc_num: r.disc_num as u32,
                is_remote: true,
                is_cached: Path::new(uri).is_file(),
                ..Default::default()
            };
        }
    }
    if let Ok(jf) = jf_arc.lock() {
        if let Some(r) = jf.lookup_track_by_path(uri) {
            return TrackItem {
                id: uri.to_string(),
                uri: uri.to_string(),
                title: jf.arena.get(r.title).to_string(),
                artist: jf.arena.get(r.artist).to_string(),
                album: jf.arena.get(r.album).to_string(),
                genre: jf.arena.get(r.genre).to_string(),
                codec: jf.arena.get(r.suffix).to_ascii_uppercase(),
                duration_ms: r.duration_ms,
                track_num: r.track_num as u32,
                disc_num: r.disc_num as u32,
                is_remote: true,
                is_cached: Path::new(uri).is_file(),
                ..Default::default()
            };
        }
    }

    if uri.starts_with('/') {
        let parsed = parse_subtrack_uri(uri);
        let mut ti = track_item_from_local_path(Path::new(parsed.file_path), lib_coord);
        ti.id = uri.to_string();
        ti.uri = uri.to_string();
        ti.nsf_subtrack = parsed.subtrack_index;
        ti
    } else {
        TrackItem {
            id: uri.to_string(),
            uri: uri.to_string(),
            title: uri.to_string(),
            is_remote: true,
            is_cached: false,
            ..Default::default()
        }
    }
}

fn parse_m3u8_tracks(path: &Path, lib_coord: &LibraryCoordinator) -> Vec<TrackItem> {
    let Ok(txt) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let parent = path.parent().unwrap_or_else(|| Path::new("/"));
    let mut pending_extinf: Option<(u32, String, String)> = None;
    let mut out = Vec::new();

    for raw in txt.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXTINF:") {
            if let Some((sec_str, disp)) = rest.split_once(',') {
                let dur_ms = sec_str
                    .trim()
                    .parse::<i64>()
                    .ok()
                    .filter(|&s| s > 0)
                    .map(|s| (s as u32).saturating_mul(1000))
                    .unwrap_or(0);
                let (artist, title) = match disp.split_once(" - ") {
                    Some((a, t)) => (a.trim().to_string(), t.trim().to_string()),
                    None => (String::new(), disp.trim().to_string()),
                };
                pending_extinf = Some((dur_ms, artist, title));
            }
            continue;
        }
        if line.starts_with('#') {
            continue;
        }

        let resolved_uri = if line.starts_with('/') || line.contains("://") {
            line.to_string()
        } else {
            parent.join(line).to_string_lossy().into_owned()
        };

        let mut item = resolve_any_track_uri(&resolved_uri, lib_coord);
        if let Some((dur_ms, artist, title)) = pending_extinf.take() {
            let unindexed = item.duration_ms == 0;
            if unindexed && dur_ms > 0 {
                item.duration_ms = dur_ms;
            }
            if (unindexed || item.artist.is_empty()) && !artist.is_empty() {
                item.artist = artist;
            }
            if (unindexed || item.title.is_empty() || item.title == item.uri) && !title.is_empty() {
                item.title = title;
            }
        }
        out.push(item);
    }
    out
}

fn write_m3u8_tracks(path: &Path, tracks: &[TrackItem]) -> Result<(), String> {
    let mut out = String::from("#EXTM3U\n");
    for t in tracks {
        let dur_s = (t.duration_ms / 1000) as i32;
        if !t.artist.is_empty() && !t.title.is_empty() {
            out.push_str(&format!("#EXTINF:{dur_s},{} - {}\n", t.artist, t.title));
        } else if !t.title.is_empty() {
            out.push_str(&format!("#EXTINF:{dur_s},{}\n", t.title));
        }
        out.push_str(&t.uri);
        out.push('\n');
    }
    write_atomic(path, out.as_bytes()).map_err(|e| e.to_string())
}

pub fn save_synced_remote_playlist(paths: &HostPaths, is_jellyfin: bool, name: &str, m3u8: &str) {
    let dir = paths.remote_playlists_dir(is_jellyfin);
    let stem = if name == FAVOURITES_SENTINEL_NAME || name == "__FAVOURITES__" {
        "__FAVOURITES__".to_string()
    } else {
        sanitize_playlist_stem(name).unwrap_or_else(|_| "Playlist".to_string())
    };
    let _ = write_atomic(&dir.join(format!("{stem}.m3u8")), m3u8.as_bytes());
}

pub fn clear_synced_remote_playlists(paths: &HostPaths, is_jellyfin: bool) {
    let dir = paths.remote_playlists_dir(is_jellyfin);
    if let Ok(rd) = fs::read_dir(&dir) {
        for item in rd.flatten() {
            let _ = fs::remove_file(item.path());
        }
    }
}

pub fn list_all_playlists(paths: &HostPaths, source: MediaSource) -> Vec<PlaylistSummary> {
    let fav_path = ensure_favourites_playlist(paths);
    let count_m3u_lines = |p: &Path| -> usize {
        fs::read_to_string(p)
            .map(|t| {
                t.lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty() && !l.starts_with('#'))
                    .count()
            })
            .unwrap_or(0)
    };

    let mut out = Vec::new();
    out.push(PlaylistSummary {
        id: fav_path.to_string_lossy().into_owned(),
        name: "Favourites".to_string(),
        track_count: count_m3u_lines(&fav_path),
        is_favourites: true,
        is_remote: false,
    });

    if let Ok(rd) = fs::read_dir(&paths.playlists_dir) {
        let mut local_pls = Vec::new();
        for item in rd.flatten() {
            let p = item.path();
            if p == fav_path {
                continue;
            }
            let is_m3u = p
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| matches!(e.to_ascii_lowercase().as_str(), "m3u" | "m3u8"))
                .unwrap_or(false);
            if !is_m3u {
                continue;
            }
            let stem = p
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Playlist")
                .to_string();
            local_pls.push(PlaylistSummary {
                id: p.to_string_lossy().into_owned(),
                name: stem,
                track_count: count_m3u_lines(&p),
                is_favourites: false,
                is_remote: false,
            });
        }
        local_pls.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        out.extend(local_pls);
    }

    // Include synced remote server `.m3u8` playlists when Navidrome or Jellyfin is active
    let remote_dir_opt = match source {
        MediaSource::Navidrome => Some(paths.remote_playlists_dir(false)),
        MediaSource::Jellyfin => Some(paths.remote_playlists_dir(true)),
        MediaSource::Local => None,
    };
    if let Some(rdir) = remote_dir_opt {
        if let Ok(rd) = fs::read_dir(&rdir) {
            let mut rem_pls = Vec::new();
            for item in rd.flatten() {
                let p = item.path();
                let is_m3u = p
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| matches!(e.to_ascii_lowercase().as_str(), "m3u" | "m3u8"))
                    .unwrap_or(false);
                if !is_m3u {
                    continue;
                }
                let stem = p
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("Playlist");
                let is_fav = stem == "__FAVOURITES__";
                let disp = if is_fav {
                    "Server Favourites".to_string()
                } else {
                    stem.to_string()
                };
                rem_pls.push(PlaylistSummary {
                    id: format!("remote-m3u:{}", p.to_string_lossy()),
                    name: disp,
                    track_count: count_m3u_lines(&p),
                    is_favourites: is_fav,
                    is_remote: true,
                });
            }
            rem_pls.sort_by(|a, b| {
                b.is_favourites
                    .cmp(&a.is_favourites)
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            });
            out.extend(rem_pls);
        }
    }

    out
}

pub fn load_playlist_tracks(playlist_id: &str, lib_coord: &LibraryCoordinator) -> Vec<TrackItem> {
    let path_str = playlist_id.strip_prefix("remote-m3u:").unwrap_or(playlist_id);
    parse_m3u8_tracks(Path::new(path_str), lib_coord)
}

fn sanitize_playlist_stem(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("Playlist name cannot be empty".to_string());
    }
    let cleaned: String = trimmed
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0') {
                '_'
            } else {
                c
            }
        })
        .collect();
    Ok(cleaned)
}

pub fn create_local_playlist(paths: &HostPaths, name: &str) -> Result<String, String> {
    let stem = sanitize_playlist_stem(name)?;
    let target = paths.playlists_dir.join(format!("{stem}.m3u8"));
    if target.exists() {
        return Err("Playlist already exists".to_string());
    }
    write_atomic(&target, b"#EXTM3U\n").map_err(|e| e.to_string())?;
    Ok(target.to_string_lossy().into_owned())
}

pub fn rename_local_playlist(
    paths: &HostPaths,
    playlist_id: &str,
    new_name: &str,
) -> Result<(), String> {
    if playlist_id.starts_with("remote-m3u:") {
        return Err("Cannot rename remote playlist".to_string());
    }
    let fav = ensure_favourites_playlist(paths);
    let old_p = Path::new(playlist_id);
    if old_p == fav {
        return Err("Cannot rename Favourites".to_string());
    }
    let stem = sanitize_playlist_stem(new_name)?;
    let new_p = paths.playlists_dir.join(format!("{stem}.m3u8"));
    if new_p == old_p {
        return Ok(());
    }
    if new_p.exists() {
        return Err("Playlist already exists".to_string());
    }
    fs::rename(old_p, new_p).map_err(|e| e.to_string())
}

pub fn delete_local_playlist(paths: &HostPaths, playlist_id: &str) -> Result<(), String> {
    if playlist_id.starts_with("remote-m3u:") {
        return Err("Cannot delete remote playlist".to_string());
    }
    let fav = ensure_favourites_playlist(paths);
    let p = Path::new(playlist_id);
    if p == fav {
        return write_atomic(&fav, b"#EXTM3U\n").map_err(|e| e.to_string());
    }
    fs::remove_file(p).map_err(|e| e.to_string())
}

pub fn add_track_to_local_playlist(
    playlist_id: &str,
    track: &TrackItem,
    lib_coord: &LibraryCoordinator,
) -> Result<(), String> {
    if playlist_id.starts_with("remote-m3u:") {
        return Err("Remote playlist is read-only".to_string());
    }
    let p = Path::new(playlist_id);
    let mut tracks = parse_m3u8_tracks(p, lib_coord);
    if !tracks.iter().any(|t| t.uri == track.uri) {
        tracks.push(track.clone());
    }
    write_m3u8_tracks(p, &tracks)
}

pub fn remove_track_from_local_playlist(
    playlist_id: &str,
    index: usize,
    lib_coord: &LibraryCoordinator,
) -> Result<(), String> {
    if playlist_id.starts_with("remote-m3u:") {
        return Err("Remote playlist is read-only".to_string());
    }
    let p = Path::new(playlist_id);
    let mut tracks = parse_m3u8_tracks(p, lib_coord);
    if index >= tracks.len() {
        return Err("Track index out of range".to_string());
    }
    tracks.remove(index);
    write_m3u8_tracks(p, &tracks)
}

// ============================================================================
// Album Art Cache (Embedded `lofty` -> Remote Cover Cache -> Folder Art)
// ============================================================================

#[derive(Default)]
pub struct AlbumArtCache {
    entries: VecDeque<(String, Option<Arc<(u32, u32, Vec<u8>)>>)>,
    dir_art_lookup: HashMap<String, Option<PathBuf>>,
    last_served_uri: String,
    last_served: Option<Arc<(u32, u32, Vec<u8>)>>,
}

impl AlbumArtCache {
    pub fn clear(&mut self) {
        self.entries.clear();
        self.dir_art_lookup.clear();
        self.last_served_uri.clear();
        self.last_served = None;
    }

    pub fn load_rgb24_ref(&mut self, uri: &str) -> Option<(u32, u32, &[u8])> {
        if uri.is_empty() {
            return None;
        }
        let base_uri = parse_subtrack_uri(uri).file_path;
        if self.last_served_uri != base_uri {
            let arc_opt = if let Some(pos) = self.entries.iter().position(|(u, _)| u == base_uri) {
                let entry = self.entries.remove(pos)?;
                let val = entry.1.clone();
                self.entries.push_back(entry);
                val
            } else {
                let decoded = self
                    .load_raw_cover_bytes(base_uri)
                    .and_then(|bytes| decode_image_rgb24(&bytes))
                    .map(|(w, h, rgb)| downscale_rgb24_if_needed(w, h, rgb, ART_MAX_DIM))
                    .map(Arc::new);

                if self.entries.len() >= ART_CACHE_CAP {
                    self.entries.pop_front();
                }
                self.entries
                    .push_back((base_uri.to_string(), decoded.clone()));
                decoded
            };
            self.last_served_uri = base_uri.to_string();
            self.last_served = arc_opt;
        }
        let arc = self.last_served.as_ref()?;
        Some((arc.0, arc.1, arc.2.as_slice()))
    }

    fn load_raw_cover_bytes(&mut self, base_uri: &str) -> Option<Vec<u8>> {
        // 1. Remote Navidrome / Jellyfin cover art lookup
        if let Some((is_jf, cover_id)) = lookup_remote_cover_id(base_uri) {
            if !cover_id.is_empty() {
                if let (Ok(tp_c), Ok(cid_c)) = (CString::new(base_uri), CString::new(cover_id)) {
                    let mut buf = [0u8; 512];
                    let ok = unsafe {
                        if is_jf {
                            tp_jellyfin_cover_path_for(
                                tp_c.as_ptr(),
                                cid_c.as_ptr(),
                                buf.as_mut_ptr() as *mut std::ffi::c_char,
                                buf.len(),
                            ) > 0
                        } else {
                            tp_navidrome_ensure_cover_cached(
                                tp_c.as_ptr(),
                                cid_c.as_ptr(),
                                buf.as_mut_ptr() as *mut std::ffi::c_char,
                                buf.len(),
                            )
                        }
                    };
                    if ok {
                        let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
                        if let Ok(p_str) = std::str::from_utf8(&buf[..len]) {
                            if !p_str.is_empty() {
                                if let Ok(bytes) = fs::read(p_str) {
                                    return Some(bytes);
                                }
                            }
                        }
                    }
                }
            }
        }

        let path = Path::new(base_uri);
        if !path.exists() {
            return None;
        }

        // 2. Embedded picture via `lofty` (`uipod_library::extract_embedded_cover_bytes`)
        if let Some(embedded) = extract_embedded_cover_bytes(path) {
            return Some(embedded);
        }

        // 3. External folder cover (`cover.jpg`, `folder.jpg`, `front.png`, `<stem>.jpg`, etc.)
        let parent = path.parent()?;
        let parent_key = parent.to_string_lossy().into_owned();
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            for ext in ["jpg", "jpeg", "png", "bmp"] {
                let sidecar = parent.join(format!("{stem}.{ext}"));
                if sidecar.is_file() {
                    if let Ok(b) = fs::read(&sidecar) {
                        return Some(b);
                    }
                }
            }
        }

        let folder_img = if let Some(cached) = self.dir_art_lookup.get(&parent_key) {
            cached.clone()
        } else {
            let found = find_folder_cover_file(parent);
            self.dir_art_lookup.insert(parent_key, found.clone());
            found
        }?;

        fs::read(folder_img).ok()
    }
}

fn lookup_remote_cover_id(uri: &str) -> Option<(bool, String)> {
    let (nav_arc, jf_arc) = with_bridge(|b| (Arc::clone(&b.nav_catalog), Arc::clone(&b.jf_catalog)));
    if let Ok(nav) = nav_arc.lock() {
        if let Some(r) = nav.lookup_by_path(uri) {
            return Some((false, nav.arena.get(r.cover_id).to_string()));
        }
    }
    if let Ok(jf) = jf_arc.lock() {
        if let Some(r) = jf.lookup_track_by_path(uri) {
            return Some((true, jf.arena.get(r.cover_id).to_string()));
        }
    }
    None
}

fn find_folder_cover_file(dir: &Path) -> Option<PathBuf> {
    const NAMES: &[&str] = &[
        "cover.jpg",
        "cover.jpeg",
        "cover.png",
        "cover.bmp",
        "folder.jpg",
        "folder.jpeg",
        "folder.png",
        "front.jpg",
        "front.png",
        "album.jpg",
        "album.png",
    ];
    for &n in NAMES {
        let p = dir.join(n);
        if p.is_file() {
            return Some(p);
        }
    }
    let rd = fs::read_dir(dir).ok()?;
    for entry in rd.flatten() {
        let fname = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if NAMES.contains(&fname.as_str()) {
            return Some(entry.path());
        }
    }
    None
}

fn downscale_rgb24_if_needed(w: u32, h: u32, rgb: Vec<u8>, max_dim: u32) -> (u32, u32, Vec<u8>) {
    if w <= max_dim && h <= max_dim {
        return (w, h, rgb);
    }
    let scale = (max_dim as f32) / (w.max(h) as f32);
    let dst_w = ((w as f32 * scale).round() as u32).max(1);
    let dst_h = ((h as f32 * scale).round() as u32).max(1);
    let mut out = vec![0u8; (dst_w * dst_h * 3) as usize];
    for dy in 0..dst_h {
        let sy = ((dy as u64 * h as u64) / dst_h as u64).min((h - 1) as u64) as usize;
        for dx in 0..dst_w {
            let sx = ((dx as u64 * w as u64) / dst_w as u64).min((w - 1) as u64) as usize;
            let s_off = (sy * w as usize + sx) * 3;
            let d_off = ((dy * dst_w + dx) as usize) * 3;
            if s_off + 3 <= rgb.len() {
                out[d_off..d_off + 3].copy_from_slice(&rgb[s_off..s_off + 3]);
            }
        }
    }
    (dst_w, dst_h, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playlists_and_bookmarks_roundtrip() {
        let tmp = std::env::temp_dir().join(format!("uipod_storage_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let paths = HostPaths::for_root(&tmp);
        let coord = LibraryCoordinator::new();

        let pl_id = create_local_playlist(&paths, "Chill Vibes").expect("create playlist");
        let track = TrackItem {
            id: "/mnt/SDCARD/Music/Boards - Dayvan.flac".to_string(),
            uri: "/mnt/SDCARD/Music/Boards - Dayvan.flac".to_string(),
            title: "Dayvan Cowboy".to_string(),
            artist: "Boards of Canada".to_string(),
            album: "The Campfire Headphase".to_string(),
            genre: "IDM".to_string(),
            codec: "FLAC".to_string(),
            duration_ms: 300_000,
            track_num: 2,
            disc_num: 1,
            is_cached: true,
            ..Default::default()
        };
        add_track_to_local_playlist(&pl_id, &track, &coord).expect("add track");
        let pls = list_all_playlists(&paths, MediaSource::Local);
        assert_eq!(pls.len(), 2); // Favourites + Chill Vibes
        assert!(pls[0].is_favourites);
        assert_eq!(pls[1].name, "Chill Vibes");
        assert_eq!(pls[1].track_count, 1);

        let loaded = load_playlist_tracks(&pl_id, &coord);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].title, "Dayvan Cowboy");

        let bm_path = paths.data_dir.join("m4b_resume.tsv");
        let mut bm = BookmarkLru::default();
        bm.insert("/Audiobooks/Dune.m4b", 123_456);
        bm.save_to(&bm_path);
        let bm2 = BookmarkLru::load_from(&bm_path);
        assert_eq!(bm2.get("/Audiobooks/Dune.m4b"), Some(123_456));

        let _ = fs::remove_dir_all(&tmp);
    }
}
