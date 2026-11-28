/***************************************************************************
 * UIPod PR 1.4: Slim Legacy Audio, DSP, Hardware Power & CedarX Video Bridge
 *
 * This header is the SINGLE boundary between pure-Rust (`uipod-host-sdl`)
 * and the surviving C audio/DSP/codec/hardware subsystem after decommissioning
 * Rockbox's legacy UI, menus, playlists, settings_list, skin_parser, fonts,
 * bitmaps, button queue, and language runtime.
 *
 * Every `uipod_legacy_*` (Rust -> C) and `uipod_rs_host_*` (C -> Rust)
 * C ABI symbol is documented and declared here.
 ****************************************************************************/
#ifndef UIPOD_LEGACY_AUDIO_BRIDGE_H
#define UIPOD_LEGACY_AUDIO_BRIDGE_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef ROCKBOX
#include "config.h"
#include "dsp_proc_settings.h"
#endif

#ifdef __cplusplus
extern "C" {
#endif

#ifndef _EQ_H
#define EQ_NUM_BANDS 10
struct eq_band_setting {
    int cutoff;
    int q;
    int gain;
};
#endif

#ifndef DSP_MISC_H
enum replaygain_types {
    REPLAYGAIN_TRACK = 0,
    REPLAYGAIN_ALBUM,
    REPLAYGAIN_SHUFFLE,
    REPLAYGAIN_OFF
};
struct replaygain_settings {
    bool noclip;
    int  type;
    int  preamp;
};
#endif

#ifndef COMPRESSOR_H
struct compressor_settings {
    int threshold;
    int makeup_gain;
    int ratio;
    int knee;
    int release_time;
    int attack_time;
};
#endif

/* ---- Chapter / Cuesheet POD (shared between `playback.c` and Rust chapter loader) ---- */
struct cue_track_info {
    char title[256];
    char performer[256];
    char songwriter[256];
    unsigned long offset; /* ms from start of audio file */
};

struct cuesheet {
    char path[512];
    char file[512];
    char title[256];
    char performer[256];
    char songwriter[256];
    int  track_count;
    int  curr_track_idx;
    struct cue_track_info *curr_track;
    struct cue_track_info tracks[128];
};

/* ---- Repeat / Single / Crossfade / Volume Constants used by `playback.c` & `pcmbuf.c` ---- */
enum {
    REPEAT_OFF = 0,
    REPEAT_ALL,
    REPEAT_ONE,
    REPEAT_SHUFFLE,
    REPEAT_AB
};

enum {
    SINGLE_MODE_OFF = 0,
    SINGLE_MODE_TRACK,
    SINGLE_MODE_ALBUM,
    SINGLE_MODE_ALBUM_ARTIST,
    SINGLE_MODE_ARTIST,
    SINGLE_MODE_COMPOSER,
    SINGLE_MODE_GROUPING,
    SINGLE_MODE_GENRE,
    SINGLE_MODE_FOLDER
};

enum {
    CROSSFADE_ENABLE_OFF = 0,
    CROSSFADE_ENABLE_AUTOSKIP,
    CROSSFADE_ENABLE_MANSKIP,
    CROSSFADE_ENABLE_SHUFFLE,
    CROSSFADE_ENABLE_SHUFFLE_OR_MANSKIP,
    CROSSFADE_ENABLE_ALWAYS
};

#ifndef UIPOD_VOLUME_ADJUST_MODE_DEFINED
#define UIPOD_VOLUME_ADJUST_MODE_DEFINED
enum volume_adjust_mode {
    VOLUME_ADJUST_DIRECT = 0,
    VOLUME_ADJUST_PERCEPTUAL
};
#endif

#define KEYCLICK_DURATION 3

/* ---- Audio-Only `global_settings` & `global_status` (owned by `uipod_legacy_audio_bridge.c`) ---- */
struct user_settings {
    int  volume;
    int  volume_limit;
    int  volume_adjust_mode;
    int  volume_adjust_norm_steps;
    int  balance;
    int  bass;
    int  treble;
    int  bass_cutoff;
    int  treble_cutoff;
    int  channel_config;
    int  stereo_width;
    int  crossfeed;
    int  crossfeed_direct_gain;
    int  crossfeed_cross_gain;
    int  crossfeed_hf_attenuation;
    int  crossfeed_hf_cutoff;
    bool eq_enabled;
    int  eq_precut;
    struct eq_band_setting eq_band_settings[EQ_NUM_BANDS];
    bool dithering_enabled;
    int  surround_enabled;
    int  surround_balance;
    int  surround_fx1;
    int  surround_fx2;
    bool surround_method2;
    int  surround_mix;
    int  pbe;
    int  pbe_precut;
    int  afr_enabled;
    struct compressor_settings compressor_settings;
    struct replaygain_settings replaygain_settings;

    /* Playback / Crossfade / DJ / Output */
    int  repeat_mode;
    bool playlist_shuffle;
    int  single_mode;
    bool cuesheet;
    int  resume_rewind;
    bool fade_on_stop;
    int  crossfade;
    int  crossfade_fade_in_delay;
    int  crossfade_fade_out_delay;
    int  crossfade_fade_in_duration;
    int  crossfade_fade_out_duration;
    int  crossfade_fade_out_mixmode;
    int  dj_crossfade_mode;     /* 0=Off, 1=Classic, 2=DjVinyl, 3=DjMasterTempo */
    int  dj_transition_len;     /* 0=Short, 1=Normal, 2=Club */
    int  dj_max_stretch;        /* 0=3%, 1=6%, 2=10%, 3=Wide */
    bool dj_keep_album_gapless;
    bool dj_quick_cut_next;

    /* Walkman Tape Mode & Studio Effects (`tape_deck_fx` + `dsp_set_texture_warp_speed`) */
    bool fx_enabled;
    bool tape_mode;
    int  tape_wow;
    int  tape_hiss;
    int  tape_crinkle;
    int  tape_saturation;
    int  tape_hf_rolloff;
    bool tape_stop_start;
    bool tape_ff_sound;
    bool fx_reverb;
    int  fx_reverb_size;
    int  fx_reverb_damp;
    int  fx_reverb_predelay;
    int  fx_reverb_width;
    int  fx_reverb_mix;
    bool fx_delay;
    int  fx_delay_time;
    int  fx_delay_feedback;
    int  fx_delay_tone;
    bool fx_delay_pingpong;
    int  fx_delay_mix;
    bool fx_chorus;
    int  fx_chorus_rate;
    int  fx_chorus_depth;
    int  fx_chorus_mix;
    bool fx_flanger;
    int  fx_flanger_rate;
    int  fx_flanger_depth;
    int  fx_flanger_feedback;
    int  fx_flanger_mix;
    int  fx_speed;              /* permille: 1000 = 1.0x (62..1500) */

    /* Hardware / Click / Lang hint */
    bool direct_dac_hw0;
    int  hp35_low_shelf;        /* 0=Off, 1=Subtle, 2=Warm, 3=Deep */
    bool menu_click;
    int  keyclick;
    bool keyclick_repeats;
    int  beep;
    unsigned char lang_file[32];
};

struct system_status {
    int      volume;
    int      last_volume_change;
    int      resume_index;
    uint32_t resume_crc32;
    uint32_t resume_elapsed;
    uint32_t resume_offset;
};

extern struct user_settings global_settings;
extern struct system_status global_status;

void sound_settings_apply(void);

/* ---- DSP / Sound Configuration (`uipod_legacy_audio_apply_dsp`) ---- */
struct uipod_legacy_dsp_params {
    int32_t volume_ddb;
    int32_t volume_limit_ddb;
    int32_t balance_pct;
    int32_t channels_idx;
    int32_t crossfeed_idx;
    bool    eq_enabled;
    int32_t eq_precut_tenths_db;
    int32_t eq_cutoff_hz[EQ_NUM_BANDS];
    int32_t eq_q_tenths[EQ_NUM_BANDS];
    int32_t eq_gain_tenths_db[EQ_NUM_BANDS];
    int32_t rg_type;
    bool    rg_noclip;
    int32_t rg_preamp_tenths_db;
    int32_t crossfade_mode;     /* 0=Off, 1=Classic, 2=DjVinyl, 3=DjMasterTempo */
    int32_t crossfade_in_sec;
    int32_t crossfade_out_sec;
    int32_t dj_transition_len;
    int32_t dj_max_stretch;
    bool    dj_keep_gapless;
    bool    dj_quick_cut;
    int32_t repeat_mode;
    bool    shuffle_enabled;
    bool    cuesheet_enabled;
    bool    direct_dac_hw0;
    int32_t hp35_low_shelf;
    int32_t menu_click_mode;
    bool    tape_enabled;
    int32_t tape_wow;
    int32_t tape_hiss;
    int32_t tape_crinkle;
    int32_t tape_sat;
    int32_t tape_hf_rolloff;
    bool    tape_stop_start;
    bool    tape_ff_sound;
    bool    reverb_enabled;
    int32_t reverb_size;
    int32_t reverb_damp;
    int32_t reverb_predelay_ms;
    int32_t reverb_width;
    int32_t reverb_mix;
    bool    delay_enabled;
    int32_t delay_time_ms;
    int32_t delay_feedback;
    int32_t delay_tone;
    bool    delay_pingpong;
    int32_t delay_mix;
    bool    chorus_enabled;
    int32_t chorus_rate;
    int32_t chorus_depth;
    int32_t chorus_mix;
    bool    flanger_enabled;
    int32_t flanger_rate;
    int32_t flanger_depth;
    int32_t flanger_feedback;
    int32_t flanger_mix;
    int32_t speed_pct;          /* permille (1000 = 1.0x, matching fx_speed 62..1500; <=0 -> 1000) */
    bool    is_ukrainian;
};

struct uipod_legacy_track_status {
    uint32_t status_flags;      /* 0=stopped, 1=playing, 3=paused */
    uint32_t elapsed_ms;
    uint32_t length_ms;
    uint32_t sample_rate_hz;
    uint32_t bitrate_kbps;
    int32_t  codec_id;
    uint32_t seek_gen;
    uint8_t  dj_active;
    uint8_t  dj_mix_kind;
    uint8_t  dj_bass_swap_flash;
    uint8_t  _pad_dj;
    float    dj_progress;
    float    dj_bpm_a;
    float    dj_bpm_b;
    char     path[512];
    char     title[256];
    char     artist[256];
    char     album[256];
    char     codec_name[32];
};

/* ============================================================================
 * Rust -> C Lifecycle, Cooperative Coroutine Pump & Transport API
 * ============================================================================ */

/* Boot C audio/DSP/codec/hardware coroutines (`system_init`, `core_allocator_init`,
 * `kernel_init`, `pcm_init`, `dsp_init`, `storage_init`, `powermgmt_init`,
 * `uipod_midi_init`, `audio_init`, `uipod_track_intel_init`). Does NOT open an
 * SDL window or spawn `sdl_event_thread`. */
void uipod_legacy_audio_init(int argc, char **argv);

/* Cleanly stop audio playback, close ALSA/SDL audio sink, and shut down kernel. */
void uipod_legacy_audio_shutdown(void);

/* Yield cooperatively into `audio`, `codec`, and `buffering` coroutines up to
 * `budget_us` microseconds so `pcmbuf` stays topped up without `sleep()`. */
void uipod_legacy_audio_pump(uint32_t budget_us);

/* Start playing the current Rust queue entry from `start_elapsed_ms`. */
bool uipod_legacy_audio_play_current(uint32_t start_elapsed_ms);
void uipod_legacy_audio_pause(void);
void uipod_legacy_audio_resume(void);
void uipod_legacy_audio_stop(void);
void uipod_legacy_audio_next(void);
void uipod_legacy_audio_prev(void);
void uipod_legacy_audio_seek_ms(uint32_t target_ms);
void uipod_legacy_audio_invalidate_lookahead(void);
void uipod_legacy_audio_set_ff_rewind_motor(bool active);
void uipod_legacy_audio_set_ff_rewind_dir(int dir); /* +1=FF, -1=RW, 0=normal */
void uipod_legacy_audio_trigger_click(void);
bool uipod_legacy_audio_is_manual_skip(void);

/* Query `audio_status()` bitflags (`AUDIO_STATUS_PLAY=1`, `AUDIO_STATUS_PAUSE=2`). */
uint32_t uipod_legacy_audio_status(void);

/* Snapshot current playing/paused track metadata, DJ-adjusted playhead, and codec info. */
bool     uipod_legacy_audio_get_track_status(struct uipod_legacy_track_status *out);

/* Read stereo S16LE PCM frames for GPU visualizers (`ahead_ms == 0` reads the
 * delay-compensated hardware speaker tap `pcm_viz_read_synced`; `ahead_ms > 0`
 * peeks ahead in `pcmbuf`). */
size_t   uipod_legacy_audio_read_viz_pcm(uint32_t ahead_ms, int16_t *out_stereo, size_t max_frames);

/* Apply full DSP, 10-band EQ, ReplayGain, Crossfade/DJ, Walkman Tape/Studio FX,
 * Direct DAC `hw:0,0`, 3.5mm warmth shelf, and Click Wheel settings. */
void uipod_legacy_audio_apply_dsp(const struct uipod_legacy_dsp_params *params);
void uipod_legacy_audio_set_volume_ddb(int32_t ddb);
void uipod_legacy_audio_set_background_mode(bool headless);
void uipod_legacy_audio_adjust_bg_trim_ddb(int32_t delta_ddb);
int32_t uipod_legacy_audio_get_sink_kind(void); /* 0=Speaker/3.5mm, 1=BT, 2=USB-C */
void uipod_legacy_audio_set_hp35_jack(bool inserted);
void uipod_legacy_audio_notify_nextui_settings_changed(void);

/* MIDI SoundFont loader (`uipod_midi.c` -> `uipod-codecs`). */
bool uipod_legacy_midi_set_soundfont(const char *sf2_path);

/* Hardware Power, Backlight & Display Blanking (`backlight-target.c` / `power-target.c`). */
void uipod_legacy_hw_set_brightness(int step_1_to_17);
void uipod_legacy_hw_backlight_on(void);
void uipod_legacy_hw_backlight_off(void);
void uipod_legacy_hw_complete_wake(void);
bool uipod_legacy_hw_take_woke_flag(void);
bool uipod_legacy_hw_is_panel_dark(void);

int  uipod_legacy_hw_battery_percent(void);
bool uipod_legacy_hw_is_charging(void);
bool uipod_legacy_hw_usb_host_connected(void);
int  uipod_legacy_hw_cpu_get_khz(void);
void uipod_legacy_hw_cpu_set_khz(int khz);
void uipod_legacy_hw_cpu_hold_dynamic(bool hold);
bool uipod_legacy_hw_charge_limit_hidden(void);
int  uipod_legacy_hw_charge_limit_get(void);
void uipod_legacy_hw_charge_limit_cycle(int dir);
void uipod_legacy_hw_deep_sleep(void);
void uipod_legacy_hw_safe_poweroff(void);

/* Hardware Video (`video-target.c` + `video-audio.c`: CedarX `tplayer` / Android `MediaPlayer`). */
bool uipod_legacy_video_probe(const char *path, void *out_retrohh_video_info);
bool uipod_legacy_video_start(const char *path_or_url, int start_ms);
void uipod_legacy_video_stop(void);
bool uipod_legacy_video_running(void);
bool uipod_legacy_video_status(int *pos_ms, int *dur_ms, bool *playing);
void uipod_legacy_video_pause(bool paused);
void uipod_legacy_video_seek(int pos_ms);
void uipod_legacy_video_set_aspect(const void *info, int aspect);
bool uipod_legacy_video_set_audio_track(int track_ordinal);
bool uipod_legacy_video_extract_srt(const char *video_path, int sub_ordinal, const void *info, char *out_srt, size_t cap);
bool uipod_legacy_video_get_overlay(int *out_overlay_rows);

/* ============================================================================
 * C -> Rust Queue, Metadata, Chapters, Streaming, Library & Event Callbacks
 * (Implemented by `uipod-host-sdl` / `uipod-ffi`)
 * ============================================================================ */

/* Playback Queue & Resume Sync (replaces Rockbox `playlist.c`) */
bool   uipod_rs_host_queue_check(int steps);
bool   uipod_rs_host_queue_peek(int steps, char *out_uri, size_t cap);
int    uipod_rs_host_queue_advance(int steps);
void   uipod_rs_host_queue_skip_broken(int steps);
int    uipod_rs_host_queue_index(void);
int    uipod_rs_host_queue_len(void);
bool   uipod_rs_host_queue_at(int index, char *out_uri, size_t cap);
void   uipod_rs_host_on_resume_update(const char *uri, uint32_t elapsed_ms, uint32_t length_ms);

/* Navidrome (`uipod-nd://`) & Jellyfin (`uipod-jf://`) Remote Streaming */
bool   uipod_rs_host_is_remote_uri(const char *uri);
bool   uipod_rs_host_fill_remote_metadata(const char *uri,
                                          char *title, size_t title_cap,
                                          char *artist, size_t artist_cap,
                                          char *album, size_t album_cap,
                                          uint32_t *length_ms,
                                          uint32_t *bitrate_kbps,
                                          uint32_t *freq_hz);
int    uipod_rs_host_prepare_remote_uri(const char *uri, char *local_out, size_t local_cap);
bool   uipod_rs_host_allow_peek_offset(int steps);
bool   uipod_rs_host_take_prefetch_done(void);

/* Scrobbling (Last.fm / ListenBrainz) & Chapter Parsing (`.cue` / `.m4b`) */
void   uipod_rs_host_on_track_change(const char *uri, const char *title, const char *artist,
                                     const char *album, uint32_t length_ms);
void   uipod_rs_host_on_track_finish(const char *uri, const char *title, const char *artist,
                                     const char *album, uint32_t elapsed_ms, uint32_t length_ms);
bool   uipod_rs_host_load_chapters(const char *audio_path,
                                   const char *embedded_cue_text, size_t embedded_cue_len,
                                   struct cuesheet *out_cue);

/* Library Music Enumeration & Single-Track Launch (`uipod_dj.c` Manual Dual-Deck DJ) */
int    uipod_rs_host_library_music_count(void);
bool   uipod_rs_host_library_music_at(int index,
                                      char *path_out, size_t path_cap,
                                      char *artist_out, size_t artist_cap,
                                      char *title_out, size_t title_cap,
                                      uint32_t *duration_ms_out);
bool   uipod_rs_host_play_single_at_ms(const char *path, uint32_t seek_ms);

/* HUD Progress Modal (`uipod_track_intel.c` background library analysis) */
uint32_t uipod_rs_host_hud_progress_begin(const char *title, const char *detail, float progress);
void     uipod_rs_host_hud_progress_update(uint32_t handle, const char *title, const char *detail, float progress);
void     uipod_rs_host_hud_progress_end(uint32_t handle);

/* Window, Input, Audio Hardware Events & Toast Notifications */
bool   uipod_rs_host_is_headless(void);
void   uipod_rs_host_get_drawable_size(int *out_w, int *out_h);
void   uipod_rs_host_get_analog_sticks(int *lx, int *ly, int *rx, int *ry);
void   uipod_rs_host_set_analog_dpad_suppressed(bool suppressed);
void   uipod_rs_host_on_sink_disconnected(void);
void   uipod_rs_host_on_android_volume_ddb(int32_t ddb);
void   uipod_rs_host_android_pump_events(void);
void   uipod_rs_host_toast(const char *msg);

#ifdef ROCKBOX
/* ---- Internal C Shims for Surviving `apps/` & `firmware/` Callers ---- */
struct mp3entry;
struct playlist_info;

struct playlist_track_info {
    char filename[512];
    int  attr;
    int  index;
    int  display_index;
};

bool        playlist_check(int steps);
const char *playlist_peek(int steps, char *buf, size_t buf_size);
int         playlist_next(int steps);
bool        playlist_next_dir(int direction);
void        playlist_skip_entry(struct playlist_info *playlist, int steps);
int         playlist_get_display_index(void);
int         playlist_amount(void);
int         playlist_get_track_info(struct playlist_info *playlist, int index,
                                    struct playlist_track_info *info);
int         playlist_update_resume_info(const struct mp3entry *id3);

bool     uipod_legacy_fill_remote_id3(const char *uri, struct mp3entry *id3);
void     uipod_legacy_enrich_remote_id3(struct mp3entry *id3);

void     lcd_set_panel_dark(bool dark);
bool     sdl_window_is_headless(void);
void     backlight_notify_hw_woke(void);
void          sdl_gl_set_video_through(bool on, int overlay_rows);
unsigned long sdl_get_ms(void);
#endif /* ROCKBOX */

#ifdef __cplusplus
}
#endif

#endif /* UIPOD_LEGACY_AUDIO_BRIDGE_H */
