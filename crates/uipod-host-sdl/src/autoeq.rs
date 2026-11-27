//! Local Graphic EQ presets (`eqs/*.cfg`) & real AutoEQ (`autoeq/INDEX.md` + 3-mirror
//! `ParametricEQ.txt` fetcher via `uipod-net` + Robert Bristow-Johnson biquad magnitude
//! evaluation onto UIPod's 10 Graphic EQ bands).

use std::f64::consts::PI;
use std::fs;
use std::path::{Path, PathBuf};

use uipod_core::config::{
    EqBandSetting, AUTOEQ_CURVES_TENTHS, AUTOEQ_PRESETS, DEFAULT_EQ_BANDS, EQ_BAND_CFG_KEYS,
};
use uipod_core::host::{AutoEqEntry, EqPresetItem};
use uipod_net::request_url;

use crate::storage::{write_atomic, HostPaths};

const AUTOEQ_RAW_GITHUB: &str =
    "https://raw.githubusercontent.com/jaakkopasanen/AutoEq/master/results";
const AUTOEQ_JSDELIVR: &str =
    "https://cdn.jsdelivr.net/gh/jaakkopasanen/AutoEq@master/results";
const AUTOEQ_GITHUB_API: &str =
    "https://api.github.com/repos/jaakkopasanen/AutoEq/contents/results";

const SAMPLE_RATE_HZ: f64 = 48_000.0;

#[derive(Clone, Debug)]
pub struct IndexedAutoEqItem {
    pub display_name: String,
    pub source_label: String,
    /// Relative URL-encoded path inside `results/`, e.g. `oratory1990/over-ear/Sennheiser%20HD%20650`.
    pub rel_encoded_dir: String,
    /// Decoded leaf headphone directory name, e.g. `Sennheiser HD 650`.
    pub leaf_name: String,
}

#[derive(Default)]
pub struct AutoEqCatalog {
    loaded: bool,
    items: Vec<IndexedAutoEqItem>,
}

