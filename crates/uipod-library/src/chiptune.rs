//! Compact pure-Rust chiptune header parsers for `.spc` (ID666), `.vgm`/`.vgz` (GD3),
//! `.gbs`, `.sid` (PSID/RSID), and `.sap`.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use flate2::read::GzDecoder;

#[derive(Debug, Clone, Default)]
pub struct ChiptuneMeta {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub composer: String,
    pub year: i16,
    pub duration_ms: u32,
    pub sample_rate: u32,
}

fn clean_fixed_text(bytes: &[u8], latin1: bool) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let slice = &bytes[..end];
    let raw: String = if latin1 {
        slice.iter().map(|&b| b as char).collect()
    } else {
        String::from_utf8_lossy(slice).into_owned()
    };
    raw.trim().to_string()
}

pub fn extract_year_4digit(s: &str) -> i16 {
    let bytes = s.as_bytes();
    let mut run = 0usize;
    let mut val = 0i32;
    for (i, &b) in bytes.iter().enumerate() {
        if b.is_ascii_digit() {
            val = val * 10 + (b - b'0') as i32;
            run += 1;
            let next_digit = bytes.get(i + 1).is_some_and(|n| n.is_ascii_digit());
            if run == 4 && !next_digit && (1970..=2099).contains(&val) {
                return val as i16;
            }
        } else {
            run = 0;
            val = 0;
        }
    }
    0
}

fn probe_spc(path: &Path) -> Option<ChiptuneMeta> {
    let mut f = File::open(path).ok()?;
    let mut hdr = [0u8; 256];
    let n = f.read(&mut hdr).ok()?;
    if n < 0xE0 || !hdr.starts_with(b"SNES-SPC700 Sound File Data") {
        return None;
    }
    let has_id666 = hdr[0x23] == 26;
    let mut m = ChiptuneMeta {
        sample_rate: 32_000,
        duration_ms: 150_000,
        ..Default::default()
    };
    if !has_id666 {
        return Some(m);
    }
    m.title = clean_fixed_text(&hdr[0x2E..0x4E], false);
    m.album = clean_fixed_text(&hdr[0x4E..0x6E], false);

    // Detect text vs binary ID666: text stores ASCII digits for seconds at 0xA9..0xAC
    let sec_txt = clean_fixed_text(&hdr[0xA9..0xAC], true);
    if !sec_txt.is_empty() && sec_txt.bytes().all(|b| b.is_ascii_digit()) {
        let secs: u32 = sec_txt.parse().unwrap_or(0);
        let fade_ms: u32 = clean_fixed_text(&hdr[0xAC..0xB1], true)
            .parse()
            .unwrap_or(0);
        if secs > 0 {
            m.duration_ms = secs.saturating_mul(1000).saturating_add(fade_ms.min(30_000));
        }
        m.artist = clean_fixed_text(&hdr[0xB1..0xD1], false);
        m.year = extract_year_4digit(&clean_fixed_text(&hdr[0x9E..0xA9], true));
    } else {
        let secs = u32::from_le_bytes([hdr[0xA9], hdr[0xAA], hdr[0xAB], 0]);
        let fade_ms = u32::from_le_bytes([hdr[0xAC], hdr[0xAD], hdr[0xAE], hdr[0xAF]]);
        if secs > 0 && secs < 7200 {
            m.duration_ms = secs.saturating_mul(1000).saturating_add(fade_ms.min(30_000));
        }
        m.artist = clean_fixed_text(&hdr[0xB0..0xD0], false);
        let yr = u16::from_le_bytes([hdr[0xA7], hdr[0xA8]]) as i32;
        if (1980..=2099).contains(&yr) {
            m.year = yr as i16;
        }
    }
    m.composer = m.artist.clone();
    Some(m)
}

