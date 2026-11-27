//! `.m3u` / `.m3u8` playlist parser, serializer, path rewriter, and atomic disk writer.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct M3uEntry {
    pub uri: String,
    pub duration_sec: Option<i32>,
    pub title: Option<String>,
}

impl M3uEntry {
    pub fn new(uri: impl Into<String>) -> Self {
        Self {
            uri: uri.into(),
            duration_sec: None,
            title: None,
        }
    }

    pub fn with_extinf(
        uri: impl Into<String>,
        duration_sec: i32,
        title: impl Into<String>,
    ) -> Self {
        Self {
            uri: uri.into(),
            duration_sec: Some(duration_sec),
            title: Some(title.into()),
        }
    }
}

/// Parses an `.m3u` or `.m3u8` text document (tolerating UTF-8 BOM, CRLF, `#EXTINF`,
/// relative/absolute paths, and canonical `#<subtrack>` URIs such as `Game.nsf#1`).
pub fn parse_m3u8(text: &str) -> Vec<M3uEntry> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut entries = Vec::new();
    let mut pending_extinf: Option<(Option<i32>, Option<String>)> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXTINF:") {
            if let Some((dur_str, tit_str)) = rest.split_once(',') {
                let dur = dur_str.trim().parse::<i32>().ok();
                let tit = tit_str.trim();
                let title = (!tit.is_empty()).then(|| tit.to_string());
                pending_extinf = Some((dur, title));
            } else {
                let dur = rest.trim().parse::<i32>().ok();
                pending_extinf = Some((dur, None));
            }
            continue;
        }
        if line.starts_with('#') {
            continue;
        }

        let (duration_sec, title) = pending_extinf.take().unwrap_or((None, None));
        entries.push(M3uEntry {
            uri: line.to_string(),
            duration_sec,
            title,
        });
    }
    entries
}

/// Convenience helper extracting only the track URI/path lines from an `.m3u`/`.m3u8` body.
pub fn parse_m3u8_uris(text: &str) -> Vec<String> {
    parse_m3u8(text).into_iter().map(|e| e.uri).collect()
}

/// Resolves a potentially relative playlist entry URI against `playlist_dir`,
/// preserving any trailing `#<subtrack>` fragment (`Castlevania.nsf#1`).
pub fn resolve_playlist_uri(playlist_dir: &str, entry_uri: &str) -> String {
    let trimmed = entry_uri.trim();
    if trimmed.is_empty() || trimmed.starts_with('/') || trimmed.contains("://") {
        return trimmed.to_string();
    }
    let dir = playlist_dir.trim_end_matches('/');
    if dir.is_empty() {
        trimmed.to_string()
    } else {
        format!("{dir}/{trimmed}")
    }
}

/// Serializes `M3uEntry` items into an `#EXTM3U` UTF-8 playlist string.
pub fn serialize_m3u8(entries: &[M3uEntry]) -> String {
    let mut out = String::with_capacity(entries.len() * 64 + 16);
    out.push_str("#EXTM3U\n");
    for e in entries {
        if e.uri.trim().is_empty() {
            continue;
        }
        if e.duration_sec.is_some() || e.title.is_some() {
            let dur = e.duration_sec.unwrap_or(-1);
            let tit = e.title.as_deref().unwrap_or("");
            out.push_str(&format!("#EXTINF:{dur},{tit}\n"));
        }
        out.push_str(e.uri.trim());
        out.push('\n');
    }
    out
}

/// Serializes bare URI strings into an `#EXTM3U` UTF-8 playlist string.
pub fn serialize_m3u8_uris<S: AsRef<str>>(uris: &[S]) -> String {
    let mut out = String::with_capacity(uris.len() * 48 + 16);
    out.push_str("#EXTM3U\n");
    for u in uris {
        let t = u.as_ref().trim();
        if !t.is_empty() {
            out.push_str(t);
            out.push('\n');
        }
    }
    out
}

/// Rewrites non-comment track path lines in an `.m3u8` body while preserving `#EXTM3U`,
/// `#EXTINF`, and comment lines verbatim.
pub fn rewrite_m3u8_paths<F>(text: &str, mut mapper: F) -> String
where
    F: FnMut(&str) -> Option<String>,
{
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut out = String::with_capacity(text.len() + 32);
    for raw_line in text.lines() {
        let clean = raw_line.trim_end_matches('\r');
        let trimmed = clean.trim();
        if !trimmed.is_empty() && !trimmed.starts_with('#') {
            if let Some(mapped) = mapper(trimmed) {
                out.push_str(&mapped);
            } else {
                out.push_str(clean);
            }
            out.push('\n');
        } else {
            out.push_str(clean);
            out.push('\n');
        }
    }
    out
}

/// Atomically writes an `.m3u8` file to disk via `<path>.tmp` + `rename`.
#[cfg(not(target_arch = "wasm32"))]
pub fn write_m3u8_atomic(path: &std::path::Path, content: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp_path = std::path::PathBuf::from(tmp);
    std::fs::write(&tmp_path, content.as_bytes())?;
    std::fs::rename(&tmp_path, path)
}
