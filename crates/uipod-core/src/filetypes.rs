//! Canonical audio, chiptune, companion sample bank, SoundFont, and video extension registry
//! shared across `UIPodApp` (`Files` browser & folder queue builder), `SdlNativeHost`,
//! `uipod-library` scanner/prober, and `FileIconKind` badges.

use uipod_ui::FileIconKind;

use crate::host::{FsEntry, FsEntryKind};

/// Complete canonical set of playable audio & chiptune file extensions (lowercase, no leading `.`),
/// unified from Rockbox `apps/filetypes.c` (`inbuilt_audio_filetypes`), `lib/rbcodec/metadata/metadata.c`
/// (`AFMT_*`), and UIPod's native Rust codecs (`nsf`, `nsfe`, `gsf`, `minigsf`, `mid`, `midi`, `kar`, `rmi`).
pub const PLAYABLE_AUDIO_EXTENSIONS: &[&str] = &[
    // Chiptune & Synth
    "nsf", "nsfe", "gsf", "minigsf", "spc", "vgm", "vgz", "gbs", "hes", "kss", "sgc", "ay",
    "vtx", "sid", "sap", "cmc", "cm3", "cmr", "cms", "dmc", "dlt", "mpt", "mpd", "rmt", "tmc",
    "tm8", "tm2", "mod", "s3m", "xm", "it", "mid", "midi", "kar", "rmi",
    // Mainstream, Lossless & Legacy Rockbox Audio
    "mp1", "mp2", "mp3", "mpa", "mpga", "flac", "ogg", "oga", "opus", "spx", "wav", "wave",
    "w64", "aif", "aiff", "au", "snd", "m4a", "m4b", "mp4", "mp4a", "alac", "aac", "wv", "ape",
    "mac", "mpc", "tta", "shn", "wma", "asf", "ac3", "a52", "adx", "dsf", "dff", "rm", "ra",
    "oma", "aa3", "at3", "mmf", "vox",
];

#[inline]
fn lower_ascii_ext<'a>(ext: &str, buf: &'a mut [u8; 16]) -> Option<&'a str> {
    let trimmed = ext.trim().trim_start_matches('.');
    if trimmed.is_empty() || trimmed.len() > buf.len() || !trimmed.is_ascii() {
        return None;
    }
    for (dst, src) in buf.iter_mut().zip(trimmed.bytes()) {
        *dst = src.to_ascii_lowercase();
    }
    std::str::from_utf8(&buf[..trimmed.len()]).ok()
}

/// Extract the raw file extension from a path or URI (stripping any `#<subtrack>` fragment first).
#[inline]
pub fn path_extension_str(path_or_uri: &str) -> &str {
    let base = path_or_uri.split('#').next().unwrap_or(path_or_uri).trim();
    let leaf = base.rsplit(['/', '\\']).next().unwrap_or(base);
    match leaf.rfind('.') {
        Some(dot) if dot > 0 && dot + 1 < leaf.len() => &leaf[dot + 1..],
        _ => "",
    }
}

/// Returns `true` if `ext` (case-insensitive, with or without a leading `.`) is a playable
/// audio or chiptune track extension.
///
/// Companion sample banks (`gsflib`) and SoundFonts (`sf2`, `sf3`) are NOT standalone tracks
/// and always return `false`.
pub fn is_playable_audio_extension(ext: &str) -> bool {
    let mut buf = [0u8; 16];
    let Some(lc) = lower_ascii_ext(ext, &mut buf) else {
        return false;
    };
    matches!(
        lc,
        // Chiptune & Synth
        "nsf" | "nsfe" | "gsf" | "minigsf" | "spc" | "vgm" | "vgz" | "gbs" | "hes" | "kss"
            | "sgc" | "ay" | "vtx" | "sid" | "sap" | "cmc" | "cm3" | "cmr" | "cms" | "dmc"
            | "dlt" | "mpt" | "mpd" | "rmt" | "tmc" | "tm8" | "tm2" | "mod" | "s3m" | "xm"
            | "it" | "mid" | "midi" | "kar" | "rmi"
            // Mainstream, Lossless & Legacy Rockbox Audio
            | "mp1" | "mp2" | "mp3" | "mpa" | "mpga" | "flac" | "ogg" | "oga" | "opus" | "spx"
            | "wav" | "wave" | "w64" | "aif" | "aiff" | "au" | "snd" | "m4a" | "m4b" | "mp4"
            | "mp4a" | "alac" | "aac" | "wv" | "ape" | "mac" | "mpc" | "tta" | "shn" | "wma"
            | "asf" | "ac3" | "a52" | "adx" | "dsf" | "dff" | "rm" | "ra" | "oma" | "aa3"
            | "at3" | "mmf" | "vox"
    )
}

