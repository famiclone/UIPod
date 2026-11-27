//! `.cue` cuesheet parser (UTF-8 / UTF-16 BOM / ISO-8859-1 tolerant) and pure-Rust
//! `.m4b` / MP4 chapter extractor (QuickTime `tref/chap` text track + Nero `chpl` atom).

use std::io::{Cursor, Read, Seek, SeekFrom};

pub const DEFAULT_CHAPTER_SKIP_THRESH_MS: u64 = 3_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChapterTrack {
    pub number: u16,
    pub title: String,
    pub performer: String,
    pub songwriter: String,
    pub start_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CueSheet {
    pub file: String,
    pub title: String,
    pub performer: String,
    pub songwriter: String,
    pub tracks: Vec<ChapterTrack>,
}

impl CueSheet {
    /// Returns the index of the active chapter/subtrack at `pos_ms`.
    pub fn find_chapter_at_ms(&self, pos_ms: u64) -> Option<usize> {
        if self.tracks.is_empty() {
            return None;
        }
        let mut idx = 0usize;
        while idx + 1 < self.tracks.len() && self.tracks[idx + 1].start_ms <= pos_ms {
            idx += 1;
        }
        Some(idx)
    }

    /// Computes target seek offset in ms when skipping forward (`dir >= 0`) or backward (`dir < 0`).
    /// Returns `None` when advancing past the final chapter (caller should advance to next file).
    pub fn skip_chapter(&self, curr_pos_ms: u64, dir: i8, skip_thresh_ms: u64) -> Option<u64> {
        let mut idx = self.find_chapter_at_ms(curr_pos_ms)?;
        if dir > 0 {
            if idx + 1 >= self.tracks.len() {
                return None;
            }
            idx += 1;
        } else if idx > 0 && curr_pos_ms.saturating_sub(self.tracks[idx].start_ms) < skip_thresh_ms
        {
            idx -= 1;
        }
        Some(self.tracks[idx].start_ms)
    }
}

fn decode_text_auto(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let u16s: Vec<u16> = rest
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let u16s: Vec<u16> = rest
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => bytes.iter().map(|&b| b as char).collect(), // ISO-8859-1 / Latin-1 fallback
    }
}

fn extract_cue_arg(rest: &str) -> &str {
    let trimmed = rest.trim();
    if let Some(after_q) = trimmed.strip_prefix('"') {
        if let Some((quoted, _)) = after_q.split_once('"') {
            return quoted;
        }
        return after_q;
    }
    trimmed.split_whitespace().next().unwrap_or("")
}

/// Parses `MM:SS:FF` (75 CD frames per second) into milliseconds.
pub fn parse_cue_timestamp_ms(ts: &str) -> Option<u64> {
    let mut parts = ts.trim().split(':');
    let mm: u64 = parts.next()?.trim().parse().ok()?;
    let ss: u64 = parts.next()?.trim().parse().ok()?;
    let ff: u64 = parts.next()?.trim().parse().ok()?;
    if ss >= 60 || ff >= 75 || mm > 30_000 {
        return None;
    }
    Some(mm * 60_000 + ss * 1_000 + (ff * 1_000) / 75)
}

