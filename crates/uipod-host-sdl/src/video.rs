//! Hardware CedarX (`tplayerslave`) / Android `MediaPlayer` video controller,
//! Jellyfin video stream planner + loopback HTTP->HTTPS proxy integration,
//! `video_resume.tsv` bookmarking, and UTF-8 `.srt` subtitle parser.

use std::ffi::{c_char, CString};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use uipod_core::host::VideoPlaybackState;
use uipod_jellyfin::{
    tp_jellyfin_plan_video_stream, tp_jellyfin_proxy_start, tp_jellyfin_report_session,
    tp_jellyfin_resolve_downloaded_video, tp_jellyfin_stop_encoding, TpJfPlannedStreamC,
};
use uipod_net::proxy::proxy_stop;

use crate::hw_bridge::{
    hw_cpu_hold_dynamic as c_hw_cpu_hold_dynamic, hw_video_extract_srt as c_video_extract_srt,
    hw_video_pause as c_video_pause, hw_video_probe as c_video_probe, hw_video_seek as c_video_seek,
    hw_video_set_aspect as c_video_set_aspect,
    hw_video_set_audio_track as c_video_set_audio_track, hw_video_start as c_video_start,
    hw_video_status as c_video_status, hw_video_stop as c_video_stop, RetrohhVideoInfo,
};
use crate::runtime_state::{active_engine, notify_audible_track_stopped, with_runtime as with_bridge};
use crate::storage::{BookmarkLru, HostPaths};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubtitleCue {
    pub start_ms: u32,
    pub end_ms: u32,
    pub text: String,
}

#[derive(Clone, Debug)]
struct SubtitleSource {
    label: String,
    kind: SubtitleSourceKind,
}

#[derive(Clone, Debug)]
enum SubtitleSourceKind {
    Off,
    ExternalFile(PathBuf),
    EmbeddedStream {
        video_path: String,
        sub_ordinal: i32,
    },
}

#[derive(Clone, Debug)]
struct AudioTrackOption {
    label: String,
    ordinal: i32,
}

#[derive(Clone, Debug)]
struct ActiveJfSession {
    item_id: String,
    media_source_id: String,
    play_session_id: String,
    is_transcoded: bool,
    using_proxy: bool,
    last_report_sec: f32,
}

pub struct VideoController {
    active: bool,
    paused: bool,
    aspect_stretch: bool,
    uri_key: String,
    probed_info: RetrohhVideoInfo,
    dur_ms: u32,
    last_pos_ms: u32,
    bookmark_accum_sec: f32,
    audio_tracks: Vec<AudioTrackOption>,
    audio_idx: usize,
    sub_sources: Vec<SubtitleSource>,
    sub_idx: usize,
    active_cues: Vec<SubtitleCue>,
    jf_session: Option<ActiveJfSession>,
    bookmarks: BookmarkLru,
    bookmarks_loaded: bool,
    bookmark_file: PathBuf,
}

impl VideoController {
    pub fn new(paths: &HostPaths) -> Self {
        let bookmark_file = paths.data_dir.join("video_resume.tsv");
        Self {
            active: false,
            paused: false,
            aspect_stretch: false,
            uri_key: String::new(),
            probed_info: RetrohhVideoInfo {
                width: 1280,
                height: 720,
                ..Default::default()
            },
            dur_ms: 0,
            last_pos_ms: 0,
            bookmark_accum_sec: 0.0,
            audio_tracks: Vec::new(),
            audio_idx: 0,
            sub_sources: Vec::new(),
            sub_idx: 0,
            active_cues: Vec::new(),
            jf_session: None,
            bookmarks: BookmarkLru::default(),
            bookmarks_loaded: false,
            bookmark_file,
        }
    }

    pub fn ensure_bookmarks_loaded(&mut self) {
        if !self.bookmarks_loaded {
            self.bookmarks_loaded = true;
            self.bookmarks = BookmarkLru::load_from(&self.bookmark_file);
        }
    }

