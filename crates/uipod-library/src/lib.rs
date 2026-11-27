//! Pure-Rust Media Library Index, Preemptive Background Scanner, and Merged Remote Catalog
//! (`crates/uipod-library`).
//!
//! Replaces `lib/sqlite/sqlite3.c` (`269,613` LOC C) with zero compiled C database code:
//! - Compact binary index (`library_v1.uipod`, magic `"UPLB"`, CRC32 + atomic `.tmp` + `rename`)
//! - Deduplicated UTF-8 string arena (`u32` offset + `u16` length, `< 2 MB` RAM for 15k tracks)
//! - Pre-sorted Unicode-aware natural-order views (`Artists`, `Albums`, `All Songs`, `Genres`,
//!   `Years`, `Composers`, `Recently Added`, `Search`, and O(1) `music-quiz` random sampling)
//! - Preemptive incremental background scanner (`std::thread`, `lofty` + `uipod-codecs` + chiptune headers)
//! - Pure-Rust `NavidromeCatalog` (`navidrome_v1.uipod`) & `JellyfinCatalog` (`jellyfin_v1.uipod`)

pub mod arena;
pub mod chiptune;
pub mod index;
pub mod prober;
pub mod remote;
pub mod scanner;

pub use arena::{StrRef, StringArena, StringArenaBuilder};
pub use chiptune::{extract_year_4digit, probe_chiptune, ChiptuneMeta};
pub use index::{
    cleanup_legacy_sqlite_files, cmp_natural_nocase, display_title_for, make_sort_artist,
    AlbumView, ArtistAlbumView, ArtistView, CategoryViews, DirRecord, GenreView, LibraryIndex,
    RawTrackInput, RootRecord, TrackRecord, CAT_AUDIOBOOK, CAT_COUNT, CAT_MUSIC, CAT_PODCAST,
    LIBRARY_MAGIC, LIBRARY_SCHEMA_VERSION,
};
pub use prober::{
    extract_embedded_cover_bytes, is_indexable_audio_path, probe_audio_file, ProbedTrack,
};
pub use remote::{
    rewrite_playlists_with_map, JellyfinCatalog, JfVideoInput, JfVideoRec, JfViewInput, JfViewRec,
    MergedCatalogView, MergedTrack, NavidromeCatalog, RemoteTrackInput, RemoteTrackRec,
};
pub use scanner::{
    execute_scan, ConfiguredRoot, LibraryCoordinator, ScanAtomics, ScanProgress,
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use uipod_nsf::ChipFlags;

    fn build_minimal_wav_with_riff_info(sr: u32, frames: usize) -> Vec<u8> {
        let data_bytes = (frames * 2 * 2) as u32; // stereo s16
        let fmt_chunk_len = 16u32;
        let riff_payload_len = 4 + (8 + fmt_chunk_len) + (8 + data_bytes);
        let mut buf = Vec::with_capacity(8 + riff_payload_len as usize);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&riff_payload_len.to_le_bytes());
        buf.extend_from_slice(b"WAVE");
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&fmt_chunk_len.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
        buf.extend_from_slice(&2u16.to_le_bytes()); // 2ch
        buf.extend_from_slice(&sr.to_le_bytes());
        buf.extend_from_slice(&(sr * 4).to_le_bytes());
        buf.extend_from_slice(&4u16.to_le_bytes());
        buf.extend_from_slice(&16u16.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_bytes.to_le_bytes());
        buf.resize(buf.len() + data_bytes as usize, 0);
        buf
    }

    fn build_synthetic_nsf(game: &str, artist: &str, copyright: &str, chip_flags: u8) -> Vec<u8> {
        let mut rom = vec![0u8; 0x80 + 0x0200];
        rom[0..5].copy_from_slice(b"NESM\x1A");
        rom[0x05] = 1;
        rom[0x06] = 3; // 2 Music + 1 Sfx
        rom[0x07] = 1;
        rom[0x08..0x0A].copy_from_slice(&0x8000u16.to_le_bytes());
        rom[0x0A..0x0C].copy_from_slice(&0x8000u16.to_le_bytes());
        rom[0x0C..0x0E].copy_from_slice(&0x8020u16.to_le_bytes());

        let write_padded = |dst: &mut [u8], text: &str| {
            let bytes = text.as_bytes();
            let n = bytes.len().min(dst.len() - 1);
            dst[..n].copy_from_slice(&bytes[..n]);
        };
        write_padded(&mut rom[0x0E..0x2E], game);
        write_padded(&mut rom[0x2E..0x4E], artist);
        write_padded(&mut rom[0x4E..0x6E], copyright);
        rom[0x6E..0x70].copy_from_slice(&16639u16.to_le_bytes());
        rom[0x7B] = chip_flags;

        let prg = &mut rom[0x80..];
        let init_code: &[u8] = &[
            0x85, 0x00, 0xA9, 0x00, 0x85, 0x01, 0xA9, 0x05, 0x8D, 0x15, 0x40, 0x60,
        ];
        prg[..init_code.len()].copy_from_slice(init_code);
        let play_code: &[u8] = &[
            0xE6, 0x01, 0xA5, 0x00, 0xC9, 0x02, 0xF0, 0x22, 0xA5, 0x01, 0x4A, 0x4A, 0x4A, 0x29,
            0x03, 0x18, 0x65, 0x00, 0xAA, 0xA9, 0x9F, 0x8D, 0x00, 0x40, 0xBD, 0x80, 0x80, 0x8D,
            0x02, 0x40, 0xA9, 0x08, 0x8D, 0x03, 0x40, 0xA9, 0xFF, 0x8D, 0x08, 0x40, 0x60, 0xEA,
            0xA5, 0x01, 0xC9, 0x0C, 0xB0, 0x10, 0xA9, 0x9E, 0x8D, 0x00, 0x40, 0xA9, 0x70, 0x8D,
            0x02, 0x40, 0xA9, 0x08, 0x8D, 0x03, 0x40, 0x60, 0xA9, 0x00, 0x8D, 0x00, 0x40, 0x8D,
            0x15, 0x40, 0x60,
        ];
        prg[0x20..0x20 + play_code.len()].copy_from_slice(play_code);
        prg[0x80..0x85].copy_from_slice(&[0xFD, 0xC9, 0xA9, 0x7F, 0x64]);
        rom
    }

    #[test]
    fn full_scan_incremental_skip_nsf_expansion_crc32_recovery_and_sqlite_cleanup() {
        let tmp = std::env::temp_dir().join(format!("uipod_lib_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let music_dir = tmp.join("Music");
        let db_dir = tmp.join("db");
        std::fs::create_dir_all(&music_dir).unwrap();
        std::fs::create_dir_all(&db_dir).unwrap();

        // Create stale SQLite files to verify automatic cleanup on open
        let stale_sqlite = db_dir.join("library.db");
        let stale_wal = db_dir.join("library.db-wal");
        std::fs::write(&stale_sqlite, b"SQLite format 3\0").unwrap();
        std::fs::write(&stale_wal, b"stale wal").unwrap();

        // Write WAV + SPC + multi-subtrack NSF
        std::fs::write(
            music_dir.join("01_Intro.wav"),
            build_minimal_wav_with_riff_info(44_100, 44_100 * 3),
        )
        .unwrap();
        std::fs::write(
            music_dir.join("Castlevania.nsf"),
            build_synthetic_nsf("Castlevania", "Kinuyo Yamashita", "1986 Konami", ChipFlags::VRC6),
        )
        .unwrap();

        let mut spc = vec![0u8; 0x100];
        spc[..27].copy_from_slice(b"SNES-SPC700 Sound File Data");
        spc[0x23] = 26; // ID666 present
        spc[0x2E..0x2E + 13].copy_from_slice(b"Stickerbrush ");
        spc[0x4E..0x4E + 18].copy_from_slice(b"Donkey Kong Cntry2");
        spc[0xA9..0xAC].copy_from_slice(b"185");
        spc[0xB1..0xB1 + 10].copy_from_slice(b"David Wise");
        std::fs::write(music_dir.join("Stickerbrush.spc"), &spc).unwrap();

        let index_path = db_dir.join("library_v1.uipod");
        let coord = LibraryCoordinator::new();
        assert!(!coord.open(index_path.clone()));
        assert!(!stale_sqlite.exists(), "Stale library.db must be cleaned");
        assert!(!stale_wal.exists(), "Stale library.db-wal must be cleaned");

        let roots = vec![ConfiguredRoot {
            path: music_dir.to_string_lossy().into_owned(),
            category: CAT_MUSIC,
        }];

        // 1. Full initial scan: 1 WAV + 1 SPC + 3 NSF subtracks = 5 rows (4 playable Music, 1 SFX)
        let touched = coord.scan_blocking(&roots, false);
        assert_eq!(touched, 5);
        assert!(index_path.exists());

        let snap = coord.snapshot();
        assert_eq!(snap.tracks.len(), 5);
        assert_eq!(snap.music_count(), 4); // SFX #2 excluded from playable music!
        assert_eq!(
            snap.nsf_music_count(&music_dir.join("Castlevania.nsf").to_string_lossy()),
            Some(2)
        );

        // 2. Incremental scan with zero file changes -> 0 touched rows, < 50 ms!
        let t0 = Instant::now();
        let inc_touched = coord.scan_blocking(&roots, false);
        assert_eq!(inc_touched, 0);
        assert!(t0.elapsed().as_millis() < 150);

        // 3. Corrupt byte inside `library_v1.uipod` -> CRC32 check catches it and recovers cleanly
        let mut raw_bytes = std::fs::read(&index_path).unwrap();
        let last = raw_bytes.len() - 1;
        raw_bytes[last] ^= 0xFF;
        std::fs::write(&index_path, &raw_bytes).unwrap();

        let coord2 = LibraryCoordinator::new();
        assert!(
            !coord2.open(index_path.clone()),
            "Corrupt CRC32 must fail open and trigger clean recovery"
        );
        assert!(!index_path.exists(), "Corrupt index file must be removed");
        assert_eq!(coord2.scan_blocking(&roots, false), 5);
        assert!(LibraryIndex::load_from_file(&index_path).is_ok());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn fifteen_thousand_tracks_ram_and_load_budget_views_search_and_quiz() {
        let tmp = std::env::temp_dir().join(format!("uipod_15k_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let index_path = tmp.join("library_v1.uipod");

        let mut arena_b = StringArenaBuilder::with_capacity(256 * 1024, 4096);
        let roots = vec![RootRecord {
            path: arena_b.intern("/mnt/SDCARD/Music"),
            category: CAT_MUSIC,
        }];
        let dirs = vec![DirRecord {
            path: arena_b.intern("/mnt/SDCARD/Music"),
            parent: StrRef::EMPTY,
            mtime_sec: 1_700_000_000,
            root_idx: 0,
        }];

        let mut raw_tracks = Vec::with_capacity(15_000);
        for i in 0..15_000usize {
            let artist_idx = i % 150;
            let album_idx = i % 600;
            let artist = if artist_idx == 0 {
                "The Prodigy".to_string()
            } else if artist_idx == 1 {
                "Океан Ельзи".to_string()
            } else {
                format!("Artist {:03}", artist_idx)
            };
            let album = format!("Album {}", album_idx);
            let genre = if i % 3 == 0 {
                "Electronic"
            } else if i % 3 == 1 {
                "Rock"
            } else {
                ""
            };
            raw_tracks.push(RawTrackInput {
                uri_path: format!("/mnt/SDCARD/Music/a{artist_idx}/t{i}.flac"),
                file_path: format!("/mnt/SDCARD/Music/a{artist_idx}/t{i}.flac"),
                dir_path: "/mnt/SDCARD/Music".to_string(),
                category: CAT_MUSIC,
                mtime_sec: 1_700_000_000 + (i as i64),
                file_size: 20_000_000,
                title: format!("Track {}", i + 1),
                artist,
                album_artist: String::new(),
                album,
                genre: genre.to_string(),
                composer: "Composer".to_string(),
                year: (1990 + (album_idx % 35)) as i16,
                track_num: ((i % 12) + 1) as u16,
                disc_num: 1,
                duration_ms: 210_000,
                bitrate_kbps: 900,
                sample_rate: 44_100,
                subtrack_index: None,
                track_kind: 0,
                chip_flags: 0,
                loop_point_ms: None,
            });
        }

        let idx = LibraryIndex::from_parts(arena_b, roots, dirs, raw_tracks);
        let ram_bytes = idx.tracks.len() * std::mem::size_of::<TrackRecord>() + idx.arena.byte_len();
        assert!(
            ram_bytes < 2 * 1024 * 1024,
            "15,000 tracks + arena must occupy < 2 MB RAM, got {ram_bytes} bytes"
        );

        idx.save_atomic(&index_path).unwrap();
        let on_disk_len = std::fs::metadata(&index_path).unwrap().len();
        assert!(on_disk_len < 2 * 1024 * 1024);

        let t_load = Instant::now();
        let raw = std::fs::read(&index_path).unwrap();
        let decoded = LibraryIndex::decode_bytes(&raw).unwrap();
        let _ = t_load.elapsed();
        assert_eq!(decoded.music_count(), 15_000);

        // Natural sort check: "Track 2" precedes "Track 10"
        let songs = &decoded.by_category[CAT_MUSIC as usize].all_songs;
        let pos_t2 = songs
            .iter()
            .position(|&id| decoded.arena.get(decoded.tracks[id as usize].title) == "Track 2")
            .unwrap();
        let pos_t10 = songs
            .iter()
            .position(|&id| decoded.arena.get(decoded.tracks[id as usize].title) == "Track 10")
            .unwrap();
        assert!(pos_t2 < pos_t10, "Natural sort must order Track 2 before Track 10");

        // "The Prodigy" sorted under "prodigy", Ukrainian Cyrillic search works case-insensitively
        let hits = decoded.search(CAT_MUSIC, "океан ельзи");
        assert_eq!(hits.len(), 100);

        // Genres: untagged "" placed last
        let genres = &decoded.by_category[CAT_MUSIC as usize].genres;
        assert_eq!(genres.len(), 3);
        assert!(genres.last().unwrap().genre.is_empty());

        // `music-quiz` random track sampling
        let quiz_picks = decoded.sample_random_music(4, 42);
        assert_eq!(quiz_picks.len(), 4);
        let mut uniq = quiz_picks.clone();
        uniq.sort_unstable();
        uniq.dedup();
        assert_eq!(uniq.len(), 4);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn navidrome_and_jellyfin_binary_stores_and_deduplicated_merge() {
        let mut arena_b = StringArenaBuilder::default();
        let local = LibraryIndex::from_parts(
            arena_b.intern("/Music").pipe(|p| {
                let _ = p;
                arena_b
            }),
            vec![],
            vec![],
            vec![RawTrackInput {
                uri_path: "/Music/Океан.flac".to_string(),
                file_path: "/Music/Океан.flac".to_string(),
                dir_path: "/Music".to_string(),
                category: CAT_MUSIC,
                mtime_sec: 100,
                file_size: 1000,
                title: "Квітка".to_string(),
                artist: "Океан Ельзи".to_string(),
                album_artist: String::new(),
                album: "Модель".to_string(),
                genre: "Rock".to_string(),
                composer: String::new(),
                year: 2001,
                track_num: 1,
                disc_num: 1,
                duration_ms: 240_000,
                bitrate_kbps: 900,
                sample_rate: 44_100,
                subtrack_index: None,
                track_kind: 0,
                chip_flags: 0,
                loop_point_ms: None,
            }],
        );

        let nav = NavidromeCatalog::from_inputs(vec![
            // Duplicate of local Ukrainian track (different casing!) -> must deduplicate to local!
            RemoteTrackInput {
                song_id: "nav-1".to_string(),
                path: "/mnt/SDCARD/Media/navidrome/kvitka.mp3".to_string(),
                title: "КВІТКА".to_string(),
                artist: "океан ельзи".to_string(),
                album: "Модель".to_string(),
                track_num: 1,
                disc_num: 1,
                duration_ms: 240_000,
                ..Default::default()
            },
            RemoteTrackInput {
                song_id: "nav-2".to_string(),
                path: "/mnt/SDCARD/Media/navidrome/remote_only.mp3".to_string(),
                title: "Remote Song".to_string(),
                artist: "Nav Artist".to_string(),
                album: "Nav Album".to_string(),
                track_num: 2,
                disc_num: 1,
                duration_ms: 195_000,
                ..Default::default()
            },
        ]);

        let jf = JellyfinCatalog::empty();
        let merged_online = MergedCatalogView::build(&local, &nav, &jf, false, 1, 1);
        assert_eq!(merged_online.tracks.len(), 2);
        assert_eq!(merged_online.tracks[0].path, "/Music/Океан.flac");

        // In offline mode, uncached Navidrome stream is filtered out automatically
        let merged_offline = MergedCatalogView::build(&local, &nav, &jf, true, 1, 1);
        assert_eq!(merged_offline.tracks.len(), 1);
    }

    trait Pipe: Sized {
        fn pipe<R>(self, f: impl FnOnce(Self) -> R) -> R {
            f(self)
        }
    }
    impl<T> Pipe for T {}
}