/// Parses a `.cue` cuesheet from raw bytes (`UTF-8`, `UTF-16LE/BE` BOM, or `ISO-8859-1`),
/// resolving relative `FILE` names against `cue_dir` when provided.
pub fn parse_cuesheet_bytes(bytes: &[u8], cue_dir: Option<&str>) -> Option<CueSheet> {
    let text = decode_text_auto(bytes);
    let mut cue = CueSheet::default();
    let mut cur_track: Option<ChapterTrack> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let mut words = line.splitn(2, char::is_whitespace);
        let cmd = words.next().unwrap_or("");
        let rest = words.next().unwrap_or("").trim();

        if cmd.eq_ignore_ascii_case("FILE") {
            if cue.file.is_empty() && cur_track.is_none() {
                cue.file = extract_cue_arg(rest).to_string();
            }
        } else if cmd.eq_ignore_ascii_case("TRACK") {
            if let Some(prev) = cur_track.take() {
                cue.tracks.push(prev);
            }
            let mut tw = rest.split_whitespace();
            let num = tw
                .next()
                .and_then(|s| s.parse::<u16>().ok())
                .unwrap_or((cue.tracks.len() + 1) as u16);
            cur_track = Some(ChapterTrack {
                number: num,
                title: String::new(),
                performer: String::new(),
                songwriter: String::new(),
                start_ms: 0,
            });
        } else if cmd.eq_ignore_ascii_case("TITLE") {
            let val = extract_cue_arg(rest).to_string();
            if let Some(ref mut t) = cur_track {
                t.title = val;
            } else {
                cue.title = val;
            }
        } else if cmd.eq_ignore_ascii_case("PERFORMER") {
            let val = extract_cue_arg(rest).to_string();
            if let Some(ref mut t) = cur_track {
                t.performer = val;
            } else {
                cue.performer = val;
            }
        } else if cmd.eq_ignore_ascii_case("SONGWRITER") {
            let val = extract_cue_arg(rest).to_string();
            if let Some(ref mut t) = cur_track {
                t.songwriter = val;
            } else {
                cue.songwriter = val;
            }
        } else if cmd.eq_ignore_ascii_case("INDEX") {
            let mut iw = rest.split_whitespace();
            let idx_no = iw.next().unwrap_or("");
            let ts_str = iw.next().unwrap_or("");
            if (idx_no == "01" || idx_no == "1") && !ts_str.is_empty() {
                if let (Some(ref mut t), Some(ms)) = (&mut cur_track, parse_cue_timestamp_ms(ts_str))
                {
                    t.start_ms = ms;
                }
            }
        }
    }

    if let Some(last) = cur_track.take() {
        cue.tracks.push(last);
    }
    if cue.tracks.is_empty() {
        return None;
    }

    if !cue.file.is_empty() && !cue.file.contains('/') && !cue.file.contains('\\') {
        if let Some(dir) = cue_dir {
            let clean_dir = dir.trim_end_matches('/');
            if !clean_dir.is_empty() {
                cue.file = format!("{clean_dir}/{}", cue.file);
            }
        }
    }

    for t in &mut cue.tracks {
        if t.performer.is_empty() && !cue.performer.is_empty() {
            t.performer = cue.performer.clone();
        }
        if t.songwriter.is_empty() && !cue.songwriter.is_empty() {
            t.songwriter = cue.songwriter.clone();
        }
    }

    Some(cue)
}

// ============================================================================
// Pure-Rust `.m4b` / MP4 Chapter Extractor (`QuickTime tref/chap` + `Nero chpl`)
// ============================================================================

const fn fourcc(b: &[u8; 4]) -> u32 {
    ((b[0] as u32) << 24) | ((b[1] as u32) << 16) | ((b[2] as u32) << 8) | (b[3] as u32)
}

const ID_MOOV: u32 = fourcc(b"moov");
const ID_TRAK: u32 = fourcc(b"trak");
const ID_MDIA: u32 = fourcc(b"mdia");
const ID_MINF: u32 = fourcc(b"minf");
const ID_STBL: u32 = fourcc(b"stbl");
const ID_UDTA: u32 = fourcc(b"udta");
const ID_TREF: u32 = fourcc(b"tref");
const ID_TKHD: u32 = fourcc(b"tkhd");
const ID_MDHD: u32 = fourcc(b"mdhd");
const ID_STTS: u32 = fourcc(b"stts");
const ID_STSC: u32 = fourcc(b"stsc");
const ID_STSZ: u32 = fourcc(b"stsz");
const ID_STCO: u32 = fourcc(b"stco");
const ID_CO64: u32 = fourcc(b"co64");
const ID_CHAP: u32 = fourcc(b"chap");
const ID_CHPL: u32 = fourcc(b"chpl");

#[derive(Default, Clone, Copy)]
struct M4bTrak {
    id: u32,
    timescale: u32,
    stts_off: u64,
    stsc_off: u64,
    stsz_off: u64,
    stco_off: u64,
    co64: bool,
}

#[derive(Default)]
struct M4bScanCtx {
    traks: Vec<M4bTrak>,
    chap_ids: Vec<u32>,
    chpl_off: u64,
}

