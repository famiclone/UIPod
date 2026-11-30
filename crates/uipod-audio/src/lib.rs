//! Standalone preemptive, OS-threaded pure-Rust audio engine (`uipod-audio`).
//!
//! Cross-target compilation architecture:
//! - `ring`, `seqlock`, `dsp`, and `resampler` compile cleanly on **all** targets including
//!   `wasm32-unknown-unknown` with zero heap allocations after initialization.
//! - `decoder`, `sink`, and `engine` compile on native POSIX / Android / macOS / Linux targets
//!   (`#[cfg(not(target_arch = "wasm32"))]`), with zero Rockbox C header or symbol dependencies.

pub mod dsp;
pub mod resampler;
pub mod ring;
pub mod seqlock;

#[cfg(not(target_arch = "wasm32"))]
pub mod decoder;
#[cfg(not(target_arch = "wasm32"))]
pub mod engine;
#[cfg(not(target_arch = "wasm32"))]
pub mod sink;

pub use dsp::{
    effective_speed_ratio, BiquadCoeffs, ClickSynth, DspChain, EqAndSpatialStage, MeierCrossfeed,
    OnePoleSlew, StereoBiquad, StudioFxRack, TapeDeckFx, TapeMotorMode, TrackReplayGain,
    VarispeedProcessor, EQ_BANDS, FF_MOTOR_GAIN,
};
pub use resampler::StereoSincResampler;
pub use ring::{FrameSpanTag, SpscStereoRing};
pub use seqlock::{AudibleStateSnapshot, PlaybackStatus, SeqLock};

#[cfg(not(target_arch = "wasm32"))]
pub use decoder::{
    open_stream_decoder, BuiltinChiptuneDecoder, CodecApi, CodecHeader, LcHeader,
    LegacyCodecRunner, Mp3Entry, QueueTrack, ResampledDeckStream, StreamDecoder, SymphoniaDecoder,
};
#[cfg(not(target_arch = "wasm32"))]
pub use engine::{AudioCmd, AudioEngine, RenderCore, SharedEngineBridge, StreamPrepareFn};
#[cfg(not(target_arch = "wasm32"))]
pub use sink::{
    compute_bg_sw_gains_ddb, AudioSink, HandoffPhase, NullTestSink, SinkGainController,
    VisualizerTapRing,
};
