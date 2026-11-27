//! Pure-Rust thread-safe tag & duration prober combining `lofty`, `uipod-codecs`
//! (`.nsf`/`.nsfe` multi-subtrack, `.gsf`/`.minigsf`, `.mid`/`.midi`), and `chiptune`.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use lofty::config::{ParseOptions, ParsingMode};
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::picture::PictureType;
use lofty::probe::Probe;
use lofty::tag::{Accessor, ItemKey};
use uipod_codecs::midi::ParsedMidi;
use uipod_codecs::nsf_bridge::format_nsf_subtrack_title;
use uipod_codecs::psf::{
    infer_track_and_title_from_path, resolve_sibling_path, PsfFile, PsfHeader, PsfTags,
    PSF_VERSION_GSF,
};
use uipod_nsf::{format_subtrack_uri, scan_nsf_container, TrackKind};

use crate::chiptune::{extract_year_4digit, probe_chiptune};

/// Supported audio extensions matching `apps/filetypes.c` (`inbuilt_audio_filetypes`),
/// with video extensions (`mp4`, `wmv`) excluded just like `!filetype_is_video`.
pub fn is_indexable_audio_path(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let e = ext.to_ascii_lowercase();
    if matches!(
        e.as_str(),
        "mp4" | "m4v" | "mkv" | "avi" | "mov" | "webm" | "mpg" | "mpeg" | "ts" | "wmv" | "rmvb"
    ) {
        return false;
    }
    matches!(
        e.as_str(),
        "mp3" | "mp2" | "mpa" | "mp1" | "ogg" | "oga" | "wma" | "asf" | "wav" | "flac"
            | "ac3" | "a52" | "mpc" | "wv" | "m4a" | "m4b" | "mod" | "mpga" | "shn"
            | "aif" | "aiff" | "spx" | "opus" | "sid" | "adx" | "nsf" | "nsfe" | "spc"
            | "ape" | "mac" | "sap" | "rm" | "ra" | "cmc" | "cm3" | "cmr" | "cms" | "dmc"
            | "dlt" | "mpt" | "mpd" | "rmt" | "tmc" | "tm8" | "tm2" | "oma" | "aa3"
            | "at3" | "mmf" | "au" | "snd" | "vox" | "w64" | "tta" | "ay" | "vtx" | "gbs"
            | "hes" | "sgc" | "vgm" | "vgz" | "kss" | "aac" | "gsf" | "minigsf" | "mid"
            | "midi" | "kar" | "rmi"
    )
}

#[derive(Debug, Clone)]
pub struct ProbedTrack {
    pub uri_path: String,
    pub file_path: String,
    pub subtrack_index: Option<u16>,
    pub track_kind: u8,
    pub chip_flags: u8,
    pub loop_point_ms: Option<u32>,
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
}

impl ProbedTrack {
    fn base_single(file_path: &str) -> Self {
        Self {
            uri_path: file_path.to_string(),
            file_path: file_path.to_string(),
            subtrack_index: None,
            track_kind: 0,
            chip_flags: 0,
            loop_point_ms: None,
            title: String::new(),
            artist: String::new(),
            album_artist: String::new(),
            album: String::new(),
            genre: String::new(),
            composer: String::new(),
            year: 0,
            track_num: 0,
            disc_num: 1,
            duration_ms: 0,
            bitrate_kbps: 0,
            sample_rate: 44_100,
        }
    }
}

fn stem_fallback(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .trim()
        .to_string()
}

fn probe_nsf_file(path: &Path, path_str: &str) -> Vec<ProbedTrack> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    let Ok(meta) = scan_nsf_container(&bytes) else {
        return Vec::new();
    };
    let artist = meta.artist.trim().to_string();
    let album = if !meta.game_title.trim().is_empty() {
        meta.game_title.trim().to_string()
    } else {
        stem_fallback(path)
    };
    let composer = meta.copyright.trim().to_string();
    let year = extract_year_4digit(&composer);

    let mut out = Vec::with_capacity(meta.subtracks.len());
    for sub in &meta.subtracks {
        let uri = format_subtrack_uri(path_str, sub.index);
        let title = format_nsf_subtrack_title(&meta, sub.index, path_str);
        out.push(ProbedTrack {
            uri_path: uri,
            file_path: path_str.to_string(),
            subtrack_index: Some(sub.index),
            track_kind: match sub.kind {
                TrackKind::Music => 0,
                TrackKind::Sfx => 1,
            },
            chip_flags: meta.chip_flags.0,
            loop_point_ms: sub.loop_point_ms,
            title,
            artist: artist.clone(),
            album_artist: String::new(),
            album: album.clone(),
            genre: "Chiptune".to_string(),
            composer: composer.clone(),
            year,
            track_num: sub.index.saturating_add(1),
            disc_num: 1,
            duration_ms: sub.duration_ms.saturating_add(sub.fade_ms),
            bitrate_kbps: 1411,
            sample_rate: 44_100,
        });
    }
    out
}