    #[inline]
    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn start(&mut self, uri: &str, _title: &str) -> Result<(), String> {
        self.ensure_bookmarks_loaded();
        self.stop();
        // Release ALSA (`hw:0,0`) / Android SDL audio cleanly before external video opens sink
        if let Some(eng) = active_engine() {
            eng.stop();
            eng.set_sink_suspended(true);
        }
        notify_audible_track_stopped();

        let mut start_ms = self.bookmarks.get(uri).unwrap_or(0) as u32;
        let probe_local_path: Option<String>;
        let mut jf_sess: Option<ActiveJfSession> = None;

        self.probed_info = RetrohhVideoInfo {
            width: 1280,
            height: 720,
            ..Default::default()
        };
        self.dur_ms = 0;

        let launch_target = if let Some(jf_id) = uri.strip_prefix("uipod-jf-video://") {
            let (planned_url, resolved_local, sess, resume_hint, dims, dur_hint) =
                plan_jellyfin_video_launch(jf_id, start_ms)?;
            if start_ms == 0 && resume_hint > 0 {
                start_ms = resume_hint;
            }
            if dims.0 > 0 && dims.1 > 0 {
                self.probed_info.width = dims.0 as i32;
                self.probed_info.height = dims.1 as i32;
            }
            if dur_hint > 0 {
                self.dur_ms = dur_hint;
            }
            probe_local_path = resolved_local;
            jf_sess = sess;
            planned_url
        } else {
            probe_local_path = Some(uri.to_string());
            uri.to_string()
        };

        self.audio_tracks.clear();
        self.sub_sources.clear();
        self.sub_sources.push(SubtitleSource {
            label: "Off".to_string(),
            kind: SubtitleSourceKind::Off,
        });

        if let Some(ref local_p) = probe_local_path {
            if let Some(info) = c_video_probe(local_p) {
                self.probed_info = info;
                let acnt = (info.audio_count as usize).min(info.audio_tracks.len());
                for i in 0..acnt {
                    let tr = &info.audio_tracks[i];
                    let lbl_raw = c_arr_str(&tr.label);
                    let label = if lbl_raw.is_empty() {
                        format!("Track {}", i + 1)
                    } else {
                        lbl_raw
                    };
                    self.audio_tracks.push(AudioTrackOption {
                        label,
                        ordinal: i as i32,
                    });
                }
                let scnt = (info.sub_count as usize).min(info.sub_tracks.len());
                for i in 0..scnt {
                    let tr = &info.sub_tracks[i];
                    let lbl_raw = c_arr_str(&tr.label);
                    let label = if lbl_raw.is_empty() {
                        format!("Sub {}", i + 1)
                    } else {
                        lbl_raw
                    };
                    if tr.external {
                        let ext_p = c_arr_str(&tr.ext_path);
                        if !ext_p.is_empty() {
                            self.sub_sources.push(SubtitleSource {
                                label,
                                kind: SubtitleSourceKind::ExternalFile(PathBuf::from(ext_p)),
                            });
                            continue;
                        }
                    }
                    self.sub_sources.push(SubtitleSource {
                        label,
                        kind: SubtitleSourceKind::EmbeddedStream {
                            video_path: local_p.clone(),
                            sub_ordinal: i as i32,
                        },
                    });
                }
            }
            if self.sub_sources.len() == 1 {
                discover_external_srt_files(Path::new(local_p), &mut self.sub_sources);
            }
        }

        if self.audio_tracks.is_empty() {
            self.audio_tracks.push(AudioTrackOption {
                label: "Default".to_string(),
                ordinal: 0,
            });
        }
        self.audio_idx = 0;
        self.sub_idx = if self.sub_sources.len() > 1 { 1 } else { 0 };
        self.reload_active_subtitles();

        // Avoid starting within the final 5 seconds of a finished video
        if self.dur_ms > 10_000 && start_ms + 5_000 >= self.dur_ms {
            start_ms = 0;
        }

        c_hw_cpu_hold_dynamic(true);
        if !c_video_start(&launch_target, start_ms as i32) {
            c_hw_cpu_hold_dynamic(false);
            if let Some(eng) = active_engine() {
                eng.set_sink_suspended(false);
            }
            if let Some(ref s) = jf_sess {
                if s.using_proxy {
                    proxy_stop();
                }
            }
            return Err("Failed to start hardware video decoder".to_string());
        }

        self.active = true;
        self.paused = false;
        self.uri_key = uri.to_string();
        self.last_pos_ms = start_ms;
        self.bookmark_accum_sec = 0.0;
        c_video_set_aspect(&self.probed_info, self.aspect_stretch);

        if let Some(ref s) = jf_sess {
            report_jf_session(0, s, start_ms, false);
        }
        self.jf_session = jf_sess;
        Ok(())
    }

