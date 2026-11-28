//! Compact pure-Rust binary media index (`library_v1.uipod`) with interned UTF-8 arena,
//! CRC32 integrity verification, atomic `.tmp` + `rename` writeback, and pre-sorted views.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::Path;

use crate::arena::{StrRef, StringArena, StringArenaBuilder};

pub const LIBRARY_MAGIC: [u8; 4] = *b"UPLB";
pub const LIBRARY_SCHEMA_VERSION: u16 = 1;
const HEADER_LEN: usize = 32;
const ROOT_REC_BYTES: usize = 8;
const DIR_REC_BYTES: usize = 24;
const TRACK_REC_BYTES: usize = 80;

pub const CAT_MUSIC: u8 = 0;
pub const CAT_PODCAST: u8 = 1;
pub const CAT_AUDIOBOOK: u8 = 2;
pub const CAT_COUNT: usize = 3;

#[derive(Debug, Clone, Copy, Default)]
pub struct RootRecord {
    pub path: StrRef,
    pub category: u8,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct DirRecord {
    pub path: StrRef,
    pub parent: StrRef,
    pub mtime_sec: i64,
    pub root_idx: u16,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct TrackRecord {
    pub duration_ms: u32,
    pub loop_point_ms: i32,
    pub mtime_sec_u32: u32,
    pub year: i16,
    pub track_num: u16,
    pub bitrate_kbps: u16,
    pub subtrack_index: i16,
    pub uri_path: StrRef,
    pub dir_path: StrRef,
    pub title: StrRef,
    pub artist: StrRef,
    pub album_artist: StrRef,
    pub album: StrRef,
    pub genre: StrRef,
    pub composer: StrRef,
    pub file_size_le: [u8; 5],
    pub sample_rate_le: [u8; 3],
    pub disc_num: u8,
    pub category: u8,
    pub track_kind: u8,
    pub chip_flags: u8,
}

impl TrackRecord {
    #[inline]
    pub fn pack_file_size(sz: u64) -> [u8; 5] {
        let clamped = sz.min(0xFF_FFFF_FFFF);
        let b = clamped.to_le_bytes();
        [b[0], b[1], b[2], b[3], b[4]]
    }

    #[inline]
    pub fn file_size(&self) -> u64 {
        let b = self.file_size_le;
        u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], 0, 0, 0])
    }

    #[inline]
    pub fn pack_sample_rate(sr: u32) -> [u8; 3] {
        let clamped = sr.min(0xFF_FFFF);
        let b = clamped.to_le_bytes();
        [b[0], b[1], b[2]]
    }

    #[inline]
    pub fn sample_rate(&self) -> u32 {
        let b = self.sample_rate_le;
        u32::from_le_bytes([b[0], b[1], b[2], 0])
    }

    #[inline]
    pub fn pack_mtime(sec: i64) -> u32 {
        sec.clamp(0, u32::MAX as i64) as u32
    }

    #[inline]
    pub fn mtime_sec(&self) -> i64 {
        self.mtime_sec_u32 as i64
    }

    #[inline]
    pub fn browse_artist(&self) -> StrRef {
        if !self.album_artist.is_empty() {
            self.album_artist
        } else {
            self.artist
        }
    }

    #[inline]
    pub fn file_path<'a>(&self, arena: &'a StringArena) -> &'a str {
        let u = arena.get(self.uri_path);
        if self.subtrack_index >= 0 {
            u.rfind('#').map(|i| &u[..i]).unwrap_or(u)
        } else {
            u
        }
    }
}

#[derive(Debug, Clone)]
pub struct RawTrackInput {
    pub uri_path: String,
    pub file_path: String,
    pub dir_path: String,
    pub category: u8,
    pub mtime_sec: i64,
    pub file_size: u64,
    pub title: String,
    pub artist: String,
    pub album_artist: String,
    pub album: String,
    pub genre: String,
    pub composer: String,
    pub year: i16,
    pub track_num: u16,
    pub disc_num: u16,
    pub duration_ms: u32,
    pub bitrate_kbps: u16,
    pub sample_rate: u32,
    pub subtrack_index: Option<u16>,
    pub track_kind: u8,
    pub chip_flags: u8,
    pub loop_point_ms: Option<u32>,
}

/// iPod-style artist sort key: strips leading `"the "` (case-insensitive) and Unicode-lowercases.
pub fn make_sort_artist(browse_artist: &str) -> String {
    let trimmed = browse_artist.trim();
    let bytes = trimmed.as_bytes();
    let rest = if bytes.len() >= 4 && bytes[..4].eq_ignore_ascii_case(b"the ") {
        trimmed.get(4..).unwrap_or("").trim_start()
    } else {
        trimmed
    };
    rest.to_lowercase()
}