fn rd_u16_be<R: Read>(r: &mut R) -> Option<u16> {
    let mut b = [0u8; 2];
    r.read_exact(&mut b).ok()?;
    Some(u16::from_be_bytes(b))
}

fn rd_u32_be<R: Read>(r: &mut R) -> Option<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b).ok()?;
    Some(u32::from_be_bytes(b))
}

fn rd_u64_be<R: Read>(r: &mut R) -> Option<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b).ok()?;
    Some(u64::from_be_bytes(b))
}

fn unescape_xml_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    input
        .replace("&apos;", "'")
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn walk_mp4_atoms<R: Read + Seek>(
    r: &mut R,
    mut pos: u64,
    end: u64,
    depth: usize,
    cur_trak: Option<usize>,
    ctx: &mut M4bScanCtx,
) {
    while pos + 8 <= end && depth < 7 {
        if r.seek(SeekFrom::Start(pos)).is_err() {
            return;
        }
        let (Some(sz32), Some(atype)) = (rd_u32_be(r), rd_u32_be(r)) else {
            return;
        };
        let (hdr, size) = if sz32 == 1 {
            let Some(sz64) = rd_u64_be(r) else {
                return;
            };
            (16u64, sz64)
        } else if sz32 == 0 {
            (8u64, end - pos)
        } else {
            (8u64, sz32 as u64)
        };
        if size < hdr || pos + size > end {
            return;
        }
        let body = pos + hdr;
        let atom_end = pos + size;

        match atype {
            ID_MOOV | ID_MDIA | ID_MINF | ID_STBL | ID_UDTA | ID_TREF => {
                walk_mp4_atoms(r, body, atom_end, depth + 1, cur_trak, ctx);
            }
            ID_TRAK => {
                if ctx.traks.len() < 16 {
                    let idx = ctx.traks.len();
                    ctx.traks.push(M4bTrak::default());
                    walk_mp4_atoms(r, body, atom_end, depth + 1, Some(idx), ctx);
                }
            }
            ID_TKHD => {
                if let Some(ti) = cur_trak {
                    let mut ver = [0u8; 1];
                    if r.read_exact(&mut ver).is_ok() {
                        let id_off = body + if ver[0] != 0 { 20 } else { 12 };
                        if r.seek(SeekFrom::Start(id_off)).is_ok() {
                            if let Some(tid) = rd_u32_be(r) {
                                ctx.traks[ti].id = tid;
                            }
                        }
                    }
                }
            }
            ID_MDHD => {
                if let Some(ti) = cur_trak {
                    let mut ver = [0u8; 1];
                    if r.read_exact(&mut ver).is_ok() {
                        let ts_off = body + if ver[0] != 0 { 20 } else { 12 };
                        if r.seek(SeekFrom::Start(ts_off)).is_ok() {
                            if let Some(ts) = rd_u32_be(r) {
                                ctx.traks[ti].timescale = ts;
                            }
                        }
                    }
                }
            }
            ID_STTS => {
                if let Some(ti) = cur_trak {
                    ctx.traks[ti].stts_off = body;
                }
            }
            ID_STSC => {
                if let Some(ti) = cur_trak {
                    ctx.traks[ti].stsc_off = body;
                }
            }
            ID_STSZ => {
                if let Some(ti) = cur_trak {
                    ctx.traks[ti].stsz_off = body;
                }
            }
            ID_STCO => {
                if let Some(ti) = cur_trak {
                    ctx.traks[ti].stco_off = body;
                    ctx.traks[ti].co64 = false;
                }
            }
            ID_CO64 => {
                if let Some(ti) = cur_trak {
                    ctx.traks[ti].stco_off = body;
                    ctx.traks[ti].co64 = true;
                }
            }
            ID_CHAP => {
                let mut p = body;
                while p + 4 <= atom_end && ctx.chap_ids.len() < 8 {
                    if r.seek(SeekFrom::Start(p)).is_err() {
                        break;
                    }
                    let Some(cid) = rd_u32_be(r) else {
                        break;
                    };
                    ctx.chap_ids.push(cid);
                    p += 4;
                }
            }
            ID_CHPL => {
                ctx.chpl_off = body;
            }
            _ => {}
        }

        pos = atom_end;
    }
}