    pub fn stop(&mut self) {
        if !self.active {
            return;
        }
        if let Some((pos, dur, _)) = c_video_status() {
            self.last_pos_ms = pos;
            if dur > 0 {
                self.dur_ms = dur;
            }
        }
        self.persist_bookmark(self.last_pos_ms, self.dur_ms);

        c_video_stop();
        c_hw_cpu_hold_dynamic(false);
        if let Some(eng) = active_engine() {
            eng.set_sink_suspended(false);
        }

        if let Some(s) = self.jf_session.take() {
            report_jf_session(2, &s, self.last_pos_ms, false);
            if s.is_transcoded {
                if let Ok(sid) = CString::new(s.play_session_id) {
                    unsafe { tp_jellyfin_stop_encoding(sid.as_ptr()) };
                }
            }
            if s.using_proxy {
                proxy_stop();
            }
        }

        self.active = false;
        self.paused = false;
        self.active_cues.clear();
    }

    pub fn poll_state(&mut self, dt_sec: f32) -> VideoPlaybackState {
        if !self.active {
            return VideoPlaybackState::default();
        }
        let Some((pos, dur, playing)) = c_video_status() else {
            return VideoPlaybackState {
                active: true,
                paused: self.paused,
                finished: true,
                pos_ms: self.last_pos_ms,
                dur_ms: self.dur_ms,
                aspect_stretch: self.aspect_stretch,
                audio_track_label: self.current_audio_label(),
                subtitle_track_label: self.current_sub_label(),
                uses_hw_underlay: true,
            };
        };

        self.last_pos_ms = pos;
        if dur > 0 {
            self.dur_ms = dur;
        }
        self.paused = !playing;

        self.bookmark_accum_sec += dt_sec.max(0.0);
        if self.bookmark_accum_sec >= 5.0 {
            self.bookmark_accum_sec = 0.0;
            self.persist_bookmark(self.last_pos_ms, self.dur_ms);
        }

        if let Some(ref mut s) = self.jf_session {
            s.last_report_sec += dt_sec.max(0.0);
            if s.last_report_sec >= 10.0 {
                s.last_report_sec = 0.0;
                let snap = s.clone();
                report_jf_session(1, &snap, self.last_pos_ms, self.paused);
            }
        }

        VideoPlaybackState {
            active: true,
            paused: self.paused,
            finished: false,
            pos_ms: self.last_pos_ms,
            dur_ms: self.dur_ms,
            aspect_stretch: self.aspect_stretch,
            audio_track_label: self.current_audio_label(),
            subtitle_track_label: self.current_sub_label(),
            uses_hw_underlay: true,
        }
    }

    pub fn set_paused(&mut self, paused: bool) {
        if !self.active || self.paused == paused {
            return;
        }
        self.paused = paused;
        c_video_pause(paused);
        if let Some(ref s) = self.jf_session {
            report_jf_session(1, s, self.last_pos_ms, paused);
        }
    }

    pub fn seek_ms(&mut self, pos_ms: u32) {
        if !self.active {
            return;
        }
        let clamped = if self.dur_ms > 0 {
            pos_ms.min(self.dur_ms)
        } else {
            pos_ms
        };
        c_video_seek(clamped as i32);
        self.last_pos_ms = clamped;
    }

    pub fn set_aspect_stretch(&mut self, stretch: bool) {
        self.aspect_stretch = stretch;
        if self.active {
            c_video_set_aspect(&self.probed_info, stretch);
        }
    }

    pub fn cycle_audio_track(&mut self, dir: i8) {
        if self.audio_tracks.len() <= 1 {
            return;
        }
        let n = self.audio_tracks.len() as isize;
        let next = ((self.audio_idx as isize) + (dir as isize)).rem_euclid(n) as usize;
        self.audio_idx = next;
        let _ = c_video_set_audio_track(self.audio_tracks[next].ordinal);
    }

    pub fn cycle_subtitle_track(&mut self, dir: i8) {
        if self.sub_sources.len() <= 1 {
            return;
        }
        let n = self.sub_sources.len() as isize;
        self.sub_idx = ((self.sub_idx as isize) + (dir as isize)).rem_euclid(n) as usize;
        self.reload_active_subtitles();
    }

    pub fn current_subtitle_line(&self) -> Option<String> {
        if !self.active || self.active_cues.is_empty() {
            return None;
        }
        let pos = self.last_pos_ms;
        let idx = self.active_cues.partition_point(|c| c.end_ms < pos);
        let cue = self.active_cues.get(idx)?;
        if pos >= cue.start_ms && pos <= cue.end_ms {
            Some(cue.text.clone())
        } else {
            None
        }
    }

