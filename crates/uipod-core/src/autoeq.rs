//! Shared AutoEQ headphone database (`INDEX.md`) parser, multi-token ranked search,
//! `FixedBandEQ.txt` / `ParametricEQ.txt` -> 10-band EQ converter, and Rockbox `.cfg` serializer.

use std::f64::consts::PI;
use std::sync::OnceLock;

use crate::config::{EqBandSetting, DEFAULT_EQ_BANDS, EQ_BAND_CFG_KEYS};
use crate::host::AutoEqEntry;

/// Bundled `jaakkopasanen/AutoEq` headphone database index (`results/INDEX.md`).
pub const BUNDLED_AUTOEQ_INDEX_MD: &str = include_str!("../../../assets/autoeq/INDEX.md");

const SAMPLE_RATE_HZ: f64 = 48_000.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexedAutoEqItem {
    pub display_name: String,
    pub source_label: String,
    /// Relative URL-encoded path inside `results/`, e.g. `oratory1990/over-ear/Sennheiser%20HD%20650`.
    pub rel_encoded_dir: String,
    /// Decoded leaf headphone directory name, e.g. `Sennheiser HD 650`.
    pub leaf_name: String,
}

static BUNDLED_ITEMS: OnceLock<Vec<IndexedAutoEqItem>> = OnceLock::new();

pub fn bundled_autoeq_items() -> &'static [IndexedAutoEqItem] {
    BUNDLED_ITEMS
        .get_or_init(|| parse_autoeq_index_md(BUNDLED_AUTOEQ_INDEX_MD))
        .as_slice()
}

pub fn parse_autoeq_index_md(md: &str) -> Vec<IndexedAutoEqItem> {
    let mut out = Vec::new();
    for raw_line in md.lines() {
        let line = raw_line.trim();
        let Some(rest) = line.strip_prefix("- [") else {
            continue;
        };
        let Some((name, after_bracket)) = rest.split_once("](") else {
            continue;
        };
        let Some((raw_link, tail)) = after_bracket.rsplit_once(") by ") else {
            // Fallback if line omits ` by <source>`
            let Some((raw_link2, tail2)) = after_bracket.split_once(')') else {
                continue;
            };
            let rel = raw_link2
                .trim()
                .strip_prefix("./")
                .unwrap_or(raw_link2.trim())
                .trim_matches('/');
            if rel.is_empty() {
                continue;
            }
            let source_label = tail2
                .trim()
                .strip_prefix("by ")
                .unwrap_or_else(|| rel.split('/').next().unwrap_or("AutoEQ"))
                .trim()
                .to_string();
            let leaf_enc = rel.rsplit('/').next().unwrap_or(rel);
            let leaf_name = percent_decode(leaf_enc);
            out.push(IndexedAutoEqItem {
                display_name: name.trim().to_string(),
                source_label,
                rel_encoded_dir: rel.to_string(),
                leaf_name,
            });
            continue;
        };
        let rel = raw_link
            .trim()
            .strip_prefix("./")
            .unwrap_or(raw_link.trim())
            .trim_matches('/');
        if rel.is_empty() {
            continue;
        }
        let leaf_enc = rel.rsplit('/').next().unwrap_or(rel);
        let leaf_name = percent_decode(leaf_enc);
        out.push(IndexedAutoEqItem {
            display_name: name.trim().to_string(),
            source_label: tail.trim().to_string(),
            rel_encoded_dir: rel.to_string(),
            leaf_name,
        });
    }
    out
}

fn source_priority(src: &str) -> u8 {
    let low = src.to_ascii_lowercase();
    if low.starts_with("oratory1990") {
        0
    } else if low.starts_with("crinacle") {
        1
    } else if low.starts_with("super review") {
        2
    } else if low.starts_with("resolve") {
        3
    } else if low.starts_with("rtings") {
        4
    } else if low.starts_with("innerfidelity") {
        5
    } else {
        6
    }
}

