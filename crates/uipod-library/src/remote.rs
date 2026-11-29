//! Pure-Rust binary catalog stores for Navidrome (`navidrome_v1.uipod`) and Jellyfin
//! (`jellyfin_v1.uipod`), plus the unified deduplicated `MergedCatalogView` across
//! Local + Navidrome + Jellyfin.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use uipod_core::playlists::rewrite_m3u8_paths;

use crate::arena::{StrRef, StringArena, StringArenaBuilder};
use crate::index::{
    cmp_natural_nocase, make_sort_artist, splitmix64_next, splitmix64_seed, LibraryIndex,
    CAT_COUNT, CAT_MUSIC,
};

const NAV_MAGIC: [u8; 4] = *b"UPNV";
const JF_MAGIC: [u8; 4] = *b"UPJF";
const REMOTE_SCHEMA_VERSION: u16 = 1;
const REMOTE_HEADER_LEN: usize = 32;
const REMOTE_TRK_STRIDE: usize = 104;
const JF_VIEW_STRIDE: usize = 20;
const JF_VIDEO_STRIDE: usize = 124;

#[derive(Debug, Clone, Default)]
pub struct RemoteTrackInput {
    pub song_id: String,
    pub path: String,
    pub cover_id: String,
    pub server_path: String,
    pub suffix: String,
    pub bit_depth: u8,
    pub category: u8,
    pub size: u64,
    pub title: String,
    pub artist: String,
    pub album_artist: String,
    pub album: String,
    pub genre: String,
    pub year: i16,
    pub track_num: u16,
    pub disc_num: u16,
    pub duration_ms: u32,
    pub bitrate_kbps: u16,
    pub sample_rate: u32,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct RemoteTrackRec {
    pub song_id: StrRef,
    pub path: StrRef,
    pub cover_id: StrRef,
    pub server_path: StrRef,
    pub suffix: StrRef,
    pub title: StrRef,
    pub artist: StrRef,
    pub album_artist: StrRef,
    pub browse_artist: StrRef,
    pub sort_artist: StrRef,
    pub album: StrRef,
    pub genre: StrRef,
    pub size: u64,
    pub duration_ms: u32,
    pub sample_rate: u32,
    pub year: i16,
    pub track_num: u16,
    pub disc_num: u16,
    pub bitrate_kbps: u16,
    pub bit_depth: u8,
    pub category: u8,
}

fn pack_remote_track(arena_b: &mut StringArenaBuilder, rt: &RemoteTrackInput) -> RemoteTrackRec {
    let ba = if !rt.album_artist.trim().is_empty() {
        rt.album_artist.trim()
    } else {
        rt.artist.trim()
    };
    let sa = make_sort_artist(ba);
    RemoteTrackRec {
        song_id: arena_b.intern(rt.song_id.trim()),
        path: arena_b.intern(rt.path.trim()),
        cover_id: arena_b.intern(rt.cover_id.trim()),
        server_path: arena_b.intern(rt.server_path.trim()),
        suffix: arena_b.intern(rt.suffix.trim()),
        title: arena_b.intern(rt.title.trim()),
        artist: arena_b.intern(rt.artist.trim()),
        album_artist: arena_b.intern(rt.album_artist.trim()),
        browse_artist: arena_b.intern(ba),
        sort_artist: arena_b.intern(&sa),
        album: arena_b.intern(rt.album.trim()),
        genre: arena_b.intern(rt.genre.trim()),
        size: rt.size,
        duration_ms: rt.duration_ms,
        sample_rate: rt.sample_rate,
        year: rt.year,
        track_num: rt.track_num,
        disc_num: rt.disc_num.max(1),
        bitrate_kbps: rt.bitrate_kbps,
        bit_depth: rt.bit_depth,
        category: rt.category.min((CAT_COUNT - 1) as u8),
    }
}

fn export_remote_track(arena: &StringArena, r: &RemoteTrackRec) -> RemoteTrackInput {
    RemoteTrackInput {
        song_id: arena.get(r.song_id).to_string(),
        path: arena.get(r.path).to_string(),
        cover_id: arena.get(r.cover_id).to_string(),
        server_path: arena.get(r.server_path).to_string(),
        suffix: arena.get(r.suffix).to_string(),
        bit_depth: r.bit_depth,
        category: r.category,
        size: r.size,
        title: arena.get(r.title).to_string(),
        artist: arena.get(r.artist).to_string(),
        album_artist: arena.get(r.album_artist).to_string(),
        album: arena.get(r.album).to_string(),
        genre: arena.get(r.genre).to_string(),
        year: r.year,
        track_num: r.track_num,
        disc_num: r.disc_num,
        duration_ms: r.duration_ms,
        bitrate_kbps: r.bitrate_kbps,
        sample_rate: r.sample_rate,
    }
}

fn write_remote_track_le(r: &RemoteTrackRec, buf: &mut Vec<u8>) {
    let before = buf.len();
    r.song_id.write_le(buf); // 6
    r.path.write_le(buf); // 12
    r.cover_id.write_le(buf); // 18
    r.server_path.write_le(buf); // 24
    r.suffix.write_le(buf); // 30
    r.title.write_le(buf); // 36
    r.artist.write_le(buf); // 42
    r.album_artist.write_le(buf); // 48
    r.browse_artist.write_le(buf); // 54
    r.sort_artist.write_le(buf); // 60
    r.album.write_le(buf); // 66
    r.genre.write_le(buf); // 72
    buf.extend_from_slice(&r.size.to_le_bytes()); // 80
    buf.extend_from_slice(&r.duration_ms.to_le_bytes()); // 84
    buf.extend_from_slice(&r.sample_rate.to_le_bytes()); // 88
    buf.extend_from_slice(&r.year.to_le_bytes()); // 90
    buf.extend_from_slice(&r.track_num.to_le_bytes()); // 92
    buf.extend_from_slice(&r.disc_num.to_le_bytes()); // 94
    buf.extend_from_slice(&r.bitrate_kbps.to_le_bytes()); // 96
    buf.push(r.bit_depth); // 97
    buf.push(r.category); // 98
    buf.extend_from_slice(&[0u8; 6]); // 104
    debug_assert_eq!(buf.len() - before, REMOTE_TRK_STRIDE);
}

fn read_remote_track_le(arena: &StringArena, s: &[u8]) -> Result<RemoteTrackRec, &'static str> {
    if s.len() < REMOTE_TRK_STRIDE {
        return Err("Truncated remote track");
    }
    let song_id = StrRef::read_le(&s[0..6]).unwrap();
    let path = StrRef::read_le(&s[6..12]).unwrap();
    let cover_id = StrRef::read_le(&s[12..18]).unwrap();
    let server_path = StrRef::read_le(&s[18..24]).unwrap();
    let suffix = StrRef::read_le(&s[24..30]).unwrap();
    let title = StrRef::read_le(&s[30..36]).unwrap();
    let artist = StrRef::read_le(&s[36..42]).unwrap();
    let album_artist = StrRef::read_le(&s[42..48]).unwrap();
    let browse_artist = StrRef::read_le(&s[48..54]).unwrap();
    let sort_artist = StrRef::read_le(&s[54..60]).unwrap();
    let album = StrRef::read_le(&s[60..66]).unwrap();
    let genre = StrRef::read_le(&s[66..72]).unwrap();

