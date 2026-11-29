//! Local Graphic EQ presets (`eqs/*.cfg`) & real AutoEQ (`autoeq/INDEX.md` + 3-mirror
//! `FixedBandEQ.txt` / `ParametricEQ.txt` fetcher via `uipod-net` + `.cfg` persistence).

use std::fs;
use std::path::PathBuf;

use uipod_core::autoeq::{
    bundled_autoeq_items, convert_parametric_eq_to_10band, format_rockbox_eq_cfg,
    parse_autoeq_index_md, percent_decode, percent_encode_path_segment, sanitize_preset_stem,
    search_autoeq_items, IndexedAutoEqItem,
};
use uipod_core::config::EqBandSetting;
use uipod_core::host::{AutoEqEntry, EqPresetItem};
use uipod_net::request_url;

use crate::runtime_state::{with_runtime as with_bridge, RuntimeHudOp as BridgeHudOp};
use crate::storage::{write_atomic, HostPaths};

const AUTOEQ_RAW_GITHUB: &str =
    "https://raw.githubusercontent.com/jaakkopasanen/AutoEq/master/results";
const AUTOEQ_JSDELIVR: &str =
    "https://cdn.jsdelivr.net/gh/jaakkopasanen/AutoEq@master/results";
const AUTOEQ_GITHUB_API: &str =
    "https://api.github.com/repos/jaakkopasanen/AutoEq/contents/results";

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
                let parsed = parse_autoeq_index_md(&txt);
                if !parsed.is_empty() {
                    self.items = parsed;
                    return;
                }
            }
        }

        // `INDEX.md` is missing locally on native target -> fetch & cache via `uipod-net` with HUD progress
        let _ = self.refresh_index_from_network(paths);
        if self.items.is_empty() {
            self.items = bundled_autoeq_items().to_vec();
        }
    }

    pub fn refresh_index_from_network(&mut self, paths: &HostPaths) -> Result<(), String> {
        let hud_handle = 9_001u32;
        with_bridge(|b| {
            b.pending_hud_ops.push(BridgeHudOp::Begin {
                handle: hud_handle,
                title: "Downloading AutoEQ...".to_string(),
                detail: "INDEX.md".to_string(),
                progress: None,
            });
        });

        let urls: [(String, &[(&str, &str)]); 3] = [
            (format!("{AUTOEQ_RAW_GITHUB}/INDEX.md"), &[]),
            (format!("{AUTOEQ_JSDELIVR}/INDEX.md"), &[]),
            (
                format!("{AUTOEQ_GITHUB_API}/INDEX.md?ref=master"),
                &[("Accept", "application/vnd.github.raw")],
            ),
        ];

        let mut last_err = "Network error fetching AutoEQ INDEX.md".to_string();
        let mut downloaded: Option<String> = None;
        for (url, headers) in &urls {
            match request_url(
                "GET",
                url,
                headers,
                None,
                false,
                12_000,
                4 * 1024 * 1024,
                None,
            ) {
                Ok(resp) if (200..300).contains(&resp.status) => {
                    if let Ok(txt) = String::from_utf8(resp.body) {
                        let parsed = parse_autoeq_index_md(&txt);
                        if !parsed.is_empty() {
                            self.items = parsed;
                            downloaded = Some(txt);
                            break;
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

        with_bridge(|b| {
            b.pending_hud_ops.push(BridgeHudOp::End { handle: hud_handle });
        });

        if let Some(txt) = downloaded {
            let index_dst = paths.data_dir.join("autoeq").join("INDEX.md");
            if let Some(parent) = index_dst.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = write_atomic(&index_dst, txt.as_bytes());
            self.loaded = true;
            Ok(())
        } else {
            Err(last_err)
        }
    }

    pub fn search(
        &mut self,
        paths: &HostPaths,
        query: &str,
        active_profile: &str,
    ) -> Vec<AutoEqEntry> {
        self.ensure_loaded(paths);
        search_autoeq_items(&self.items, query, active_profile)
    }

    pub fn fetch_and_convert(
        &mut self,
        paths: &HostPaths,
        entry_id: &str,
    ) -> Result<([EqBandSetting; 10], i16, String), String> {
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
                save_local_eq_preset(paths, &display_name, &bands, preamp)?;
                return Ok((bands, preamp, display_name));
            }
        }

        let hud_handle = 9_002u32;
        with_bridge(|b| {
            b.pending_hud_ops.push(BridgeHudOp::Begin {
                handle: hud_handle,
                title: "Downloading AutoEQ...".to_string(),
                detail: display_name.clone(),
                progress: None,
            });
        });

        let encoded_leaf = percent_encode_path_segment(&leaf_name);
        let variants = ["FixedBandEQ.txt", "ParametricEQ.txt"];
        let mut last_err = "Network error fetching AutoEQ profile".to_string();
        let mut fetched_result: Option<(String, [EqBandSetting; 10], i16)> = None;

        'outer: for variant in variants {
            let urls: [(String, &[(&str, &str)]); 3] = [
                (
                    format!("{AUTOEQ_RAW_GITHUB}/{rel_dir}/{encoded_leaf}%20{variant}"),
                    &[],
                ),
                (
                    format!("{AUTOEQ_JSDELIVR}/{rel_dir}/{encoded_leaf}%20{variant}"),
                    &[],
                ),
                (
                    format!(
                        "{AUTOEQ_GITHUB_API}/{rel_dir}/{encoded_leaf}%20{variant}?ref=master"
                    ),
                    &[("Accept", "application/vnd.github.raw")],
                ),
            ];

            for (url, headers) in &urls {
                match request_url("GET", url, headers, None, false, 10_000, 128 * 1024, None) {
                    Ok(resp) if (200..300).contains(&resp.status) => {
                        if let Ok(txt) = String::from_utf8(resp.body) {
                            if let Ok((bands, preamp)) = convert_parametric_eq_to_10band(&txt) {
                                fetched_result = Some((txt, bands, preamp));
                                break 'outer;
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
        }

        with_bridge(|b| {
            b.pending_hud_ops.push(BridgeHudOp::End { handle: hud_handle });
        });

        let (txt, bands, preamp) = fetched_result.ok_or(last_err)?;
        if let Some(parent) = cache_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = write_atomic(&cache_path, txt.as_bytes());
        save_local_eq_preset(paths, &display_name, &bands, preamp)?;
        Ok((bands, preamp, display_name))
    }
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
    let cleaned = sanitize_preset_stem(name);
    if cleaned.is_empty() {
        return Err("Preset name cannot be empty".to_string());
    }
    let _ = fs::create_dir_all(&paths.eqs_dir);
    let out = format_rockbox_eq_cfg(&cleaned, bands, preamp_tenths_db);
    let target = paths.eqs_dir.join(format!("{cleaned}.cfg"));
    write_atomic(&target, out.as_bytes()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autoeq_index_and_cached_profile_save_to_eqs_cfg_and_list_in_browse_presets() {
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

        let tmp = std::env::temp_dir().join(format!("uipod_autoeq_cfg_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let paths = HostPaths {
            rb_dir: tmp.join("rb"),
            data_dir: tmp.join("data"),
            sdcard_root: tmp.clone(),
            playlists_dir: tmp.join("Playlists"),
            eqs_dir: tmp.join("data").join("eqs"),
            autoeq_cache_dir: tmp.join("data").join("autoeq_cache"),
            remote_cache_dir: tmp.join("data").join("remote_cache"),
            legacy_cfg_fallbacks: Vec::new(),
        };
        fs::create_dir_all(paths.data_dir.join("autoeq")).unwrap();
        fs::create_dir_all(&paths.autoeq_cache_dir).unwrap();
        fs::create_dir_all(&paths.eqs_dir).unwrap();
        fs::write(paths.data_dir.join("autoeq").join("INDEX.md"), md).unwrap();

        let peq = "\
Preamp: -5.4 dB
Filter 1: ON LSC Fc 105 Hz Gain 5.5 dB Q 0.70
Filter 2: ON PK Fc 1000 Hz Gain -2.0 dB Q 1.40
Filter 3: ON HSC Fc 8000 Hz Gain 3.0 dB Q 0.70
";
        fs::write(paths.autoeq_cache_dir.join("Sennheiser HD 650.txt"), peq).unwrap();

        let mut catalog = AutoEqCatalog::default();
        let results = catalog.search(&paths, "", "");
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].name, "Sennheiser HD 650");
        assert_eq!(results[0].source, "oratory1990");

        let (bands, preamp, name) = catalog
            .fetch_and_convert(&paths, &results[0].id)
            .expect("apply cached autoeq");
        assert_eq!(name, "Sennheiser HD 650");
        assert_eq!(preamp, -54);
        assert!(bands[0].gain_tenths_db > 30);
        assert!(bands[5].gain_tenths_db < -10);
        assert!(bands[9].gain_tenths_db > 15);

        // Must have saved `<userdata>/eqs/Sennheiser HD 650.cfg` and appear in Browse Presets
        assert!(paths.eqs_dir.join("Sennheiser HD 650.cfg").is_file());
        let presets = list_local_eq_presets(&paths);
        assert_eq!(presets.len(), 1);
        assert_eq!(presets[0].name, "Sennheiser HD 650");
        let (loaded_bands, loaded_preamp) =
            load_local_eq_preset(&paths, &presets[0].id).expect("load saved cfg");
        assert_eq!(loaded_preamp, -54);
        assert_eq!(loaded_bands, bands);

        let _ = fs::remove_dir_all(&tmp);
    }
}