fn make_alnum_lower(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

pub fn search_autoeq_items(
    items: &[IndexedAutoEqItem],
    query: &str,
    active_profile: &str,
) -> Vec<AutoEqEntry> {
    let q_trimmed = query.trim();
    if q_trimmed.is_empty() {
        return items
            .iter()
            .map(|item| AutoEqEntry {
                id: format!("remote:{}", item.rel_encoded_dir),
                active: !active_profile.is_empty()
                    && item.display_name.eq_ignore_ascii_case(active_profile),
                name: item.display_name.clone(),
                source: item.source_label.clone(),
            })
            .collect();
    }

    let q_low = q_trimmed.to_ascii_lowercase();
    let q_alnum = make_alnum_lower(q_trimmed);
    let tokens: Vec<(&str, String)> = q_trimmed
        .split_whitespace()
        .take(8)
        .map(|t| (t, make_alnum_lower(t)))
        .collect();

    let mut matches: Vec<(u8, usize)> = Vec::new();
    for (idx, item) in items.iter().enumerate() {
        let name_low = item.display_name.to_ascii_lowercase();
        let src_low = item.source_label.to_ascii_lowercase();
        let name_alnum = make_alnum_lower(&item.display_name);
        let src_alnum = make_alnum_lower(&item.source_label);

        let mut all_ok = true;
        let mut all_in_name = true;
        for (tok_raw, tok_alnum) in &tokens {
            let tok_low = tok_raw.to_ascii_lowercase();
            let in_name = name_low.contains(&tok_low)
                || (!tok_alnum.is_empty() && name_alnum.contains(tok_alnum));
            if in_name {
                continue;
            }
            all_in_name = false;
            let in_src = src_low.contains(&tok_low)
                || (!tok_alnum.is_empty() && src_alnum.contains(tok_alnum));
            if !in_src {
                all_ok = false;
                break;
            }
        }
        if !all_ok {
            continue;
        }

        let rank = if name_low == q_low || (!q_alnum.is_empty() && name_alnum == q_alnum) {
            0
        } else if name_low.starts_with(&q_low)
            || (!q_alnum.is_empty() && name_alnum.starts_with(&q_alnum))
        {
            1
        } else if !q_alnum.is_empty() && name_alnum.contains(&q_alnum) {
            2
        } else if all_in_name {
            3
        } else {
            4
        };
        matches.push((rank, idx));
    }

    matches.sort_by(|&(ra, ia), &(rb, ib)| {
        ra.cmp(&rb).then_with(|| {
            let ea = &items[ia];
            let eb = &items[ib];
            let name_cmp = ea
                .display_name
                .to_ascii_lowercase()
                .cmp(&eb.display_name.to_ascii_lowercase());
            if name_cmp == std::cmp::Ordering::Equal {
                source_priority(&ea.source_label)
                    .cmp(&source_priority(&eb.source_label))
                    .then_with(|| {
                        ea.source_label
                            .to_ascii_lowercase()
                            .cmp(&eb.source_label.to_ascii_lowercase())
                    })
            } else if ra <= 2 && ea.display_name.len() != eb.display_name.len() {
                ea.display_name.len().cmp(&eb.display_name.len())
            } else {
                name_cmp
            }
        })
    });

    matches
        .into_iter()
        .map(|(_, idx)| {
            let item = &items[idx];
            AutoEqEntry {
                id: format!("remote:{}", item.rel_encoded_dir),
                active: !active_profile.is_empty()
                    && item.display_name.eq_ignore_ascii_case(active_profile),
                name: item.display_name.clone(),
                source: item.source_label.clone(),
            }
        })
        .collect()
}

pub fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn percent_encode_path_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'(' | b')') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn sanitize_preset_stem(name: &str) -> String {
    name.trim()
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0') {
                '_'
            } else {
                c
            }
        })
        .collect()
}

pub fn format_rockbox_eq_cfg(
    label: &str,
    bands: &[EqBandSetting; 10],
    preamp_tenths_db: i16,
) -> String {
    let precut = (-preamp_tenths_db).clamp(-120, 240);
    let mut out = String::with_capacity(512);
    let short_lbl: String = label.chars().take(96).collect();
    out.push_str(&format!("# AutoEQ: {short_lbl}\neq enabled: on\n"));
    out.push_str(&format!("eq precut: {precut}\n"));
    for (b, key) in bands.iter().zip(EQ_BAND_CFG_KEYS.iter()) {
        out.push_str(&format!(
            "{key}: {}, {}, {}\n",
            b.cutoff_hz, b.q_tenths, b.gain_tenths_db
        ));
    }
    out
}

