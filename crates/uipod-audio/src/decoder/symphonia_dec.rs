//! Pure-Rust `SymphoniaDecoder` (`MP1/MP2/MP3`, `FLAC`, `WAV`, `AIFF`, `Ogg Vorbis`,
//! `MP4/M4A/M4B/ALAC/AAC`) with:
//! - LAME Xing/Info & container gapless delay/padding trimming (`enable_gapless: true`).
//! - Fallback iTunes `iTunSMPB` hex gapless tag parser when MP4 container lacks `elst`.
//! - Sample-exact virtual `[subrange_start_ms .. subrange_end_ms]` chapter sub-ranges (`.cue` / `.m4b`).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{Decoder, DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::{MetadataOptions, Value};
use symphonia::core::probe::Hint;
use symphonia::core::units::Time;

use crate::decoder::StreamDecoder;

/// Parse iTunes `iTunSMPB` gapless hex string:
/// `" 00000000 <delay_hex8> <padding_hex8> <valid_samples_hex16> ..."`
pub fn parse_itunsmpb_value(text: &str) -> Option<(u32, u32, u64)> {
    let mut toks = text.split_whitespace();
    let zero = toks.next()?;
    let delay_hex = toks.next()?;
    let pad_hex = toks.next()?;
    let samples_hex = toks.next()?;
    let z = u32::from_str_radix(zero, 16).ok()?;
    if z != 0 {
        return None;
    }
    let delay = u32::from_str_radix(delay_hex, 16).ok()?;
    let padding = u32::from_str_radix(pad_hex, 16).ok()?;
    let valid_samples = u64::from_str_radix(samples_hex, 16).ok()?;
    Some((delay, padding, valid_samples))
}

/// Fast header/footer scan for `iTunSMPB` in `.m4a`/`.m4b`/`.mp4` files when Symphonia's
/// `isomp4` demuxer did not already extract `codec_params.delay` from an `elst` atom.
fn scan_mp4_itunsmpb_fast(path: &Path) -> Option<(u32, u32, u64)> {
    let ext = path.extension()?.to_str()?;
    if !matches!(
        ext.to_ascii_lowercase().as_str(),
        "m4a" | "m4b" | "mp4" | "aac"
    ) {
        return None;
    }
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let head_n = len.min(262_144) as usize;
    let mut buf = vec![0u8; head_n];
    f.read_exact(&mut buf).ok()?;
    if let Some(found) = find_itunsmpb_in_bytes(&buf) {
        return Some(found);
    }
    if len > 262_144 {
        let tail_n = (len - 262_144).min(262_144) as usize;
        buf.resize(tail_n, 0);
        f.seek(SeekFrom::End(-(tail_n as i64))).ok()?;
        f.read_exact(&mut buf).ok()?;
        if let Some(found) = find_itunsmpb_in_bytes(&buf) {
            return Some(found);
        }
    }
    None
}

fn find_itunsmpb_in_bytes(haystack: &[u8]) -> Option<(u32, u32, u64)> {
    let needle = b"iTunSMPB";
    let pos = haystack.windows(needle.len()).position(|w| w == needle)?;
    let window_end = (pos + 256).min(haystack.len());
    let slice = &haystack[pos + needle.len()..window_end];
    // Locate `"data"` atom payload (`4` bytes size + `"data"` + `8` bytes type/locale = `+16`)
    let data_pos = slice.windows(4).position(|w| w == b"data")?;
    let payload_start = data_pos + 12;
    if payload_start >= slice.len() {
        return None;
    }
    let ascii_end = slice[payload_start..]
        .iter()
        .position(|&b| b == 0 || (!b.is_ascii_hexdigit() && b != b' '))
        .map(|p| payload_start + p)
        .unwrap_or(slice.len());
    let s = std::str::from_utf8(&slice[payload_start..ascii_end]).ok()?;
    parse_itunsmpb_value(s)
}

pub struct SymphoniaDecoder {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    sample_rate: u32,
    bitrate_kbps: u32,
    duration_ms: u32,

    /// Extra manual lead-trim frames when `iTunSMPB` is present without demuxer `delay`.
    manual_lead_trim: u64,
    skip_rem_frames: u64,
    /// Optional absolute valid frame ceiling from `iTunSMPB` or `subrange_end_ms`.
    max_emit_frames: Option<u64>,
    emitted_frames: u64,

    subrange_start_ms: u32,
    subrange_end_ms: Option<u32>,

    sample_buf: Option<SampleBuffer<f32>>,
    pkt_fifo: Vec<f32>,
    pkt_cursor: usize,
    eof: bool,
}