    for sr in [
        song_id,
        path,
        cover_id,
        server_path,
        suffix,
        title,
        artist,
        album_artist,
        browse_artist,
        sort_artist,
        album,
        genre,
    ] {
        if !arena.validate_ref(sr) {
            return Err("Out-of-bounds remote StrRef");
        }
    }

    Ok(RemoteTrackRec {
        song_id,
        path,
        cover_id,
        server_path,
        suffix,
        title,
        artist,
        album_artist,
        browse_artist,
        sort_artist,
        album,
        genre,
        size: u64::from_le_bytes(s[72..80].try_into().unwrap()),
        duration_ms: u32::from_le_bytes(s[80..84].try_into().unwrap()),
        sample_rate: u32::from_le_bytes(s[84..88].try_into().unwrap()),
        year: i16::from_le_bytes([s[88], s[89]]),
        track_num: u16::from_le_bytes([s[90], s[91]]),
        disc_num: u16::from_le_bytes([s[92], s[93]]),
        bitrate_kbps: u16::from_le_bytes([s[94], s[95]]),
        bit_depth: s[96],
        category: s[97].min((CAT_COUNT - 1) as u8),
    })
}

/// Rewrites `.m3u` / `.m3u8` files in `dir_path` (and optional `single_file`) using `path_map`.
pub fn rewrite_playlists_with_map(
    dir_path: Option<&Path>,
    single_file: Option<&Path>,
    path_map: &HashMap<String, String>,
) {
    if path_map.is_empty() {
        return;
    }
    let rewrite_one = |pl_path: &Path| {
        let Ok(content) = std::fs::read_to_string(pl_path) else {
            return;
        };
        let updated = rewrite_m3u8_paths(&content, |line| path_map.get(line).cloned());
        if updated != content {
            let _ = uipod_core::playlists::write_m3u8_atomic(pl_path, &updated);
        }
    };

    if let Some(sf) = single_file {
        if sf.exists() {
            rewrite_one(sf);
        }
    }
    if let Some(dp) = dir_path {
        if let Ok(rd) = std::fs::read_dir(dp) {
            for entry in rd.flatten() {
                let p = entry.path();
                if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
                    if ext.eq_ignore_ascii_case("m3u8") || ext.eq_ignore_ascii_case("m3u") {
                        rewrite_one(&p);
                    }
                }
            }
        }
    }
}

// ============================================================================
// 1. Pure-Rust Navidrome Catalog (`navidrome_v1.uipod`)
// ============================================================================

#[derive(Default)]
pub struct NavidromeCatalog {
    pub arena: StringArena,
    pub tracks: Vec<RemoteTrackRec>,
    by_path: HashMap<String, usize>,
    by_song_id: HashMap<String, usize>,
    staging: Option<(bool, Vec<RemoteTrackInput>)>, // (replace_all, rows)
}

impl NavidromeCatalog {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn from_inputs(inputs: Vec<RemoteTrackInput>) -> Self {
        let mut arena_b =
            StringArenaBuilder::with_capacity(inputs.len() * 48 + 1024, inputs.len() + 64);
        let mut seen_song_ids = HashSet::with_capacity(inputs.len());
        let mut seen_paths = HashSet::with_capacity(inputs.len());
        let mut tracks = Vec::with_capacity(inputs.len());

        for rt in inputs {
            if rt.song_id.is_empty() || rt.path.is_empty() {
                continue;
            }
            if !seen_song_ids.insert(rt.song_id.clone()) || !seen_paths.insert(rt.path.clone()) {
                continue;
            }
            tracks.push(pack_remote_track(&mut arena_b, &rt));
        }

        let mut cat = Self {
            arena: arena_b.finish(),
            tracks,
            by_path: HashMap::new(),
            by_song_id: HashMap::new(),
            staging: None,
        };
        cat.rebuild_lookup();
        cat
    }

    fn rebuild_lookup(&mut self) {
        self.by_path.clear();
        self.by_path.reserve(self.tracks.len());
        self.by_song_id.clear();
        self.by_song_id.reserve(self.tracks.len());
        for (i, t) in self.tracks.iter().enumerate() {
            let p = self.arena.get(t.path);
            if !p.is_empty() {
                self.by_path.insert(p.to_string(), i);
            }
            let sid = self.arena.get(t.song_id);
            if !sid.is_empty() {
                self.by_song_id.insert(sid.to_string(), i);
            }
        }
    }

    pub fn cleanup_legacy_sqlite(index_path: &Path) {
        if let Some(parent) = index_path.parent() {
            for n in [
                "navidrome.db",
                "navidrome.db-journal",
                "navidrome.db-wal",
                "navidrome.db.new",
            ] {
                let _ = std::fs::remove_file(parent.join(n));
            }
        }
        let _ = std::fs::remove_file("/tmp/uipod-navidrome.db");
    }

