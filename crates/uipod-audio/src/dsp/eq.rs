//! 10-band Parametric EQ + Precut + `Headphone Warmth` (`hp35_low_shelf`) + ReplayGain
//! + Channel Modes + Balance + Jan Meier Passive Crossfeed.
//!
//! Zero heap allocations, `wasm32`-clean, independent `L`/`R` filter states, and per-sample
//! slewing so live slider edits never produce zipper noise or clicks.

use uipod_core::config::{DspConfig, EqBandSetting, DEFAULT_EQ_BANDS};

use crate::dsp::biquad::{BiquadCoeffs, OnePoleSlew, StereoBiquad};

pub const EQ_BANDS: usize = 10;

/// Per-track ReplayGain metadata (in dB and linear peak `[0.0..2.0]`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TrackReplayGain {
    pub track_gain_db: Option<f32>,
    pub album_gain_db: Option<f32>,
    pub track_peak: Option<f32>,
    pub album_peak: Option<f32>,
}

/// Jan Meier "simple" passive stereo crossfeed circuit (`lib/rbcodec/dsp/crossfeed.c`).
#[derive(Clone, Copy, Debug, Default)]
pub struct MeierCrossfeed {
    enabled: bool,
    vcl: f32,
    vcr: f32,
    vdiff: f32,
    coef1: f32,
    coef2: f32,
}

impl MeierCrossfeed {
    pub fn new(sample_rate: u32) -> Self {
        let mut s = Self::default();
        s.set_sample_rate(sample_rate);
        s
    }

    #[inline]
    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        let fs = sample_rate.max(8_000) as f32;
        self.coef1 = 2128.0 / fs;
        self.coef2 = 1000.0 / fs;
    }

    #[inline]
    pub fn set_enabled(&mut self, enabled: bool) {
        if enabled && !self.enabled {
            self.flush();
        }
        self.enabled = enabled;
    }

    #[inline]
    pub fn flush(&mut self) {
        self.vcl = 0.0;
        self.vcr = 0.0;
        self.vdiff = 0.0;
    }

    #[inline]
    pub fn step(&mut self, lin: f32, rin: f32) -> (f32, f32) {
        if !self.enabled {
            return (lin, rin);
        }
        let lout = lin + self.vcl;
        let rout = rin + self.vcr;
        let common = self.vdiff * self.coef2;
        self.vcl -= self.vcl * self.coef1 + common;
        self.vcr -= self.vcr * self.coef1 - common;
        self.vdiff = lout - rout;
        (lout, rout)
    }
}

pub struct EqAndSpatialStage {
    sample_rate: u32,
    eq_active: bool,
    band_specs: [EqBandSetting; EQ_BANDS],
    bands: [StereoBiquad; EQ_BANDS],
    active_band_mask: u16,
    hp35_biquad: StereoBiquad,
    hp35_profile: u8,
    hp35_jack_inserted: bool,
    hp35_route_is_codec: bool,
    hp35_active: bool,
    preamp_slew: OnePoleSlew,
    rg_slew: OnePoleSlew,
    bal_l_slew: OnePoleSlew,
    bal_r_slew: OnePoleSlew,
    channels_idx: usize,
    crossfeed: MeierCrossfeed,
    shuffle_active: bool,
    track_rg: TrackReplayGain,
    cached_dsp: DspConfig,
    initialized: bool,
}

impl Default for EqAndSpatialStage {
    fn default() -> Self {
        Self::new(48_000)
    }
}