/// Returns `true` if `ext` is a companion sample/ROM bank (`.gsflib`) required on disk by
/// sibling `.minigsf` tracks, which must never be queued or indexed as a standalone track.
pub fn is_companion_audio_bank(ext: &str) -> bool {
    let mut buf = [0u8; 16];
    matches!(lower_ascii_ext(ext, &mut buf), Some("gsflib"))
}

/// Returns `true` if `ext` is a SoundFont bank (`.sf2`, `.sf3`).
pub fn is_soundfont_extension(ext: &str) -> bool {
    let mut buf = [0u8; 16];
    matches!(lower_ascii_ext(ext, &mut buf), Some("sf2" | "sf3"))
}

/// Returns `true` if `ext` is a multi-subtrack NES/Famicom container (`.nsf`, `.nsfe`).
pub fn is_nsf_container_extension(ext: &str) -> bool {
    let mut buf = [0u8; 16];
    matches!(lower_ascii_ext(ext, &mut buf), Some("nsf" | "nsfe"))
}

/// Returns `true` if `ext` is a Standard MIDI / Karaoke / RIFF-MIDI file.
pub fn is_midi_extension(ext: &str) -> bool {
    let mut buf = [0u8; 16];
    matches!(
        lower_ascii_ext(ext, &mut buf),
        Some("mid" | "midi" | "kar" | "rmi")
    )
}

/// Returns `true` if `ext` is an M3U / M3U8 playlist file.
pub fn is_playlist_extension(ext: &str) -> bool {
    let mut buf = [0u8; 16];
    matches!(lower_ascii_ext(ext, &mut buf), Some("m3u" | "m3u8"))
}

/// Returns `true` if `ext` is a video container routed to the video player when browsing files
/// or excluded from audio-only library/folder scanning (`!filetype_is_video`).
pub fn is_video_extension(ext: &str) -> bool {
    let mut buf = [0u8; 16];
    matches!(
        lower_ascii_ext(ext, &mut buf),
        Some("mp4" | "m4v" | "mkv" | "avi" | "mov" | "webm" | "mpg" | "mpeg" | "ts" | "wmv" | "rmvb")
    )
}

/// Returns `true` if `ext` is a standalone audio track suitable for music folder playback queues
/// and `uipod-library` audio indexing (excludes `.gsflib`, `.sf2`, and video containers).
pub fn is_standalone_audio_extension(ext: &str) -> bool {
    !is_companion_audio_bank(ext)
        && !is_soundfont_extension(ext)
        && !is_video_extension(ext)
        && is_playable_audio_extension(ext)
}

#[inline]
pub fn is_playable_audio_path(path_or_uri: &str) -> bool {
    is_playable_audio_extension(path_extension_str(path_or_uri))
}

#[inline]
pub fn is_standalone_audio_path(path_or_uri: &str) -> bool {
    is_standalone_audio_extension(path_extension_str(path_or_uri))
}

#[inline]
pub fn is_companion_audio_bank_path(path_or_uri: &str) -> bool {
    is_companion_audio_bank(path_extension_str(path_or_uri))
}

#[inline]
pub fn is_soundfont_path(path_or_uri: &str) -> bool {
    is_soundfont_extension(path_extension_str(path_or_uri))
}