fn read_qt_sample_title<R: Read + Seek>(
    r: &mut R,
    off: u64,
    sample_size: u32,
    chap_num: u16,
) -> String {
    if r.seek(SeekFrom::Start(off)).is_ok() {
        if let Some(mut len) = rd_u16_be(r).map(|v| v as usize) {
            if sample_size >= 2 {
                len = len.min((sample_size - 2) as usize);
            }
            len = len.min(512);
            if len > 0 {
                let mut raw = vec![0u8; len];
                if r.read_exact(&mut raw).is_ok() {
                    let text = if raw.starts_with(&[0xFF, 0xFE]) || raw.starts_with(&[0xFE, 0xFF])
                    {
                        decode_text_auto(&raw)
                    } else {
                        String::from_utf8_lossy(&raw).into_owned()
                    };
                    let cleaned = unescape_xml_entities(text.trim_matches('\0').trim());
                    if !cleaned.is_empty() {
                        return cleaned;
                    }
                }
            }
        }
    }
    format!("Chapter {chap_num}")
}

fn load_qt_chapter_trak<R: Read + Seek>(r: &mut R, t: &M4bTrak) -> Vec<ChapterTrack> {
    if t.timescale == 0
        || t.stts_off == 0
        || t.stsc_off == 0
        || t.stsz_off == 0
        || t.stco_off == 0
    {
        return Vec::new();
    }
    const MAX_CHAPTERS: usize = 256;

    if r.seek(SeekFrom::Start(t.stts_off)).is_err() {
        return Vec::new();
    }
    let (Some(_ver), Some(nent)) = (rd_u32_be(r), rd_u32_be(r)) else {
        return Vec::new();
    };
    let mut starts_ms = Vec::new();
    let mut acc_ticks = 0u64;
    for _ in 0..nent {
        if starts_ms.len() >= MAX_CHAPTERS {
            break;
        }
        let (Some(cnt), Some(delta)) = (rd_u32_be(r), rd_u32_be(r)) else {
            return Vec::new();
        };
        for _ in 0..cnt {
            if starts_ms.len() >= MAX_CHAPTERS {
                break;
            }
            starts_ms.push((acc_ticks * 1000) / (t.timescale as u64));
            acc_ticks = acc_ticks.saturating_add(delta as u64);
        }
    }
    if starts_ms.len() < 2 {
        return Vec::new();
    }

    if r.seek(SeekFrom::Start(t.stsz_off)).is_err() {
        return Vec::new();
    }
    let (Some(_), Some(uniform), Some(scnt)) = (rd_u32_be(r), rd_u32_be(r), rd_u32_be(r)) else {
        return Vec::new();
    };
    let n = starts_ms.len().min(scnt as usize);
    if n < 2 {
        return Vec::new();
    }
    let mut sample_sizes = Vec::with_capacity(n);
    for _ in 0..n {
        if uniform != 0 {
            sample_sizes.push(uniform);
        } else if let Some(sz) = rd_u32_be(r) {
            sample_sizes.push(sz);
        } else {
            return Vec::new();
        }
    }

    if r.seek(SeekFrom::Start(t.stco_off)).is_err() {
        return Vec::new();
    }
    let (Some(_), Some(nchunks_raw)) = (rd_u32_be(r), rd_u32_be(r)) else {
        return Vec::new();
    };
    let nchunks = (nchunks_raw as usize).min(MAX_CHAPTERS);
    let mut chunk_offs = Vec::with_capacity(nchunks);
    for _ in 0..nchunks {
        let off = if t.co64 {
            rd_u64_be(r)
        } else {
            rd_u32_be(r).map(|v| v as u64)
        };
        let Some(off) = off else {
            return Vec::new();
        };
        chunk_offs.push(off);
    }

    if r.seek(SeekFrom::Start(t.stsc_off)).is_err() {
        return Vec::new();
    }
    let (Some(_), Some(nstsc_raw)) = (rd_u32_be(r), rd_u32_be(r)) else {
        return Vec::new();
    };
    let nstsc = (nstsc_raw as usize).min(MAX_CHAPTERS);
    if nstsc == 0 {
        return Vec::new();
    }
    let mut stsc = Vec::with_capacity(nstsc);
    for _ in 0..nstsc {
        let (Some(first_chunk), Some(spc), Some(_desc)) =
            (rd_u32_be(r), rd_u32_be(r), rd_u32_be(r))
        else {
            return Vec::new();
        };
        stsc.push((first_chunk, spc));
    }

    let mut sample_offs = Vec::with_capacity(n);
    let mut entry = 0usize;
    for (c_idx, &chunk_base) in chunk_offs.iter().enumerate() {
        if sample_offs.len() >= n {
            break;
        }
        let chunk_1based = (c_idx + 1) as u32;
        while entry + 1 < stsc.len() && chunk_1based >= stsc[entry + 1].0 {
            entry += 1;
        }
        let mut off = chunk_base;
        for _ in 0..stsc[entry].1 {
            if sample_offs.len() >= n {
                break;
            }
            let s_idx = sample_offs.len();
            sample_offs.push(off);
            off = off.saturating_add(sample_sizes[s_idx] as u64);
        }
    }
    if sample_offs.len() < 2 {
        return Vec::new();
    }

    let mut out = Vec::with_capacity(sample_offs.len());
    for i in 0..sample_offs.len() {
        let num = (i + 1) as u16;
        let title = read_qt_sample_title(r, sample_offs[i], sample_sizes[i], num);
        out.push(ChapterTrack {
            number: num,
            title,
            performer: String::new(),
            songwriter: String::new(),
            start_ms: starts_ms[i],
        });
    }
    out
}