fn read_gsflib_trailer(base_dir: &Path, lib_rel: &str) -> Option<PsfTags> {
    let lib_path = resolve_sibling_path(base_dir, lib_rel)?;
    let mut f = File::open(lib_path).ok()?;
    let flen = f.metadata().ok()?.len();
    if flen < 16 {
        return None;
    }
    let mut hdr_b = [0u8; 16];
    f.read_exact(&mut hdr_b).ok()?;
    let hdr = PsfHeader::parse(&hdr_b).ok()?;
    let tag_off = hdr.tag_offset()?;
    if tag_off >= flen {
        return None;
    }
    let tag_len = (flen - tag_off).min(32_768) as usize;
    f.seek(SeekFrom::Start(tag_off)).ok()?;
    let mut tag_buf = vec![0u8; tag_len];
    f.read_exact(&mut tag_buf).ok()?;
    Some(PsfTags::parse_tag_section(&tag_buf))
}

fn probe_gsf_file(path: &Path, path_str: &str) -> Option<ProbedTrack> {
    let bytes = std::fs::read(path).ok()?;
    let mut tags = PsfFile::parse_tags_from_slice(&bytes, Some(PSF_VERSION_GSF)).ok()?;
    if let (Some(parent_dir), Some(ref lib_rel)) = (path.parent(), &tags.lib) {
        if let Some(parent_tags) = read_gsflib_trailer(parent_dir, lib_rel) {
            tags.merge_fallback_from(&parent_tags);
        }
    }
    let (inf_trk, inf_title) = infer_track_and_title_from_path(path_str);
    let mut trk = ProbedTrack::base_single(path_str);
    trk.title = tags
        .title
        .clone()
        .or(inf_title)
        .unwrap_or_else(|| stem_fallback(path));
    trk.artist = tags.artist.clone().unwrap_or_default();
    trk.album = tags.game.clone().unwrap_or_default();
    trk.genre = tags
        .genre
        .clone()
        .unwrap_or_else(|| "Chiptune".to_string());
    trk.composer = tags.copyright.clone().unwrap_or_default();
    trk.year = tags
        .year
        .unwrap_or(0)
        .clamp(i16::MIN as i32, i16::MAX as i32) as i16;
    trk.track_num = tags.track_num.or(inf_trk).unwrap_or(0) as u16;
    trk.duration_ms = tags.total_duration_ms();
    trk.bitrate_kbps = 1411;
    trk.sample_rate = 44_100;
    Some(trk)
}

fn probe_midi_file(path: &Path, path_str: &str) -> Option<ProbedTrack> {
    let bytes = std::fs::read(path).ok()?;
    let parsed = ParsedMidi::parse(&bytes).ok()?;
    let (inf_trk, inf_title) = infer_track_and_title_from_path(path_str);
    let mut trk = ProbedTrack::base_single(path_str);
    trk.title = parsed
        .meta
        .title
        .or(inf_title)
        .unwrap_or_else(|| stem_fallback(path));
    trk.artist = parsed.meta.artist.unwrap_or_default();
    trk.album = "MIDI".to_string();
    trk.genre = "MIDI".to_string();
    trk.track_num = inf_trk.unwrap_or(0) as u16;
    trk.duration_ms = parsed.meta.duration_ms;
    trk.bitrate_kbps = 1411;
    trk.sample_rate = 44_100;
    Some(trk)
}