impl AutoEqCatalog {
    pub fn ensure_loaded(&mut self, paths: &HostPaths) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        for cand in [
            paths.rb_dir.join("autoeq").join("INDEX.md"),
            paths.data_dir.join("autoeq").join("INDEX.md"),
            PathBuf::from("assets/autoeq/INDEX.md"),
            PathBuf::from("pak/uipod/autoeq/INDEX.md"),
        ] {
            if let Ok(txt) = fs::read_to_string(&cand) {
                self.items = parse_autoeq_index_md(&txt);
                break;
            }
        }
    }

    pub fn search(&mut self, paths: &HostPaths, query: &str, active_profile: &str) -> Vec<AutoEqEntry> {
        self.ensure_loaded(paths);
        let q = query.trim().to_lowercase();
        let mut out = Vec::new();

        if q.is_empty() {
            for (i, &name) in AUTOEQ_PRESETS.iter().enumerate() {
                let is_active = if i == 0 {
                    active_profile.is_empty()
                } else {
                    active_profile == name
                };
                out.push(AutoEqEntry {
                    id: format!("bundled:{i}"),
                    name: name.to_string(),
                    source: "Bundled".to_string(),
                    active: is_active,
                });
            }
            if let Ok(rd) = fs::read_dir(&paths.autoeq_cache_dir) {
                let mut cached = Vec::new();
                for ent in rd.flatten() {
                    let p = ent.path();
                    if p.extension().and_then(|e| e.to_str()) == Some("txt") {
                        let stem = p
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("Cached")
                            .to_string();
                        let is_active = !active_profile.is_empty() && active_profile == stem;
                        cached.push(AutoEqEntry {
                            id: format!("cached:{}", p.to_string_lossy()),
                            name: stem,
                            source: "Cached".to_string(),
                            active: is_active,
                        });
                    }
                }
                cached.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
                out.extend(cached);
            }
            for item in self.items.iter().take(80) {
                out.push(AutoEqEntry {
                    id: format!("remote:{}", item.rel_encoded_dir),
                    active: !active_profile.is_empty() && active_profile == item.display_name,
                    name: item.display_name.clone(),
                    source: item.source_label.clone(),
                });
            }
            return out;
        }

        for (i, &name) in AUTOEQ_PRESETS.iter().enumerate().skip(1) {
            if name.to_lowercase().contains(&q) {
                out.push(AutoEqEntry {
                    id: format!("bundled:{i}"),
                    name: name.to_string(),
                    source: "Bundled".to_string(),
                    active: active_profile == name,
                });
            }
        }

        let tokens: Vec<&str> = q.split_whitespace().collect();
        for item in &self.items {
            let hay_name = item.display_name.to_lowercase();
            let hay_src = item.source_label.to_lowercase();
            if tokens
                .iter()
                .all(|t| hay_name.contains(t) || hay_src.contains(t))
            {
                out.push(AutoEqEntry {
                    id: format!("remote:{}", item.rel_encoded_dir),
                    active: !active_profile.is_empty() && active_profile == item.display_name,
                    name: item.display_name.clone(),
                    source: item.source_label.clone(),
                });
                if out.len() >= 150 {
                    break;
                }
            }
        }
        out
    }

    pub fn fetch_and_convert(
        &mut self,
        paths: &HostPaths,
        entry_id: &str,
    ) -> Result<([EqBandSetting; 10], i16, String), String> {
        if let Some(idx_str) = entry_id.strip_prefix("bundled:") {
            if let Ok(idx) = idx_str.parse::<usize>() {
                if idx < AUTOEQ_CURVES_TENTHS.len() {
                    let (gains, preamp) = AUTOEQ_CURVES_TENTHS[idx];
                    let mut bands = DEFAULT_EQ_BANDS;
                    for (b, &g) in bands.iter_mut().zip(gains.iter()) {
                        b.gain_tenths_db = g;
                    }
                    let name = if idx == 0 {
                        String::new()
                    } else {
                        AUTOEQ_PRESETS[idx].to_string()
                    };
                    return Ok((bands, preamp, name));
                }
            }
        }

        if let Some(cached_path) = entry_id.strip_prefix("cached:") {
            let txt = fs::read_to_string(cached_path).map_err(|e| e.to_string())?;
            let label = Path::new(cached_path)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("AutoEQ")
                .to_string();
            let (bands, preamp) = convert_parametric_eq_to_10band(&txt)?;
            return Ok((bands, preamp, label));
        }

        let rel_dir = entry_id
            .strip_prefix("remote:")
            .unwrap_or(entry_id)
            .trim_matches('/');
        self.ensure_loaded(paths);

        let (display_name, leaf_name) = self
            .items
            .iter()
            .find(|it| it.rel_encoded_dir == rel_dir)
            .map(|it| (it.display_name.clone(), it.leaf_name.clone()))
            .unwrap_or_else(|| {
                let raw_leaf = rel_dir.rsplit('/').next().unwrap_or(rel_dir);
                let dec = percent_decode(raw_leaf);
                (dec.clone(), dec)
            });

        let cache_key = sanitize_cache_filename(&display_name);
        let cache_path = paths.autoeq_cache_dir.join(format!("{cache_key}.txt"));
        if let Ok(cached_txt) = fs::read_to_string(&cache_path) {
            if let Ok((bands, preamp)) = convert_parametric_eq_to_10band(&cached_txt) {
                return Ok((bands, preamp, display_name));
            }
        }

        let encoded_leaf = percent_encode_path_segment(&leaf_name);
        let urls: [(String, &[(&str, &str)]); 3] = [
            (
                format!("{AUTOEQ_RAW_GITHUB}/{rel_dir}/{encoded_leaf}%20ParametricEQ.txt"),
                &[],
            ),
            (
                format!("{AUTOEQ_JSDELIVR}/{rel_dir}/{encoded_leaf}%20ParametricEQ.txt"),
                &[],
            ),
            (
                format!(
                    "{AUTOEQ_GITHUB_API}/{rel_dir}/{encoded_leaf}%20ParametricEQ.txt?ref=master"
                ),
                &[("Accept", "application/vnd.github.raw")],
            ),
        ];

        let mut last_err = "Network error fetching AutoEQ profile".to_string();
        for (url, headers) in &urls {
            match request_url("GET", url, headers, None, false, 10_000, 128 * 1024, None) {
                Ok(resp) if (200..300).contains(&resp.status) => {
                    if let Ok(txt) = String::from_utf8(resp.body) {
                        if let Ok((bands, preamp)) = convert_parametric_eq_to_10band(&txt) {
                            let _ = write_atomic(&cache_path, txt.as_bytes());
                            return Ok((bands, preamp, display_name));
                        }
                    }
                }
                Ok(resp) => {
                    last_err = format!("AutoEQ HTTP {}", resp.status);
                }
                Err(e) => {
                    last_err = e.to_string();
                }
            }
        }
        Err(last_err)
    }
}

// ============================================================================
// `INDEX.md` Parser & URL Percent Helpers
// ============================================================================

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
        let Some((raw_link, tail)) = after_bracket.split_once(')') else {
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
        let source_label = tail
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
    }
    out
}

fn percent_decode(input: &str) -> String {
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

fn percent_encode_path_segment(s: &str) -> String {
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

fn sanitize_cache_filename(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.' | '(' | ')') {
                c
            } else {
                '_'
            }
        })
        .take(96)
        .collect()
}

// ============================================================================
// ParametricEQ.txt Parser -> 10-Band Graphic EQ Magnitude Converter
// ============================================================================