/// Classify a file extension into `(FsEntryKind, uppercase_badge_tag)` for `Files` (`Screen::Browse`).
pub fn classify_fs_extension(ext: &str) -> (FsEntryKind, String) {
    let trimmed = ext.trim().trim_start_matches('.');
    let tag = trimmed.to_ascii_uppercase();
    let mut buf = [0u8; 16];
    let lc = lower_ascii_ext(trimmed, &mut buf).unwrap_or("");

    let kind = if is_nsf_container_extension(lc) {
        FsEntryKind::NsfContainer
    } else if is_companion_audio_bank(lc) {
        FsEntryKind::CompanionBank
    } else if is_soundfont_extension(lc) {
        FsEntryKind::SoundFont
    } else if is_playlist_extension(lc) {
        FsEntryKind::Playlist
    } else if is_video_extension(lc) {
        FsEntryKind::Video
    } else if is_playable_audio_extension(lc) || lc == "cue" {
        FsEntryKind::Audio
    } else if lc == "uipod" || lc == "so" {
        FsEntryKind::Plugin
    } else if matches!(
        lc,
        "txt" | "md" | "markdown" | "cfg" | "ini" | "log" | "json" | "toml" | "nfo" | "lrc"
            | "srt" | "epub" | "fb2" | "mobi" | "prc" | "azw"
    ) {
        FsEntryKind::EbookOrText
    } else {
        FsEntryKind::Other
    };

    (kind, tag)
}

/// Resolve the effective `FsEntryKind` for a browser row, upgrading `FsEntryKind::Other` via the
/// canonical extension registry if a host omitted classification.
pub fn resolve_fs_entry_kind(entry: &FsEntry) -> FsEntryKind {
    if entry.kind != FsEntryKind::Other {
        return entry.kind;
    }
    let ext = {
        let from_path = path_extension_str(&entry.path);
        if !from_path.is_empty() {
            from_path
        } else {
            path_extension_str(&entry.name)
        }
    };
    if ext.is_empty() {
        FsEntryKind::Other
    } else {
        classify_fs_extension(ext).0
    }
}

/// Canonical `FileIconKind` for a `Files` browser entry.
pub fn file_icon_for_fs_entry(entry: &FsEntry) -> FileIconKind {
    let kind = resolve_fs_entry_kind(entry);
    match kind {
        FsEntryKind::Dir => FileIconKind::Folder,
        FsEntryKind::NsfContainer => FileIconKind::from_tag("NSF"),
        FsEntryKind::Playlist => FileIconKind::from_tag("M3U"),
        FsEntryKind::SoundFont => FileIconKind::from_tag("SF2"),
        FsEntryKind::Plugin => FileIconKind::from_tag("UIPOD"),
        FsEntryKind::CompanionBank => FileIconKind::Text("LIB".to_string()),
        FsEntryKind::Audio => {
            let raw = if !entry.icon_tag.is_empty() {
                entry.icon_tag.as_str()
            } else {
                path_extension_str(&entry.name)
            };
            FileIconKind::from_tag(if raw.is_empty() { "WAV" } else { raw })
        }
        FsEntryKind::Video => {
            if !entry.icon_tag.is_empty() {
                FileIconKind::from_tag(&entry.icon_tag)
            } else {
                FileIconKind::Video("MP4".to_string())
            }
        }
        FsEntryKind::EbookOrText => {
            if !entry.icon_tag.is_empty() {
                FileIconKind::from_tag(&entry.icon_tag)
            } else {
                FileIconKind::Text("TXT".to_string())
            }
        }
        FsEntryKind::Other => {
            let raw = if !entry.icon_tag.is_empty() {
                entry.icon_tag.as_str()
            } else {
                path_extension_str(&entry.name)
            };
            if raw.is_empty() {
                FileIconKind::Text("FILE".to_string())
            } else {
                FileIconKind::from_tag(raw)
            }
        }
    }
}