/// Case-insensitive Unicode + natural numeric comparator (`"Track 2"` < `"Track 10"`).
pub fn cmp_natural_nocase(a: &str, b: &str) -> Ordering {
    let mut ca = a.chars().peekable();
    let mut cb = b.chars().peekable();

    loop {
        match (ca.peek(), cb.peek()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(&ac), Some(&bc)) if ac.is_ascii_digit() && bc.is_ascii_digit() => {
                let mut na = String::new();
                let mut nb = String::new();
                while let Some(&c) = ca.peek() {
                    if c.is_ascii_digit() {
                        na.push(c);
                        ca.next();
                    } else {
                        break;
                    }
                }
                while let Some(&c) = cb.peek() {
                    if c.is_ascii_digit() {
                        nb.push(c);
                        cb.next();
                    } else {
                        break;
                    }
                }
                let sa = na.trim_start_matches('0');
                let sb = nb.trim_start_matches('0');
                let ord = sa
                    .len()
                    .cmp(&sb.len())
                    .then_with(|| sa.cmp(sb))
                    .then_with(|| na.len().cmp(&nb.len()));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            _ => {
                let ac = ca.next().unwrap();
                let bc = cb.next().unwrap();
                if ac == bc {
                    continue;
                }
                let mut la = ac.to_lowercase();
                let mut lb = bc.to_lowercase();
                loop {
                    match (la.next(), lb.next()) {
                        (Some(x), Some(y)) if x != y => return x.cmp(&y),
                        (None, Some(_)) => return Ordering::Less,
                        (Some(_), None) => return Ordering::Greater,
                        (None, None) => break,
                        _ => {}
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ArtistAlbumView {
    pub album: StrRef,
    pub year: i16,
    pub tracks: Vec<u32>,
}

#[derive(Debug, Clone, Default)]
pub struct ArtistView {
    pub sort_artist: String,
    pub browse_artist: StrRef,
    pub track_count: u32,
    pub albums: Vec<ArtistAlbumView>,
    pub all_tracks: Vec<u32>,
}

#[derive(Debug, Clone, Default)]
pub struct AlbumView {
    pub album: StrRef,
    pub year: i16,
    pub tracks: Vec<u32>,
}

#[derive(Debug, Clone, Default)]
pub struct GenreView {
    pub genre: StrRef,
    pub artists: Vec<StrRef>,
    pub tracks: Vec<u32>,
}

#[derive(Debug, Clone, Default)]
pub struct CategoryViews {
    pub artists: Vec<ArtistView>,
    pub albums: Vec<AlbumView>,
    pub all_songs: Vec<u32>,
    pub genres: Vec<GenreView>,
    pub years: Vec<(i16, Vec<u32>)>,
    pub composers: Vec<(StrRef, Vec<u32>)>,
    pub recently_added: Vec<u32>,
    pub playable_tracks: Vec<u32>,
}

#[derive(Debug, Clone, Default)]
pub struct LibraryIndex {
    pub arena: StringArena,
    pub roots: Vec<RootRecord>,
    pub dirs: Vec<DirRecord>,
    pub tracks: Vec<TrackRecord>,
    pub by_category: [CategoryViews; CAT_COUNT],
    by_file_path: HashMap<String, Vec<u32>>,
    uri_lookup: HashMap<String, u32>,
    dir_set: HashMap<String, usize>,
}

/// Removes stale SQLite `library.db` / `-journal` / `-wal` / tmpfs artifacts once migrated.
pub fn cleanup_legacy_sqlite_files(index_path: &Path) {
    if let Some(parent) = index_path.parent() {
        for name in [
            "library.db",
            "library.db-journal",
            "library.db-wal",
            "library.db-shm",
            "library.db.new",
        ] {
            let _ = std::fs::remove_file(parent.join(name));
        }
    }
    let _ = std::fs::remove_file("/tmp/uipod-library.db");
}

impl LibraryIndex {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn from_parts(
        mut arena_b: StringArenaBuilder,
        roots: Vec<RootRecord>,
        dirs: Vec<DirRecord>,
        raw_tracks: Vec<RawTrackInput>,
    ) -> Self {
        let mut tracks = Vec::with_capacity(raw_tracks.len());
        for rt in raw_tracks {
            let uri_path = arena_b.intern(&rt.uri_path);
            let dir_path = arena_b.intern(&rt.dir_path);
            let title = arena_b.intern(rt.title.trim());
            let artist = arena_b.intern(rt.artist.trim());
            let album_artist = arena_b.intern(rt.album_artist.trim());
            let album = arena_b.intern(rt.album.trim());
            let genre = arena_b.intern(rt.genre.trim());
            let composer = arena_b.intern(rt.composer.trim());

            tracks.push(TrackRecord {
                duration_ms: rt.duration_ms,
                loop_point_ms: rt.loop_point_ms.map(|v| v as i32).unwrap_or(-1),
                mtime_sec_u32: TrackRecord::pack_mtime(rt.mtime_sec),
                year: rt.year,
                track_num: rt.track_num,
                bitrate_kbps: rt.bitrate_kbps,
                subtrack_index: rt.subtrack_index.map(|v| v as i16).unwrap_or(-1),
                uri_path,
                dir_path,
                title,
                artist,
                album_artist,
                album,
                genre,
                composer,
                file_size_le: TrackRecord::pack_file_size(rt.file_size),
                sample_rate_le: TrackRecord::pack_sample_rate(rt.sample_rate),
                disc_num: rt.disc_num.clamp(1, 255) as u8,
                category: rt.category.min((CAT_COUNT - 1) as u8),
                track_kind: rt.track_kind,
                chip_flags: rt.chip_flags,
            });
        }

        let mut idx = Self {
            arena: arena_b.finish(),
            roots,
            dirs,
            tracks,
            ..Default::default()
        };
        idx.rebuild_views();
        idx
    }

    pub fn rebuild_views(&mut self) {
        self.by_file_path.clear();
        self.uri_lookup.clear();
        self.dir_set.clear();
        self.by_category = Default::default();

        for (di, d) in self.dirs.iter().enumerate() {
            let s = self.arena.get(d.path).to_string();
            if !s.is_empty() {
                self.dir_set.insert(s, di);
            }
        }

        for (ti, t) in self.tracks.iter().enumerate() {
            let tid = ti as u32;
            let fp = t.file_path(&self.arena).to_string();
            self.by_file_path.entry(fp).or_default().push(tid);
            self.uri_lookup
                .insert(self.arena.get(t.uri_path).to_string(), tid);

            if t.track_kind == 0 {
                let c = (t.category as usize).min(CAT_COUNT - 1);
                self.by_category[c].playable_tracks.push(tid);
            }
        }

        // Ensure subtracks per file_path are ordered by subtrack_index
        for list in self.by_file_path.values_mut() {
            list.sort_by_key(|&tid| {
                let t = &self.tracks[tid as usize];
                (t.subtrack_index, tid)
            });
        }

        let arena = &self.arena;
        let tracks = &self.tracks;

        for cat_views in &mut self.by_category {
            let playable = &cat_views.playable_tracks;
            if playable.is_empty() {
                continue;
            }

            // 1. All Songs: sorted by `(title_or_basename_nocase, path)`
            let mut all_songs = playable.clone();
            all_songs.sort_by(|&a, &b| {
                let ta = &tracks[a as usize];
                let tb = &tracks[b as usize];
                let na = display_title_for(arena, ta);
                let nb = display_title_for(arena, tb);
                cmp_natural_nocase(na, nb)
                    .then_with(|| arena.get(ta.uri_path).cmp(arena.get(tb.uri_path)))
            });
            cat_views.all_songs = all_songs;

            // 2. Recently Added: `mtime_sec DESC, tid DESC`
            let mut recent = playable.clone();
            recent.sort_by(|&a, &b| {
                tracks[b as usize]
                    .mtime_sec_u32
                    .cmp(&tracks[a as usize].mtime_sec_u32)
                    .then_with(|| b.cmp(&a))
            });
            cat_views.recently_added = recent;

            // 3. Flat Albums -> Tracks `(disc_num, track_num, title, path)`
            let mut album_map: HashMap<StrRef, (i16, Vec<u32>)> = HashMap::new();
            // 4. Artists (grouped by `sort_artist`)
            let mut artist_map: HashMap<String, (StrRef, Vec<u32>)> = HashMap::new();
            let mut sort_cache: HashMap<StrRef, String> = HashMap::new();
            // 5. Genres
            let mut genre_map: HashMap<StrRef, Vec<u32>> = HashMap::new();
            // 6. Years & Composers
            let mut year_map: HashMap<i16, Vec<u32>> = HashMap::new();
            let mut comp_map: HashMap<StrRef, Vec<u32>> = HashMap::new();

            for &tid in playable {
                let t = &tracks[tid as usize];
                if !t.album.is_empty() {
                    let e = album_map.entry(t.album).or_insert((0, Vec::new()));
                    if t.year > e.0 {
                        e.0 = t.year;
                    }
                    e.1.push(tid);
                }

                let ba_ref = t.browse_artist();
                let sa_key = sort_cache
                    .entry(ba_ref)
                    .or_insert_with(|| make_sort_artist(arena.get(ba_ref)))
                    .clone();
                let ae = artist_map.entry(sa_key).or_insert((ba_ref, Vec::new()));
                if ae.0.is_empty() && !ba_ref.is_empty() {
                    ae.0 = ba_ref;
                }
                ae.1.push(tid);

                genre_map.entry(t.genre).or_default().push(tid);
                if t.year > 0 {
                    year_map.entry(t.year).or_default().push(tid);
                }
                if !t.composer.is_empty() {
                    comp_map.entry(t.composer).or_default().push(tid);
                }
            }

            let mut albums: Vec<AlbumView> = album_map
                .into_iter()
                .map(|(alb, (yr, mut trks))| {
                    sort_album_tracks(arena, tracks, &mut trks);
                    AlbumView {
                        album: alb,
                        year: yr,
                        tracks: trks,
                    }
                })
                .collect();
            albums.sort_by(|a, b| cmp_natural_nocase(arena.get(a.album), arena.get(b.album)));
            cat_views.albums = albums;

            let mut artists: Vec<ArtistView> = artist_map
                .into_iter()
                .map(|(sa, (ba, mut trks))| {
                    let count = trks.len() as u32;
                    let mut by_alb: HashMap<StrRef, (i16, Vec<u32>)> = HashMap::new();
                    for &tid in &trks {
                        let t = &tracks[tid as usize];
                        if !t.album.is_empty() {
                            let entry = by_alb.entry(t.album).or_insert((0, Vec::new()));
                            if t.year > entry.0 {
                                entry.0 = t.year;
                            }
                            entry.1.push(tid);
                        }
                    }
                    let mut alb_views: Vec<ArtistAlbumView> = by_alb
                        .into_iter()
                        .map(|(alb, (yr, mut atrks))| {
                            sort_album_tracks(arena, tracks, &mut atrks);
                            ArtistAlbumView {
                                album: alb,
                                year: yr,
                                tracks: atrks,
                            }
                        })
                        .collect();
                    alb_views.sort_by(|a, b| {
                        a.year
                            .cmp(&b.year)
                            .then_with(|| cmp_natural_nocase(arena.get(a.album), arena.get(b.album)))
                    });

                    trks.sort_by(|&a, &b| {
                        arena
                            .get(tracks[a as usize].uri_path)
                            .cmp(arena.get(tracks[b as usize].uri_path))
                    });

                    ArtistView {
                        sort_artist: sa,
                        browse_artist: ba,
                        track_count: count,
                        albums: alb_views,
                        all_tracks: trks,
                    }
                })
                .collect();
            artists.sort_by(|a, b| cmp_natural_nocase(&a.sort_artist, &b.sort_artist));
            cat_views.artists = artists;

            let mut genres: Vec<GenreView> = genre_map
                .into_iter()
                .map(|(g, mut trks)| {
                    trks.sort_by(|&a, &b| {
                        let ta = &tracks[a as usize];
                        let tb = &tracks[b as usize];
                        cmp_natural_nocase(arena.get(ta.album), arena.get(tb.album))
                            .then_with(|| ta.disc_num.cmp(&tb.disc_num))
                            .then_with(|| ta.track_num.cmp(&tb.track_num))
                            .then_with(|| {
                                cmp_natural_nocase(
                                    display_title_for(arena, ta),
                                    display_title_for(arena, tb),
                                )
                            })
                            .then_with(|| arena.get(ta.uri_path).cmp(arena.get(tb.uri_path)))
                    });
                    let mut g_artists: Vec<StrRef> = Vec::new();
                    for &tid in &trks {
                        let ba = tracks[tid as usize].browse_artist();
                        if !g_artists.contains(&ba) {
                            g_artists.push(ba);
                        }
                    }
                    g_artists.sort_by(|&a, &b| cmp_natural_nocase(arena.get(a), arena.get(b)));
                    GenreView {
                        genre: g,
                        artists: g_artists,
                        tracks: trks,
                    }
                })
                .collect();
            genres.sort_by(|a, b| {
                a.genre
                    .is_empty()
                    .cmp(&b.genre.is_empty())
                    .then_with(|| cmp_natural_nocase(arena.get(a.genre), arena.get(b.genre)))
            });
            cat_views.genres = genres;

            let mut years: Vec<(i16, Vec<u32>)> = year_map
                .into_iter()
                .map(|(yr, mut trks)| {
                    sort_album_tracks(arena, tracks, &mut trks);
                    (yr, trks)
                })
                .collect();
            years.sort_by_key(|(yr, _)| std::cmp::Reverse(*yr));
            cat_views.years = years;

            let mut composers: Vec<(StrRef, Vec<u32>)> = comp_map
                .into_iter()
                .map(|(c, mut trks)| {
                    sort_album_tracks(arena, tracks, &mut trks);
                    (c, trks)
                })
                .collect();
            composers.sort_by(|(a, _), (b, _)| cmp_natural_nocase(arena.get(*a), arena.get(*b)));
            cat_views.composers = composers;
        }
    }

    // ========================================================================
    // Binary Serialization (`library_v1.uipod`, Magic `"UPLB"` + CRC32)
    // ========================================================================

    pub fn encode_bytes(&self) -> Vec<u8> {
        let payload_len = self.roots.len() * ROOT_REC_BYTES
            + self.dirs.len() * DIR_REC_BYTES
            + self.tracks.len() * TRACK_REC_BYTES
            + self.arena.byte_len();
        let mut buf = Vec::with_capacity(HEADER_LEN + payload_len);
        buf.resize(HEADER_LEN, 0);

        for r in &self.roots {
            r.path.write_le(&mut buf);
            buf.push(r.category);
            buf.push(0);
        }

        for d in &self.dirs {
            d.path.write_le(&mut buf);
            d.parent.write_le(&mut buf);
            buf.extend_from_slice(&d.mtime_sec.to_le_bytes());
            buf.extend_from_slice(&d.root_idx.to_le_bytes());
            buf.extend_from_slice(&0u16.to_le_bytes());
        }

        for t in &self.tracks {
            let before = buf.len();
            t.uri_path.write_le(&mut buf); // +6 = 6
            t.dir_path.write_le(&mut buf); // +6 = 12
            t.title.write_le(&mut buf); // +6 = 18
            t.artist.write_le(&mut buf); // +6 = 24
            t.album_artist.write_le(&mut buf); // +6 = 30
            t.album.write_le(&mut buf); // +6 = 36
            t.genre.write_le(&mut buf); // +6 = 42
            t.composer.write_le(&mut buf); // +6 = 48
            buf.extend_from_slice(&t.duration_ms.to_le_bytes()); // +4 = 52
            buf.extend_from_slice(&t.loop_point_ms.to_le_bytes()); // +4 = 56
            buf.extend_from_slice(&t.mtime_sec_u32.to_le_bytes()); // +4 = 60
            buf.extend_from_slice(&t.year.to_le_bytes()); // +2 = 62
            buf.extend_from_slice(&t.track_num.to_le_bytes()); // +2 = 64
            buf.extend_from_slice(&t.bitrate_kbps.to_le_bytes()); // +2 = 66
            buf.extend_from_slice(&t.subtrack_index.to_le_bytes()); // +2 = 68
            buf.extend_from_slice(&t.file_size_le); // +5 = 73
            buf.extend_from_slice(&t.sample_rate_le); // +3 = 76
            buf.push(t.disc_num); // 77
            buf.push(t.category); // 78
            buf.push(t.track_kind); // 79
            buf.push(t.chip_flags); // 80
            debug_assert_eq!(buf.len() - before, TRACK_REC_BYTES);
        }

        buf.extend_from_slice(self.arena.as_bytes());

        let crc = crc32fast::hash(&buf[HEADER_LEN..]);
        buf[0..4].copy_from_slice(&LIBRARY_MAGIC);
        buf[4..6].copy_from_slice(&LIBRARY_SCHEMA_VERSION.to_le_bytes());
        buf[6..8].copy_from_slice(&0u16.to_le_bytes());
        buf[8..12].copy_from_slice(&(self.roots.len() as u32).to_le_bytes());
        buf[12..16].copy_from_slice(&(self.dirs.len() as u32).to_le_bytes());
        buf[16..20].copy_from_slice(&(self.tracks.len() as u32).to_le_bytes());
        buf[20..24].copy_from_slice(&(self.arena.byte_len() as u32).to_le_bytes());
        buf[24..28].copy_from_slice(&crc.to_le_bytes());
        buf[28..32].copy_from_slice(&0u32.to_le_bytes());
        buf
    }

    pub fn decode_bytes(raw: &[u8]) -> Result<Self, &'static str> {
        const TRK_STRIDE: usize = TRACK_REC_BYTES;
        if raw.len() < HEADER_LEN {
            return Err("File truncated before header");
        }
        if raw[0..4] != LIBRARY_MAGIC {
            return Err("Invalid magic header");
        }
        let ver = u16::from_le_bytes([raw[4], raw[5]]);
        if ver != LIBRARY_SCHEMA_VERSION {
            return Err("Unsupported schema version");
        }
        let root_count = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]) as usize;
        let dir_count = u32::from_le_bytes([raw[12], raw[13], raw[14], raw[15]]) as usize;
        let track_count = u32::from_le_bytes([raw[16], raw[17], raw[18], raw[19]]) as usize;
        let arena_len = u32::from_le_bytes([raw[20], raw[21], raw[22], raw[23]]) as usize;
        let expected_crc = u32::from_le_bytes([raw[24], raw[25], raw[26], raw[27]]);

        let roots_bytes = root_count
            .checked_mul(ROOT_REC_BYTES)
            .ok_or("Root count overflow")?;
        let dirs_bytes = dir_count
            .checked_mul(DIR_REC_BYTES)
            .ok_or("Dir count overflow")?;
        let tracks_bytes = track_count
            .checked_mul(TRK_STRIDE)
            .ok_or("Track count overflow")?;
        let total_expected = HEADER_LEN
            .checked_add(roots_bytes)
            .and_then(|v| v.checked_add(dirs_bytes))
            .and_then(|v| v.checked_add(tracks_bytes))
            .and_then(|v| v.checked_add(arena_len))
            .ok_or("Section offset overflow")?;

        if raw.len() != total_expected {
            return Err("File length mismatch");
        }

        let actual_crc = crc32fast::hash(&raw[HEADER_LEN..]);
        if actual_crc != expected_crc {
            return Err("CRC32 checksum mismatch");
        }

        let arena_off = HEADER_LEN + roots_bytes + dirs_bytes + tracks_bytes;
        let arena = StringArena::from_utf8_bytes(raw[arena_off..].to_vec())?;

        let mut cur = HEADER_LEN;
        let mut roots = Vec::with_capacity(root_count);
        for _ in 0..root_count {
            let path = StrRef::read_le(&raw[cur..cur + 6]).ok_or("Bad root StrRef")?;
            if !arena.validate_ref(path) {
                return Err("Out-of-bounds root StrRef");
            }
            let category = raw[cur + 6].min((CAT_COUNT - 1) as u8);
            roots.push(RootRecord { path, category });
            cur += ROOT_REC_BYTES;
        }

        let mut dirs = Vec::with_capacity(dir_count);
        for _ in 0..dir_count {
            let s = &raw[cur..cur + DIR_REC_BYTES];
            let path = StrRef::read_le(&s[0..6]).ok_or("Bad dir path")?;
            let parent = StrRef::read_le(&s[6..12]).ok_or("Bad dir parent")?;
            if !arena.validate_ref(path) || !arena.validate_ref(parent) {
                return Err("Out-of-bounds dir StrRef");
            }
            let mtime_sec = i64::from_le_bytes(s[12..20].try_into().unwrap());
            let root_idx = u16::from_le_bytes([s[20], s[21]]);
            dirs.push(DirRecord {
                path,
                parent,
                mtime_sec,
                root_idx,
            });
            cur += DIR_REC_BYTES;
        }

        let mut tracks = Vec::with_capacity(track_count);
        for _ in 0..track_count {
            let s = &raw[cur..cur + TRK_STRIDE];
            let uri_path = StrRef::read_le(&s[0..6]).unwrap();
            let dir_path = StrRef::read_le(&s[6..12]).unwrap();
            let title = StrRef::read_le(&s[12..18]).unwrap();
            let artist = StrRef::read_le(&s[18..24]).unwrap();
            let album_artist = StrRef::read_le(&s[24..30]).unwrap();
            let album = StrRef::read_le(&s[30..36]).unwrap();
            let genre = StrRef::read_le(&s[36..42]).unwrap();
            let composer = StrRef::read_le(&s[42..48]).unwrap();

            for sr in [
                uri_path,
                dir_path,
                title,
                artist,
                album_artist,
                album,
                genre,
                composer,
            ] {
                if !arena.validate_ref(sr) {
                    return Err("Out-of-bounds track StrRef");
                }
            }

            tracks.push(TrackRecord {
                duration_ms: u32::from_le_bytes(s[48..52].try_into().unwrap()),
                loop_point_ms: i32::from_le_bytes(s[52..56].try_into().unwrap()),
                mtime_sec_u32: u32::from_le_bytes(s[56..60].try_into().unwrap()),
                year: i16::from_le_bytes([s[60], s[61]]),
                track_num: u16::from_le_bytes([s[62], s[63]]),
                bitrate_kbps: u16::from_le_bytes([s[64], s[65]]),
                subtrack_index: i16::from_le_bytes([s[66], s[67]]),
                uri_path,
                dir_path,
                title,
                artist,
                album_artist,
                album,
                genre,
                composer,
                file_size_le: s[68..73].try_into().unwrap(),
                sample_rate_le: s[73..76].try_into().unwrap(),
                disc_num: s[76].max(1),
                category: s[77].min((CAT_COUNT - 1) as u8),
                track_kind: s[78],
                chip_flags: s[79],
            });
            cur += TRK_STRIDE;
        }

        let mut idx = Self {
            arena,
            roots,
            dirs,
            tracks,
            ..Default::default()
        };
        idx.rebuild_views();
        Ok(idx)
    }

    pub fn save_atomic(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = std::fs::create_dir_all(parent);
            }
        }
        let encoded = self.encode_bytes();
        let mut tmp_os = path.as_os_str().to_os_string();
        tmp_os.push(".tmp");
        let tmp_path = std::path::PathBuf::from(tmp_os);
        std::fs::write(&tmp_path, &encoded)?;
        std::fs::rename(&tmp_path, path)
    }

    pub fn load_from_file(path: &Path) -> Result<Self, &'static str> {
        let meta = std::fs::metadata(path).map_err(|_| "Failed to stat library file")?;
        let file_len = meta.len();
        if file_len < HEADER_LEN as u64 || file_len > 64 * 1024 * 1024 {
            return Err("Invalid library file size");
        }
        let bytes = std::fs::read(path).map_err(|_| "Failed to read library file")?;
        Self::decode_bytes(&bytes)
    }

    // ========================================================================
    // Fast O(1) & Pre-Sorted Queries
    // ========================================================================

    #[inline]
    pub fn is_file_unchanged(&self, file_path: &str, file_size: u64, mtime_sec: i64) -> bool {
        let Some(tids) = self.by_file_path.get(file_path) else {
            return false;
        };
        let Some(&first_tid) = tids.first() else {
            return false;
        };
        let t = &self.tracks[first_tid as usize];
        t.file_size() == file_size.min(0xFF_FFFF_FFFF)
            && t.mtime_sec_u32 == TrackRecord::pack_mtime(mtime_sec)
    }

    pub fn tracks_for_file(&self, file_path: &str) -> Vec<&TrackRecord> {
        let Some(tids) = self.by_file_path.get(file_path) else {
            return Vec::new();
        };
        tids.iter().map(|&id| &self.tracks[id as usize]).collect()
    }

    pub fn nsf_music_count(&self, file_path: &str) -> Option<usize> {
        let tids = self.by_file_path.get(file_path)?;
        if tids.is_empty() {
            return None;
        }
        Some(
            tids.iter()
                .filter(|&&id| self.tracks[id as usize].track_kind == 0)
                .count(),
        )
    }

    pub fn get_loop_point_ms(&self, track_uri: &str) -> Option<i32> {
        let &tid = self.uri_lookup.get(track_uri)?;
        let lp = self.tracks[tid as usize].loop_point_ms;
        (lp >= 0).then_some(lp)
    }

    #[inline]
    pub fn music_count(&self) -> usize {
        self.by_category[CAT_MUSIC as usize].playable_tracks.len()
    }

    pub fn music_at(&self, index: usize) -> Option<(&str, &str, &str, u32)> {
        let &tid = self.by_category[CAT_MUSIC as usize]
            .playable_tracks
            .get(index)?;
        let t = &self.tracks[tid as usize];
        let path = self.arena.get(t.uri_path);
        let artist = if !t.artist.is_empty() {
            self.arena.get(t.artist)
        } else {
            self.arena.get(t.browse_artist())
        };
        let title = self.arena.get(t.title);
        Some((path, artist, title, t.duration_ms))
    }

    /// O(1)-per-pick uniform Fisher-Yates partial sample for `music-quiz` & `Shuffle All`.
    pub fn sample_random_music(&self, count: usize, seed: u64) -> Vec<usize> {
        let n = self.music_count();
        if n == 0 || count == 0 {
            return Vec::new();
        }
        let take = count.min(n);
        let mut indices: Vec<usize> = (0..n).collect();
        let mut rng = splitmix64_seed(seed);
        for i in 0..take {
            let j = i + (splitmix64_next(&mut rng) as usize % (n - i));
            indices.swap(i, j);
        }
        indices.truncate(take);
        indices
    }

    /// Fast case-insensitive Unicode substring search across Title, Artist, and Album.
    pub fn search(&self, category: u8, query: &str) -> Vec<&TrackRecord> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        let cat = (category as usize).min(CAT_COUNT - 1);
        let mut out = Vec::new();
        for &tid in &self.by_category[cat].all_songs {
            let t = &self.tracks[tid as usize];
            let title = display_title_for(&self.arena, t);
            let artist = self.arena.get(t.browse_artist());
            let album = self.arena.get(t.album);
            if title.to_lowercase().contains(&q)
                || artist.to_lowercase().contains(&q)
                || album.to_lowercase().contains(&q)
            {
                out.push(t);
            }
        }
        out
    }

    /// Enumerates playable music tracks under `dir_path` (including subdirectories and `.nsf#idx`
    /// subtracks while excluding SFX). Returns `None` if `dir_path` is not an indexed directory.
    pub fn folder_music_paths(
        &self,
        dir_path: &str,
        shuffle: bool,
        max_limit: usize,
        seed: u64,
    ) -> Option<Vec<&str>> {
        let clean = if dir_path.len() > 1 {
            dir_path.trim_end_matches('/')
        } else {
            dir_path
        };
        if !self.dir_set.contains_key(clean) {
            return None;
        }
        let prefix = format!("{clean}/");
        let mut matches: Vec<u32> = self
            .tracks
            .iter()
            .enumerate()
            .filter_map(|(i, t)| {
                if t.track_kind != 0 {
                    return None;
                }
                let dp = self.arena.get(t.dir_path);
                if dp == clean || dp.starts_with(&prefix) {
                    Some(i as u32)
                } else {
                    None
                }
            })
            .collect();

        if shuffle {
            let mut rng = splitmix64_seed(seed);
            let take = max_limit.min(matches.len());
            let n = matches.len();
            for i in 0..take {
                let j = i + (splitmix64_next(&mut rng) as usize % (n - i));
                matches.swap(i, j);
            }
            matches.truncate(take);
        } else {
            matches.sort_by(|&a, &b| {
                let ta = &self.tracks[a as usize];
                let tb = &self.tracks[b as usize];
                self.arena
                    .get(ta.dir_path)
                    .cmp(self.arena.get(tb.dir_path))
                    .then_with(|| ta.file_path(&self.arena).cmp(tb.file_path(&self.arena)))
                    .then_with(|| ta.subtrack_index.cmp(&tb.subtrack_index))
                    .then_with(|| self.arena.get(ta.uri_path).cmp(self.arena.get(tb.uri_path)))
            });
            if matches.len() > max_limit {
                matches.truncate(max_limit);
            }
        }

        Some(
            matches
                .into_iter()
                .map(|id| self.arena.get(self.tracks[id as usize].uri_path))
                .collect(),
        )
    }

    // ========================================================================
    // File Manager Cascade Mutations (`Delete` & `Rename` / `Move`)
    // ========================================================================

    pub fn with_path_deleted(&self, path: &str, is_dir: bool) -> Option<Self> {
        let clean = if path.len() > 1 {
            path.trim_end_matches('/')
        } else {
            path
        };
        if clean.is_empty() {
            return None;
        }
        let prefix = format!("{clean}/");

        let mut arena_b =
            StringArenaBuilder::with_capacity(self.arena.byte_len(), self.tracks.len() + 64);
        let roots: Vec<RootRecord> = self
            .roots
            .iter()
            .map(|r| RootRecord {
                path: arena_b.intern(self.arena.get(r.path)),
                category: r.category,
            })
            .collect();

        let mut dirs = Vec::with_capacity(self.dirs.len());
        for d in &self.dirs {
            let dp = self.arena.get(d.path);
            if is_dir && (dp == clean || dp.starts_with(&prefix)) {
                continue;
            }
            dirs.push(DirRecord {
                path: arena_b.intern(dp),
                parent: arena_b.intern(self.arena.get(d.parent)),
                mtime_sec: d.mtime_sec,
                root_idx: d.root_idx,
            });
        }

        let mut raw_tracks = Vec::with_capacity(self.tracks.len());
        let mut removed_any = dirs.len() != self.dirs.len();
        for t in &self.tracks {
            let fp = t.file_path(&self.arena);
            let up = self.arena.get(t.uri_path);
            let dp = self.arena.get(t.dir_path);
            let drop_it = if is_dir {
                dp == clean || dp.starts_with(&prefix)
            } else {
                fp == clean || up == clean
            };
            if drop_it {
                removed_any = true;
                continue;
            }
            raw_tracks.push(self.export_raw_track(t));
        }

        if !removed_any {
            return None;
        }
        Some(Self::from_parts(arena_b, roots, dirs, raw_tracks))
    }

    pub fn with_path_renamed(&self, old_path: &str, new_path: &str, is_dir: bool) -> Option<Self> {
        let old_clean = if old_path.len() > 1 {
            old_path.trim_end_matches('/')
        } else {
            old_path
        };
        let new_clean = if new_path.len() > 1 {
            new_path.trim_end_matches('/')
        } else {
            new_path
        };
        if old_clean.is_empty() || new_clean.is_empty() || old_clean == new_clean {
            return None;
        }
        let old_prefix = format!("{old_clean}/");

        let mut arena_b =
            StringArenaBuilder::with_capacity(self.arena.byte_len() + 256, self.tracks.len() + 64);
        let roots: Vec<RootRecord> = self
            .roots
            .iter()
            .map(|r| RootRecord {
                path: arena_b.intern(self.arena.get(r.path)),
                category: r.category,
            })
            .collect();

        let new_parent_of = |p: &str| -> String {
            match p.rfind('/') {
                Some(0) => "/".to_string(),
                Some(pos) => p[..pos].to_string(),
                None => String::new(),
            }
        };

        let mut changed = false;
        let mut dirs = Vec::with_capacity(self.dirs.len());
        for d in &self.dirs {
            let dp = self.arena.get(d.path);
            let pp = self.arena.get(d.parent);
            if is_dir && dp == old_clean {
                changed = true;
                dirs.push(DirRecord {
                    path: arena_b.intern(new_clean),
                    parent: arena_b.intern(&new_parent_of(new_clean)),
                    mtime_sec: d.mtime_sec,
                    root_idx: d.root_idx,
                });
            } else if is_dir && dp.starts_with(&old_prefix) {
                changed = true;
                let suffix = &dp[old_clean.len()..];
                let mapped_dp = format!("{new_clean}{suffix}");
                let mapped_pp = if pp == old_clean {
                    new_clean.to_string()
                } else if pp.starts_with(&old_prefix) {
                    format!("{new_clean}{}", &pp[old_clean.len()..])
                } else {
                    pp.to_string()
                };
                dirs.push(DirRecord {
                    path: arena_b.intern(&mapped_dp),
                    parent: arena_b.intern(&mapped_pp),
                    mtime_sec: d.mtime_sec,
                    root_idx: d.root_idx,
                });
            } else {
                dirs.push(DirRecord {
                    path: arena_b.intern(dp),
                    parent: arena_b.intern(pp),
                    mtime_sec: d.mtime_sec,
                    root_idx: d.root_idx,
                });
            }
        }

        let mut raw_tracks = Vec::with_capacity(self.tracks.len());
        for t in &self.tracks {
            let fp = t.file_path(&self.arena);
            let up = self.arena.get(t.uri_path);
            let dp = self.arena.get(t.dir_path);

            if !is_dir && (fp == new_clean || up == new_clean) {
                // Overwrite target collision cleanup
                changed = true;
                continue;
            }

            let mut rt = self.export_raw_track(t);
            if !is_dir && (fp == old_clean || up == old_clean) {
                changed = true;
                rt.file_path = new_clean.to_string();
                rt.dir_path = new_parent_of(new_clean);
                rt.uri_path = if let Some(sub) = rt.subtrack_index {
                    format!("{new_clean}#{sub}")
                } else {
                    new_clean.to_string()
                };
            } else if is_dir && (dp == old_clean || dp.starts_with(&old_prefix)) {
                changed = true;
                rt.dir_path = format!("{new_clean}{}", &dp[old_clean.len()..]);
                if fp.starts_with(&old_prefix) {
                    rt.file_path = format!("{new_clean}{}", &fp[old_clean.len()..]);
                }
                if up.starts_with(&old_prefix) {
                    rt.uri_path = format!("{new_clean}{}", &up[old_clean.len()..]);
                }
            }
            raw_tracks.push(rt);
        }

        if !changed {
            return None;
        }
        Some(Self::from_parts(arena_b, roots, dirs, raw_tracks))
    }

    fn export_raw_track(&self, t: &TrackRecord) -> RawTrackInput {
        RawTrackInput {
            uri_path: self.arena.get(t.uri_path).to_string(),
            file_path: t.file_path(&self.arena).to_string(),
            dir_path: self.arena.get(t.dir_path).to_string(),
            category: t.category,
            mtime_sec: t.mtime_sec(),
            file_size: t.file_size(),
            title: self.arena.get(t.title).to_string(),
            artist: self.arena.get(t.artist).to_string(),
            album_artist: self.arena.get(t.album_artist).to_string(),
            album: self.arena.get(t.album).to_string(),
            genre: self.arena.get(t.genre).to_string(),
            composer: self.arena.get(t.composer).to_string(),
            year: t.year,
            track_num: t.track_num,
            disc_num: t.disc_num as u16,
            duration_ms: t.duration_ms,
            bitrate_kbps: t.bitrate_kbps,
            sample_rate: t.sample_rate(),
            subtrack_index: (t.subtrack_index >= 0).then_some(t.subtrack_index as u16),
            track_kind: t.track_kind,
            chip_flags: t.chip_flags,
            loop_point_ms: (t.loop_point_ms >= 0).then_some(t.loop_point_ms as u32),
        }
    }
}

pub fn display_title_for<'a>(arena: &'a StringArena, t: &TrackRecord) -> &'a str {
    let tit = arena.get(t.title);
    if !tit.is_empty() {
        return tit;
    }
    let fp = t.file_path(arena);
    fp.rsplit('/').next().unwrap_or(fp)
}

fn sort_album_tracks(arena: &StringArena, tracks: &[TrackRecord], tids: &mut [u32]) {
    tids.sort_by(|&a, &b| {
        let ta = &tracks[a as usize];
        let tb = &tracks[b as usize];
        ta.disc_num
            .cmp(&tb.disc_num)
            .then_with(|| ta.track_num.cmp(&tb.track_num))
            .then_with(|| {
                cmp_natural_nocase(display_title_for(arena, ta), display_title_for(arena, tb))
            })
            .then_with(|| arena.get(ta.uri_path).cmp(arena.get(tb.uri_path)))
    });
}

#[inline]
pub(crate) fn splitmix64_seed(seed: u64) -> u64 {
    seed ^ 0x9E37_79B9_7F4A_7C15
}

#[inline]
pub(crate) fn splitmix64_next(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}