    fn current_audio_label(&self) -> String {
        self.audio_tracks
            .get(self.audio_idx)
            .map(|t| t.label.clone())
            .unwrap_or_else(|| "Default".to_string())
    }

    fn current_sub_label(&self) -> String {
        self.sub_sources
            .get(self.sub_idx)
            .map(|s| s.label.clone())
            .unwrap_or_else(|| "Off".to_string())
    }

    fn reload_active_subtitles(&mut self) {
        self.active_cues.clear();
        let Some(src) = self.sub_sources.get(self.sub_idx).cloned() else {
            return;
        };
        match src.kind {
            SubtitleSourceKind::Off => {}
            SubtitleSourceKind::ExternalFile(p) => {
                if let Ok(bytes) = fs::read(&p) {
                    let txt = decode_text_lossy_bom(&bytes);
                    self.active_cues = parse_srt_subtitles(&txt);
                }
            }
            SubtitleSourceKind::EmbeddedStream {
                video_path,
                sub_ordinal,
            } => {
                if let Some(extracted_p) =
                    c_video_extract_srt(&video_path, sub_ordinal, &self.probed_info)
                {
                    if let Ok(bytes) = fs::read(&extracted_p) {
                        let txt = decode_text_lossy_bom(&bytes);
                        self.active_cues = parse_srt_subtitles(&txt);
                    }
                }
            }
        }
    }

    fn persist_bookmark(&mut self, pos_ms: u32, dur_ms: u32) {
        if self.uri_key.is_empty() {
            return;
        }
        let store_pos = if dur_ms > 15_000 && pos_ms + 8_000 >= dur_ms {
            0
        } else if pos_ms >= 3_000 {
            pos_ms as u64
        } else {
            return;
        };
        self.bookmarks.insert(&self.uri_key, store_pos);
        self.bookmarks.save_to(&self.bookmark_file);

        if let Some(jf_id) = self.uri_key.strip_prefix("uipod-jf-video://") {
            let jf_arc = with_bridge(|b| Arc::clone(&b.jf_catalog));
            if let Ok(mut jf) = jf_arc.lock() {
                jf.update_video_resume_ms(jf_id, store_pos as u32);
            };
        }
    }
}

// ============================================================================
// Jellyfin Video Stream Planner + Loopback Proxy Helper
// ============================================================================

#[allow(clippy::type_complexity)]
fn plan_jellyfin_video_launch(
    item_id: &str,
    start_ms: u32,
) -> Result<
    (
        String,
        Option<String>,
        Option<ActiveJfSession>,
        u32,
        (u32, u32),
        u32,
    ),
    String,