fn probe_with_lofty(path: &Path, path_str: &str) -> Option<ProbedTrack> {
    let opts = ParseOptions::new()
        .parsing_mode(ParsingMode::Relaxed)
        .read_cover_art(false);
    let tagged = Probe::open(path).ok()?.options(opts).read().ok()?;
    let props = tagged.properties();

    let mut trk = ProbedTrack::base_single(path_str);
    trk.duration_ms = props.duration().as_millis().min(u32::MAX as u128) as u32;
    trk.bitrate_kbps = props
        .audio_bitrate()
        .or_else(|| props.overall_bitrate())
        .unwrap_or(0)
        .min(u16::MAX as u32) as u16;
    trk.sample_rate = props.sample_rate().unwrap_or(44_100);

    // Prefer primary tag, falling back across any secondary tags for missing fields
    for tag in tagged
        .primary_tag()
        .into_iter()
        .chain(tagged.tags().iter())
    {
        if trk.title.is_empty() {
            if let Some(v) = tag.title() {
                let s = v.trim();
                if !s.is_empty() {
                    trk.title = s.to_string();
                }
            }
        }
        if trk.artist.is_empty() {
            if let Some(v) = tag.artist() {
                let s = v.trim();
                if !s.is_empty() {
                    trk.artist = s.to_string();
                }
            }
        }
        if trk.album_artist.is_empty() {
            if let Some(v) = tag.get_string(&ItemKey::AlbumArtist) {
                let s = v.trim();
                if !s.is_empty() {
                    trk.album_artist = s.to_string();
                }
            }
        }
        if trk.album.is_empty() {
            if let Some(v) = tag.album() {
                let s = v.trim();
                if !s.is_empty() {
                    trk.album = s.to_string();
                }
            }
        }
        if trk.genre.is_empty() {
            if let Some(v) = tag.genre() {
                let s = v.trim();
                if !s.is_empty() {
                    trk.genre = s.to_string();
                }
            }
        }
        if trk.composer.is_empty() {
            if let Some(v) = tag.get_string(&ItemKey::Composer) {
                let s = v.trim();
                if !s.is_empty() {
                    trk.composer = s.to_string();
                }
            }
        }
        if trk.year == 0 {
            if let Some(y) = tag.year() {
                if (1..=9999).contains(&y) {
                    trk.year = y as i16;
                }
            }
        }
        if trk.track_num == 0 {
            if let Some(n) = tag.track() {
                trk.track_num = n.min(u16::MAX as u32) as u16;
            }
        }
        if trk.disc_num <= 1 {
            if let Some(d) = tag.disk() {
                if d > 0 {
                    trk.disc_num = d.min(u16::MAX as u32) as u16;
                }
            }
        }
    }

    Some(trk)
}

/// Probes an audio file on disk and returns `1..=N` `ProbedTrack` records (`N` subtracks for `.nsf`/`.nsfe`).
/// Never touches Rockbox VFS; 100% safe to run on background OS threads.
pub fn probe_audio_file(path: &Path) -> Vec<ProbedTrack> {
    let path_str = path.to_string_lossy();
    let ext_lc = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    if ext_lc == "nsf" || ext_lc == "nsfe" {
        return probe_nsf_file(path, &path_str);
    }

    if ext_lc == "gsf" || ext_lc == "minigsf" {
        if let Some(t) = probe_gsf_file(path, &path_str) {
            return vec![t];
        }
        return Vec::new();
    }

    if matches!(ext_lc.as_str(), "mid" | "midi" | "kar" | "rmi") {
        if let Some(t) = probe_midi_file(path, &path_str) {
            return vec![t];
        }
        return Vec::new();
    }

    if matches!(
        ext_lc.as_str(),
        "spc" | "vgm" | "vgz" | "gbs" | "sid" | "sap"
    ) {
        let mut trk = ProbedTrack::base_single(&path_str);
        if let Some(cm) = probe_chiptune(path, &ext_lc) {
            trk.title = if cm.title.is_empty() {
                stem_fallback(path)
            } else {
                cm.title
            };
            trk.artist = cm.artist;
            trk.album = cm.album;
            trk.composer = cm.composer;
            trk.genre = "Chiptune".to_string();
            trk.year = cm.year;
            trk.duration_ms = cm.duration_ms;
            trk.sample_rate = cm.sample_rate.max(32_000);
            trk.bitrate_kbps = 1411;
        } else {
            trk.title = stem_fallback(path);
            trk.genre = "Chiptune".to_string();
        }
        return vec![trk];
    }

    if let Some(trk) = probe_with_lofty(path, &path_str) {
        return vec![trk];
    }

    // Graceful fallback for untagged / exotic audio formats (e.g. .mod, .adx, .ay, .hes, .kss)
    // as long as the file exists and is non-empty on disk.
    if std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0) {
        let mut trk = ProbedTrack::base_single(&path_str);
        trk.title = stem_fallback(path);
        vec![trk]
    } else {
        Vec::new()
    }
}

/// Extracts raw embedded cover art (`JPEG` / `PNG` / `BMP`) bytes from an audio file's tags,
/// preferring `PictureType::CoverFront` and falling back to the first non-empty embedded picture.
pub fn extract_embedded_cover_bytes(path: &Path) -> Option<Vec<u8>> {
    let opts = ParseOptions::new()
        .parsing_mode(ParsingMode::Relaxed)
        .read_cover_art(true);
    let tagged = Probe::open(path).ok()?.options(opts).read().ok()?;

    for tag in tagged
        .primary_tag()
        .into_iter()
        .chain(tagged.tags().iter())
    {
        if let Some(pic) = tag
            .pictures()
            .iter()
            .find(|p| p.pic_type() == PictureType::CoverFront && !p.data().is_empty())
        {
            return Some(pic.data().to_vec());
        }
    }
    for tag in tagged
        .primary_tag()
        .into_iter()
        .chain(tagged.tags().iter())
    {
        if let Some(pic) = tag.pictures().iter().find(|p| !p.data().is_empty()) {
            return Some(pic.data().to_vec());
        }
    }
    None
}
