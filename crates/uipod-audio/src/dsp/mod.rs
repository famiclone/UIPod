//! Unified real-time `DspChain` (`wasm32`-clean, zero heap allocations after `DspChain::new`).
//!
//! Signal flow on the output render callback:
//! 1. Fractional Varispeed (`Speed` `1.5x .. 1/16x` gated by `fx_enabled`)
//! 2. ReplayGain + 10-band Parametric EQ + Precut + Channel Mode + Balance + Meier Crossfeed + HP35 Warmth
//! 3. Analog Cassette Deck (`TapeDeckFx`: wow/flutter, saturation, head bump, tone, crinkle, hiss)
//! 4. Studio FX Rack (`Chorus` -> `Flanger` -> `Delay` -> `Reverb`, gated by `fx_enabled`)
//! 5. Click-free `5 ms` raised-cosine scrub mute + `0.40x` FF/RW motor whir
//! 6. Click-Wheel piezo impulse synth (mixed post-volume at hardware edge)

pub mod biquad;
pub mod click;
pub mod effects;
pub mod eq;
pub mod tape_fx;

use uipod_core::config::{DspConfig, EqBandSetting};

pub use biquad::{BiquadCoeffs, OnePoleSlew, StereoBiquad};
pub use click::ClickSynth;
pub use effects::{effective_speed_ratio, StudioFxRack, VarispeedProcessor};
pub use eq::{EqAndSpatialStage, MeierCrossfeed, TrackReplayGain, EQ_BANDS};
pub use tape_fx::{TapeDeckFx, TapeMotorMode, FF_MOTOR_GAIN};

pub struct DspChain {
    sample_rate: u32,
    pub varispeed: VarispeedProcessor,
    pub eq_spatial: EqAndSpatialStage,
    pub tape: TapeDeckFx,
    pub studio_fx: StudioFxRack,
    cfg: DspConfig,
}

impl Default for DspChain {
    fn default() -> Self {
        Self::new(48_000)
    }
}

impl DspChain {
    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate.clamp(8_000, 192_000);
        let mut init_cfg = DspConfig::default();
        init_cfg.eq_enabled = false;
        init_cfg.hp35_low_shelf = 0;
        let mut chain = Self {
            sample_rate: sr,
            varispeed: VarispeedProcessor::new(sr),
            eq_spatial: EqAndSpatialStage::new(sr),
            tape: TapeDeckFx::new(sr),
            studio_fx: StudioFxRack::new(sr),
            cfg: init_cfg,
        };
        chain.apply_config(&init_cfg, None, true);
        chain
    }

    #[inline]
    pub fn config(&self) -> &DspConfig {
        &self.cfg
    }

    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        let sr = sample_rate.clamp(8_000, 192_000);
        if self.sample_rate == sr {
            return;
        }
        self.sample_rate = sr;
        self.varispeed.set_sample_rate(sr);
        self.eq_spatial.set_sample_rate(sr);
        self.tape.set_sample_rate(sr);
        self.studio_fx.set_sample_rate(sr);
    }

    pub fn apply_config(
        &mut self,
        cfg: &DspConfig,
        custom_bands: Option<&[EqBandSetting; EQ_BANDS]>,
        snap_immediately: bool,
    ) {
        let transport_playing =
            self.tape.motor_mode() != TapeMotorMode::Stopped && !self.tape.is_pause_pending();
        let spindown_braking =
            self.tape.motor_mode() == TapeMotorMode::SpinDown && self.tape.is_pause_pending();
        self.apply_config_with_transport(
            cfg,
            custom_bands,
            snap_immediately,
            transport_playing,
            spindown_braking,
        );
    }

    pub fn apply_config_with_transport(
        &mut self,
        cfg: &DspConfig,
        custom_bands: Option<&[EqBandSetting; EQ_BANDS]>,
        snap_immediately: bool,
        transport_playing: bool,
        spindown_braking: bool,
    ) {
        let prev_speed = effective_speed_ratio(self.cfg.fx_enabled, self.cfg.speed_permille);
        let next_speed = effective_speed_ratio(cfg.fx_enabled, cfg.speed_permille);
        self.cfg = *cfg;

        self.varispeed.set_target_speed(next_speed, snap_immediately);
        if (next_speed - 1.0).abs() < 1e-9 && (prev_speed - 1.0).abs() < 1e-9 {
            self.varispeed.reset();
        }
        self.eq_spatial.apply_config(cfg, custom_bands, snap_immediately);
        self.tape
            .apply_config_with_transport(cfg, transport_playing, spindown_braking);
        self.studio_fx.apply_config(cfg);
    }

    pub fn on_seek_or_stop(&mut self) {
        self.varispeed.reset();
        self.eq_spatial.flush();
        self.tape.on_seek_or_stop();
        self.studio_fx.clear_all();
    }

    /// Process post-varispeed stereo `f32` samples in-place through EQ/Spatial, Tape, Studio FX, and Scrub/FF.
    pub fn process_post_speed_in_place(&mut self, interleaved: &mut [f32]) {
        self.eq_spatial.process_in_place(interleaved);
        self.tape.process_steady_in_place(interleaved);
        self.studio_fx.process_in_place(interleaved);
        self.tape.apply_scrub_and_ff_motor_in_place(interleaved);
    }

    /// Process post-Tape stereo `f32` samples through Studio FX and Scrub/FF when `eq_spatial`
    /// already ran upstream of varispeed `TapeDeckFx` capstan consumption.
    pub fn process_post_tape_in_place(&mut self, interleaved: &mut [f32]) {
        self.studio_fx.process_in_place(interleaved);
        self.tape.apply_scrub_and_ff_motor_in_place(interleaved);
    }
}