impl SymphoniaDecoder {
    pub fn open(
        file_path: &str,
        duration_hint_ms: u32,
        subrange_start_ms: u32,
        subrange_end_ms: Option<u32>,
    ) -> Result<Self, String> {
        let phys_path = Path::new(file_path);
        let file = File::open(phys_path).map_err(|e| format!("Cannot open {file_path}: {e}"))?;
        let file_bytes = file.metadata().map(|m| m.len()).unwrap_or(0);
        let mss = MediaSourceStream::new(Box::new(file), Default::default());

        let mut hint = Hint::new();
        if let Some(ext) = phys_path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }

        let mut fmt_opts = FormatOptions::default();
        fmt_opts.enable_gapless = true;

        let mut probed = symphonia::default::get_probe()
            .format(&hint, mss, &fmt_opts, &MetadataOptions::default())
            .map_err(|e| format!("Symphonia probe failed for {file_path}: {e}"))?;

        let mut itunsmpb: Option<(u32, u32, u64)> = None;
        if let Some(meta_rev) = probed.metadata.get().and_then(|m| m.current().cloned()) {
            for tag in meta_rev.tags() {
                if tag.key.eq_ignore_ascii_case("iTunSMPB")
                    || tag.key.ends_with("iTunSMPB")
                {
                    if let Value::String(ref s) = tag.value {
                        itunsmpb = parse_itunsmpb_value(s);
                    }
                }
            }
        }
        if let Some(meta_rev) = probed.format.metadata().current() {
            for tag in meta_rev.tags() {
                if tag.key.eq_ignore_ascii_case("iTunSMPB")
                    || tag.key.ends_with("iTunSMPB")
                {
                    if let Value::String(ref s) = tag.value {
                        itunsmpb = parse_itunsmpb_value(s);
                    }
                }
            }
        }
        if itunsmpb.is_none() {
            itunsmpb = scan_mp4_itunsmpb_fast(phys_path);
        }

        let track = probed
            .format
            .tracks()
            .iter()
            .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
            .ok_or_else(|| format!("No audio track in {file_path}"))?;

        let track_id = track.id;
        let codec_params = track.codec_params.clone();
        let sr = codec_params.sample_rate.unwrap_or(44_100).max(8_000);

        // If `codec_params.delay` is None, apply manual `iTunSMPB` gapless trim!
        let (manual_lead_trim, smp_valid_frames) = if codec_params.delay.is_none() {
            if let Some((dly, _pad, valid)) = itunsmpb {
                (dly as u64, if valid > 0 { Some(valid) } else { None })
            } else {
                (0, None)
            }
        } else {
            (0, None)
        };

        let full_frames = smp_valid_frames.or(codec_params.n_frames);
        let raw_dur_ms = full_frames
            .map(|nf| ((nf * 1000) / (sr as u64)) as u32)
            .unwrap_or(duration_hint_ms);

        let chapter_dur_ms = if let Some(end_ms) = subrange_end_ms {
            end_ms.saturating_sub(subrange_start_ms)
        } else if raw_dur_ms > subrange_start_ms {
            raw_dur_ms - subrange_start_ms
        } else {
            duration_hint_ms
        };

        let max_emit_frames = if let Some(end_ms) = subrange_end_ms {
            let span_ms = end_ms.saturating_sub(subrange_start_ms) as u64;
            Some((span_ms * (sr as u64)) / 1000)
        } else {
            smp_valid_frames.map(|vf| {
                let start_f = ((subrange_start_ms as u64) * (sr as u64)) / 1000;
                vf.saturating_sub(start_f)
            })
        };

        let bitrate_kbps = if raw_dur_ms > 0 && file_bytes > 0 {
            ((file_bytes * 8) / (raw_dur_ms as u64)) as u32
        } else {
            0
        };

        let decoder = symphonia::default::get_codecs()
            .make(&codec_params, &DecoderOptions::default())
            .map_err(|e| format!("Unsupported codec in {file_path}: {e}"))?;

        let mut dec = Self {
            format: probed.format,
            decoder,
            track_id,
            sample_rate: sr,
            bitrate_kbps,
            duration_ms: chapter_dur_ms,
            manual_lead_trim,
            skip_rem_frames: manual_lead_trim,
            max_emit_frames,
            emitted_frames: 0,
            subrange_start_ms,
            subrange_end_ms,
            sample_buf: None,
            pkt_fifo: Vec::with_capacity(8192),
            pkt_cursor: 0,
            eof: false,
        };