    pub fn save_atomic(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = std::fs::create_dir_all(parent);
            }
        }
        let mut buf = Vec::with_capacity(
            REMOTE_HEADER_LEN + self.tracks.len() * REMOTE_TRK_STRIDE + self.arena.byte_len(),
        );
        buf.resize(REMOTE_HEADER_LEN, 0);
        for t in &self.tracks {
            write_remote_track_le(t, &mut buf);
        }
        buf.extend_from_slice(self.arena.as_bytes());
        let crc = crc32fast::hash(&buf[REMOTE_HEADER_LEN..]);
        buf[0..4].copy_from_slice(&NAV_MAGIC);
        buf[4..6].copy_from_slice(&REMOTE_SCHEMA_VERSION.to_le_bytes());
        buf[8..12].copy_from_slice(&(self.tracks.len() as u32).to_le_bytes());
        buf[12..16].copy_from_slice(&(self.arena.byte_len() as u32).to_le_bytes());
        buf[24..28].copy_from_slice(&crc.to_le_bytes());

        let mut tmp = path.as_os_str().to_os_string();
        tmp.push(".tmp");
        let tmp_p = std::path::PathBuf::from(tmp);
        std::fs::write(&tmp_p, &buf)?;
        std::fs::rename(&tmp_p, path)
    }

    pub fn load_from_file(path: &Path) -> Result<Self, &'static str> {
        let meta = std::fs::metadata(path).map_err(|_| "Failed to stat navidrome catalog")?;
        if meta.len() < REMOTE_HEADER_LEN as u64 || meta.len() > 64 * 1024 * 1024 {
            return Err("Invalid navidrome catalog size");
        }
        let raw = std::fs::read(path).map_err(|_| "Failed to read navidrome catalog")?;
        if raw.len() < REMOTE_HEADER_LEN || raw[0..4] != NAV_MAGIC {
            return Err("Invalid navidrome magic");
        }
        let ver = u16::from_le_bytes([raw[4], raw[5]]);
        if ver != REMOTE_SCHEMA_VERSION {
            return Err("Unsupported navidrome schema");
        }
        let trk_cnt = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]) as usize;
        let arena_len = u32::from_le_bytes([raw[12], raw[13], raw[14], raw[15]]) as usize;
        let expected_crc = u32::from_le_bytes([raw[24], raw[25], raw[26], raw[27]]);

        let trks_bytes = trk_cnt
            .checked_mul(REMOTE_TRK_STRIDE)
            .ok_or("Nav track overflow")?;
        let total = REMOTE_HEADER_LEN
            .checked_add(trks_bytes)
            .and_then(|v| v.checked_add(arena_len))
            .ok_or("Nav size overflow")?;
        if raw.len() != total {
            return Err("Nav file length mismatch");
        }
        if crc32fast::hash(&raw[REMOTE_HEADER_LEN..]) != expected_crc {
            return Err("Nav CRC32 mismatch");
        }

        let arena_off = REMOTE_HEADER_LEN + trks_bytes;
        let arena = StringArena::from_utf8_bytes(raw[arena_off..].to_vec())?;
        let mut tracks = Vec::with_capacity(trk_cnt);
        let mut cur = REMOTE_HEADER_LEN;
        for _ in 0..trk_cnt {
            tracks.push(read_remote_track_le(
                &arena,
                &raw[cur..cur + REMOTE_TRK_STRIDE],
            )?);
            cur += REMOTE_TRK_STRIDE;
        }
        let mut out = Self {
            arena,
            tracks,
            by_path: HashMap::new(),
            by_song_id: HashMap::new(),
            staging: None,
        };
        out.rebuild_lookup();
        Ok(out)
    }

    pub fn lookup_by_path(&self, path: &str) -> Option<&RemoteTrackRec> {
        let &idx = self.by_path.get(path)?;
        self.tracks.get(idx)
    }

    pub fn lookup_by_song_id(&self, song_id: &str) -> Option<&RemoteTrackRec> {
        let &idx = self.by_song_id.get(song_id)?;
        self.tracks.get(idx)
    }

    pub fn begin_sync(&mut self, replace_all: bool) {
        self.staging = Some((replace_all, Vec::new()));
    }

    pub fn stage_song(&mut self, song: RemoteTrackInput) {
        if let Some((_, ref mut list)) = self.staging {
            list.push(song);
        }
    }

    /// Commits staged sync rows. Returns `true` if the catalog changed.
    pub fn commit_sync(&mut self) -> bool {
        let Some((replace_all, staged)) = self.staging.take() else {
            return false;
        };
        if replace_all {
            *self = Self::from_inputs(staged);
            true
        } else {
            if staged.is_empty() {
                return false;
            }
            let before_len = self.tracks.len();
            let mut combined: Vec<RemoteTrackInput> = self
                .tracks
                .iter()
                .map(|r| export_remote_track(&self.arena, r))
                .collect();
            let existing_ids: HashSet<String> = combined.iter().map(|t| t.song_id.clone()).collect();
            let existing_paths: HashSet<String> = combined.iter().map(|t| t.path.clone()).collect();
            for s in staged {
                if !existing_ids.contains(&s.song_id) && !existing_paths.contains(&s.path) {
                    combined.push(s);
                }
            }
            if combined.len() == before_len {
                return false;
            }
            *self = Self::from_inputs(combined);
            true
        }
    }

    pub fn rollback_sync(&mut self) {
        self.staging = None;
    }

    /// Repaths every track using `mapper(song_id, server_path, browse_artist, album, track_num, title, suffix, old_path, &used_paths) -> Option<String>`,
    /// returning the `old_path -> new_path` map for `.m3u8` playlist updating.
    pub fn repath_all<F>(&mut self, mut mapper: F) -> HashMap<String, String>
    where
        F: FnMut(
            &str,
            &str,
            &str,
            &str,
            u16,
            &str,
            &str,
            &str,
            &HashSet<String>,
        ) -> Option<String>,
    {
        let mut path_map = HashMap::new();
        let mut used_new = HashSet::with_capacity(self.tracks.len());
        let mut updated_inputs = Vec::with_capacity(self.tracks.len());

        for r in &self.tracks {
            let mut inp = export_remote_track(&self.arena, r);
            let ba = self.arena.get(r.browse_artist);
            if let Some(new_p) = mapper(
                &inp.song_id,
                &inp.server_path,
                ba,
                &inp.album,
                inp.track_num,
                &inp.title,
                &inp.suffix,
                &inp.path,
                &used_new,
            ) {
                if !new_p.is_empty() {
                    if new_p != inp.path {
                        path_map.insert(inp.path.clone(), new_p.clone());
                    }
                    used_new.insert(new_p.clone());
                    inp.path = new_p;
                }
            } else {
                used_new.insert(inp.path.clone());
            }
            updated_inputs.push(inp);
        }

        if !path_map.is_empty() {
            *self = Self::from_inputs(updated_inputs);
        }
        path_map
    }
}

// ============================================================================
// 2. Pure-Rust Jellyfin Catalog (`jellyfin_v1.uipod`: Views + Videos + Audio)
// ============================================================================

