use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int};
use std::ptr;

use uipod_codecs::nsf_bridge::{
    UipodRsNsfContainerHeader, UipodRsNsfSubtrackInfo, uipod_rs_nsf_get_active_chip_flags,
    uipod_rs_nsf_get_channel_descriptors, uipod_rs_nsf_get_channel_mute_mask,
    uipod_rs_nsf_get_endless_loop, uipod_rs_nsf_parse_metadata, uipod_rs_nsf_reset_session,
    uipod_rs_nsf_scan_container, uipod_rs_nsf_set_channel_mute_mask, uipod_rs_nsf_set_endless_loop,
};
use uipod_codecs::{
    UipodRsTrackMeta, get_nsf_active_chip_flags, get_nsf_apu_telemetry, get_nsf_channel_mute_mask,
    reset_nsf_runtime_session, set_nsf_channel_mute_mask, uipod_rs_codec_close,
    uipod_rs_codec_elapsed_ms, uipod_rs_codec_open, uipod_rs_codec_render_s16,
    uipod_rs_codec_seek_step_ms,
};
use uipod_core::playlists::{
    M3uEntry, parse_m3u8, rewrite_m3u8_paths, serialize_m3u8, write_m3u8_atomic,
};
use uipod_library::{CAT_MUSIC, ConfiguredRoot, LibraryCoordinator, LibraryIndex};
use uipod_nsf::{ChipFlags, SubtrackUri, TrackKind};

/// Builds a valid multi-subtrack 6502 NSF ROM containing:
/// - Subtracks `0` & `1`: continuous arpeggiating Pulse 1 + Triangle music (`TrackKind::Music`)
/// - Subtrack `2`: short 12-frame coin SFX (`TrackKind::Sfx`)
fn build_synthetic_nsf(game: &str, artist: &str, copyright: &str, chip_flags: u8) -> Vec<u8> {
    let mut rom = vec![0u8; 0x80 + 0x0200];
    rom[0..5].copy_from_slice(b"NESM\x1A");
    rom[0x05] = 1; // version
    rom[0x06] = 3; // 3 total songs (2 Music, 1 SFX)
    rom[0x07] = 1; // starting song (1-based)
    rom[0x08..0x0A].copy_from_slice(&0x8000u16.to_le_bytes()); // load
    rom[0x0A..0x0C].copy_from_slice(&0x8000u16.to_le_bytes()); // init
    rom[0x0C..0x0E].copy_from_slice(&0x8020u16.to_le_bytes()); // play

    let write_padded = |dst: &mut [u8], text: &str| {
        let bytes = text.as_bytes();
        let n = bytes.len().min(dst.len() - 1);
        dst[..n].copy_from_slice(&bytes[..n]);
    };
    write_padded(&mut rom[0x0E..0x2E], game);
    write_padded(&mut rom[0x2E..0x4E], artist);
    write_padded(&mut rom[0x4E..0x6E], copyright);
    rom[0x6E..0x70].copy_from_slice(&16639u16.to_le_bytes()); // NTSC 60 Hz
    rom[0x7B] = chip_flags;

    let prg = &mut rom[0x80..];
    // INIT ($8000): A = subtrack (0, 1, 2)
    // Store subtrack in $00, reset frame counter $01 = 0, enable Pulse1 + Triangle ($4015 = $05)
    let init_code: &[u8] = &[
        0x85, 0x00, // STA $00 (subtrack)
        0xA9, 0x00, // LDA #$00
        0x85, 0x01, // STA $01 (tick)
        0xA9, 0x05, // LDA #$05
        0x8D, 0x15, 0x40, // STA $4015
        0x60, // RTS
    ];
    prg[0x00..init_code.len()].copy_from_slice(init_code);

    // PLAY ($8020):
    // Increment $01; if subtrack ($00) == 2 (SFX), silence after 12 frames;
    // otherwise step through 4 arpeggio notes every 8 frames so heuristic sees continuous Music!
    let play_code: &[u8] = &[
        0xE6, 0x01, // 8020: INC $01
        0xA5, 0x00, // 8022: LDA $00
        0xC9, 0x02, // 8024: CMP #$02
        0xF0, 0x22, // 8026: BEQ $804A (SFX handler)
        // Music handler: index = (($01 >> 3) & 3)
        0xA5, 0x01, // 8028: LDA $01
        0x4A, // 802A: LSR A
        0x4A, // 802B: LSR A
        0x4A, // 802C: LSR A
        0x29, 0x03, // 802D: AND #$03
        0x18, // 802F: CLC
        0x65, 0x00, // 8030: ADC $00 (offset pitch table slightly between song 0 & song 1)
        0xAA, // 8032: TAX
        0xA9, 0x9F, // 8033: LDA #$9F (50% duty, constant vol 15)
        0x8D, 0x00, 0x40, // 8035: STA $4000
        0xBD, 0x80, 0x80, // 8038: LDA $8080,X (period lo)
        0x8D, 0x02, 0x40, // 803B: STA $4002
        0xA9, 0x08, // 803E: LDA #$08
        0x8D, 0x03, 0x40, // 8040: STA $4003
        0xA9, 0xFF, // 8043: LDA #$FF (Triangle linear counter)
        0x8D, 0x08, 0x40, // 8045: STA $4008
        0x60, // 8048: RTS
        0xEA, // 8049: NOP
        // SFX handler ($804A): play quick 2-tone blip for 12 frames, then mute $4015 = 0
        0xA5, 0x01, // 804A: LDA $01
        0xC9, 0x0C, // 804C: CMP #$0C
        0xB0, 0x10, // 804E: BCS $8060 (mute)
        0xA9, 0x9E, // 8050: LDA #$9E
        0x8D, 0x00, 0x40, // 8052: STA $4000
        0xA9, 0x70, // 8055: LDA #$70
        0x8D, 0x02, 0x40, // 8057: STA $4002
        0xA9, 0x08, // 805A: LDA #$08
        0x8D, 0x03, 0x40, // 805C: STA $4003
        0x60, // 805F: RTS
        // Mute ($8060):
        0xA9, 0x00, // 8060: LDA #$00
        0x8D, 0x00, 0x40, // 8062: STA $4000
        0x8D, 0x15, 0x40, // 8065: STA $4015
        0x60, // 8068: RTS
    ];
    prg[0x20..0x20 + play_code.len()].copy_from_slice(play_code);

    // Note period table at $8080 (5 entries)
    prg[0x80..0x85].copy_from_slice(&[0xFD, 0xC9, 0xA9, 0x7F, 0x64]);
    rom
}