fn parse_vgm_bytes(buf: &[u8]) -> Option<ChiptuneMeta> {
    if buf.len() < 0x40 || &buf[0..4] != b"Vgm " {
        return None;
    }
    let total_samples = u32::from_le_bytes([buf[0x18], buf[0x19], buf[0x1A], buf[0x1B]]);
    let duration_ms = if total_samples > 0 {
        ((total_samples as u64 * 1000) / 44_100).min(u32::MAX as u64) as u32
    } else {
        150_000
    };
    let mut m = ChiptuneMeta {
        duration_ms,
        sample_rate: 44_100,
        ..Default::default()
    };

    let gd3_rel = u32::from_le_bytes([buf[0x14], buf[0x15], buf[0x16], buf[0x17]]) as usize;
    if gd3_rel > 0 {
        let gd3_off = 0x14usize.saturating_add(gd3_rel);
        if gd3_off + 12 <= buf.len() && &buf[gd3_off..gd3_off + 4] == b"Gd3 " {
            let gd3_len = u32::from_le_bytes([
                buf[gd3_off + 8],
                buf[gd3_off + 9],
                buf[gd3_off + 10],
                buf[gd3_off + 11],
            ]) as usize;
            let start = gd3_off + 12;
            let end = start.saturating_add(gd3_len).min(buf.len());
            let mut strs = Vec::with_capacity(10);
            let mut cur_u16 = Vec::new();
            for pair in buf[start..end].chunks_exact(2) {
                let ch = u16::from_le_bytes([pair[0], pair[1]]);
                if ch == 0 {
                    strs.push(String::from_utf16_lossy(&cur_u16).trim().to_string());
                    cur_u16.clear();
                    if strs.len() >= 10 {
                        break;
                    }
                } else {
                    cur_u16.push(ch);
                }
            }
            // GD3 string order: 0=Track(EN), 1=Track(JP), 2=Game(EN), 3=Game(JP),
            // 4=System(EN), 5=System(JP), 6=Author(EN), 7=Author(JP), 8=Date
            let pick = |en_i: usize, jp_i: usize| -> String {
                strs.get(en_i)
                    .filter(|s| !s.is_empty())
                    .or_else(|| strs.get(jp_i).filter(|s| !s.is_empty()))
                    .cloned()
                    .unwrap_or_default()
            };
            m.title = pick(0, 1);
            m.album = pick(2, 3);
            m.artist = pick(6, 7);
            m.composer = m.artist.clone();
            if let Some(date) = strs.get(8) {
                m.year = extract_year_4digit(date);
            }
        }
    }
    Some(m)
}

fn probe_vgm(path: &Path, is_vgz: bool) -> Option<ChiptuneMeta> {
    let mut f = File::open(path).ok()?;
    if is_vgz {
        // Decompress bounded stream (up to 4 MB) so GD3 trailer is captured safely
        let mut dec = GzDecoder::new(f).take(4 * 1024 * 1024);
        let mut raw = Vec::new();
        dec.read_to_end(&mut raw).ok()?;
        parse_vgm_bytes(&raw)
    } else {
        let f_len = f.metadata().ok()?.len();
        if f_len <= 4 * 1024 * 1024 {
            let mut raw = Vec::with_capacity(f_len as usize);
            f.read_to_end(&mut raw).ok()?;
            parse_vgm_bytes(&raw)
        } else {
            let mut hdr = [0u8; 0x40];
            f.read_exact(&mut hdr).ok()?;
            if &hdr[0..4] != b"Vgm " {
                return None;
            }
            let total_samples = u32::from_le_bytes([hdr[0x18], hdr[0x19], hdr[0x1A], hdr[0x1B]]);
            let mut m = ChiptuneMeta {
                duration_ms: ((total_samples as u64 * 1000) / 44_100).max(150_000) as u32,
                sample_rate: 44_100,
                ..Default::default()
            };
            let gd3_rel = u32::from_le_bytes([hdr[0x14], hdr[0x15], hdr[0x16], hdr[0x17]]) as u64;
            let gd3_off = 0x14u64.saturating_add(gd3_rel);
            if gd3_rel > 0 && gd3_off + 12 <= f_len {
                f.seek(SeekFrom::Start(gd3_off)).ok()?;
                let mut tail = vec![0u8; (f_len - gd3_off).min(32_768) as usize];
                let got = f.read(&mut tail).ok()?;
                tail.truncate(got);
                let mut synth = Vec::with_capacity(0x40 + tail.len());
                synth.extend_from_slice(&hdr);
                // Re-point relative GD3 offset at 0x14 to right after the 0x40 header (`0x2C`)
                synth[0x14..0x18].copy_from_slice(&0x2Cu32.to_le_bytes());
                synth.extend_from_slice(&tail);
                if let Some(parsed) = parse_vgm_bytes(&synth) {
                    m = parsed;
                }
            }
            Some(m)
        }
    }
}