// ============================================================================
// FixedBandEQ.txt / ParametricEQ.txt -> 10-Band EQ Converter
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FilterKind {
    Peaking,
    LowShelf,
    HighShelf,
}

#[derive(Clone, Copy, Debug)]
struct RawFilter {
    kind: FilterKind,
    fc_hz: f64,
    gain_db: f64,
    q: f64,
}

#[derive(Clone, Copy, Debug)]
struct BiquadCoeffs {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
}

impl BiquadCoeffs {
    fn from_parametric(
        kind: FilterKind,
        fc_hz: f64,
        gain_db: f64,
        q: f64,
        fs: f64,
    ) -> Option<Self> {
        if fc_hz <= 1.0 || fc_hz >= fs * 0.495 || q <= 0.01 {
            return None;
        }
        let a = 10.0_f64.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * fc_hz / fs;
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        let alpha = sin_w0 / (2.0 * q);

        let (b0, b1, b2, a0, a1, a2) = match kind {
            FilterKind::Peaking => (
                1.0 + alpha * a,
                -2.0 * cos_w0,
                1.0 - alpha * a,
                1.0 + alpha / a,
                -2.0 * cos_w0,
                1.0 - alpha / a,
            ),
            FilterKind::LowShelf => {
                let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha),
                    2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w0),
                    a * ((a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha),
                    (a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha,
                    -2.0 * ((a - 1.0) + (a + 1.0) * cos_w0),
                    (a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha,
                )
            }
            FilterKind::HighShelf => {
                let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha),
                    -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w0),
                    a * ((a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha),
                    (a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha,
                    2.0 * ((a - 1.0) - (a + 1.0) * cos_w0),
                    (a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha,
                )
            }
        };

        if a0.abs() < 1e-12 {
            return None;
        }
        Some(Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
        })
    }

    fn magnitude_db_at(&self, freq_hz: f64, fs: f64) -> f64 {
        let w = 2.0 * PI * freq_hz / fs;
        let cw = w.cos();
        let sw = w.sin();
        let c2w = (2.0 * w).cos();
        let s2w = (2.0 * w).sin();

        let num_re = self.b0 + self.b1 * cw + self.b2 * c2w;
        let num_im = -(self.b1 * sw + self.b2 * s2w);
        let den_re = 1.0 + self.a1 * cw + self.a2 * c2w;
        let den_im = -(self.a1 * sw + self.a2 * s2w);

        let num_mag2 = num_re * num_re + num_im * num_im;
        let den_mag2 = (den_re * den_re + den_im * den_im).max(1e-18);
        10.0 * (num_mag2 / den_mag2).max(1e-18).log10()
    }
}