#[derive(Debug, Clone, Default)]
pub struct JfViewInput {
    pub id: String,
    pub name: String,
    pub collection_type: String,
    pub view_kind: u8,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct JfViewRec {
    pub id: StrRef,
    pub name: StrRef,
    pub collection_type: StrRef,
    pub view_kind: u8,
}

#[derive(Debug, Clone, Default)]
pub struct JfVideoInput {
    pub id: String,
    pub view_id: String,
    pub item_type: u8,
    pub played: u8,
    pub name: String,
    pub series_id: String,
    pub series_name: String,
    pub season_id: String,
    pub season_name: String,
    pub season_number: i32,
    pub episode_number: i32,
    pub year: i16,
    pub duration_ms: u32,
    pub resume_ms: u32,
    pub media_source_id: String,
    pub container: String,
    pub video_codec: String,
    pub audio_codec: String,
    pub width: u16,
    pub height: u16,
    pub ratio_num: u16,
    pub ratio_den: u16,
    pub bit_depth: u8,
    pub bitrate: u32,
    pub chapters_csv: String,
    pub local_path: String,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct JfVideoRec {
    pub id: StrRef,
    pub view_id: StrRef,
    pub name: StrRef,
    pub series_id: StrRef,
    pub series_name: StrRef,
    pub season_id: StrRef,
    pub season_name: StrRef,
    pub media_source_id: StrRef,
    pub container: StrRef,
    pub video_codec: StrRef,
    pub audio_codec: StrRef,
    pub chapters_csv: StrRef,
    pub local_path: StrRef,
    pub season_number: i32,
    pub episode_number: i32,
    pub duration_ms: u32,
    pub resume_ms: u32,
    pub bitrate: u32,
    pub year: i16,
    pub width: u16,
    pub height: u16,
    pub ratio_num: u16,
    pub ratio_den: u16,
    pub item_type: u8,
    pub played: u8,
    pub bit_depth: u8,
}

#[derive(Default)]
struct JfStaging {
    views: Vec<JfViewInput>,
    videos: Vec<JfVideoInput>,
    tracks: Vec<RemoteTrackInput>,
}

#[derive(Default)]
pub struct JellyfinCatalog {
    pub arena: StringArena,
    pub views: Vec<JfViewRec>,
    pub videos: Vec<JfVideoRec>,
    pub tracks: Vec<RemoteTrackRec>,
    track_by_path: HashMap<String, usize>,
    track_by_song_id: HashMap<String, usize>,
    video_by_id: HashMap<String, usize>,
    staging: Option<JfStaging>,
}

impl JellyfinCatalog {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn from_parts(
        view_in: Vec<JfViewInput>,
        video_in: Vec<JfVideoInput>,
        track_in: Vec<RemoteTrackInput>,
    ) -> Self {
        let est_str = view_in.len() * 3 + video_in.len() * 6 + track_in.len() * 6 + 64;
        let mut arena_b = StringArenaBuilder::with_capacity(est_str * 16, est_str);

        let mut seen_views = HashSet::new();
        let mut views = Vec::with_capacity(view_in.len());
        for v in view_in {
            if v.id.is_empty() || !seen_views.insert(v.id.clone()) {
                continue;
            }
            views.push(JfViewRec {
                id: arena_b.intern(v.id.trim()),
                name: arena_b.intern(v.name.trim()),
                collection_type: arena_b.intern(v.collection_type.trim()),
                view_kind: v.view_kind,
            });
        }

        let mut seen_vids = HashSet::new();
        let mut videos = Vec::with_capacity(video_in.len());
        for it in video_in {
            if it.id.is_empty() || it.view_id.is_empty() {
                continue;
            }
            if !seen_vids.insert((it.view_id.clone(), it.id.clone())) {
                continue;
            }
            videos.push(JfVideoRec {
                id: arena_b.intern(it.id.trim()),
                view_id: arena_b.intern(it.view_id.trim()),
                name: arena_b.intern(it.name.trim()),
                series_id: arena_b.intern(it.series_id.trim()),
                series_name: arena_b.intern(it.series_name.trim()),
                season_id: arena_b.intern(it.season_id.trim()),
                season_name: arena_b.intern(it.season_name.trim()),
                media_source_id: arena_b.intern(it.media_source_id.trim()),
                container: arena_b.intern(it.container.trim()),
                video_codec: arena_b.intern(it.video_codec.trim()),
                audio_codec: arena_b.intern(it.audio_codec.trim()),
                chapters_csv: arena_b.intern(it.chapters_csv.trim()),
                local_path: arena_b.intern(it.local_path.trim()),
                season_number: it.season_number,
                episode_number: it.episode_number,
                duration_ms: it.duration_ms,
                resume_ms: it.resume_ms,
                bitrate: it.bitrate,
                year: it.year,
                width: it.width,
                height: it.height,
                ratio_num: it.ratio_num,
                ratio_den: it.ratio_den,
                item_type: it.item_type,
                played: it.played,
                bit_depth: it.bit_depth,
            });
        }

        let mut seen_song_ids = HashSet::new();
        let mut seen_paths = HashSet::new();
        let mut tracks = Vec::with_capacity(track_in.len());
        for rt in track_in {
            if rt.song_id.is_empty() || rt.path.is_empty() {
                continue;
            }
            if !seen_song_ids.insert(rt.song_id.clone()) || !seen_paths.insert(rt.path.clone()) {
                continue;
            }
            tracks.push(pack_remote_track(&mut arena_b, &rt));
        }

        let mut cat = Self {
            arena: arena_b.finish(),
            views,
            videos,
            tracks,
            track_by_path: HashMap::new(),
            track_by_song_id: HashMap::new(),
            video_by_id: HashMap::new(),
            staging: None,
        };
        cat.rebuild_lookups();
        cat
    }

    fn rebuild_lookups(&mut self) {
        self.track_by_path.clear();
        self.track_by_song_id.clear();
        for (i, t) in self.tracks.iter().enumerate() {
            let p = self.arena.get(t.path);
            if !p.is_empty() {
                self.track_by_path.insert(p.to_string(), i);
            }
            let sid = self.arena.get(t.song_id);
            if !sid.is_empty() {
                self.track_by_song_id.insert(sid.to_string(), i);
            }
        }
        self.video_by_id.clear();
        for (i, v) in self.videos.iter().enumerate() {
            let id = self.arena.get(v.id);
            if !id.is_empty() {
                self.video_by_id.entry(id.to_string()).or_insert(i);
            }
        }
    }

    pub fn cleanup_legacy_sqlite(index_path: &Path) {
        if let Some(parent) = index_path.parent() {
            for n in [
                "jellyfin.db",
                "jellyfin.db-journal",
                "jellyfin.db-wal",
                "jellyfin.db.new",
            ] {
                let _ = std::fs::remove_file(parent.join(n));
            }
        }
        let _ = std::fs::remove_file("/tmp/uipod-jellyfin.db");
    }

    pub fn save_atomic(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = std::fs::create_dir_all(parent);
            }
        }
        let cap = REMOTE_HEADER_LEN
            + self.views.len() * JF_VIEW_STRIDE
            + self.videos.len() * JF_VIDEO_STRIDE
            + self.tracks.len() * REMOTE_TRK_STRIDE
            + self.arena.byte_len();
        let mut buf = Vec::with_capacity(cap);
        buf.resize(REMOTE_HEADER_LEN, 0);

        for v in &self.views {
            let b0 = buf.len();
            v.id.write_le(&mut buf); // 6
            v.name.write_le(&mut buf); // 12
            v.collection_type.write_le(&mut buf); // 18
            buf.push(v.view_kind); // 19
            buf.push(0); // 20
            debug_assert_eq!(buf.len() - b0, JF_VIEW_STRIDE);
        }

        for it in &self.videos {
            let b0 = buf.len();
            it.id.write_le(&mut buf); // 6
            it.view_id.write_le(&mut buf); // 12
            it.name.write_le(&mut buf); // 18
            it.series_id.write_le(&mut buf); // 24
            it.series_name.write_le(&mut buf); // 30
            it.season_id.write_le(&mut buf); // 36
            it.season_name.write_le(&mut buf); // 42
            it.media_source_id.write_le(&mut buf); // 48
            it.container.write_le(&mut buf); // 54
            it.video_codec.write_le(&mut buf); // 60
            it.audio_codec.write_le(&mut buf); // 66
            it.chapters_csv.write_le(&mut buf); // 72
            it.local_path.write_le(&mut buf); // 78
            buf.extend_from_slice(&0u16.to_le_bytes()); // 80
            buf.extend_from_slice(&it.season_number.to_le_bytes()); // 84
            buf.extend_from_slice(&it.episode_number.to_le_bytes()); // 88
            buf.extend_from_slice(&it.duration_ms.to_le_bytes()); // 92
            buf.extend_from_slice(&it.resume_ms.to_le_bytes()); // 96
            buf.extend_from_slice(&it.bitrate.to_le_bytes()); // 100
            buf.extend_from_slice(&it.year.to_le_bytes()); // 102
            buf.extend_from_slice(&it.width.to_le_bytes()); // 104
            buf.extend_from_slice(&it.height.to_le_bytes()); // 106
            buf.extend_from_slice(&it.ratio_num.to_le_bytes()); // 108
            buf.extend_from_slice(&it.ratio_den.to_le_bytes()); // 110
            buf.push(it.item_type); // 111
            buf.push(it.played); // 112
            buf.push(it.bit_depth); // 113
            buf.extend_from_slice(&[0u8; 11]); // 124
            debug_assert_eq!(buf.len() - b0, JF_VIDEO_STRIDE);
        }

