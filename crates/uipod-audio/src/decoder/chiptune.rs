//! `BuiltinChiptuneDecoder` wrapping pure-Rust `uipod-nsf` & `uipod-codecs`:
//! - `.nsf` / `.nsfe` (`#<subtrack>`, live APU channel mute mask, endless loop, 60 Hz APU telemetry)
//! - `.gsf` / `.minigsf` (automatically resolving sibling `_lib` `.gsflib` ROM banks)
//! - `.mid` / `.midi` / `.kar` / `.rmi` (with live hot-swappable `.sf2` SoundFonts)

use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use uipod_codecs::gsf::{load_gsf_from_disk, GsfDecoder};
use uipod_codecs::midi::{MidiDecoder, ParsedMidi};
use uipod_codecs::{NsfDecoder, RustAudioDecoder};
use uipod_nsf::{is_nsf_path, SubtrackUri};

use crate::decoder::StreamDecoder;

const NSF_RENDER_QUANTUM_FRAMES: usize = 128; // ~2.7 ms @ 48 kHz for sub-quantum mute response

pub struct BuiltinChiptuneDecoder {
    inner: Box<dyn RustAudioDecoder>,
    sample_rate: u32,
    duration_ms: u32,
    is_nsf: bool,
    nsf_mute_state: Option<Arc<AtomicU32>>,
    last_nsf_mute_state: u32,
    scratch_s16: Vec<i16>,
    eof: bool,
}

impl BuiltinChiptuneDecoder {
    pub fn supports_path(phys_path: &Path) -> bool {
        let Some(ext) = phys_path.extension().and_then(|e| e.to_str()) else {
            return false;
        };
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "nsf" | "nsfe" | "gsf" | "minigsf" | "mid" | "midi" | "kar" | "rmi"
        )
    }

    pub fn open(uri_str: &str, preferred_sr: u32, duration_hint_ms: u32) -> Result<Self, String> {
        let sub = SubtrackUri::parse(uri_str.trim());
        let phys_path = Path::new(sub.file_path);
        let bytes =
            std::fs::read(phys_path).map_err(|e| format!("Cannot read {}: {e}", sub.file_path))?;

        if is_nsf_path(uri_str) {
            let target_sr = if preferred_sr >= 8_000 {
                preferred_sr.clamp(8_000, 192_000)
            } else {
                uipod_codecs::nsf_bridge::NSF_SAMPLE_RATE
            };
            let dec =
                NsfDecoder::open_with_rate(uri_str, &bytes, target_sr).map_err(|e| e.to_string())?;
            let sr = dec.sample_rate().max(8_000);
            let dur = if duration_hint_ms > 0 {
                duration_hint_ms
            } else {
                dec.duration_ms()
            };
            return Ok(Self {
                inner: Box::new(dec),
                sample_rate: sr,
                duration_ms: dur,
                is_nsf: true,
                nsf_mute_state: None,
                last_nsf_mute_state: 0,
                scratch_s16: vec![0i16; 2048 * 2],
                eof: false,
            });
        }

        let ext = phys_path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        if ext == "gsf" || ext == "minigsf" {
            let img = load_gsf_from_disk(&bytes, sub.file_path).map_err(|e| e.to_string())?;
            let dec = GsfDecoder::from_image(img);
            let sr = dec.sample_rate().max(8_000);
            let dur = if duration_hint_ms > 0 {
                duration_hint_ms
            } else {
                dec.duration_ms()
            };
            return Ok(Self {
                inner: Box::new(dec),
                sample_rate: sr,
                duration_ms: dur,
                is_nsf: false,
                nsf_mute_state: None,
                last_nsf_mute_state: 0,
                scratch_s16: vec![0i16; 2048 * 2],
                eof: false,
            });
        }

        if matches!(ext.as_str(), "mid" | "midi" | "kar" | "rmi") {
            let parsed = ParsedMidi::parse(&bytes).map_err(|e| e.to_string())?;
            let dec = MidiDecoder::new(parsed);
            let sr = dec.sample_rate().max(8_000);
            let dur = if duration_hint_ms > 0 {
                duration_hint_ms
            } else {
                dec.duration_ms()
            };
            return Ok(Self {
                inner: Box::new(dec),
                sample_rate: sr,
                duration_ms: dur,
                is_nsf: false,
                nsf_mute_state: None,
                last_nsf_mute_state: 0,
                scratch_s16: vec![0i16; 2048 * 2],
                eof: false,
            });
        }

        Err(format!("Unsupported chiptune/MIDI extension: {ext}"))
    }
}

impl StreamDecoder for BuiltinChiptuneDecoder {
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
        0
    }

    #[inline]
    fn is_native_nsf(&self) -> bool {
        self.is_nsf
    }

    #[inline]
    fn is_live_synth(&self) -> bool {
        true
    }

    fn bind_nsf_mute_atomic(&mut self, mute_state: Arc<AtomicU32>) {
        self.last_nsf_mute_state = mute_state.load(Ordering::Acquire);
        self.nsf_mute_state = Some(mute_state);
    }

    #[inline]
    fn is_eof(&self) -> bool {
        self.eof
    }

    fn seek_ms(&mut self, target_ms: u32) {
        self.inner.seek_ms(target_ms);
        self.eof = false;
    }

    fn decode_f32(&mut self, dst_interleaved: &mut [f32], loop_forever: bool) -> usize {
        let want_frames = dst_interleaved.len() / 2;
        if want_frames == 0 || (self.eof && !loop_forever) {
            return 0;
        }
        let inv = 1.0 / 32_768.0f32;
        let max_quantum = if self.is_nsf {
            NSF_RENDER_QUANTUM_FRAMES.min(self.scratch_s16.len() / 2)
        } else {
            self.scratch_s16.len() / 2
        };
        let mut written = 0usize;

        while written < want_frames {
            if self.is_nsf {
                if let Some(ref mute_atom) = self.nsf_mute_state {
                    let raw = mute_atom.load(Ordering::Acquire);
                    if raw != self.last_nsf_mute_state {
                        self.last_nsf_mute_state = raw;
                        uipod_codecs::set_nsf_channel_mute_mask((raw & 0xFFFF) as u16);
                    }
                } else {
                    std::sync::atomic::fence(Ordering::Acquire);
                }
            }
            let chunk = (want_frames - written).min(max_quantum);
            let got = self
                .inner
                .render_stereo_s16(&mut self.scratch_s16[..chunk * 2], loop_forever);
            if got == 0 {
                self.eof = true;
                break;
            }
            for i in 0..got * 2 {
                dst_interleaved[written * 2 + i] = (self.scratch_s16[i] as f32) * inv;
            }
            written += got;
        }
        written
    }
}