fn build_minimal_midi() -> Vec<u8> {
    let mut midi = Vec::new();
    midi.extend_from_slice(b"MThd");
    midi.extend_from_slice(&6u32.to_be_bytes());
    midi.extend_from_slice(&0u16.to_be_bytes()); // format 0
    midi.extend_from_slice(&1u16.to_be_bytes()); // 1 track
    midi.extend_from_slice(&480u16.to_be_bytes()); // 480 tpqn

    let trk: &[u8] = &[
        0x00, 0x90, 60, 100, // Note On C4
        0x83, 0x60, 0x80, 60, 0, // +480 ticks: Note Off C4
        0x00, 0xFF, 0x2F, 0x00, // End of Track
    ];
    midi.extend_from_slice(b"MTrk");
    midi.extend_from_slice(&(trk.len() as u32).to_be_bytes());
    midi.extend_from_slice(trk);
    midi
}

#[test]
fn pure_rust_library_scanner_true_shuffle_cascade_and_m3u8_roundtrip() {
    let tmp_dir = std::env::temp_dir().join(format!("uipod_phase2_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    let music_dir = tmp_dir.join("Music");
    let db_dir = tmp_dir.join("userdata");
    std::fs::create_dir_all(&music_dir).unwrap();
    std::fs::create_dir_all(&db_dir).unwrap();

    // Seed stale legacy SQLite artifacts to verify automatic removal on pure-Rust index open/save
    let stale_db = db_dir.join("library.db");
    let stale_wal = db_dir.join("library.db-wal");
    std::fs::write(&stale_db, b"SQLite format 3\0").unwrap();
    std::fs::write(&stale_wal, b"stale-wal").unwrap();

    let prelude_path = music_dir.join("Prelude.mid");
    let castlevania_path = music_dir.join("Castlevania.nsf");
    let megaman_path = music_dir.join("MegaMan2.nsf");
    let contra_path = music_dir.join("Contra.nsf");

    std::fs::write(&prelude_path, build_minimal_midi()).unwrap();
    std::fs::write(
        &castlevania_path,
        build_synthetic_nsf("Castlevania", "Kinuyo Yamashita", "1986 Konami", ChipFlags::VRC6),
    )
    .unwrap();
    std::fs::write(
        &megaman_path,
        build_synthetic_nsf("Mega Man 2", "Takashi Tateishi", "1988 Capcom", 0),
    )
    .unwrap();
    std::fs::write(
        &contra_path,
        build_synthetic_nsf("Contra", "Kazuki Muraoka", "1988 Konami", 0),
    )
    .unwrap();

    // 1. Verify C-ABI container scanner yields 3 subtracks (2 Music + 1 Sfx) per synthetic NSF
    unsafe {
        for real_path in [&castlevania_path, &megaman_path, &contra_path] {
            let c_real = CString::new(real_path.to_str().unwrap()).unwrap();
            let mut hdr = UipodRsNsfContainerHeader {
                game_title: [0; 256],
                artist: [0; 256],
                copyright: [0; 256],
                total_subtracks: 0,
                starting_subtrack: 0,
                chip_flags: 0,
                is_pal: 0,
                payload_crc32: 0,
            };
            let mut subs = [UipodRsNsfSubtrackInfo {
                subtrack_index: 0,
                track_kind: 0,
                chip_flags: 0,
                duration_ms: 0,
                fade_ms: 0,
                loop_point_ms: -1,
                title: [0; 256],
            }; 16];

            let count = uipod_rs_nsf_scan_container(
                c_real.as_ptr(),
                ptr::null(),
                0,
                &mut hdr,
                subs.as_mut_ptr(),
                subs.len(),
            );
            assert_eq!(count, 3, "Each synthetic NSF must yield 3 subtracks");
            assert_eq!(subs[0].track_kind, TrackKind::Music as u8);
            assert_eq!(subs[1].track_kind, TrackKind::Music as u8);
            assert_eq!(subs[2].track_kind, TrackKind::Sfx as u8);
        }
    }

    // 2. Scan media directory via pure-Rust `uipod-library` coordinator
    let index_file = db_dir.join("library_v1.uipod");
    let coord = LibraryCoordinator::new();
    coord.open(index_file.clone());
    assert!(!stale_db.exists(), "Legacy library.db must be cleaned up");
    assert!(!stale_wal.exists(), "Legacy library.db-wal must be cleaned up");

    let touched = coord.scan_blocking(
        &[ConfiguredRoot {
            path: music_dir.to_string_lossy().into_owned(),
            category: CAT_MUSIC,
        }],
        true,
    );
    assert!(touched >= 4);

    // Reload from persisted `library_v1.uipod` to verify CRC32 + binary serialization round-trip
    let persisted = LibraryIndex::load_from_file(&index_file).expect("library_v1.uipod must load cleanly");
    // 1 MIDI + (3 NSF * 3 subtracks) = 10 total records; 1 MIDI + (3 NSF * 2 Music) = 7 playable Music tracks
    assert_eq!(persisted.tracks.len(), 10);
    assert_eq!(persisted.music_count(), 7);

    let prelude_str = prelude_path.to_string_lossy();
    let prelude_rows = persisted.tracks_for_file(&prelude_str);
    assert_eq!(prelude_rows.len(), 1, "Standard Prelude.mid row must be indexed");
    assert_eq!(prelude_rows[0].file_path(&persisted.arena), prelude_str.as_ref());
    assert_eq!(prelude_rows[0].subtrack_index, -1);
    assert_eq!(prelude_rows[0].track_kind, TrackKind::Music as u8);

    let cv_str = castlevania_path.to_string_lossy();
    assert_eq!(persisted.tracks_for_file(&cv_str).len(), 3);
    assert_eq!(persisted.nsf_music_count(&cv_str), Some(2));

    // 3. Verify True Subtrack Shuffle (`sample_random_music` & `folder_music_paths`) excludes SFX `#2`
    let sampled = persisted.sample_random_music(64, 0xCAFE_BABE);
    assert_eq!(sampled.len(), 7);
    let mut shuffled_paths = Vec::new();
    for midx in sampled {
        let (p, _artist, _title, _dur) = persisted.music_at(midx).unwrap();
        assert!(!p.ends_with("#2"), "SFX subtrack #2 leaked into Shuffle: {p}");
        shuffled_paths.push(p.to_string());
    }
    let mm_str = megaman_path.to_string_lossy();
    let co_str = contra_path.to_string_lossy();
    assert!(shuffled_paths.iter().any(|p| p == &format!("{cv_str}#0")));
    assert!(shuffled_paths.iter().any(|p| p == &format!("{cv_str}#1")));
    assert!(shuffled_paths.iter().any(|p| p == &format!("{mm_str}#0")));
    assert!(shuffled_paths.iter().any(|p| p == &format!("{mm_str}#1")));
    assert!(shuffled_paths.iter().any(|p| p == &format!("{co_str}#0")));
    assert!(shuffled_paths.iter().any(|p| p == &format!("{co_str}#1")));

    let folder_shuffled = persisted
        .folder_music_paths(&music_dir.to_string_lossy(), true, 64, 0x1234_5678)
        .expect("Indexed folder query must succeed");
    assert_eq!(folder_shuffled.len(), 7);
    assert!(folder_shuffled.iter().all(|p| !p.ends_with("#2")));

    // 4. Verify File Manager rename cascade (`Contra.nsf` -> `Probotector.nsf`) & delete cascade
    let probotector_path = music_dir.join("Probotector.nsf");
    let pr_str = probotector_path.to_string_lossy();
    coord.mutate_in_place(|idx| idx.with_path_renamed(&co_str, &pr_str, false));
    {
        let snap = coord.snapshot();
        assert!(snap.tracks_for_file(&co_str).is_empty());
        let pr_tracks = snap.tracks_for_file(&pr_str);
        assert_eq!(pr_tracks.len(), 3);
        assert_eq!(snap.arena.get(pr_tracks[0].uri_path), format!("{pr_str}#0"));
        assert_eq!(snap.arena.get(pr_tracks[1].uri_path), format!("{pr_str}#1"));
        assert_eq!(snap.arena.get(pr_tracks[2].uri_path), format!("{pr_str}#2"));
    }
    coord.mutate_in_place(|idx| idx.with_path_deleted(&pr_str, false));
    {
        let snap = coord.snapshot();
        assert_eq!(snap.tracks.len(), 7);
        assert_eq!(snap.music_count(), 5);
        assert!(snap.tracks_for_file(&pr_str).is_empty());
    }

    // 5. Verify `.m3u8` round-trip serialization + path rewrite + metadata lookup via `uipod-core`
    let m3u8_path = tmp_dir.join("VampireHunters.m3u8");
    let entries = vec![
        M3uEntry::with_extinf(
            "/Music/Castlevania.nsf#1",
            124,
            "Kinuyo Yamashita - Castlevania - Track 02",
        ),
        M3uEntry::new("/Music/Contra.nsf#0"),
    ];
    write_m3u8_atomic(&m3u8_path, &serialize_m3u8(&entries)).unwrap();
    let read_back = std::fs::read_to_string(&m3u8_path).unwrap();
    let parsed = parse_m3u8(&read_back);
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].uri, "/Music/Castlevania.nsf#1");
    assert_eq!(parsed[1].uri, "/Music/Contra.nsf#0");

    let rewritten = rewrite_m3u8_paths(&read_back, |line| {
        line.strip_prefix("/Music/Contra.nsf")
            .map(|rest| format!("/Music/Probotector.nsf{rest}"))
    });
    let reparsed = parse_m3u8(&serialize_m3u8(&parse_m3u8(&rewritten)));
    assert_eq!(reparsed[1].uri, "/Music/Probotector.nsf#0");

    let uri = SubtrackUri::parse(&parsed[0].uri);
    assert_eq!(uri.file_path, "/Music/Castlevania.nsf");
    assert_eq!(uri.subtrack_index, Some(1));
    assert_eq!(
        uipod_nsf::format_subtrack_uri(uri.file_path, uri.subtrack_index.unwrap()),
        "/Music/Castlevania.nsf#1"
    );

    // Resolve subtrack metadata directly from container bytes + `/Music/Castlevania.nsf#1` URI
    unsafe {
        let cv_bytes = std::fs::read(&castlevania_path).unwrap();
        let c_uri = CString::new(parsed[0].uri.as_str()).unwrap();
        let mut meta = UipodRsTrackMeta {
            title: [0; 256],
            artist: [0; 256],
            album: [0; 256],
            genre: [0; 128],
            composer: [0; 256],
            comment: [0; 256],
            year: 0,
            track_num: 0,
            duration_ms: 0,
            sample_rate: 0,
            bitrate_kbps: 0,
        };
        assert_eq!(
            uipod_rs_nsf_parse_metadata(cv_bytes.as_ptr(), cv_bytes.len(), c_uri.as_ptr(), &mut meta),
            1
        );
        assert_eq!(meta.track_num, 2); // subtrack #1 -> track 2
        assert_eq!(meta.year, 1986);
        assert_eq!(
            CStr::from_ptr(meta.album.as_ptr().cast::<c_char>()).to_string_lossy(),
            "Castlevania"
        );
        assert_eq!(
            CStr::from_ptr(meta.comment.as_ptr().cast::<c_char>()).to_string_lossy(),
            "VRC6"
        );
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn nsf_channel_mute_mask_live_audio_same_container_persistence_and_reset_hygiene() {
    let game_a = build_synthetic_nsf("Castlevania III", "Konami Kukeiha Club", "1989 Konami", ChipFlags::VRC6);
    let game_b = build_synthetic_nsf("Mega Man 2", "Takashi Tateishi", "1988 Capcom", 0);
    let midi_bytes = build_minimal_midi();

    unsafe {
        reset_nsf_runtime_session();
        assert_eq!(get_nsf_channel_mute_mask(), 0);
        assert_eq!(get_nsf_active_chip_flags(), None);
        assert_eq!(uipod_rs_nsf_get_active_chip_flags(), -1);

        let c_nsf = CString::new("nsf").unwrap();
        let c_midi = CString::new("midi").unwrap();
        let uri_a0 = CString::new("/Music/Castlevania3.nsf#0").unwrap();
        let uri_a1 = CString::new("/Music/Castlevania3.nsf#1").unwrap();
        let uri_b0 = CString::new("/Music/MegaMan2.nsf#0").unwrap();
        let uri_mid = CString::new("/Music/Stage.mid").unwrap();

        // 1. Open Game A Subtrack #0 -> verify active VRC6 chip flags & 8 channel descriptors (5 2A03 + 3 VRC6)
        assert_eq!(
            uipod_rs_codec_open(c_nsf.as_ptr(), uri_a0.as_ptr(), game_a.as_ptr(), game_a.len()),
            0
        );
        assert_eq!(get_nsf_active_chip_flags(), Some(ChipFlags(ChipFlags::VRC6)));
        assert_eq!(uipod_rs_nsf_get_active_chip_flags(), ChipFlags::VRC6 as c_int);
        assert_eq!(uipod_rs_nsf_get_channel_descriptors(ChipFlags::VRC6, ptr::null_mut(), 0), 8);

        // Render unmuted frames -> verify audible PCM output
        let mut pcm = vec![0i16; 2048 * 2];
        let frames = uipod_rs_codec_render_s16(pcm.as_mut_ptr(), 2048, 0);
        assert_eq!(frames, 2048);
        let peak_unmuted = pcm.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        assert!(peak_unmuted > 200, "Expected audible PCM before muting, got peak={peak_unmuted}");

        // 2. Mute all channels live (`0x00FF`) -> verify immediate silence & SeqLock telemetry sync
        uipod_rs_nsf_set_channel_mute_mask(0x00FF);
        assert_eq!(uipod_rs_nsf_get_channel_mute_mask(), 0x00FF);
        // Drain the ~15 Hz AC-coupling capacitor decay (~90 ms = 4096 samples), then verify crisp zero output
        let _ = uipod_rs_codec_render_s16(pcm.as_mut_ptr(), 2048, 0);
        let _ = uipod_rs_codec_render_s16(pcm.as_mut_ptr(), 2048, 0);
        let frames_muted = uipod_rs_codec_render_s16(pcm.as_mut_ptr(), 2048, 0);
        assert_eq!(frames_muted, 2048);
        let peak_muted = pcm[..(frames_muted as usize) * 2]
            .iter()
            .map(|s| s.unsigned_abs())
            .max()
            .unwrap_or(0);
        assert!(
            peak_muted <= 2,
            "All-channel mute mask 0x00FF must silence synthesis immediately, got peak={peak_muted}"
        );
        let tel = get_nsf_apu_telemetry();
        assert_eq!(tel.mute_mask, 0x00FF);
        assert_eq!(tel.channel_count, 8);

        // Verify in-track seek (`L2`/`R2`) and `endless_loop` runtime toggle
        assert_eq!(uipod_rs_codec_seek_step_ms(3_000, u32::MAX), 1);
        assert!(uipod_rs_codec_elapsed_ms() >= 2_980);

        assert_eq!(uipod_rs_nsf_get_endless_loop(), 0);
        uipod_rs_nsf_set_endless_loop(1);
        assert_eq!(uipod_rs_nsf_get_endless_loop(), 1);
        // Sync live `endless_loop` into active engine and verify `Seek +15s` past 2-loop boundary
        let _ = uipod_rs_codec_render_s16(pcm.as_mut_ptr(), 64, 0);
        assert_eq!(uipod_rs_codec_seek_step_ms(15_000, u32::MAX), 1);
        assert!(uipod_rs_codec_elapsed_ms() >= 14_980);
        uipod_rs_nsf_set_endless_loop(0);

        // 3. Set custom bassline mask (`0b00011` = mute Pulse 1 & Pulse 2) and step to Subtrack #1
        //    within the SAME `.nsf` container -> mask MUST persist!
        set_nsf_channel_mute_mask(0b00011);
        uipod_rs_codec_close();
        assert_eq!(
            uipod_rs_codec_open(c_nsf.as_ptr(), uri_a1.as_ptr(), game_a.as_ptr(), game_a.len()),
            0
        );
        assert_eq!(
            get_nsf_channel_mute_mask(),
            0b00011,
            "Channel mute mask must persist across subtracks within the same .nsf container"
        );

        // 4. Switch to a DIFFERENT `.nsf` container (`MegaMan2.nsf#0`) -> mask MUST reset to 0!
        uipod_rs_codec_close();
        assert_eq!(
            uipod_rs_codec_open(c_nsf.as_ptr(), uri_b0.as_ptr(), game_b.as_ptr(), game_b.len()),
            0
        );
        assert_eq!(
            get_nsf_channel_mute_mask(),
            0,
            "Channel mute mask must reset to 0 when switching to a different .nsf container"
        );
        assert_eq!(get_nsf_active_chip_flags(), Some(ChipFlags(0)));

        // 5. Mute a channel, then switch to a standard/non-NSF file (`Stage.mid`) -> mask MUST reset to 0
        //    and `get_nsf_active_chip_flags()` MUST become `None`!
        set_nsf_channel_mute_mask(0b00101);
        uipod_rs_codec_close();
        assert_eq!(
            uipod_rs_codec_open(
                c_midi.as_ptr(),
                uri_mid.as_ptr(),
                midi_bytes.as_ptr(),
                midi_bytes.len()
            ),
            0
        );
        assert_eq!(
            get_nsf_channel_mute_mask(),
            0,
            "Channel mute mask must reset to 0 when loading a non-NSF audio file"
        );
        assert_eq!(get_nsf_active_chip_flags(), None);
        uipod_rs_codec_close();

        // 6. Open NSF again, set mask, then stop playback cleanly (`uipod_rs_nsf_reset_session`) -> mask MUST reset to 0!
        assert_eq!(
            uipod_rs_codec_open(c_nsf.as_ptr(), uri_b0.as_ptr(), game_b.as_ptr(), game_b.len()),
            0
        );
        set_nsf_channel_mute_mask(0b01111);
        uipod_rs_codec_close();
        uipod_rs_nsf_reset_session();
        assert_eq!(get_nsf_channel_mute_mask(), 0);
        assert_eq!(get_nsf_active_chip_flags(), None);
    }
}