        for t in &self.tracks {
            write_remote_track_le(t, &mut buf);
        }

        buf.extend_from_slice(self.arena.as_bytes());
        let crc = crc32fast::hash(&buf[REMOTE_HEADER_LEN..]);
        buf[0..4].copy_from_slice(&JF_MAGIC);
        buf[4..6].copy_from_slice(&REMOTE_SCHEMA_VERSION.to_le_bytes());
        buf[8..12].copy_from_slice(&(self.views.len() as u32).to_le_bytes());
        buf[12..16].copy_from_slice(&(self.videos.len() as u32).to_le_bytes());
        buf[16..20].copy_from_slice(&(self.tracks.len() as u32).to_le_bytes());
        buf[20..24].copy_from_slice(&(self.arena.byte_len() as u32).to_le_bytes());
        buf[24..28].copy_from_slice(&crc.to_le_bytes());

        let mut tmp = path.as_os_str().to_os_string();
        tmp.push(".tmp");
        let tmp_p = std::path::PathBuf::from(tmp);
        std::fs::write(&tmp_p, &buf)?;
        std::fs::rename(&tmp_p, path)
    }

    pub fn load_from_file(path: &Path) -> Result<Self, &'static str> {
        let meta = std::fs::metadata(path).map_err(|_| "Failed to stat jellyfin catalog")?;
        if meta.len() < REMOTE_HEADER_LEN as u64 || meta.len() > 64 * 1024 * 1024 {
            return Err("Invalid jellyfin catalog size");
        }
        let raw = std::fs::read(path).map_err(|_| "Failed to read jellyfin catalog")?;
        if raw.len() < REMOTE_HEADER_LEN || raw[0..4] != JF_MAGIC {
            return Err("Invalid jellyfin magic");
        }
        let ver = u16::from_le_bytes([raw[4], raw[5]]);
        if ver != REMOTE_SCHEMA_VERSION {
            return Err("Unsupported jellyfin schema");
        }
        let view_cnt = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]) as usize;
        let vid_cnt = u32::from_le_bytes([raw[12], raw[13], raw[14], raw[15]]) as usize;
        let trk_cnt = u32::from_le_bytes([raw[16], raw[17], raw[18], raw[19]]) as usize;
        let arena_len = u32::from_le_bytes([raw[20], raw[21], raw[22], raw[23]]) as usize;
        let expected_crc = u32::from_le_bytes([raw[24], raw[25], raw[26], raw[27]]);

        let views_b = view_cnt.checked_mul(JF_VIEW_STRIDE).ok_or("JF view overflow")?;
        let vids_b = vid_cnt.checked_mul(JF_VIDEO_STRIDE).ok_or("JF vid overflow")?;
        let trks_b = trk_cnt
            .checked_mul(REMOTE_TRK_STRIDE)
            .ok_or("JF trk overflow")?;
        let total = REMOTE_HEADER_LEN
            .checked_add(views_b)
            .and_then(|v| v.checked_add(vids_b))
            .and_then(|v| v.checked_add(trks_b))
            .and_then(|v| v.checked_add(arena_len))
            .ok_or("JF size overflow")?;
        if raw.len() != total {
            return Err("JF length mismatch");
        }
        if crc32fast::hash(&raw[REMOTE_HEADER_LEN..]) != expected_crc {
            return Err("JF CRC32 mismatch");
        }

        let arena_off = REMOTE_HEADER_LEN + views_b + vids_b + trks_b;
        let arena = StringArena::from_utf8_bytes(raw[arena_off..].to_vec())?;

        let mut cur = REMOTE_HEADER_LEN;
        let mut views = Vec::with_capacity(view_cnt);
        for _ in 0..view_cnt {
            let s = &raw[cur..cur + JF_VIEW_STRIDE];
            let id = StrRef::read_le(&s[0..6]).unwrap();
            let name = StrRef::read_le(&s[6..12]).unwrap();
            let collection_type = StrRef::read_le(&s[12..18]).unwrap();
            if !arena.validate_ref(id)
                || !arena.validate_ref(name)
                || !arena.validate_ref(collection_type)
            {
                return Err("Bad JF view StrRef");
            }
            views.push(JfViewRec {
                id,
                name,
                collection_type,
                view_kind: s[18],
            });
            cur += JF_VIEW_STRIDE;
        }

        let mut videos = Vec::with_capacity(vid_cnt);
        for _ in 0..vid_cnt {
            let s = &raw[cur..cur + JF_VIDEO_STRIDE];
            let id = StrRef::read_le(&s[0..6]).unwrap();
            let view_id = StrRef::read_le(&s[6..12]).unwrap();
            let name = StrRef::read_le(&s[12..18]).unwrap();
            let series_id = StrRef::read_le(&s[18..24]).unwrap();
            let series_name = StrRef::read_le(&s[24..30]).unwrap();
            let season_id = StrRef::read_le(&s[30..36]).unwrap();
            let season_name = StrRef::read_le(&s[36..42]).unwrap();
            let media_source_id = StrRef::read_le(&s[42..48]).unwrap();
            let container = StrRef::read_le(&s[48..54]).unwrap();
            let video_codec = StrRef::read_le(&s[54..60]).unwrap();
            let audio_codec = StrRef::read_le(&s[60..66]).unwrap();
            let chapters_csv = StrRef::read_le(&s[66..72]).unwrap();
            let local_path = StrRef::read_le(&s[72..78]).unwrap();

            for sr in [
                id,
                view_id,
                name,
                series_id,
                series_name,
                season_id,
                season_name,
                media_source_id,
                container,
                video_codec,
                audio_codec,
                chapters_csv,
                local_path,
            ] {
                if !arena.validate_ref(sr) {
                    return Err("Bad JF video StrRef");
                }
            }

            videos.push(JfVideoRec {
                id,
                view_id,
                name,
                series_id,
                series_name,
                season_id,
                season_name,
                media_source_id,
                container,
                video_codec,
                audio_codec,
                chapters_csv,
                local_path,
                season_number: i32::from_le_bytes(s[80..84].try_into().unwrap()),
                episode_number: i32::from_le_bytes(s[84..88].try_into().unwrap()),
                duration_ms: u32::from_le_bytes(s[88..92].try_into().unwrap()),
                resume_ms: u32::from_le_bytes(s[92..96].try_into().unwrap()),
                bitrate: u32::from_le_bytes(s[96..100].try_into().unwrap()),
                year: i16::from_le_bytes([s[100], s[101]]),
                width: u16::from_le_bytes([s[102], s[103]]),
                height: u16::from_le_bytes([s[104], s[105]]),
                ratio_num: u16::from_le_bytes([s[106], s[107]]),
                ratio_den: u16::from_le_bytes([s[108], s[109]]),
                item_type: s[110],
                played: s[111],
                bit_depth: s[112],
            });
            cur += JF_VIDEO_STRIDE;
        }

        let mut tracks = Vec::with_capacity(trk_cnt);
        for _ in 0..trk_cnt {
            tracks.push(read_remote_track_le(
                &arena,
                &raw[cur..cur + REMOTE_TRK_STRIDE],
            )?);
            cur += REMOTE_TRK_STRIDE;
        }

        let mut cat = Self {
            arena,
            views,
            videos,
            tracks,
            track_by_path: HashMap::new(),
            track_by_song_id: HashMap::new(),
            video_by_id: HashMap::new(),
            staging: None,
        };
        cat.rebuild_lookups();
        Ok(cat)
    }

    pub fn has_tracks(&self) -> bool {
        !self.tracks.is_empty()
    }

    pub fn has_media(&self) -> bool {
        !self.views.is_empty() || !self.tracks.is_empty()
    }

    pub fn lookup_track_by_path(&self, path: &str) -> Option<&RemoteTrackRec> {
        let &idx = self.track_by_path.get(path)?;
        self.tracks.get(idx)
    }

    pub fn lookup_track_by_song_id(&self, song_id: &str) -> Option<&RemoteTrackRec> {
        let &idx = self.track_by_song_id.get(song_id)?;
        self.tracks.get(idx)
    }

    pub fn lookup_video_by_id(&self, item_id: &str) -> Option<&JfVideoRec> {
        let &idx = self.video_by_id.get(item_id)?;
        self.videos.get(idx)
    }

    pub fn update_video_resume_ms(&mut self, item_id: &str, resume_ms: u32) {
        let target = item_id.trim();
        for v in &mut self.videos {
            if self.arena.get(v.id) == target {
                v.resume_ms = resume_ms;
            }
        }
    }

    pub fn begin_sync(&mut self) {
        self.staging = Some(JfStaging::default());
    }

    pub fn stage_view(&mut self, v: JfViewInput) {
        if let Some(ref mut s) = self.staging {
            s.views.push(v);
        }
    }

    pub fn stage_video(&mut self, v: JfVideoInput) {
        if let Some(ref mut s) = self.staging {
            s.videos.push(v);
        }
    }

    pub fn stage_song(&mut self, t: RemoteTrackInput) {
        if let Some(ref mut s) = self.staging {
            s.tracks.push(t);
        }
    }

    pub fn commit_sync(&mut self) {
        if let Some(s) = self.staging.take() {
            *self = Self::from_parts(s.views, s.videos, s.tracks);
        }
    }

    pub fn rollback_sync(&mut self) {
        self.staging = None;
    }

    fn export_all(&self) -> (Vec<JfViewInput>, Vec<JfVideoInput>, Vec<RemoteTrackInput>) {
        let a = &self.arena;
        let views = self
            .views
            .iter()
            .map(|v| JfViewInput {
                id: a.get(v.id).to_string(),
                name: a.get(v.name).to_string(),
                collection_type: a.get(v.collection_type).to_string(),
                view_kind: v.view_kind,
            })
            .collect();
        let vids = self
            .videos
            .iter()
            .map(|it| JfVideoInput {
                id: a.get(it.id).to_string(),
                view_id: a.get(it.view_id).to_string(),
                item_type: it.item_type,
                played: it.played,
                name: a.get(it.name).to_string(),
                series_id: a.get(it.series_id).to_string(),
                series_name: a.get(it.series_name).to_string(),
                season_id: a.get(it.season_id).to_string(),
                season_name: a.get(it.season_name).to_string(),
                season_number: it.season_number,
                episode_number: it.episode_number,
                year: it.year,
                duration_ms: it.duration_ms,
                resume_ms: it.resume_ms,
                media_source_id: a.get(it.media_source_id).to_string(),
                container: a.get(it.container).to_string(),
                video_codec: a.get(it.video_codec).to_string(),
                audio_codec: a.get(it.audio_codec).to_string(),
                width: it.width,
                height: it.height,
                ratio_num: it.ratio_num,
                ratio_den: it.ratio_den,
                bit_depth: it.bit_depth,
                bitrate: it.bitrate,
                chapters_csv: a.get(it.chapters_csv).to_string(),
                local_path: a.get(it.local_path).to_string(),
            })
            .collect();
        let trks = self
            .tracks
            .iter()
            .map(|r| export_remote_track(a, r))
            .collect();
        (views, vids, trks)
    }

    pub fn repath_audio_for_quality(&mut self, new_quality: u8) -> HashMap<String, String> {
        let (views, vids, mut trks) = self.export_all();
        let mut path_map = HashMap::new();
        for t in &mut trks {
            let new_p = swap_jf_audio_suffix(&t.path, &t.suffix, new_quality);
            if new_p != t.path {
                path_map.insert(t.path.clone(), new_p.clone());
                t.path = new_p;
            }
        }
        if !path_map.is_empty() {
            *self = Self::from_parts(views, vids, trks);
        }
        path_map
    }

    pub fn repath_roots(
        &mut self,
        old_vroot: &str,
        new_vroot: &str,
        old_aroot: &str,
        new_aroot: &str,
    ) -> (bool, HashMap<String, String>) {
        let v_diff = !old_vroot.is_empty() && !new_vroot.is_empty() && old_vroot != new_vroot;
        let a_diff = !old_aroot.is_empty() && !new_aroot.is_empty() && old_aroot != new_aroot;
        if !v_diff && !a_diff {
            return (false, HashMap::new());
        }
        let (views, mut vids, mut trks) = self.export_all();
        let mut any_updated = false;
        let mut audio_map = HashMap::new();

        if a_diff {
            let op = old_aroot.trim_end_matches('/');
            let np = new_aroot.trim_end_matches('/');
            let pref = format!("{op}/");
            for t in &mut trks {
                if t.path == op {
                    let mapped = np.to_string();
                    audio_map.insert(t.path.clone(), mapped.clone());
                    t.path = mapped;
                    any_updated = true;
                } else if t.path.starts_with(&pref) {
                    let mapped = format!("{np}{}", &t.path[op.len()..]);
                    audio_map.insert(t.path.clone(), mapped.clone());
                    t.path = mapped;
                    any_updated = true;
                }
            }
        }

        if v_diff {
            let op = old_vroot.trim_end_matches('/');
            let np = new_vroot.trim_end_matches('/');
            let pref = format!("{op}/");
            for v in &mut vids {
                if v.local_path == op {
                    v.local_path = np.to_string();
                    any_updated = true;
                } else if v.local_path.starts_with(&pref) {
                    v.local_path = format!("{np}{}", &v.local_path[op.len()..]);
                    any_updated = true;
                }
            }
        }

        if any_updated {
            *self = Self::from_parts(views, vids, trks);
        }
        (any_updated, audio_map)
    }
}