fn load_nero_chpl<R: Read + Seek>(r: &mut R, chpl_off: u64) -> Vec<ChapterTrack> {
    if chpl_off == 0 || r.seek(SeekFrom::Start(chpl_off + 8)).is_err() {
        return Vec::new();
    }
    let mut cnt_b = [0u8; 1];
    if r.read_exact(&mut cnt_b).is_err() {
        return Vec::new();
    }
    let n = cnt_b[0] as usize;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let Some(ts_100ns) = rd_u64_be(r) else {
            break;
        };
        let mut len_b = [0u8; 1];
        if r.read_exact(&mut len_b).is_err() {
            break;
        }
        let tlen = len_b[0] as usize;
        let mut raw = vec![0u8; tlen];
        if tlen > 0 && r.read_exact(&mut raw).is_err() {
            break;
        }
        let num = (i + 1) as u16;
        let parsed = unescape_xml_entities(String::from_utf8_lossy(&raw).trim());
        let title = if parsed.is_empty() {
            format!("Chapter {num}")
        } else {
            parsed
        };
        out.push(ChapterTrack {
            number: num,
            title,
            performer: String::new(),
            songwriter: String::new(),
            start_ms: ts_100ns / 10_000,
        });
    }
    out
}

/// Extracts ordered `.m4b` / MP4 chapters (QuickTime chapter track primary, Nero `chpl` fallback).
pub fn extract_m4b_chapters_from_reader<R: Read + Seek>(
    r: &mut R,
    total_len: u64,
) -> Vec<ChapterTrack> {
    let mut ctx = M4bScanCtx::default();
    walk_mp4_atoms(r, 0, total_len, 0, None, &mut ctx);

    let mut chapters = Vec::new();
    for &cid in &ctx.chap_ids {
        if let Some(trak) = ctx.traks.iter().find(|t| t.id == cid).copied() {
            let candidate = load_qt_chapter_trak(r, &trak);
            if candidate.len() >= 2 {
                chapters = candidate;
                break;
            }
        }
    }
    if chapters.len() < 2 && ctx.chpl_off != 0 {
        chapters = load_nero_chpl(r, ctx.chpl_off);
    }
    if chapters.len() < 2 {
        return Vec::new();
    }
    for w in chapters.windows(2) {
        if w[1].start_ms < w[0].start_ms {
            return Vec::new();
        }
    }
    chapters
}

/// Extracts `.m4b` / MP4 chapters from an in-memory byte slice.
pub fn extract_m4b_chapters_bytes(bytes: &[u8]) -> Vec<ChapterTrack> {
    let mut cur = Cursor::new(bytes);
    extract_m4b_chapters_from_reader(&mut cur, bytes.len() as u64)
}
