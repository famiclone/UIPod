/***************************************************************************
 * UIPod: C FFI declarations for `crates/uipod-track-intel` (`libuipod_ffi.a`).
 ****************************************************************************/
#ifndef UIPOD_RS_TRACK_INTEL_H
#define UIPOD_RS_TRACK_INTEL_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* ---- Plain C ABI Telemetry & Manual DJ Structs (`ABI v11`) ---- */
enum uipod_dj_track_source
{
    UIPOD_DJ_SRC_QUEUE      = 0,
    UIPOD_DJ_SRC_FAVOURITES = 1,
    UIPOD_DJ_SRC_LIBRARY    = 2,
};

struct UIPodPluginChannelState
{
    uint8_t active;
    uint8_t muted;
    uint8_t onset_trigger;
    uint8_t duty_or_mode;
    float   volume;
    float   freq_hz;
};

struct UIPodPluginApuTelemetry
{
    uint8_t                        has_apu_telemetry;
    uint8_t                        channel_count;
    uint8_t                        chip_flags;
    uint8_t                        reserved;
    uint16_t                       mute_mask;
    uint16_t                       pad;
    struct UIPodPluginChannelState channels[8];
};

struct UIPodPluginTrackAnalysis
{
    uint64_t key_hash;
    uint32_t record_crc32;
    uint16_t subtrack_index;
    uint8_t  channels;
    uint8_t  analysis_flags;
    uint32_t duration_ms;
    uint32_t sample_rate;
    float    bpm;
    float    bpm_confidence;
    uint32_t first_beat_offset_ms;
    float    tag_tbpm;
    float    tonal_balance[5];
    float    avg_rms;
    float    crest_factor;
    float    kick_baseline;
    float    snare_baseline;
    uint8_t  title[64];
    uint8_t  artist[56];
    uint8_t  album[40];
    uint8_t  genre[20];
    uint8_t  energy_contour[256];
};

struct UIPodPluginLiveTelemetry
{
    uint64_t                       track_key_hash;
    uint64_t                       beat_index;
    uint32_t                       seq_generation;
    uint8_t                        status;
    uint8_t                        has_analysis;
    uint8_t                        bar_beat;
    uint8_t                        beat_flags;
    uint32_t                       playhead_ms;
    uint32_t                       duration_ms;
    uint32_t                       sample_rate;
    float                          output_latency_ms;
    float                          bpm;
    float                          bpm_confidence;
    float                          beat_phase;
    float                          bar_phase;
    float                          kick_impulse;
    float                          snare_impulse;
    float                          structural_energy;
    float                          vu_l;
    float                          vu_r;
    float                          vu_peak_l;
    float                          vu_peak_r;
    float                          bands_5[5];
    uint8_t                        spectrum_64[64];
    uint8_t                        spectrum_peak_64[64];
    int8_t                         waveform_256[256];
    uint8_t                        beat_substeps_16[16];
    struct UIPodPluginApuTelemetry apu;
};

struct UIPodDjDeckTelemetry
{
    uint8_t  loaded;
    uint8_t  playing;
    uint8_t  loop_beats;
    uint8_t  sync_locked;
    uint32_t elapsed_ms;
    uint32_t remaining_ms;
    uint32_t duration_ms;
    uint32_t cue_ms;
    float    native_bpm;
    float    effective_bpm;
    float    beat_phase;
    float    bar_phase;
    float    filter_val;
    uint8_t  bars_peak_24[24];
    uint8_t  bars_kick_24[24];
    uint8_t  title[96];
    uint8_t  artist[80];
};

struct UIPodDjTelemetry
{
    uint32_t                    seq_generation;
    uint8_t                     session_active;
    uint8_t                     bass_swap_enabled;
    uint8_t                     tempo_mode;
    uint8_t                     reserved;
    float                       crossfader;
    int16_t                     analog_lx;
    int16_t                     analog_ly;
    int16_t                     analog_rx;
    int16_t                     analog_ry;
    struct UIPodDjDeckTelemetry decks[2];
};

typedef size_t (*uipod_intel_pcm_fallback_fn)(int16_t *out_stereo,
                                              size_t max_frames,
                                              uint32_t *out_sr);

void uipod_rs_intel_init(const char *db_path,
                         uipod_intel_pcm_fallback_fn pcm_fallback);

uint64_t uipod_rs_intel_compute_key(const char *raw_path,
                                    uint64_t file_size,
                                    int64_t mtime_sec,
                                    int32_t cue_subtrack,
                                    uint32_t duration_ms);

int32_t uipod_rs_intel_on_track_change(const char *raw_path,
                                       uint64_t file_size,
                                       int64_t mtime_sec,
                                       int32_t cue_subtrack,
                                       uint32_t slice_start_ms,
                                       uint32_t duration_ms,
                                       uint32_t sample_rate,
                                       const char *title,
                                       const char *artist,
                                       const char *album,
                                       const char *genre);