fn swap_jf_audio_suffix(old_path: &str, orig_suffix: &str, new_quality: u8) -> String {
    let (dir_prefix, fname) = match old_path.rfind('/') {
        Some(idx) => (
            old_path.get(..=idx).unwrap_or(""),
            old_path.get(idx + 1..).unwrap_or(old_path),
        ),
        None => ("", old_path),
    };
    let fb = fname.as_bytes();
    let stem = if fb.len() >= 9
        && (fb[fb.len() - 9..].eq_ignore_ascii_case(b".320k.mp3")
            || fb[fb.len() - 9..].eq_ignore_ascii_case(b".192k.mp3"))
    {
        fname.get(..fname.len() - 9).unwrap_or(fname)
    } else if let Some(dot) = fname.rfind('.') {
        if dot > 0 {
            fname.get(..dot).unwrap_or(fname)
        } else {
            fname
        }
    } else {
        fname
    };

    let new_suf = if new_quality == 1 {
        ".320k.mp3".to_string()
    } else if new_quality == 2 {
        ".192k.mp3".to_string()
    } else {
        let clean_ext: String = orig_suffix
            .trim_start_matches('.')
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .take(8)
            .map(|c| c.to_ascii_lowercase())
            .collect();
        format!(".{}", if clean_ext.is_empty() { "mp3" } else { &clean_ext })
    };
    format!("{dir_prefix}{stem}{new_suf}")
}

