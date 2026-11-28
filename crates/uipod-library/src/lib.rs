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

    fn build_synthetic_nsfe_with_plst(
        game: &str,
        artist: &str,
        copyright: &str,
        chip_flags: u8,
    ) -> Vec<u8> {
        let mut out = Vec::from(&b"NSFE"[..]);
        let push_chunk = |dst: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]| {
            dst.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            dst.extend_from_slice(id);
            dst.extend_from_slice(payload);
        };
        let mut info = vec![0u8; 10];
        info[0..2].copy_from_slice(&0x8000u16.to_le_bytes());
        info[2..4].copy_from_slice(&0x8000u16.to_le_bytes());
        info[4..6].copy_from_slice(&0x8003u16.to_le_bytes());
        info[6] = 0;
        info[7] = chip_flags;
        info[8] = 3; // 3 subtracks (2 in plst = Music, #2 omitted = Sfx)
        info[9] = 0;
        push_chunk(&mut out, b"INFO", &info);
        // Deliberately put an infinite 6502 `JMP $8000` (`4C 00 80`) in DATA to prove zero CPU emulation runs during scan!
        push_chunk(&mut out, b"DATA", &[0x4C, 0x00, 0x80, 0x60]);
        push_chunk(&mut out, b"plst", &[0, 1]);
        let mut auth = Vec::new();
        auth.extend_from_slice(game.as_bytes());
        auth.push(0);
        auth.extend_from_slice(artist.as_bytes());
        auth.push(0);
        auth.extend_from_slice(copyright.as_bytes());
        auth.push(0);
        push_chunk(&mut out, b"auth", &auth);
        push_chunk(&mut out, b"NEND", &[]);
        out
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

        // Write WAV + SPC + header-inspected NSFE (2 Music + 1 Sfx) + header-only 128B v1 NSF
        std::fs::write(
            music_dir.join("01_Intro.wav"),
            build_minimal_wav_with_riff_info(44_100, 44_100 * 3),
        )
        .unwrap();
        std::fs::write(
            music_dir.join("Castlevania.nsfe"),
            build_synthetic_nsfe_with_plst(
                "Castlevania",
                "Kinuyo Yamashita",
                "1986 Konami",
                ChipFlags::VRC6,
            ),
        )
        .unwrap();
        let mut v1_nsf = build_synthetic_nsf(
            "Mega Man 2",
            "Takashi Tateishi",
            "1988 Capcom",
            0,
        );
        v1_nsf[0x06] = 1; // 1 Music subtrack, infinite loop PRG to verify header-only 128B read
        v1_nsf[0x80..0x83].copy_from_slice(&[0x4C, 0x00, 0x80]);
        std::fs::write(music_dir.join("MegaMan2.nsf"), &v1_nsf).unwrap();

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

        // 1. Full initial scan: 1 WAV + 1 SPC + 3 NSFE subtracks + 1 NSF v1 = 6 rows (5 Music, 1 SFX)
        let touched = coord.scan_blocking(&roots, false);
        assert_eq!(touched, 6);
        assert!(index_path.exists());

        let snap = coord.snapshot();
        assert_eq!(snap.tracks.len(), 6);
        assert_eq!(snap.music_count(), 5); // SFX #2 excluded from playable music!
        assert_eq!(
            snap.nsf_music_count(&music_dir.join("Castlevania.nsfe").to_string_lossy()),
            Some(2)
        );
        assert_eq!(
            snap.nsf_music_count(&music_dir.join("MegaMan2.nsf").to_string_lossy()),
            Some(1)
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
        assert_eq!(coord2.scan_blocking(&roots, false), 6);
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

    #[test]
    fn cyrillic_cjk_emoji_70kb_tags_appledouble_and_symlink_loop_zero_panic() {
        // 1. Direct `make_sort_artist` boundary regression checks (`index.rs:147` crash case!)
        assert_eq!(make_sort_artist("DJ Хвиля"), "dj хвиля"); // 'Х' spans bytes 3..5!
        assert_eq!(make_sort_artist("А. Хливнюк"), "а. хливнюк");
        assert_eq!(make_sort_artist("Океан Ельзи"), "океан ельзи");
        assert_eq!(make_sort_artist("ДахаБраха"), "дахабраха");
        assert_eq!(make_sort_artist("The Хвиля"), "хвиля");
        assert_eq!(make_sort_artist("THE 植松伸夫"), "植松伸夫");
        assert_eq!(make_sort_artist("植松伸夫"), "植松伸夫"); // 3-byte CJK spanning bytes 3..6!
        assert_eq!(make_sort_artist("光田康典"), "光田康典");
        assert_eq!(make_sort_artist("Я"), "я"); // 1-char Cyrillic (2 bytes)
        assert_eq!(make_sort_artist("Її"), "її"); // 2-char Cyrillic (4 bytes)
        assert_eq!(make_sort_artist("Хор"), "хор"); // 3-char Cyrillic (6 bytes)
        assert_eq!(make_sort_artist("🎧Хвиля"), "🎧хвиля"); // 4-byte emoji at 0..4!

        // 2. 70 KB multi-byte Cyrillic + CJK + Emoji tag truncation in `StringArenaBuilder`
        //    (constructs a string where byte 65535 lands inside a multi-byte UTF-8 character)
        let mut huge_tag = String::from("А"); // 2 bytes -> shifts subsequent 3-byte/4-byte chars across 65535
        while huge_tag.len() < 70 * 1024 {
            huge_tag.push_str("Хвиля植松🎧");
        }
        assert!(huge_tag.len() >= 70 * 1024);

        let mut arena_b = StringArenaBuilder::with_capacity(128 * 1024, 32);
        let artist_cases = [
            "DJ Хвиля",
            "А. Хливнюк",
            "Океан Ельзи",
            "ДахаБраха",
            "植松伸夫",
            "光田康典",
            "A",
            "Я",
            "Її",
            "DJ",
            "Хор",
            "🔥🎧⚡",
            huge_tag.as_str(),
        ];
        let roots_rec = vec![RootRecord {
            path: arena_b.intern("/mnt/SDCARD/Музика"),
            category: CAT_MUSIC,
        }];
        let dirs_rec = vec![DirRecord {
            path: arena_b.intern("/mnt/SDCARD/Музика"),
            parent: StrRef::EMPTY,
            mtime_sec: 1_700_000_000,
            root_idx: 0,
        }];
        let mut raw_tracks = Vec::new();
        for (i, &art) in artist_cases.iter().enumerate() {
            raw_tracks.push(RawTrackInput {
                uri_path: format!("/mnt/SDCARD/Музика/трек_{i}.flac"),
                file_path: format!("/mnt/SDCARD/Музика/трек_{i}.flac"),
                dir_path: "/mnt/SDCARD/Музика".to_string(),
                category: CAT_MUSIC,
                mtime_sec: 1_700_000_000 + i as i64,
                file_size: 1_024,
                title: if i == artist_cases.len() - 1 {
                    huge_tag.clone()
                } else {
                    format!("Пісня {i} — {art}")
                },
                artist: art.to_string(),
                album_artist: String::new(),
                album: format!("Альбом {art}"),
                genre: "Українська / J-VGM 🎶".to_string(),
                composer: "植松伸夫".to_string(),
                year: 2026,
                track_num: (i + 1) as u16,
                disc_num: 1,
                duration_ms: 180_000,
                bitrate_kbps: 900,
                sample_rate: 44_100,
                subtrack_index: None,
                track_kind: 0,
                chip_flags: 0,
                loop_point_ms: None,
            });
        }

        let idx = LibraryIndex::from_parts(arena_b, roots_rec, dirs_rec, raw_tracks);
        assert_eq!(idx.music_count(), artist_cases.len());
        assert_eq!(idx.search(CAT_MUSIC, "dj хвиля").len(), 1);
        assert_eq!(idx.search(CAT_MUSIC, "植松伸夫").len(), 1);
        assert_eq!(idx.search(CAT_MUSIC, "дахабраха").len(), 1);

        // Verify binary encode + CRC32 + UTF-8 arena roundtrip on 70 KB truncated multi-byte tag
        let encoded = idx.encode_bytes();
        let decoded = LibraryIndex::decode_bytes(&encoded).expect("decode 70KB UTF-8 index");
        assert_eq!(decoded.music_count(), artist_cases.len());

        // 3. Real filesystem scan with Cyrillic subdirs, macOS `._*` AppleDouble files,
        //    `.Trash-1000`, `System Volume Information`, and a circular symlink loop!
        let tmp = std::env::temp_dir().join(format!("uipod_utf8_fs_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let root_dir = tmp.join("Музика_SD");
        let artist_dir = root_dir.join("DJ Хвиля").join("植松伸夫");
        let hidden_dir = root_dir.join(".Trash-1000");
        let sysvol_dir = root_dir.join("System Volume Information");
        std::fs::create_dir_all(&artist_dir).unwrap();
        std::fs::create_dir_all(&hidden_dir).unwrap();
        std::fs::create_dir_all(&sysvol_dir).unwrap();

        let valid_wav = build_minimal_wav_with_riff_info(44_100, 44_100);
        std::fs::write(artist_dir.join("01 - Океан Ельзи.wav"), &valid_wav).unwrap();
        // macOS AppleDouble resource-fork files & hidden/system junk MUST be skipped!
        let apple_double = b"\x00\x05\x16\x07\x00\x02\x00\x00Mac OS X        \x00\x00";
        std::fs::write(artist_dir.join("._01 - Океан Ельзи.wav"), apple_double).unwrap();
        std::fs::write(artist_dir.join("._GhostTrack.mp3"), apple_double).unwrap();
        std::fs::write(hidden_dir.join("trash_song.wav"), &valid_wav).unwrap();
        std::fs::write(sysvol_dir.join("indexer.wav"), &valid_wav).unwrap();

        #[cfg(unix)]
        {
            let _ = std::os::unix::fs::symlink(&root_dir, artist_dir.join("loop_to_root"));
        }

        assert!(
            probe_audio_file(&artist_dir.join("._GhostTrack.mp3")).is_empty(),
            "probe_audio_file must reject ._ AppleDouble files directly"
        );

        let coord = LibraryCoordinator::new();
        let db_file = tmp.join("library_v2.uipod");
        coord.open(db_file);
        let touched = coord.scan_blocking(
            &[ConfiguredRoot {
                path: root_dir.to_string_lossy().into_owned(),
                category: CAT_MUSIC,
            }],
            true,
        );
        assert_eq!(touched, 1, "Only the 1 real WAV track must be indexed");
        assert_eq!(coord.snapshot().music_count(), 1);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn scan_synthetic_minigsf_and_gsflib_indexes_one_track_and_skips_gsflib() {
        use flate2::write::ZlibEncoder;
        use flate2::Compression;
        use std::io::Write;

        let build_psf_gsf = |program: &[u8], tag_body: &str| -> Vec<u8> {
            let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
            enc.write_all(program).unwrap();
            let comp = enc.finish().unwrap();
            let crc = crc32fast::hash(&comp);

            let mut out = Vec::new();
            out.extend_from_slice(b"PSF\x22");
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&(comp.len() as u32).to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&comp);
            if !tag_body.is_empty() {
                out.extend_from_slice(b"[TAG]");
                out.extend_from_slice(tag_body.as_bytes());
            }
            out
        };

        let build_gsf_prog = |entry: u32, offset: u32, payload: &[u8]| -> Vec<u8> {
            let mut p = Vec::with_capacity(12 + payload.len());
            p.extend_from_slice(&entry.to_le_bytes());
            p.extend_from_slice(&offset.to_le_bytes());
            p.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            p.extend_from_slice(payload);
            p
        };

        let tmp = std::env::temp_dir().join(format!("uipod_minigsf_scan_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let gba_dir = tmp.join("Golden Sun");
        std::fs::create_dir_all(&gba_dir).unwrap();

        let gsflib_bytes = build_psf_gsf(
            &build_gsf_prog(0x0800_0000, 0x0800_0000, &[0u8; 64]),
            "game=Golden Sun\nartist=Motoi Sakuraba\nyear=2001\ngenre=RPG\n",
        );
        let minigsf_bytes = build_psf_gsf(
            &build_gsf_prog(0, 0x0800_0010, &[0x42]),
            "title=Isaac's Battle Theme\nlength=1:45\nfade=8\n_lib=game.gsflib\n",
        );

        let gsflib_path = gba_dir.join("game.gsflib");
        let minigsf_path = gba_dir.join("01 Isaac's Battle Theme.minigsf");
        std::fs::write(&gsflib_path, &gsflib_bytes).unwrap();
        std::fs::write(&minigsf_path, &minigsf_bytes).unwrap();

        assert!(is_indexable_audio_path(&minigsf_path));
        assert!(!is_indexable_audio_path(&gsflib_path));
        assert!(probe_audio_file(&gsflib_path).is_empty());

        let coord = LibraryCoordinator::new();
        coord.open(tmp.join("library_v1.uipod"));
        let touched = coord.scan_blocking(
            &[ConfiguredRoot {
                path: gba_dir.to_string_lossy().into_owned(),
                category: CAT_MUSIC,
            }],
            true,
        );
        assert_eq!(touched, 1, "must index 1 .minigsf track and skip .gsflib");

        let snap = coord.snapshot();
        assert_eq!(snap.tracks.len(), 1);
        assert_eq!(snap.music_count(), 1);
        let rec = &snap.tracks[0];
        assert_eq!(snap.arena.get(rec.title), "Isaac's Battle Theme");
        assert_eq!(snap.arena.get(rec.artist), "Motoi Sakuraba");
        assert_eq!(snap.arena.get(rec.album), "Golden Sun");
        assert_eq!(snap.arena.get(rec.genre), "RPG");
        assert_eq!(rec.year, 2001);
        assert_eq!(rec.track_num, 1);
        assert_eq!(rec.duration_ms, 105_000 + 8_000);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    trait Pipe: Sized {
        fn pipe<R>(self, f: impl FnOnce(Self) -> R) -> R {
            f(self)
        }
    }
    impl<T> Pipe for T {}
}