> {
    let jf_arc = with_bridge(|b| Arc::clone(&b.jf_catalog));
    let meta = {
        let jf = jf_arc.lock().map_err(|_| "Catalog lock error".to_string())?;
        let v = jf
            .lookup_video_by_id(item_id)
            .ok_or_else(|| "Video item not found in Jellyfin catalog".to_string())?;
        (
            jf.arena.get(v.local_path).to_string(),
            jf.arena.get(v.media_source_id).to_string(),
            jf.arena.get(v.container).to_string(),
            jf.arena.get(v.video_codec).to_string(),
            jf.arena.get(v.audio_codec).to_string(),
            v.width as u32,
            v.height as u32,
            v.bit_depth as u32,
            v.bitrate,
            v.resume_ms,
            v.duration_ms,
        )
    };

    let (
        planned_local,
        msid,
        container,
        vcodec,
        acodec,
        width,
        height,
        bit_depth,
        bitrate,
        resume_ms,
        dur_ms,
    ) = meta;

    if let Ok(pl_c) = CString::new(planned_local.as_str()) {
        let mut resolved = [0u8; 512];
        let n = unsafe {
            tp_jellyfin_resolve_downloaded_video(
                pl_c.as_ptr(),
                resolved.as_mut_ptr() as *mut c_char,
                resolved.len(),
            )
        };
        if n > 0 {
            if let Ok(s) = std::str::from_utf8(&resolved[..n]) {
                if !s.is_empty() && Path::new(s).is_file() {
                    return Ok((
                        s.to_string(),
                        Some(s.to_string()),
                        None,
                        resume_ms,
                        (width, height),
                        dur_ms,
                    ));
                }
            }
        }
    }

    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(1);
    let session_id = format!("uipod{now_ms:x}");

    let c_id = CString::new(item_id).unwrap_or_default();
    let c_msid = CString::new(msid.as_str()).unwrap_or_default();
    let c_cont = CString::new(container).unwrap_or_default();
    let c_vcod = CString::new(vcodec).unwrap_or_default();
    let c_acod = CString::new(acodec).unwrap_or_default();
    let c_sid = CString::new(session_id.as_str()).unwrap_or_default();

    let mut plan = TpJfPlannedStreamC {
        is_https: 0,
        allow_self_signed: 0,
        is_transcoded: 0,
        _pad: 0,
        port: 0,
        _pad2: 0,
        host: [0; 256],
        path_and_query: [0; 1024],
        extra_headers: [0; 512],
        download_ext: [0; 16],
    };
    let mut err_buf = [0 as c_char; 192];
    let rc = unsafe {
        tp_jellyfin_plan_video_stream(
            c_id.as_ptr(),
            c_msid.as_ptr(),
            c_cont.as_ptr(),
            c_vcod.as_ptr(),
            c_acod.as_ptr(),
            width,
            height,
            bit_depth,
            bitrate,
            start_ms,
            c_sid.as_ptr(),
            &mut plan,
            err_buf.as_mut_ptr(),
            err_buf.len(),
        )
    };
    if rc != 0 {
        return Err(c_char_buf_str(&err_buf, "Failed to plan Jellyfin video stream"));
    }

    let host_str = u8_buf_str(&plan.host);
    let pq_str = u8_buf_str(&plan.path_and_query);
    let hdr_str = u8_buf_str(&plan.extra_headers);

    let (stream_url, using_proxy) = if plan.is_https != 0 {
        let c_host = CString::new(host_str.as_str()).unwrap_or_default();
        let c_pq = CString::new(pq_str.as_str()).unwrap_or_default();
        let c_hdr = CString::new(hdr_str.as_str()).unwrap_or_default();
        let mut local_port: u16 = 0;
        let prc = unsafe {
            tp_jellyfin_proxy_start(
                1,
                c_host.as_ptr(),
                plan.port,
                c_pq.as_ptr(),
                c_hdr.as_ptr(),
                plan.allow_self_signed,
                &mut local_port,
                err_buf.as_mut_ptr(),
                err_buf.len(),
            )
        };
        if prc != 0 || local_port == 0 {
            return Err(c_char_buf_str(&err_buf, "Failed to start HTTPS stream proxy"));
        }
        (format!("http://127.0.0.1:{local_port}{pq_str}"), true)
    } else {
        (format!("http://{host_str}:{}{pq_str}", plan.port), false)
    };

    let sess = ActiveJfSession {
        item_id: item_id.to_string(),
        media_source_id: msid,
        play_session_id: session_id,
        is_transcoded: plan.is_transcoded != 0,
        using_proxy,
        last_report_sec: 0.0,
    };

    Ok((
        stream_url,
        None,
        Some(sess),
        resume_ms,
        (width, height),
        dur_ms,
    ))
}

fn report_jf_session(kind: u8, sess: &ActiveJfSession, pos_ms: u32, paused: bool) {
    let c_id = CString::new(sess.item_id.as_str()).unwrap_or_default();
    let c_msid = CString::new(sess.media_source_id.as_str()).unwrap_or_default();
    let c_sid = CString::new(sess.play_session_id.as_str()).unwrap_or_default();
    unsafe {
        tp_jellyfin_report_session(
            kind,
            c_id.as_ptr(),
            c_msid.as_ptr(),
            c_sid.as_ptr(),
            pos_ms,
            if paused { 1 } else { 0 },
        );
    }
}

// ============================================================================
// `.srt` Subtitle Discovery & Parser
// ============================================================================