void uipod_rs_intel_prefetch_track(const char *raw_path,
                                   uint64_t file_size,
                                   int64_t mtime_sec,
                                   int32_t cue_subtrack,
                                   uint32_t slice_start_ms,
                                   uint32_t duration_ms,
                                   uint32_t sample_rate,
                                   const char *title,
                                   const char *artist,
                                   const char *album,
                                   const char *genre);

int32_t uipod_rs_intel_is_ready(uint64_t key_hash);

int32_t uipod_rs_intel_ensure_current(const char *raw_path,
                                      uint64_t file_size,
                                      int64_t mtime_sec,
                                      int32_t cue_subtrack,
                                      uint32_t slice_start_ms,
                                      uint32_t duration_ms,
                                      uint32_t sample_rate,
                                      const char *title,
                                      const char *artist,
                                      const char *album,
                                      const char *genre,
                                      uint32_t timeout_ms);

void uipod_rs_intel_clear_active(void);

int32_t uipod_rs_intel_lookup_tempo(uint64_t key_hash,
                                    float *out_bpm,
                                    float *out_conf,
                                    uint32_t *out_first_beat_ms);

void uipod_rs_intel_audio_tap_push(const int16_t *stereo_s16,
                                   size_t frames,
                                   uint32_t sample_rate,
                                   uint32_t output_delay_us,
                                   uint64_t now_ms);

void uipod_rs_intel_step_live(uint8_t status,
                              uint64_t track_key_hash,
                              uint32_t playhead_ms,
                              uint32_t duration_ms,
                              float output_latency_ms,
                              uint64_t now_ms);

bool uipod_rs_intel_get_active_analysis(struct UIPodPluginTrackAnalysis *out);
bool uipod_rs_intel_get_live_telemetry(struct UIPodPluginLiveTelemetry *out);

void uipod_rs_dj_set_intel_hints(float bpm_a,
                                 float conf_a,
                                 int32_t first_beat_a_ms,
                                 float bpm_b,
                                 float conf_b,
                                 int32_t first_beat_b_ms);

/* Manual Dual-Deck DJ Engine (`ABI v11+`, `DJ Mixer` Plugin) */
int32_t  uipod_rs_manual_dj_is_active(void);
uint32_t uipod_rs_manual_dj_sample_rate(void);
int32_t  uipod_rs_manual_dj_session_begin(uint32_t sample_rate);
void     uipod_rs_manual_dj_sync_playhead_ms(uint8_t deck, uint32_t playhead_ms);
void     uipod_rs_manual_dj_session_activate(bool active);
void     uipod_rs_manual_dj_register_opus(int (*get_size_fn)(int channels),
                                          int (*init_fn)(void *st, int32_t fs, int channels),
                                          int (*decode_fn)(void *st,
                                                           const uint8_t *data,
                                                           int32_t len,
                                                           int16_t *pcm,
                                                           int frame_size,
                                                           int decode_fec));
void    uipod_rs_manual_dj_session_end(uint8_t *out_dom_deck,
                                       char *out_path,
                                       size_t path_cap,
                                       uint32_t *out_elapsed_ms,
                                       uint8_t *out_playing);
bool    uipod_rs_manual_dj_load_deck(uint8_t deck,
                                     const char *path,
                                     const char *title,
                                     const char *artist,
                                     uint32_t duration_ms,
                                     uint32_t start_ms,
                                     bool start_paused,
                                     uint64_t intel_key_hash,
                                     const int16_t *seeded_pcm,
                                     size_t seeded_frames);
void    uipod_rs_manual_dj_set_playing(uint8_t deck, bool playing, bool quantize);
void    uipod_rs_manual_dj_cue(uint8_t deck, uint8_t cue_action);
void    uipod_rs_manual_dj_seek_beats(uint8_t deck, int32_t delta_beats);
void    uipod_rs_manual_dj_set_crossfader(float position, bool bass_swap_enabled);
void    uipod_rs_manual_dj_set_tempo(uint8_t deck,
                                     float target_bpm_ratio,
                                     uint8_t tempo_mode,
                                     float momentary_bend);
void    uipod_rs_manual_dj_set_sync(uint8_t deck, bool enabled);
void    uipod_rs_manual_dj_set_loop(uint8_t deck, uint8_t loop_beats);
void    uipod_rs_manual_dj_set_filter(uint8_t deck, float filter_value);
size_t  uipod_rs_manual_dj_render_s16(int16_t *out_stereo_s16,
                                      size_t frames,
                                      uint32_t sample_rate);
bool    uipod_rs_manual_dj_get_telemetry(struct UIPodDjTelemetry *out,
                                         int16_t analog_lx,
                                         int16_t analog_ly,
                                         int16_t analog_rx,
                                         int16_t analog_ry);

#ifdef __cplusplus
}
#endif

#endif /* UIPOD_RS_TRACK_INTEL_H */
