//! Unified `StreamDecoder` abstraction & format router (`#[cfg(not(target_arch = "wasm32"))]`).

pub mod chiptune;
pub mod legacy_codec;
pub mod symphonia_dec;

use std::path::Path;
use std::sync::atomic::AtomicU32;
use std::sync::Arc;

use uipod_nsf::{is_nsf_path, SubtrackUri};

use crate::dsp::TrackReplayGain;
use crate::resampler::StereoSincResampler;

pub use chiptune::BuiltinChiptuneDecoder;
pub use legacy_codec::{
    CodecApi, CodecHeader, EmbeddedCuesheet, LcHeader, LegacyCodecRunner, Mp3Entry,
    CODEC_ACTION_HALT, CODEC_ACTION_NULL, CODEC_ACTION_SEEK_TIME, CODEC_API_VERSION, CODEC_ERROR,
    CODEC_LOAD, CODEC_MAGIC, CODEC_OK, CODEC_UNLOAD, DSP_SET_FREQUENCY, DSP_SET_SAMPLE_DEPTH,
    DSP_SET_STEREO_MODE, STEREO_INTERLEAVED, STEREO_MONO, STEREO_NONINTERLEAVED,
};
pub use symphonia_dec::SymphoniaDecoder;

/// Queue item descriptor passed into `AudioEngine`.
#[derive(Clone, Debug)]
pub struct QueueTrack {
    pub track_id: u64,
    pub uri: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub track_num: i32,
    pub duration_ms: u32,
    /// Optional chapter start offset (ms) for `.cue` & `.m4b` virtual subtracks.
    pub subrange_start_ms: u32,
    /// Optional chapter end offset (ms) for `.cue` & `.m4b` virtual subtracks.
    pub subrange_end_ms: Option<u32>,
    pub replaygain: TrackReplayGain,
    /// Optional cached `(bpm, confidence, first_beat_offset_ms)` from `uipod-track-intel`.
    pub bpm_hint: Option<(f32, f32, Option<u32>)>,
    /// Optional directory containing `.codec` / `lib*.so` plugins for legacy formats.
    pub codec_dir: Option<String>,
    /// Optional in-memory `CodecHeader` pointer for testing `LegacyCodecRunner` without `.so` files.
    pub mock_codec_header_addr: Option<usize>,
}

impl Default for QueueTrack {
    fn default() -> Self {
        Self {
            track_id: 0,
            uri: String::new(),
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            track_num: 0,
            duration_ms: 0,
            subrange_start_ms: 0,
            subrange_end_ms: None,
            replaygain: TrackReplayGain::default(),
            bpm_hint: None,
            codec_dir: None,
            mock_codec_header_addr: None,
        }
    }
}

impl QueueTrack {
    pub fn from_path(track_id: u64, path: impl Into<String>) -> Self {
        Self {
            track_id,
            uri: path.into(),
            ..Self::default()
        }
    }
}

pub trait StreamDecoder: Send {
    fn sample_rate(&self) -> u32;
    fn duration_ms(&self) -> u32;
    fn bitrate_kbps(&self) -> u32;
    fn is_native_nsf(&self) -> bool {
        false
    }
    fn is_live_synth(&self) -> bool {
        false
    }
    fn bind_nsf_mute_atomic(&mut self, _mute_state: Arc<AtomicU32>) {}
    fn is_eof(&self) -> bool;
    fn seek_ms(&mut self, target_ms: u32);
    fn decode_f32(&mut self, dst_interleaved: &mut [f32], loop_forever: bool) -> usize;
}

/// Map legacy file extensions to their Rockbox `.codec` plugin root name.
fn legacy_codec_root_for_ext(ext: &str) -> Option<&'static str> {
    match ext.to_ascii_lowercase().as_str() {
        "opus" => Some("opus"),
        "spc" => Some("spc"),
        "gbs" => Some("gbs"),
        "vgm" | "vgz" => Some("vgm"),
        "wv" => Some("wavpack"),
        "ape" | "mac" => Some("ape"),
        "mpc" | "mp+" | "mpp" => Some("mpc"),
        "tta" => Some("tta"),
        "sid" => Some("sid"),
        "sap" => Some("asap"),
        "mod" => Some("mod"),
        "spx" => Some("speex"),
        "wma" | "asf" => Some("wma"),
        "shn" => Some("shorten"),
        "adx" => Some("adx"),
        "ay" => Some("ay"),
        "hes" => Some("hes"),
        "sgc" => Some("sgc"),
        "kss" => Some("kss"),
        "ac3" | "a52" => Some("a52"),
        _ => None,
    }
}