fn probe_gbs(path: &Path) -> Option<ChiptuneMeta> {
    let mut f = File::open(path).ok()?;
    let mut hdr = [0u8; 0x70];
    f.read_exact(&mut hdr).ok()?;
    if &hdr[0..3] != b"GBS" {
        return None;
    }
    let game = clean_fixed_text(&hdr[0x10..0x30], true);
    let artist = clean_fixed_text(&hdr[0x30..0x50], true);
    let copy = clean_fixed_text(&hdr[0x50..0x70], true);
    Some(ChiptuneMeta {
        title: game.clone(),
        artist: artist.clone(),
        album: game,
        composer: copy.clone(),
        year: extract_year_4digit(&copy),
        duration_ms: 150_000,
        sample_rate: 44_100,
    })
}

fn probe_sid(path: &Path) -> Option<ChiptuneMeta> {
    let mut f = File::open(path).ok()?;
    let mut hdr = [0u8; 0x76];
    f.read_exact(&mut hdr).ok()?;
    if &hdr[0..4] != b"PSID" && &hdr[0..4] != b"RSID" {
        return None;
    }
    let title = clean_fixed_text(&hdr[0x16..0x36], true);
    let author = clean_fixed_text(&hdr[0x36..0x56], true);
    let released = clean_fixed_text(&hdr[0x56..0x76], true);
    Some(ChiptuneMeta {
        title,
        artist: author.clone(),
        album: "Commodore 64 SID".to_string(),
        composer: author,
        year: extract_year_4digit(&released),
        duration_ms: 180_000,
        sample_rate: 44_100,
    })
}

fn probe_sap(path: &Path) -> Option<ChiptuneMeta> {
    let mut f = File::open(path).ok()?;
    let mut buf = [0u8; 1024];
    let n = f.read(&mut buf).ok()?;
    if n < 4 || !buf.starts_with(b"SAP") {
        return None;
    }
    let header_end = buf[..n]
        .windows(2)
        .position(|w| w == [0xFF, 0xFF])
        .unwrap_or(n);
    let text = String::from_utf8_lossy(&buf[..header_end]);
    let mut m = ChiptuneMeta {
        album: "Atari SAP".to_string(),
        duration_ms: 150_000,
        sample_rate: 44_100,
        ..Default::default()
    };
    let unquote = |s: &str| s.trim().trim_matches('"').trim().to_string();
    for line in text.lines() {
        let l = line.trim();
        if let Some(rest) = l.strip_prefix("NAME ") {
            m.title = unquote(rest);
        } else if let Some(rest) = l.strip_prefix("AUTHOR ") {
            m.artist = unquote(rest);
            m.composer = m.artist.clone();
        } else if let Some(rest) = l.strip_prefix("DATE ") {
            m.year = extract_year_4digit(&unquote(rest));
        } else if let Some(rest) = l.strip_prefix("TIME ") {
            let t = rest.split_whitespace().next().unwrap_or("");
            if let Some((mm_s, ss_s)) = t.split_once(':') {
                if let (Ok(mm), Ok(ss)) = (mm_s.parse::<u32>(), ss_s.parse::<f32>()) {
                    let ms = mm * 60_000 + (ss * 1000.0) as u32;
                    if ms > 0 {
                        m.duration_ms = ms;
                    }
                }
            }
        }
    }
    Some(m)
}

pub fn probe_chiptune(path: &Path, ext_lc: &str) -> Option<ChiptuneMeta> {
    match ext_lc {
        "spc" => probe_spc(path),
        "vgm" => probe_vgm(path, false),
        "vgz" => probe_vgm(path, true),
        "gbs" => probe_gbs(path),
        "sid" => probe_sid(path),
        "sap" => probe_sap(path),
        _ => None,
    }
}