#[derive(Clone, Copy, Debug)]
enum FilterKind {
    Peaking,
    LowShelf,
    HighShelf,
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
    fn from_parametric(kind: FilterKind, fc_hz: f64, gain_db: f64, q: f64, fs: f64) -> Option<Self> {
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
    let mut filters: Vec<BiquadCoeffs> = Vec::new();

    for raw_line in txt.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("Preamp:") {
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
        if line.starts_with("Filter") {
            if let Some(f) = parse_filter_line(line) {
                filters.push(f);
            }
        }
    }

    if filters.is_empty() && parsed_preamp_db.is_none() {
        return Err("Invalid ParametricEQ.txt format".to_string());
    }

    let mut bands = DEFAULT_EQ_BANDS;
    let mut max_boost_tenths: i16 = 0;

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
        Some(db) => (db * 10.0).round().clamp(-240.0, 240.0) as i16,
        None => (-max_boost_tenths).clamp(-240, 0),
    };

    Ok((bands, preamp_tenths))
}

fn parse_filter_line(line: &str) -> Option<BiquadCoeffs> {
    let (_, rhs) = line.split_once(':')?;
    let toks: Vec<&str> = rhs.split_whitespace().collect();
    if toks.len() < 8 || !toks[0].eq_ignore_ascii_case("ON") {
        return None;
    }
    let kind = match toks[1].to_ascii_uppercase().as_str() {
        "PK" | "PEQ" => FilterKind::Peaking,
        "LSC" | "LS" | "LSH" => FilterKind::LowShelf,
        "HSC" | "HS" | "HSH" => FilterKind::HighShelf,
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

    BiquadCoeffs::from_parametric(
        kind,
        fc_hz?,
        gain_db?,
        q_val.unwrap_or(0.7071),
        SAMPLE_RATE_HZ,
    )
}

// ============================================================================
// Local `eqs/*.cfg` Preset Load / Save / List
// ============================================================================

pub fn list_local_eq_presets(paths: &HostPaths) -> Vec<EqPresetItem> {
    let mut items = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for dir in [&paths.eqs_dir, &paths.rb_dir.join("eqs")] {
        let Ok(rd) = fs::read_dir(dir) else {
            continue;
        };
        for item in rd.flatten() {
            let p = item.path();
            if p.extension().and_then(|e| e.to_str()) != Some("cfg") {
                continue;
            }
            if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                if seen.insert(stem.to_lowercase()) {
                    items.push(EqPresetItem {
                        id: stem.to_string(),
                        name: stem.to_string(),
                    });
                }
            }
        }
    }
    items.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    items
}

pub fn load_local_eq_preset(paths: &HostPaths, id: &str) -> Option<([EqBandSetting; 10], i16)> {
    let trimmed = id.trim();
    let cands = [
        paths.eqs_dir.join(format!("{trimmed}.cfg")),
        paths.rb_dir.join("eqs").join(format!("{trimmed}.cfg")),
        PathBuf::from(trimmed),
    ];
    let txt = cands.iter().find_map(|p| fs::read_to_string(p).ok())?;
    let parsed = uipod_core::config::UipodSettings::parse_rockbox_cfg(&txt);
    Some((parsed.eq_bands, parsed.dsp.eq_preamp_tenths_db))
}

pub fn save_local_eq_preset(
    paths: &HostPaths,
    name: &str,
    bands: &[EqBandSetting; 10],
    preamp_tenths_db: i16,
) -> Result<(), String> {
    let cleaned: String = name
        .trim()
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0') {
                '_'
            } else {
                c
            }
        })
        .collect();
    if cleaned.is_empty() {
        return Err("Preset name cannot be empty".to_string());
    }
    let precut = (-preamp_tenths_db).max(0);
    let mut out = String::from("# UIPod EQ Preset\neq enabled: on\n");
    out.push_str(&format!("eq precut: {precut}\n"));
    for (b, key) in bands.iter().zip(EQ_BAND_CFG_KEYS.iter()) {
        out.push_str(&format!(
            "{key}: {}, {}, {}\n",
            b.cutoff_hz, b.q_tenths, b.gain_tenths_db
        ));
    }
    let target = paths.eqs_dir.join(format!("{cleaned}.cfg"));
    write_atomic(&target, out.as_bytes()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autoeq_index_and_parametric_converter_work() {
        let md = "\
# Index
- [Sennheiser HD 650](./oratory1990/over-ear/Sennheiser%20HD%20650) by oratory1990
- [Moondrop Blessing 2](./crinacle/711%20in-ear/Moondrop%20Blessing%202) by Crinacle
";
        let items = parse_autoeq_index_md(md);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].display_name, "Sennheiser HD 650");
        assert_eq!(items[0].leaf_name, "Sennheiser HD 650");
        assert_eq!(items[0].source_label, "oratory1990");

        let peq = "\
Preamp: -5.4 dB
Filter 1: ON LSC Fc 105 Hz Gain 5.5 dB Q 0.70
Filter 2: ON PK Fc 1000 Hz Gain -2.0 dB Q 1.40
Filter 3: ON HSC Fc 8000 Hz Gain 3.0 dB Q 0.70
";
        let (bands, preamp) = convert_parametric_eq_to_10band(peq).expect("convert peq");
        assert_eq!(preamp, -54);
        assert!(bands[0].gain_tenths_db > 30);
        assert!(bands[5].gain_tenths_db < -10);
        assert!(bands[9].gain_tenths_db > 15);
    }
}