// ============================================================================
// 3. Unified Deduplicated `MergedCatalogView` (Local + Navidrome + Jellyfin)
// ============================================================================

#[derive(Debug, Clone)]
pub struct MergedTrack {
    pub path: String,
    pub category: u8,
    pub title: String,
    pub artist: String,
    pub browse_artist: String,
    pub sort_artist: String,
    pub album: String,
    pub genre: String,
    pub year: i16,
    pub track_num: u16,
    pub disc_num: u16,
    pub duration_ms: u32,
}

#[derive(Default)]
pub struct MergedCatalogView {
    pub local_gen: u32,
    pub remote_gen: u32,
    pub offline_mode: bool,
    pub tracks: Vec<MergedTrack>,
    by_path: HashMap<String, usize>,
}

fn norm_dedup_token(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut in_ws = false;
    for ch in src.trim().chars() {
        if ch.is_whitespace() || (ch as u32) <= 0x20 {
            in_ws = true;
            continue;
        }
        if in_ws && !out.is_empty() {
            out.push(' ');
            in_ws = false;
        }
        for lc in ch.to_lowercase() {
            out.push(lc);
        }
    }
    out
}

fn build_dedup_key(
    category: u8,
    path: &str,
    browse_artist: &str,
    album: &str,
    disc_num: u16,
    track_num: u16,
    title: &str,
    subtrack_index: i16,
) -> String {
    let n_title = norm_dedup_token(title);
    if category != CAT_MUSIC || n_title.is_empty() {
        return format!("p:{path}");
    }
    let n_artist = norm_dedup_token(browse_artist);
    let n_album = norm_dedup_token(album);
    let ndisc = disc_num.max(1);
    if subtrack_index >= 0 {
        format!("m:{n_artist}\x1f{n_album}\x1f{ndisc}\x1f{track_num}\x1f{n_title}\x1fsub:{subtrack_index}")
    } else {
        format!("m:{n_artist}\x1f{n_album}\x1f{ndisc}\x1f{track_num}\x1f{n_title}")
    }
}

fn base_file_exists_nonempty(uri: &str) -> bool {
    let base = uipod_nsf::SubtrackUri::parse(uri).file_path;
    std::fs::metadata(base).is_ok_and(|m| m.is_file() && m.len() > 0)
}

impl MergedCatalogView {
    pub fn build(
        local: &LibraryIndex,
        nav: &NavidromeCatalog,
        jf: &JellyfinCatalog,
        offline_mode: bool,
        local_gen: u32,
        remote_gen: u32,
    ) -> Self {
        let cap = local.tracks.len() + nav.tracks.len() + jf.tracks.len();
        let mut tracks = Vec::with_capacity(cap);
        let mut seen_paths = HashSet::with_capacity(cap);
        let mut seen_keys = HashSet::with_capacity(cap);

        // 1) Local SD tracks first (prefer local files over remote streams)
        for t in &local.tracks {
            if t.track_kind != 0 {
                continue;
            }
            let path = local.arena.get(t.uri_path);
            if path.is_empty() {
                continue;
            }
            let title = local.arena.get(t.title);
            let artist = local.arena.get(t.artist);
            let ba = local.arena.get(t.browse_artist());
            let sa = make_sort_artist(ba);
            let album = local.arena.get(t.album);
            let genre = local.arena.get(t.genre);

            let dkey = build_dedup_key(
                t.category,
                path,
                ba,
                album,
                t.disc_num as u16,
                t.track_num,
                title,
                t.subtrack_index,
            );
            if seen_paths.contains(path) || seen_keys.contains(&(t.category, dkey.clone())) {
                continue;
            }
            seen_paths.insert(path.to_string());
            seen_keys.insert((t.category, dkey));
            tracks.push(MergedTrack {
                path: path.to_string(),
                category: t.category,
                title: title.to_string(),
                artist: artist.to_string(),
                browse_artist: ba.to_string(),
                sort_artist: sa,
                album: album.to_string(),
                genre: genre.to_string(),
                year: t.year,
                track_num: t.track_num,
                disc_num: t.disc_num as u16,
                duration_ms: t.duration_ms,
            });
        }

        // 2) Navidrome + 3) Jellyfin
        for (arena, list) in [(&nav.arena, &nav.tracks), (&jf.arena, &jf.tracks)] {
            for r in list {
                let path = arena.get(r.path);
                if path.is_empty() {
                    continue;
                }
                if offline_mode && !base_file_exists_nonempty(path) {
                    continue;
                }
                let title = arena.get(r.title);
                let artist = arena.get(r.artist);
                let ba = arena.get(r.browse_artist);
                let sa = arena.get(r.sort_artist);
                let album = arena.get(r.album);
                let genre = arena.get(r.genre);
                let dkey = build_dedup_key(
                    r.category,
                    path,
                    ba,
                    album,
                    r.disc_num,
                    r.track_num,
                    title,
                    -1,
                );
                if seen_paths.contains(path) || seen_keys.contains(&(r.category, dkey.clone())) {
                    continue;
                }
                seen_paths.insert(path.to_string());
                seen_keys.insert((r.category, dkey));
                tracks.push(MergedTrack {
                    path: path.to_string(),
                    category: r.category,
                    title: title.to_string(),
                    artist: artist.to_string(),
                    browse_artist: ba.to_string(),
                    sort_artist: sa.to_string(),
                    album: album.to_string(),
                    genre: genre.to_string(),
                    year: r.year,
                    track_num: r.track_num,
                    disc_num: r.disc_num,
                    duration_ms: r.duration_ms,
                });
            }
        }

        let mut by_path = HashMap::with_capacity(tracks.len());
        for (idx, trk) in tracks.iter().enumerate() {
            by_path.insert(trk.path.clone(), idx);
        }

        Self {
            local_gen,
            remote_gen,
            offline_mode,
            tracks,
            by_path,
        }
    }

    #[inline]
    pub fn lookup_by_path(&self, path: &str) -> Option<&MergedTrack> {
        let &idx = self.by_path.get(path)?;
        self.tracks.get(idx)
    }