fn discover_external_srt_files(video_path: &Path, out: &mut Vec<SubtitleSource>) {
    let Some(parent) = video_path.parent() else {
        return;
    };
    let Some(stem) = video_path.file_stem().and_then(|s| s.to_str()) else {
        return;
    };
    let stem_low = stem.to_lowercase();
    let Ok(rd) = fs::read_dir(parent) else {
        return;
    };
    let mut found: Vec<(String, PathBuf)> = Vec::new();
    for entry in rd.flatten() {
        let p = entry.path();
        if p.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("srt"))
            != Some(true)
        {
            continue;
        }
        let Some(sub_stem) = p.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let sub_low = sub_stem.to_lowercase();
        if sub_low == stem_low {
            found.push(("External SRT".to_string(), p));
        } else if let Some(rest) = sub_low.strip_prefix(&format!("{stem_low}.")) {
            found.push((format!("SRT ({})", rest.to_uppercase()), p));
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    for (label, path) in found {
        out.push(SubtitleSource {
            label,
            kind: SubtitleSourceKind::ExternalFile(path),
        });
    }
}

fn decode_text_lossy_bom(bytes: &[u8]) -> String {
    let stripped = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    String::from_utf8_lossy(stripped).into_owned()
}

pub fn parse_srt_subtitles(srt: &str) -> Vec<SubtitleCue> {
    let mut cues = Vec::new();
    let normalized = srt.replace("\r\n", "\n").replace('\r', "\n");
    for block in normalized.split("\n\n") {
        let mut lines = block.lines().map(str::trim).filter(|l| !l.is_empty());
        let Some(first) = lines.next() else {
            continue;
        };
        let time_line = if first.contains("-->") {
            first
        } else {
            match lines.next() {
                Some(l) if l.contains("-->") => l,
                _ => continue,
            }
        };
        let Some((lhs, rhs)) = time_line.split_once("-->") else {
            continue;
        };
        let (Some(start_ms), Some(end_ms)) =
            (parse_srt_timestamp_ms(lhs), parse_srt_timestamp_ms(rhs))
        else {
            continue;
        };
        if end_ms <= start_ms {
            continue;
        }

        let mut body = String::new();
        for l in lines {
            let clean = strip_subtitle_markup(l);
            if !clean.is_empty() {
                if !body.is_empty() {
                    body.push(' ');
                }
                body.push_str(&clean);
            }
        }
        if !body.is_empty() {
            cues.push(SubtitleCue {
                start_ms,
                end_ms,
                text: body,
            });
        }
    }
    cues.sort_by_key(|c| c.start_ms);
    cues
}

fn parse_srt_timestamp_ms(raw: &str) -> Option<u32> {
    let tok = raw.split_whitespace().next()?.trim();
    let (hms, ms_str) = tok.split_once(',').or_else(|| tok.split_once('.'))?;
    let mut parts = hms.split(':');
    let h: u32 = parts.next()?.parse().ok()?;
    let m: u32 = parts.next()?.parse().ok()?;
    let s: u32 = parts.next()?.parse().ok()?;
    let mut ms_norm = ms_str.chars().take(3).collect::<String>();
    while ms_norm.len() < 3 {
        ms_norm.push('0');
    }
    let ms: u32 = ms_norm.parse().ok()?;
    Some(h * 3_600_000 + m * 60_000 + s * 1_000 + ms)
}

fn strip_subtitle_markup(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut in_angle = false;
    let mut in_brace = false;
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '<' {
            in_angle = true;
        } else if ch == '>' && in_angle {
            in_angle = false;
        } else if ch == '{' && i + 1 < chars.len() && chars[i + 1] == '\\' {
            in_brace = true;
        } else if ch == '}' && in_brace {
            in_brace = false;
        } else if !in_angle && !in_brace {
            out.push(ch);
        }
        i += 1;
    }
    out.trim().to_string()
}

fn c_arr_str(buf: &[c_char]) -> String {
    let bytes: &[u8] =
        unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, buf.len()) };
    u8_buf_str(bytes)
}

fn c_char_buf_str(buf: &[c_char], fallback: &str) -> String {
    let s = c_arr_str(buf);
    if s.is_empty() {
        fallback.to_string()
    } else {
        s
    }
}

fn u8_buf_str(buf: &[u8]) -> String {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn srt_parser_handles_timestamps_and_strips_tags() {
        let sample = "\u{FEFF}1\r\n00:00:01,250 --> 00:00:04,500\r\n<i>Hello</i>, world!\r\n{\\an8}Second line\r\n\r\n2\n00:01:02.05 --> 00:01:05.100\nPlain cue\n";
        let cues = parse_srt_subtitles(sample);
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].start_ms, 1250);
        assert_eq!(cues[0].end_ms, 4500);
        assert_eq!(cues[0].text, "Hello, world! Second line");
        assert_eq!(cues[1].start_ms, 62_050);
        assert_eq!(cues[1].end_ms, 65_100);
        assert_eq!(cues[1].text, "Plain cue");
    }
}