        if subrange_start_ms > 0 {
            dec.seek_ms(0);
        }
        Ok(dec)
    }

    fn refill_packet_fifo(&mut self) -> bool {
        self.pkt_fifo.clear();
        self.pkt_cursor = 0;

        while !self.eof {
            let Ok(packet) = self.format.next_packet() else {
                self.eof = true;
                return false;
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            let Ok(decoded) = self.decoder.decode(&packet) else {
                continue;
            };
            let spec = *decoded.spec();
            let ch = spec.channels.count().max(1);
            let mut frames = decoded.frames();
            if frames == 0 {
                continue;
            }

            let need_cap = (frames * ch).max(4096);
            if self
                .sample_buf
                .as_ref()
                .map(|b| b.capacity() < frames * ch)
                .unwrap_or(true)
            {
                self.sample_buf = Some(SampleBuffer::<f32>::new(need_cap as u64, spec));
            }
            let sbuf = self.sample_buf.as_mut().unwrap();
            sbuf.copy_interleaved_ref(decoded);
            let samples = sbuf.samples();

            let skip = (self.skip_rem_frames as usize).min(frames);
            self.skip_rem_frames -= skip as u64;
            if skip >= frames {
                continue;
            }
            frames -= skip;

            if let Some(max_f) = self.max_emit_frames {
                let rem_allow = max_f.saturating_sub(self.emitted_frames) as usize;
                if rem_allow == 0 {
                    self.eof = true;
                    return false;
                }
                if frames > rem_allow {
                    frames = rem_allow;
                }
            }

            self.pkt_fifo.reserve(frames * 2);
            if ch == 1 {
                for &m in &samples[skip..skip + frames] {
                    let v = m.clamp(-1.0, 1.0);
                    self.pkt_fifo.push(v);
                    self.pkt_fifo.push(v);
                }
            } else {
                for f in 0..frames {
                    let base = (skip + f) * ch;
                    self.pkt_fifo.push(samples[base].clamp(-1.0, 1.0));
                    self.pkt_fifo.push(samples[base + 1].clamp(-1.0, 1.0));
                }
            }

            if !self.pkt_fifo.is_empty() {
                return true;
            }
        }
        false
    }
}

impl StreamDecoder for SymphoniaDecoder {
    #[inline]
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    #[inline]
    fn duration_ms(&self) -> u32 {
        self.duration_ms
    }

    #[inline]
    fn bitrate_kbps(&self) -> u32 {
        self.bitrate_kbps
    }

    #[inline]
    fn is_eof(&self) -> bool {
        if let Some(max_f) = self.max_emit_frames {
            if self.emitted_frames >= max_f {
                return true;
            }
        }
        self.eof && self.pkt_cursor >= self.pkt_fifo.len()
    }

    fn seek_ms(&mut self, target_ms: u32) {
        let clamped_rel = if let Some(end_ms) = self.subrange_end_ms {
            target_ms.min(end_ms.saturating_sub(self.subrange_start_ms))
        } else if self.duration_ms > 0 {
            target_ms.min(self.duration_ms)
        } else {
            target_ms
        };
        let abs_ms = self.subrange_start_ms.saturating_add(clamped_rel);
        let abs_sec = (abs_ms as f64) / 1000.0;
        let sec = abs_sec.floor() as u64;
        let frac = (abs_sec - (sec as f64)).clamp(0.0, 0.999_999_999);

        let _ = self.format.seek(
            SeekMode::Accurate,
            SeekTo::Time {
                time: Time::new(sec, frac),
                track_id: Some(self.track_id),
            },
        );
        self.decoder.reset();
        self.pkt_fifo.clear();
        self.pkt_cursor = 0;
        self.skip_rem_frames = if abs_ms == 0 { self.manual_lead_trim } else { 0 };
        self.emitted_frames = ((clamped_rel as u64) * (self.sample_rate as u64)) / 1000;
        self.eof = false;
    }

    fn decode_f32(&mut self, dst_interleaved: &mut [f32], loop_forever: bool) -> usize {
        let want_frames = dst_interleaved.len() / 2;
        if want_frames == 0 {
            return 0;
        }
        let mut written = 0usize;

        while written < want_frames {
            if let Some(max_f) = self.max_emit_frames {
                if self.emitted_frames >= max_f {
                    if loop_forever {
                        self.seek_ms(0);
                    } else {
                        self.eof = true;
                        break;
                    }
                }
            }

            if self.pkt_cursor >= self.pkt_fifo.len() && !self.refill_packet_fifo() {
                if loop_forever && self.emitted_frames > 0 {
                    self.seek_ms(0);
                    if !self.refill_packet_fifo() {
                        break;
                    }
                } else {
                    break;
                }
            }

            let avail_frames = (self.pkt_fifo.len() - self.pkt_cursor) / 2;
            let mut take = avail_frames.min(want_frames - written);
            if let Some(max_f) = self.max_emit_frames {
                let rem = max_f.saturating_sub(self.emitted_frames) as usize;
                take = take.min(rem);
            }
            if take == 0 {
                break;
            }

            let src_start = self.pkt_cursor;
            let dst_start = written * 2;
            dst_interleaved[dst_start..dst_start + take * 2]
                .copy_from_slice(&self.pkt_fifo[src_start..src_start + take * 2]);
            self.pkt_cursor += take * 2;
            self.emitted_frames += take as u64;
            written += take;
        }

        written
    }
}