    pub fn music_paths_shuffled_sample(&self, max_limit: usize, seed: u64) -> Vec<&str> {
        let mut indices: Vec<usize> = self
            .tracks
            .iter()
            .enumerate()
            .filter_map(|(i, t)| (t.category == CAT_MUSIC).then_some(i))
            .collect();
        if indices.is_empty() || max_limit == 0 {
            return Vec::new();
        }
        if indices.len() > max_limit {
            let mut rng = splitmix64_seed(seed);
            let n = indices.len();
            for i in 0..max_limit {
                let j = i + (splitmix64_next(&mut rng) as usize % (n - i));
                indices.swap(i, j);
            }
            indices.truncate(max_limit);
        }
        indices.sort_by(|&a, &b| {
            let ta = &self.tracks[a];
            let tb = &self.tracks[b];
            ta.title
                .cmp(&tb.title)
                .then_with(|| ta.path.cmp(&tb.path))
        });
        indices.into_iter().map(|i| self.tracks[i].path.as_str()).collect()
    }

    pub fn artists(&self, category: u8) -> Vec<(&str, i32)> {
        let mut groups: HashMap<&str, (&str, i32)> = HashMap::new();
        for t in &self.tracks {
            if t.category != category {
                continue;
            }
            let e = groups
                .entry(t.sort_artist.as_str())
                .or_insert((t.browse_artist.as_str(), 0));
            if e.0.is_empty() && !t.browse_artist.is_empty() {
                e.0 = t.browse_artist.as_str();
            }
            e.1 += 1;
        }
        let mut sorted: Vec<(&str, (&str, i32))> = groups.into_iter().collect();
        sorted.sort_by(|(sa_a, _), (sa_b, _)| cmp_natural_nocase(sa_a, sa_b));
        sorted.into_iter().map(|(_, v)| v).collect()
    }

    pub fn albums(&self, category: u8, browse_artist: Option<&str>) -> Vec<(&str, i32)> {
        let mut groups: HashMap<&str, i16> = HashMap::new();
        for t in &self.tracks {
            if t.category != category {
                continue;
            }
            if let Some(ba) = browse_artist {
                if t.browse_artist != ba {
                    continue;
                }
            }
            let e = groups.entry(t.album.as_str()).or_insert(0);
            if t.year > *e {
                *e = t.year;
            }
        }
        let mut out: Vec<(&str, i32)> = groups
            .into_iter()
            .map(|(alb, yr)| (alb, yr as i32))
            .collect();
        if browse_artist.is_some() {
            out.sort_by(|(alb_a, yr_a), (alb_b, yr_b)| {
                (*yr_a <= 0)
                    .cmp(&(*yr_b <= 0))
                    .then_with(|| yr_a.cmp(yr_b))
                    .then_with(|| cmp_natural_nocase(alb_a, alb_b))
            });
        } else {
            out.sort_by(|(alb_a, _), (alb_b, _)| cmp_natural_nocase(alb_a, alb_b));
        }
        out
    }

    /// Returns `(album_title, year, track_count)` for a single artist sorted chronologically.
    pub fn artist_albums_detailed(&self, category: u8, browse_artist: &str) -> Vec<(&str, i16, u32)> {
        let mut groups: HashMap<&str, (i16, u32)> = HashMap::new();
        for t in &self.tracks {
            if t.category != category || t.browse_artist != browse_artist {
                continue;
            }
            let e = groups.entry(t.album.as_str()).or_insert((0, 0));
            if t.year > e.0 {
                e.0 = t.year;
            }
            e.1 += 1;
        }
        let mut out: Vec<(&str, i16, u32)> = groups
            .into_iter()
            .map(|(alb, (yr, cnt))| (alb, yr, cnt))
            .collect();
        out.sort_by(|(alb_a, yr_a, _), (alb_b, yr_b, _)| {
            (*yr_a <= 0)
                .cmp(&(*yr_b <= 0))
                .then_with(|| yr_a.cmp(yr_b))
                .then_with(|| cmp_natural_nocase(alb_a, alb_b))
        });
        out
    }

    pub fn tracks<'a>(
        &'a self,
        category: u8,
        browse_artist: Option<&str>,
        album: Option<&str>,
    ) -> Vec<(&'a str, &'a str)> {
        let mut matching: Vec<&MergedTrack> = self
            .tracks
            .iter()
            .filter(|t| {
                t.category == category
                    && browse_artist.map_or(true, |ba| t.browse_artist == ba)
                    && album.map_or(true, |alb| t.album == alb)
            })
            .collect();

        if album.is_some() {
            matching.sort_by(|a, b| {
                a.disc_num
                    .cmp(&b.disc_num)
                    .then_with(|| a.track_num.cmp(&b.track_num))
                    .then_with(|| cmp_natural_nocase(&a.title, &b.title))
                    .then_with(|| a.path.cmp(&b.path))
            });
        } else if browse_artist.is_some() {
            matching.sort_by(|a, b| {
                (a.year <= 0)
                    .cmp(&(b.year <= 0))
                    .then_with(|| a.year.cmp(&b.year))
                    .then_with(|| cmp_natural_nocase(&a.album, &b.album))
                    .then_with(|| a.disc_num.cmp(&b.disc_num))
                    .then_with(|| a.track_num.cmp(&b.track_num))
                    .then_with(|| cmp_natural_nocase(&a.title, &b.title))
                    .then_with(|| a.path.cmp(&b.path))
            });
        } else {
            matching.sort_by(|a, b| {
                cmp_natural_nocase(&a.title, &b.title).then_with(|| a.path.cmp(&b.path))
            });
        }

        matching
            .into_iter()
            .map(|t| (t.title.as_str(), t.path.as_str()))
            .collect()
    }

    pub fn genres(&self, category: u8) -> Vec<(&str, i32)> {
        let mut groups: HashMap<&str, i32> = HashMap::new();
        for t in &self.tracks {
            if t.category != category {
                continue;
            }
            *groups.entry(t.genre.as_str()).or_insert(0) += 1;
        }
        let mut out: Vec<(&str, i32)> = groups.into_iter().collect();
        out.sort_by(|(ga, _), (gb, _)| {
            ga.is_empty()
                .cmp(&gb.is_empty())
                .then_with(|| cmp_natural_nocase(ga, gb))
        });
        out
    }

    pub fn genre_tracks<'a>(&'a self, category: u8, genre: &str) -> Vec<(&'a str, &'a str)> {
        let mut matching: Vec<&MergedTrack> = self
            .tracks
            .iter()
            .filter(|t| t.category == category && t.genre == genre)
            .collect();
        matching.sort_by(|a, b| {
            cmp_natural_nocase(&a.album, &b.album)
                .then_with(|| a.disc_num.cmp(&b.disc_num))
                .then_with(|| a.track_num.cmp(&b.track_num))
                .then_with(|| cmp_natural_nocase(&a.title, &b.title))
                .then_with(|| a.path.cmp(&b.path))
        });
        matching
            .into_iter()
            .map(|t| (t.title.as_str(), t.path.as_str()))
            .collect()
    }
}