impl EqAndSpatialStage {
    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate.clamp(8_000, 192_000);
        let mut stage = Self {
            sample_rate: sr,
            eq_active: false,
            band_specs: DEFAULT_EQ_BANDS,
            bands: [StereoBiquad::new(sr); EQ_BANDS],
            active_band_mask: 0,
            hp35_biquad: StereoBiquad::new(sr),
            hp35_profile: 2,
            hp35_jack_inserted: false,
            hp35_route_is_codec: true,
            hp35_active: false,
            preamp_slew: OnePoleSlew::new(1.0, sr, 0.0015),
            rg_slew: OnePoleSlew::new(1.0, sr, 0.002),
            bal_l_slew: OnePoleSlew::new(1.0, sr, 0.0015),
            bal_r_slew: OnePoleSlew::new(1.0, sr, 0.0015),
            channels_idx: 0,
            crossfeed: MeierCrossfeed::new(sr),
            shuffle_active: false,
            track_rg: TrackReplayGain::default(),
            cached_dsp: DspConfig::default(),
            initialized: false,
        };
        let mut init_cfg = DspConfig::default();
        init_cfg.eq_enabled = false;
        init_cfg.hp35_low_shelf = 0;
        stage.apply_config(&init_cfg, None, true);
        stage
    }

    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        let sr = sample_rate.clamp(8_000, 192_000);
        if self.sample_rate == sr {
            return;
        }
        self.sample_rate = sr;
        for b in &mut self.bands {
            b.set_sample_rate(sr);
        }
        self.hp35_biquad.set_sample_rate(sr);
        self.preamp_slew.set_sample_rate(sr, 0.0015);
        self.rg_slew.set_sample_rate(sr, 0.002);
        self.bal_l_slew.set_sample_rate(sr, 0.0015);
        self.bal_r_slew.set_sample_rate(sr, 0.0015);
        self.crossfeed.set_sample_rate(sr);
        let cfg = self.cached_dsp;
        let specs = self.band_specs;
        self.apply_config(&cfg, Some(&specs), true);
    }

    pub fn flush(&mut self) {
        for b in &mut self.bands {
            b.clear_state();
        }
        self.hp35_biquad.clear_state();
        self.crossfeed.flush();
    }

    pub fn set_hp35_route_state(&mut self, jack_inserted: bool, route_is_codec: bool) {
        let was_active = self.hp35_active;
        self.hp35_jack_inserted = jack_inserted;
        self.hp35_route_is_codec = route_is_codec;
        self.recompute_hp35(!was_active);
    }

    pub fn set_track_replaygain(&mut self, rg: TrackReplayGain, shuffle_active: bool) {
        self.track_rg = rg;
        self.shuffle_active = shuffle_active;
        self.recompute_replaygain(false);
    }

    pub fn apply_config(
        &mut self,
        cfg: &DspConfig,
        custom_bands: Option<&[EqBandSetting; EQ_BANDS]>,
        snap_immediately: bool,
    ) {
        let snap = snap_immediately || !self.initialized;
        let was_eq = self.eq_active;
        self.cached_dsp = *cfg;
        if let Some(specs) = custom_bands {
            self.band_specs = *specs;
        } else {
            for i in 0..EQ_BANDS {
                self.band_specs[i].gain_tenths_db = cfg.eq_bands_tenths_db[i];
            }
        }

        let eq_on = cfg.eq_enabled && !cfg.eq_bypass;
        if eq_on && !was_eq {
            for b in &mut self.bands {
                b.clear_state();
            }
        }
        self.eq_active = eq_on;

        let fs = self.sample_rate as f64;
        if eq_on {
            let preamp_db = (cfg.eq_preamp_tenths_db.clamp(-240, 240) as f64) * 0.1;
            let preamp_lin = 10.0f64.powf(preamp_db / 20.0) as f32;
            if snap {
                self.preamp_slew.reset(preamp_lin);
            } else {
                self.preamp_slew.set_target(preamp_lin);
            }

            let mut mask = 0u16;
            for b in 0..EQ_BANDS {
                let spec = self.band_specs[b];
                let gain = spec.gain_tenths_db;
                let coeffs = if gain == 0 {
                    BiquadCoeffs::unity()
                } else if b == 0 {
                    mask |= 1 << b;
                    BiquadCoeffs::rbj_low_shelf(
                        fs,
                        spec.cutoff_hz as f64,
                        (spec.q_tenths as f64) * 0.1,
                        (gain as f64) * 0.1,
                        0.0,
                    )
                } else if b == EQ_BANDS - 1 {
                    mask |= 1 << b;
                    BiquadCoeffs::rbj_high_shelf(fs, spec.cutoff_hz as f64, spec.q_tenths, gain)
                } else {
                    mask |= 1 << b;
                    BiquadCoeffs::rbj_peaking(fs, spec.cutoff_hz as f64, spec.q_tenths, gain)
                };
                self.bands[b].set_target(coeffs, snap);
            }
            self.active_band_mask = mask | self.active_band_mask;
            // Keep bands with settling coefficients active until settled
            let mut next_mask = 0u16;
            for b in 0..EQ_BANDS {
                if self.band_specs[b].gain_tenths_db != 0 {
                    next_mask |= 1 << b;
                }
            }
            if snap {
                self.active_band_mask = next_mask;
            } else {
                self.active_band_mask |= next_mask;
            }
        } else {
            if snap {
                self.preamp_slew.reset(1.0);
                self.active_band_mask = 0;
            } else {
                self.preamp_slew.set_target(1.0);
            }
            for b in 0..EQ_BANDS {
                self.bands[b].set_target(BiquadCoeffs::unity(), snap);
            }
        }

        self.hp35_profile = cfg.hp35_low_shelf.min(3);
        self.recompute_hp35(snap);
        self.recompute_replaygain(snap);

        // Balance (-100..=100)
        let bal = cfg.balance_pct.clamp(-100, 100) as f32;
        let gl = if bal > 0.0 {
            (1.0 - bal * 0.01).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let gr = if bal < 0.0 {
            (1.0 + bal * 0.01).clamp(0.0, 1.0)
        } else {
            1.0
        };
        if snap {
            self.bal_l_slew.reset(gl);
            self.bal_r_slew.reset(gr);
        } else {
            self.bal_l_slew.set_target(gl);
            self.bal_r_slew.set_target(gr);
        }

        self.channels_idx = cfg.channels_idx.min(6);
        self.crossfeed.set_enabled(cfg.crossfeed_idx == 1);
        self.initialized = true;
    }

    fn recompute_hp35(&mut self, snap: bool) {
        let should_run =
            self.hp35_profile > 0 && self.hp35_jack_inserted && self.hp35_route_is_codec;
        if should_run && !self.hp35_active {
            self.hp35_biquad.clear_state();
        }
        self.hp35_active = should_run;
        let fs = self.sample_rate as f64;
        let coeffs = match (should_run, self.hp35_profile) {
            (true, 1) => BiquadCoeffs::rbj_low_shelf(fs, 90.0, 0.55, 2.5, -0.9),
            (true, 2) => BiquadCoeffs::rbj_low_shelf(fs, 95.0, 0.58, 4.0, -1.6),
            (true, 3..) => BiquadCoeffs::rbj_low_shelf(fs, 105.0, 0.60, 6.0, -2.6),
            _ => BiquadCoeffs::unity(),
        };
        self.hp35_biquad.set_target(coeffs, snap);
    }

    fn recompute_replaygain(&mut self, snap: bool) {
        let cfg = &self.cached_dsp;
        // UIPod DSP order: 0=Off, 1=Track, 2=Album, 3=Track (Shuffle)
        let (gain_opt, peak_opt) = match cfg.rg_type {
            1 => (
                self.track_rg.track_gain_db.or(self.track_rg.album_gain_db),
                self.track_rg.track_peak.or(self.track_rg.album_peak),
            ),
            2 => (
                self.track_rg.album_gain_db.or(self.track_rg.track_gain_db),
                self.track_rg.album_peak.or(self.track_rg.track_peak),
            ),
            3 => {
                if self.shuffle_active {
                    (
                        self.track_rg.track_gain_db.or(self.track_rg.album_gain_db),
                        self.track_rg.track_peak.or(self.track_rg.album_peak),
                    )
                } else {
                    (
                        self.track_rg.album_gain_db.or(self.track_rg.track_gain_db),
                        self.track_rg.album_peak.or(self.track_rg.track_peak),
                    )
                }
            }
            _ => (None, None),
        };

        let mut lin = if let Some(gdb) = gain_opt {
            let total_db = (gdb + (cfg.rg_preamp_db as f32)).clamp(-36.0, 24.0);
            10.0f32.powf(total_db / 20.0)
        } else {
            1.0
        };
        if cfg.rg_noclip {
            if let Some(pk) = peak_opt.filter(|&p| p > 1e-4) {
                lin = lin.min(1.0 / pk);
            }
        }
        if snap {
            self.rg_slew.reset(lin);
        } else {
            self.rg_slew.set_target(lin);
        }
    }

    #[inline]
    pub fn is_bit_exact_bypass(&self) -> bool {
        !self.eq_active
            && self.active_band_mask == 0
            && !self.hp35_active
            && (self.preamp_slew.current() - 1.0).abs() < 1e-6
            && self.preamp_slew.is_settled()
            && (self.rg_slew.current() - 1.0).abs() < 1e-6
            && self.rg_slew.is_settled()
            && (self.bal_l_slew.current() - 1.0).abs() < 1e-6
            && self.bal_l_slew.is_settled()
            && (self.bal_r_slew.current() - 1.0).abs() < 1e-6
            && self.bal_r_slew.is_settled()
            && self.channels_idx == 0
            && !self.crossfeed.enabled
    }

    pub fn process_in_place(&mut self, interleaved: &mut [f32]) {
        if self.is_bit_exact_bypass() {
            return;
        }
        let frames = interleaved.len() / 2;
        for i in 0..frames {
            let mut l = interleaved[i * 2];
            let mut r = interleaved[i * 2 + 1];

            // 1. ReplayGain + EQ Preamp
            let g_pre = self.rg_slew.next() * self.preamp_slew.next();
            l *= g_pre;
            r *= g_pre;

            // 2. Channel routing mode
            match self.channels_idx {
                1 => {
                    let m = 0.5 * (l + r);
                    l = m;
                    r = m;
                }
                3 => {
                    r = l;
                }
                4 => {
                    l = r;
                }
                5 => {
                    let v = 0.5 * (l - r);
                    l = v;
                    r = v;
                }
                6 => {
                    std::mem::swap(&mut l, &mut r);
                }
                _ => {}
            }

            // 3. Balance
            l *= self.bal_l_slew.next();
            r *= self.bal_r_slew.next();

            // 4. Meier Crossfeed
            (l, r) = self.crossfeed.step(l, r);

            // 5. 10-band Parametric EQ
            if self.active_band_mask != 0 {
                let mask = self.active_band_mask;
                for b in 0..EQ_BANDS {
                    if (mask & (1 << b)) != 0 {
                        (l, r) = self.bands[b].step(l, r);
                    }
                }
            }

            // 6. 3.5mm Headphone Warmth Low-Shelf
            if self.hp35_active {
                (l, r) = self.hp35_biquad.step(l, r);
            }

            interleaved[i * 2] = l;
            interleaved[i * 2 + 1] = r;
        }

        if !self.eq_active && self.preamp_slew.is_settled() {
            self.active_band_mask = 0;
        }
    }
}