/// Open the appropriate `StreamDecoder` (`BuiltinChiptuneDecoder`, `SymphoniaDecoder`, or `LegacyCodecRunner`).
pub fn open_stream_decoder(track: &QueueTrack, preferred_sr: u32) -> Result<Box<dyn StreamDecoder>, String> {
    // 0. Explicit mock `CodecHeader` (deterministic tests for `LegacyCodecRunner`)
    if let Some(hdr_addr) = track.mock_codec_header_addr {
        let hdr_ptr = hdr_addr as *const CodecHeader;
        let runner = unsafe { LegacyCodecRunner::open_with_header(hdr_ptr, &track.uri, track.duration_ms)? };
        return Ok(Box::new(runner));
    }

    let sub = SubtrackUri::parse(track.uri.trim());
    let phys_path = Path::new(sub.file_path);

    // 1. Built-in Chiptunes & MIDI (`.nsf`/`.nsfe`, `.gsf`/`.minigsf`, `.mid`/`.midi`/`.kar`/`.rmi`)
    if is_nsf_path(&track.uri) || BuiltinChiptuneDecoder::supports_path(phys_path) {
        // Reset NSF runtime session if switching away from `.nsf`
        if !is_nsf_path(&track.uri) {
            uipod_codecs::reset_nsf_runtime_session();
        }
        let dec = BuiltinChiptuneDecoder::open(&track.uri, preferred_sr, track.duration_ms)?;
        return Ok(Box::new(dec));
    }

    uipod_codecs::reset_nsf_runtime_session();

    // 2. Pure-Rust Symphonia (`MP1/MP2/MP3`, `FLAC`, `WAV`, `AIFF`, `Vorbis`, `MP4/M4A/M4B/ALAC/AAC`)
    let ext = phys_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    if legacy_codec_root_for_ext(ext).is_none() {
        if let Ok(sym) = SymphoniaDecoder::open(
            sub.file_path,
            track.duration_ms,
            track.subrange_start_ms,
            track.subrange_end_ms,
        ) {
            return Ok(Box::new(sym));
        }
    }

    // 3. Legacy `.codec` / `lib*.so` fallback via `LegacyCodecRunner`
    if let Some(codec_root) = legacy_codec_root_for_ext(ext) {
        let runner = LegacyCodecRunner::open_plugin(
            codec_root,
            track.codec_dir.as_deref(),
            sub.file_path,
            track.duration_ms,
        )?;
        return Ok(Box::new(runner));
    }

    // Last-chance probe via Symphonia for extensionless / non-standard filenames
    let sym = SymphoniaDecoder::open(
        sub.file_path,
        track.duration_ms,
        track.subrange_start_ms,
        track.subrange_end_ms,
    )?;
    Ok(Box::new(sym))
}

/// Wraps a `StreamDecoder` with `StereoSincResampler` so `DecodeWorker` always receives
/// frames at the exact target `engine_sr` (bit-exact passthrough when `src_sr == engine_sr`).
pub struct ResampledDeckStream {
    inner: Box<dyn StreamDecoder>,
    engine_sr: u32,
    resampler: StereoSincResampler,
    raw_fifo: Vec<f32>,
    raw_cursor: usize,
    resampler_drained: bool,
}

impl ResampledDeckStream {
    pub fn new(inner: Box<dyn StreamDecoder>, engine_sr: u32) -> Self {
        Self {
            inner,
            engine_sr: engine_sr.clamp(8_000, 192_000),
            resampler: StereoSincResampler::new(),
            raw_fifo: Vec::with_capacity(4096 * 2),
            raw_cursor: 0,
            resampler_drained: false,
        }
    }

    #[inline]
    pub fn source_sample_rate(&self) -> u32 {
        self.inner.sample_rate()
    }

    #[inline]
    pub fn duration_ms(&self) -> u32 {
        self.inner.duration_ms()
    }

    #[inline]
    pub fn bitrate_kbps(&self) -> u32 {
        self.inner.bitrate_kbps()
    }

    #[inline]
    pub fn is_native_nsf(&self) -> bool {
        self.inner.is_native_nsf()
    }

    #[inline]
    pub fn is_live_synth(&self) -> bool {
        self.inner.is_live_synth()
    }

    #[inline]
    pub fn is_eof(&self) -> bool {
        let src_sr = self.inner.sample_rate();
        if src_sr == self.engine_sr {
            self.inner.is_eof()
        } else {
            self.inner.is_eof() && self.resampler_drained
        }
    }

    pub fn seek_ms(&mut self, target_ms: u32) {
        self.inner.seek_ms(target_ms);
        self.resampler.reset();
        self.raw_fifo.clear();
        self.raw_cursor = 0;
        self.resampler_drained = false;
    }

    pub fn decode_engine_sr_f32(
        &mut self,
        dst_interleaved: &mut [f32],
        loop_forever: bool,
    ) -> usize {
        let want_frames = dst_interleaved.len() / 2;
        if want_frames == 0 {
            return 0;
        }
        let src_sr = self.inner.sample_rate().max(8_000);
        if src_sr == self.engine_sr {
            return self.inner.decode_f32(dst_interleaved, loop_forever);
        }

        let mut total_out = 0usize;
        let mut pull_buf = [0.0f32; 1024 * 2];

        while total_out < want_frames {
            if self.raw_cursor >= self.raw_fifo.len() && !self.inner.is_eof() {
                self.raw_fifo.clear();
                self.raw_cursor = 0;
                let got = self.inner.decode_f32(&mut pull_buf, loop_forever);
                if got > 0 {
                    self.raw_fifo.extend_from_slice(&pull_buf[..got * 2]);
                }
            }
            let avail_in = &self.raw_fifo[self.raw_cursor..];
            let inner_eof = self.inner.is_eof() && avail_in.is_empty();
            let (c_in, p_out) = self.resampler.process(
                avail_in,
                src_sr,
                self.engine_sr,
                1.0,
                inner_eof,
                &mut dst_interleaved[total_out * 2..],
            );
            self.raw_cursor += c_in * 2;
            total_out += p_out;
            if p_out == 0 && c_in == 0 && self.inner.is_eof() {
                self.resampler_drained = true;
                break;
            }
            if p_out == 0 && avail_in.is_empty() && self.inner.is_eof() {
                self.resampler_drained = true;
                break;
            }
        }
        total_out
    }
}