pub fn convert_parametric_eq_to_10band(txt: &str) -> Result<([EqBandSetting; 10], i16), String> {
    let mut parsed_preamp_db: Option<f64> = None;
    let mut raw_filters: Vec<RawFilter> = Vec::new();

    for raw_line in txt.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line
            .strip_prefix("Preamp:")
            .or_else(|| line.strip_prefix("preamp:"))
        {
            let num_str = rest
                .trim()
                .trim_end_matches("dB")
                .trim_end_matches("db")
                .trim();
            if let Ok(v) = num_str.parse::<f64>() {
                parsed_preamp_db = Some(v);
            }
            continue;
        }
        if line.len() >= 6 && line[..6].eq_ignore_ascii_case("filter") {
            if let Some(f) = parse_raw_filter_line(line) {
                raw_filters.push(f);
            }
        }
    }

    if raw_filters.is_empty() && parsed_preamp_db.is_none() {
        return Err("Invalid ParametricEQ.txt format".to_string());
    }

    let mut bands = DEFAULT_EQ_BANDS;
    let mut max_boost_tenths: i16 = 0;

    // Exact 10-band octave `FixedBandEQ.txt` fast path (matching pre-PR-1.4 `uipod_autoeq.c`)
    let all_pk = raw_filters.len() == 10 && raw_filters.iter().all(|f| f.kind == FilterKind::Peaking);
    if all_pk {
        let mut sorted = raw_filters.clone();
        sorted.sort_by(|a, b| a.fc_hz.partial_cmp(&b.fc_hz).unwrap_or(std::cmp::Ordering::Equal));
        let is_iso_octave = sorted
            .iter()
            .zip(DEFAULT_EQ_BANDS.iter())
            .all(|(f, def)| (f.fc_hz - def.cutoff_hz as f64).abs() <= def.cutoff_hz as f64 * 0.15);
        if is_iso_octave {
            for (i, (band, rf)) in bands.iter_mut().zip(sorted.iter()).enumerate() {
                band.q_tenths = if i == 0 || i == 9 {
                    7
                } else {
                    (rf.q * 10.0).round().clamp(5.0, 60.0) as i32
                };
                let tenths = (rf.gain_db * 10.0).round().clamp(-240.0, 240.0) as i16;
                band.gain_tenths_db = tenths;
                if tenths > max_boost_tenths {
                    max_boost_tenths = tenths;
                }
            }
            let preamp_tenths = match parsed_preamp_db {
                Some(db) => (db * 10.0).round().clamp(-240.0, 120.0) as i16,
                None => (-max_boost_tenths).clamp(-240, 0),
            };
            return Ok((bands, preamp_tenths));
        }
    }

    let filters: Vec<BiquadCoeffs> = raw_filters
        .into_iter()
        .filter_map(|rf| {
            BiquadCoeffs::from_parametric(rf.kind, rf.fc_hz, rf.gain_db, rf.q, SAMPLE_RATE_HZ)
        })
        .collect();

    for band in &mut bands {
        let f_hz = band.cutoff_hz as f64;
        let sum_db: f64 = filters
            .iter()
            .map(|bq| bq.magnitude_db_at(f_hz, SAMPLE_RATE_HZ))
            .sum();
        let tenths = (sum_db * 10.0).round().clamp(-240.0, 240.0) as i16;
        band.gain_tenths_db = tenths;
        if tenths > max_boost_tenths {
            max_boost_tenths = tenths;
        }
    }

    let preamp_tenths = match parsed_preamp_db {
        Some(db) => (db * 10.0).round().clamp(-240.0, 120.0) as i16,
        None => (-max_boost_tenths).clamp(-240, 0),
    };

    Ok((bands, preamp_tenths))
}

fn parse_raw_filter_line(line: &str) -> Option<RawFilter> {
    let (_, rhs) = line.split_once(':')?;
    let toks: Vec<&str> = rhs.split_whitespace().collect();
    if toks.len() < 8 || !toks[0].eq_ignore_ascii_case("ON") {
        return None;
    }
    let kind = match toks[1].to_ascii_uppercase().as_str() {
        "PK" | "PEQ" => FilterKind::Peaking,
        "LSC" | "LS" | "LSH" | "LSQ" => FilterKind::LowShelf,
        "HSC" | "HS" | "HSH" | "HSQ" => FilterKind::HighShelf,
        _ => return None,
    };

    let mut fc_hz: Option<f64> = None;
    let mut gain_db: Option<f64> = None;
    let mut q_val: Option<f64> = None;

    let mut i = 2;
    while i < toks.len() {
        if toks[i].eq_ignore_ascii_case("Fc") && i + 1 < toks.len() {
            fc_hz = toks[i + 1].parse::<f64>().ok();
            i += 2;
        } else if toks[i].eq_ignore_ascii_case("Gain") && i + 1 < toks.len() {
            gain_db = toks[i + 1].parse::<f64>().ok();
            i += 2;
        } else if toks[i].eq_ignore_ascii_case("Q") && i + 1 < toks.len() {
            q_val = toks[i + 1].parse::<f64>().ok();
            i += 2;
        } else {
            i += 1;
        }
    }

    Some(RawFilter {
        kind,
        fc_hz: fc_hz?,
        gain_db: gain_db?,
        q: q_val.unwrap_or(0.7071),
    })
}
