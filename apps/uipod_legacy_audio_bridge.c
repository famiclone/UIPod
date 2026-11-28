/***************************************************************************
 * UIPod PR 1.4: Slim Legacy Audio, DSP, Hardware Power & CedarX Video Bridge
 *
 * Replaces `apps/main.c`, `apps/settings.c`, `apps/settings_list.c`,
 * `apps/status.c`, `apps/playlist.c`, `apps/cuesheet.c`, and `apps/uipod_m4b.c`
 * with a minimal headless C audio/DSP/hardware runtime driven by pure-Rust
 * (`uipod-host-sdl`).
 ****************************************************************************/
#include "uipod_legacy_audio_bridge.h"

#include <SDL.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#include "kernel.h"
#include "kernel/kernel-internal.h"
#include "abrepeat.h"
#include "audio.h"
#include "audio_thread.h"
#include "audiohw.h"
#include "backlight-target.h"
#include "buffering.h"
#include "codecs.h"
#include "core_alloc.h"
#include "dsp_core.h"
#include "filesystem-app.h"
#include "metadata.h"
#include "misc.h"
#include "pathfuncs.h"
#include "pcm.h"
#include "pcmbuf.h"
#include "playback.h"
#include "power-target.h"
#include "power.h"
#include "powermgmt.h"
#include "sound.h"
#include "storage.h"
#include "string-extra.h"
#include "system.h"
#include "tape_deck_fx.h"
#include "trimpod_alsa.h"
#include "uipod_dj.h"
#include "uipod_midi.h"
#include "uipod_rs_codecs.h"
#include "uipod_rs_net.h"
#include "uipod_track_intel.h"
#include "rbunicode.h"
#include "video-target.h"

/*PCM sink visualizer & direct DAC hooks (`pcm-alsa.c` and `pcm-sdl-android.c`) */
extern unsigned pcm_viz_read_synced(int16_t *out, unsigned max_frames, unsigned *sample_rate_out);
extern unsigned pcm_viz_latest(int16_t *out, unsigned max_frames);
extern void     pcm_alsa_set_direct_hw(bool enabled);
extern unsigned int pcm_alsa_output_delay_us(void);
extern bool     audio_is_codec_seeking(void);

struct user_settings global_settings;
struct system_status global_status;

static bool         s_initialized        = false;
static volatile int s_panel_dark         = 0;
static volatile int s_hw_woke            = 0;
static volatile int s_video_through      = 0;
static volatile int s_video_overlay_rows = 0;
static bool         s_cpu_dynamic_held   = false;

/* Default 10-band Graphic EQ cutoffs & Q values (matching `settings_list.c`). */
static const int k_default_eq_cutoffs[EQ_NUM_BANDS] = {
    32, 64, 125, 250, 500, 1000, 2000, 4000, 8000, 16000
};
static const int k_default_eq_q[EQ_NUM_BANDS] = {
    7, 10, 10, 10, 10, 10, 10, 10, 10, 7
};

static void init_default_audio_settings(void)
{
    memset(&global_settings, 0, sizeof(global_settings));
    memset(&global_status, 0, sizeof(global_status));

    int max_vol = sound_max(SOUND_VOLUME);
    global_settings.volume                   = 0;
    global_settings.volume_limit             = max_vol;
    global_settings.volume_adjust_mode       = VOLUME_ADJUST_PERCEPTUAL;
    global_settings.volume_adjust_norm_steps = 40;
    global_settings.balance                  = 0;
    global_settings.bass                     = 0;
    global_settings.treble                   = 0;
    global_settings.bass_cutoff              = 1;
    global_settings.treble_cutoff            = 1;
    global_settings.channel_config           = 0;
    global_settings.stereo_width             = 100;
    global_settings.crossfeed                = CROSSFEED_TYPE_NONE;
    global_settings.crossfeed_direct_gain    = -15;
    global_settings.crossfeed_cross_gain     = -60;
    global_settings.crossfeed_hf_attenuation = -160;
    global_settings.crossfeed_hf_cutoff      = 700;

    global_settings.eq_enabled = false;
    global_settings.eq_precut  = 0;
    for (int i = 0; i < EQ_NUM_BANDS; i++)
    {
        global_settings.eq_band_settings[i].cutoff = k_default_eq_cutoffs[i];
        global_settings.eq_band_settings[i].q      = k_default_eq_q[i];
        global_settings.eq_band_settings[i].gain   = 0;
    }

    global_settings.dithering_enabled = false;
    global_settings.surround_enabled  = 0;
    global_settings.surround_balance  = 35;
    global_settings.surround_fx1      = 3400;
    global_settings.surround_fx2      = 320;
    global_settings.surround_method2  = false;
    global_settings.surround_mix      = 50;
    global_settings.pbe               = 0;
    global_settings.pbe_precut        = 0;
    global_settings.afr_enabled       = 0;

    global_settings.compressor_settings.threshold    = 0;
    global_settings.compressor_settings.makeup_gain  = 1;
    global_settings.compressor_settings.ratio        = 1;
    global_settings.compressor_settings.knee         = 0;
    global_settings.compressor_settings.release_time = 500;
    global_settings.compressor_settings.attack_time  = 5;

    global_settings.replaygain_settings.noclip = false;
    global_settings.replaygain_settings.type   = REPLAYGAIN_OFF;
    global_settings.replaygain_settings.preamp = 0;

    global_settings.repeat_mode                = REPEAT_OFF;
    global_settings.playlist_shuffle           = false;
    global_settings.single_mode                = SINGLE_MODE_OFF;
    global_settings.cuesheet                   = true;
    global_settings.resume_rewind              = 0;
    global_settings.fade_on_stop               = true;
    global_settings.crossfade                  = CROSSFADE_ENABLE_OFF;
    global_settings.crossfade_fade_in_delay    = 0;
    global_settings.crossfade_fade_out_delay   = 0;
    global_settings.crossfade_fade_in_duration = 2;
    global_settings.crossfade_fade_out_duration= 4;
    global_settings.crossfade_fade_out_mixmode = 0;
    global_settings.dj_crossfade_mode          = 0;
    global_settings.dj_transition_len          = 1;
    global_settings.dj_max_stretch             = 1;
    global_settings.dj_keep_album_gapless      = true;
    global_settings.dj_quick_cut_next          = true;

    global_settings.fx_enabled         = true;
    global_settings.tape_mode          = false;
    global_settings.tape_wow           = 35;
    global_settings.tape_hiss          = 20;
    global_settings.tape_crinkle       = 15;
    global_settings.tape_saturation    = 45;
    global_settings.tape_hf_rolloff    = 30;
    global_settings.tape_stop_start    = true;
    global_settings.tape_ff_sound      = true;
    global_settings.fx_reverb          = false;
    global_settings.fx_reverb_size     = 55;
    global_settings.fx_reverb_damp     = 45;
    global_settings.fx_reverb_predelay = 15;
    global_settings.fx_reverb_width    = 85;
    global_settings.fx_reverb_mix      = 25;
    global_settings.fx_delay           = false;
    global_settings.fx_delay_time      = 320;
    global_settings.fx_delay_feedback  = 35;
    global_settings.fx_delay_tone      = 50;
    global_settings.fx_delay_pingpong  = true;
    global_settings.fx_delay_mix       = 20;
    global_settings.fx_chorus          = false;
    global_settings.fx_chorus_rate     = 35;
    global_settings.fx_chorus_depth    = 40;
    global_settings.fx_chorus_mix      = 30;
    global_settings.fx_flanger         = false;
    global_settings.fx_flanger_rate    = 25;
    global_settings.fx_flanger_depth   = 55;
    global_settings.fx_flanger_feedback= 45;
    global_settings.fx_flanger_mix     = 35;
    global_settings.fx_speed           = 1000;

    global_settings.direct_dac_hw0   = true;
    global_settings.hp35_low_shelf   = 2;
    global_settings.menu_click       = true;
    global_settings.keyclick         = 0;
    global_settings.keyclick_repeats = false;
    global_settings.beep             = 0;

    global_status.volume       = 0;
    global_status.resume_index = -1;
}

static void apply_eq_sink(void)
{
    int cutoff[EQ_NUM_BANDS];
    int q[EQ_NUM_BANDS];
    int gain[EQ_NUM_BANDS];

    for (int i = 0; i < EQ_NUM_BANDS; i++)
    {
        cutoff[i] = global_settings.eq_band_settings[i].cutoff;
        q[i]      = global_settings.eq_band_settings[i].q;
        gain[i]   = global_settings.eq_band_settings[i].gain;
    }

    /* 10-band EQ runs at the zero-lag hardware sink (`tape_deck_fx`), keeping
     * Rockbox's pre-pcmbuf DSP EQ disabled so live adjustments take effect in ~20ms. */
    dsp_eq_enable(false);
    dsp_set_eq_precut(0);
    tape_deck_fx_set_eq(global_settings.eq_enabled,
                        global_settings.eq_precut,
                        cutoff, q, gain);
}

static void apply_tape_and_studio_fx(void)
{
    bool fx_on = global_settings.fx_enabled;
    struct tape_deck_params p;
    memset(&p, 0, sizeof(p));

    p.master_enabled       = fx_on;
    p.enabled              = global_settings.tape_mode;
    p.wow_pct              = global_settings.tape_wow;
    p.hiss_pct             = global_settings.tape_hiss;
    p.crinkle_pct          = global_settings.tape_crinkle;
    p.sat_pct              = global_settings.tape_saturation;
    p.tone_pct             = global_settings.tape_hf_rolloff;
    p.pause_fx             = global_settings.tape_stop_start;
    p.ff_sound             = global_settings.tape_ff_sound;

    p.reverb_on            = global_settings.fx_reverb;
    p.reverb_size_pct      = global_settings.fx_reverb_size;
    p.reverb_damp_pct      = global_settings.fx_reverb_damp;
    p.reverb_predelay_ms   = global_settings.fx_reverb_predelay;
    p.reverb_width_pct     = global_settings.fx_reverb_width;
    p.reverb_mix_pct       = global_settings.fx_reverb_mix;

    p.delay_on             = global_settings.fx_delay;
    p.delay_time_ms        = global_settings.fx_delay_time;
    p.delay_feedback_pct   = global_settings.fx_delay_feedback;
    p.delay_tone_pct       = global_settings.fx_delay_tone;
    p.delay_pingpong       = global_settings.fx_delay_pingpong;
    p.delay_mix_pct        = global_settings.fx_delay_mix;

    p.chorus_on            = global_settings.fx_chorus;
    p.chorus_rate_pct      = global_settings.fx_chorus_rate;
    p.chorus_depth_pct     = global_settings.fx_chorus_depth;
    p.chorus_mix_pct       = global_settings.fx_chorus_mix;

    p.flanger_on           = global_settings.fx_flanger;
    p.flanger_rate_pct     = global_settings.fx_flanger_rate;
    p.flanger_depth_pct    = global_settings.fx_flanger_depth;
    p.flanger_feedback_pct = global_settings.fx_flanger_feedback;
    p.flanger_mix_pct      = global_settings.fx_flanger_mix;

    int speed_permille = fx_on ? global_settings.fx_speed : 1000;
    dsp_set_texture_warp_speed(speed_permille);
    tape_deck_fx_set_params(&p);
}

void sound_settings_apply(void)
{
    sound_set(SOUND_BALANCE, global_settings.balance);
    sound_set(SOUND_VOLUME, global_status.volume);
    sound_set(SOUND_CHANNELS, global_settings.channel_config);
    sound_set(SOUND_STEREO_WIDTH, global_settings.stereo_width);

    apply_eq_sink();
    replaygain_update();

    dsp_set_crossfeed_type(global_settings.crossfeed);
    dsp_set_crossfeed_direct_gain(global_settings.crossfeed_direct_gain);
    dsp_set_crossfeed_cross_params(global_settings.crossfeed_cross_gain,
                                   global_settings.crossfeed_hf_attenuation,
                                   global_settings.crossfeed_hf_cutoff);

    dsp_dither_enable(global_settings.dithering_enabled);

    dsp_surround_set_balance(global_settings.surround_balance);
    dsp_surround_set_cutoff(global_settings.surround_fx1, global_settings.surround_fx2);
    dsp_surround_mix(global_settings.surround_mix);
    dsp_surround_enable(global_settings.surround_enabled);

    dsp_afr_enable(global_settings.afr_enabled);
    dsp_pbe_precut(global_settings.pbe_precut);
    dsp_pbe_enable(global_settings.pbe);

    dsp_set_compressor(&global_settings.compressor_settings);
    apply_tape_and_studio_fx();
}

/* ============================================================================
 * Lifecycle & Cooperative Coroutine Pump
 * ============================================================================ */

static uint64_t monotonic_ns(void)
{
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts) == 0)
        return (uint64_t)ts.tv_sec * 1000000000ULL + (uint64_t)ts.tv_nsec;
    return (uint64_t)SDL_GetTicks() * 1000000ULL;
}

static bool has_other_runnable_coroutine(void)
{
#ifndef HAVE_SDL_THREADS
    struct core_entry *corep = __core_id_entry(CURRENT_CORE);
    if (!TIME_BEFORE(current_tick, corep->next_tmo_check))
        return true;
    struct thread_entry *cur = corep->running;
    if (cur != NULL && corep->rtr.head != NULL && RTR_THREAD_NEXT(cur) != cur)
        return true;
    return false;
#else
    return true;
#endif
}

void uipod_legacy_audio_init(int argc, char **argv)
{
    if (s_initialized)
        return;
    s_initialized = true;

    sys_handle_argv(argc, argv);
    system_init();
    core_allocator_init();
    kernel_init();
    /* CRITICAL: `kernel_init()` starts with IRQs disabled (`interrupt_level != 0`).
     * Enable IRQs immediately so the 100 Hz `tick_timer` never blocks on `sim_irq_mtx`
     * and `current_tick` advances before `pcm_init` / `powermgmt_init` / `audio_init`. */
    enable_irq();
    uipod_rs_net_register_coroutine_yield(yield);
    paths_init();

    init_default_audio_settings();
    unicode_init();
    pcm_init();
    dsp_init();
    storage_init();

    powermgmt_init();
    backlight_hw_init();
    retrohh_cpu_apply_saved();
    retrohh_charge_limit_init();
    init_battery_tables();

    uipod_midi_init();

    sound_settings_apply();
    pcm_alsa_set_direct_hw(global_settings.direct_dac_hw0);
    tape_deck_fx_set_hp35_profile(global_settings.hp35_low_shelf);
    uipod_dj_apply_settings();
    setvol();

    /* `audio_init()` spawns `audio` (which calls `playback_init()` -> `buffering_init()`)
     * and `codec` coroutines. Let newly spawned coroutines reach their initial wait states. */
    audio_init();
    uipod_track_intel_init();

    for (int i = 0; i < 6 && has_other_runnable_coroutine(); i++)
        yield();
}

void uipod_legacy_audio_shutdown(void)
{
    if (!s_initialized)
        return;
    enable_irq();
    audio_hard_stop();
    audiohw_close();
    sim_kernel_shutdown();
    s_initialized = false;
}

void uipod_legacy_audio_pump(uint32_t budget_us)
{
    if (!s_initialized)
        return;

    enable_irq();

    if (!has_other_runnable_coroutine())
        return;

    const uint64_t start_ns  = monotonic_ns();
    const uint64_t budget_ns = (uint64_t)budget_us * 1000ULL;

    /* Strictly cap cooperative `yield()` slices per frame (`<= 12`) using `CLOCK_MONOTONIC`
     * (never `current_tick`) and exit immediately once all worker coroutines are sleeping/blocked. */
    for (int i = 0; i < 12; i++)
    {
        yield();

        if (!has_other_runnable_coroutine())
            break;
        if (!(audio_status() & AUDIO_STATUS_PLAY) && i >= 1)
            break;
        if (budget_ns == 0 || (monotonic_ns() - start_ns) >= budget_ns)
            break;
    }
}

/* ============================================================================
 * Transport, Status, Visualizer Tap & DSP Sync
 * ============================================================================ */

extern bool audio_pending_track_skip_is_manual(void);
extern void audio_flush_and_reload_tracks(void);
static volatile bool     s_ui_manual_skip      = false;
static int               s_scrub_dir           = 0;
static volatile uint32_t s_seek_gen            = 0;
static volatile uint32_t s_last_seek_target_ms = 0;
static volatile uint64_t s_last_seek_mono_ns   = 0;
static bool              s_scrub_dj_captured   = false;
static bool              s_scrub_was_deck_b    = false;
static char              s_scrub_deck_a_path[512] = "";

bool uipod_legacy_audio_play_current(uint32_t start_elapsed_ms)
{
    if (!s_initialized)
        return false;

    char uri[512];
    if (!uipod_rs_host_queue_peek(0, uri, sizeof(uri)) || uri[0] == '\0')
        return false;

    if (uipod_rs_host_is_remote_uri(uri))
    {
        char local_path[512];
        if (uipod_rs_host_prepare_remote_uri(uri, local_path, sizeof(local_path)) < 0)
            return false;
    }

    s_scrub_dir         = 0;
    s_scrub_dj_captured = false;
    s_scrub_was_deck_b  = false;
    s_scrub_deck_a_path[0] = '\0';
    s_last_seek_mono_ns = 0;
    uipod_dj_reset();
    tape_deck_fx_set_ffmode(0);
    audio_play((unsigned long)start_elapsed_ms, 0);
    if (audio_status() & AUDIO_STATUS_PAUSE)
        audio_resume();

    for (int i = 0; i < 8; i++)
        yield();
    return true;
}

void uipod_legacy_audio_pause(void)
{
    if (!s_initialized)
        return;
    if ((audio_status() & AUDIO_STATUS_PLAY) && !(audio_status() & AUDIO_STATUS_PAUSE))
    {
        audio_pause();
        yield();
    }
}

void uipod_legacy_audio_resume(void)
{
    if (!s_initialized)
        return;
    if (audio_status() & AUDIO_STATUS_PAUSE)
    {
        tape_deck_fx_set_ffmode(0);
        audio_resume();
        yield();
    }
}

void uipod_legacy_audio_stop(void)
{
    if (!s_initialized)
        return;
    s_scrub_dir         = 0;
    s_scrub_dj_captured = false;
    s_scrub_was_deck_b  = false;
    s_scrub_deck_a_path[0] = '\0';
    s_last_seek_mono_ns = 0;
    tape_deck_fx_set_ffmode(0);
    uipod_dj_reset();
    audio_stop();
    for (int i = 0; i < 4; i++)
        yield();
}

void uipod_legacy_audio_invalidate_lookahead(void)
{
    if (!s_initialized)
        return;
    if (!(audio_status() & AUDIO_STATUS_PLAY))
        return;
    if (!uipod_dj_invalidate_next_track())
        return;
    audio_flush_and_reload_tracks();
    for (int i = 0; i < 4 && has_other_runnable_coroutine(); i++)
        yield();
}

void uipod_legacy_audio_next(void)
{
    if (!s_initialized)
        return;
    s_scrub_dir         = 0;
    s_scrub_dj_captured = false;
    s_last_seek_mono_ns = 0;
    tape_deck_fx_set_ffmode(0);
    s_ui_manual_skip = true;
    audio_next();
    s_ui_manual_skip = false;
    for (int i = 0; i < 6; i++)
        yield();
}

void uipod_legacy_audio_prev(void)
{
    if (!s_initialized)
        return;
    s_scrub_dir         = 0;
    s_scrub_dj_captured = false;
    s_last_seek_mono_ns = 0;
    tape_deck_fx_set_ffmode(0);
    s_ui_manual_skip = true;
    audio_prev();
    s_ui_manual_skip = false;
    for (int i = 0; i < 6; i++)
        yield();
}

bool uipod_legacy_audio_is_manual_skip(void)
{
    return s_ui_manual_skip || audio_pending_track_skip_is_manual();
}

static void bump_seek_gen(void)
{
    uint32_t next_gen = __atomic_load_n(&s_seek_gen, __ATOMIC_RELAXED) + 1U;
    if (next_gen == 0U)
        next_gen = 1U;
    __atomic_store_n(&s_seek_gen, next_gen, __ATOMIC_RELEASE);
}

void uipod_legacy_audio_seek_ms(uint32_t target_ms)
{
    if (!s_initialized)
        return;
    int st = audio_status();
    if (!(st & AUDIO_STATUS_PLAY))
        return;

    bool was_scrubbing = (s_scrub_dir != 0);
    s_scrub_dir = 0;
    tape_deck_fx_set_ffmode(0);

    bool dj_had_state  = false;
    bool was_deck_b_fg = false;
    char deck_a_path[512] = "";
    if (s_scrub_dj_captured)
    {
        dj_had_state  = true;
        was_deck_b_fg = s_scrub_was_deck_b;
        strlcpy(deck_a_path, s_scrub_deck_a_path, sizeof(deck_a_path));
        s_scrub_dj_captured = false;
        s_scrub_was_deck_b  = false;
        s_scrub_deck_a_path[0] = '\0';
    }
    else
    {
        struct uipod_rs_dj_playhead dj_ph;
        const struct uipod_dj_deck_meta *meta_a = NULL;
        if (uipod_dj_query_playhead_meta(&dj_ph, &meta_a, NULL))
        {
            dj_had_state  = true;
            was_deck_b_fg = (dj_ph.is_deck_b_foreground != 0);
            if (meta_a && meta_a->path[0])
                strlcpy(deck_a_path, meta_a->path, sizeof(deck_a_path));
        }
    }

    struct mp3entry *cur_id3 = audio_current_track();

    /* If a crossfade transition had just crossed DMA (`PLAYING_ID3` == Track 2) BEFORE
     * the audible midpoint reached the speaker (`!was_deck_b_fg`), rewind the premature
     * queue advance back to Track 1 so seeking inside Track 1 stays on Track 1! */
    if (dj_had_state && !was_deck_b_fg && deck_a_path[0] &&
        cur_id3 && cur_id3->path[0] && strcmp(cur_id3->path, deck_a_path) != 0)
    {
        s_ui_manual_skip = true;
        int adv = uipod_rs_host_queue_advance(-1);
        s_ui_manual_skip = false;
        if (adv >= 0)
        {
            uipod_dj_on_seek(target_ms, 0U);
            __atomic_store_n(&s_last_seek_target_ms, target_ms, __ATOMIC_RELEASE);
            __atomic_store_n(&s_last_seek_mono_ns, monotonic_ns(), __ATOMIC_RELEASE);
            audio_play((unsigned long)target_ms, 0);
            if (st & AUDIO_STATUS_PAUSE)
                audio_pause();
            for (int i = 0; i < 8 && has_other_runnable_coroutine(); i++)
                yield();
            bump_seek_gen();
            return;
        }
    }

    uipod_dj_note_seek_promote_deck_b(dj_had_state && was_deck_b_fg);
    uint32_t cur_len = cur_id3 ? (uint32_t)cur_id3->length : 0U;
    uipod_dj_on_seek(target_ms, cur_len);

    if ((st & AUDIO_STATUS_PAUSE) && !was_scrubbing)
        audio_pre_ff_rewind();
    else if (!was_scrubbing)
        pcmbuf_seamless_seek_splice();

    __atomic_store_n(&s_last_seek_target_ms, target_ms, __ATOMIC_RELEASE);
    __atomic_store_n(&s_last_seek_mono_ns, monotonic_ns(), __ATOMIC_RELEASE);
    audio_ff_rewind((long)target_ms);

    const uint64_t seek_pump_start = monotonic_ns();
    for (int i = 0; i < 16; i++)
    {
        yield();
        if (i >= 3 && !audio_is_codec_seeking())
            break;
        if (!has_other_runnable_coroutine())
            break;
        if ((monotonic_ns() - seek_pump_start) >= 4000000ULL)
            break;
    }
    bump_seek_gen();
}

void uipod_legacy_audio_set_ff_rewind_motor(bool active)
{
    uipod_legacy_audio_set_ff_rewind_dir(active ? 1 : 0);
}

void uipod_legacy_audio_set_ff_rewind_dir(int dir)
{
    int norm = dir > 0 ? 1 : (dir < 0 ? -1 : 0);
    int prev = s_scrub_dir;
    s_scrub_dir = norm;
    tape_deck_fx_set_ffmode(norm);
    if (norm != 0 && prev == 0 && s_initialized && (audio_status() & AUDIO_STATUS_PLAY))
    {
        struct uipod_rs_dj_playhead dj_ph;
        const struct uipod_dj_deck_meta *meta_a = NULL;
        if (uipod_dj_query_playhead_meta(&dj_ph, &meta_a, NULL))
        {
            s_scrub_dj_captured = true;
            s_scrub_was_deck_b  = (dj_ph.is_deck_b_foreground != 0);
            strlcpy(s_scrub_deck_a_path,
                    (meta_a && meta_a->path[0]) ? meta_a->path : "",
                    sizeof(s_scrub_deck_a_path));
            uipod_dj_note_seek_promote_deck_b(s_scrub_was_deck_b);
        }
        else
        {
            s_scrub_dj_captured = false;
            s_scrub_was_deck_b  = false;
            s_scrub_deck_a_path[0] = '\0';
        }
        audio_pre_ff_rewind();
        yield();
    }
}

void uipod_legacy_audio_trigger_click(void)
{
    uipod_menu_click();
}

uint32_t uipod_legacy_audio_status(void)
{
    if (!s_initialized)
        return 0;
    return (uint32_t)audio_status();
}

bool uipod_legacy_audio_get_track_status(struct uipod_legacy_track_status *out)
{
    if (!out)
        return false;
    memset(out, 0, sizeof(*out));
    if (!s_initialized)
        return false;

    out->seek_gen = __atomic_load_n(&s_seek_gen, __ATOMIC_ACQUIRE);

    int st = audio_status();
    out->status_flags = (uint32_t)(st & (AUDIO_STATUS_PLAY | AUDIO_STATUS_PAUSE));
    if (!(st & AUDIO_STATUS_PLAY))
        return false;

    struct mp3entry *id3 = audio_current_track();
    if (!id3)
        return false;

    struct uipod_rs_dj_playhead dj_ph;
    const struct uipod_dj_deck_meta *meta_a = NULL;
    const struct uipod_dj_deck_meta *meta_b = NULL;
    if (uipod_dj_query_playhead_meta(&dj_ph, &meta_a, &meta_b))
    {
        const bool show_deck_b = (dj_ph.is_deck_b_foreground != 0);
        const struct uipod_dj_deck_meta *fg = show_deck_b ? meta_b : meta_a;
        const struct mp3entry *fb_id3 = id3;

        if (show_deck_b && fg && fg->path[0] && strcmp(id3->path, fg->path) != 0)
        {
            struct mp3entry *nid3 = audio_next_track();
            if (nid3 && nid3->path[0])
                fb_id3 = nid3;
        }

        out->elapsed_ms         = show_deck_b ? dj_ph.deck_b_elapsed_ms : dj_ph.deck_a_elapsed_ms;
        out->length_ms          = (fg && fg->length_ms > 0) ? fg->length_ms : (uint32_t)fb_id3->length;
        out->dj_active          = dj_ph.telemetry.active;
        out->dj_mix_kind        = dj_ph.telemetry.mix_kind;
        out->dj_bass_swap_flash = dj_ph.telemetry.bass_swap_flash;
        out->dj_progress        = dj_ph.telemetry.progress;
        out->dj_bpm_a           = dj_ph.telemetry.bpm_a;
        out->dj_bpm_b           = dj_ph.telemetry.bpm_b;

        if (fg && fg->path[0])
        {
            out->sample_rate_hz = fg->sample_rate_hz > 0 ? fg->sample_rate_hz : (uint32_t)fb_id3->frequency;
            out->bitrate_kbps   = fg->bitrate_kbps > 0 ? fg->bitrate_kbps : (uint32_t)fb_id3->bitrate;
            out->codec_id       = fg->codec_id;
            strlcpy(out->path, fg->path, sizeof(out->path));
            if (fg->title[0])
                strlcpy(out->title, fg->title, sizeof(out->title));
            if (fg->artist[0])
                strlcpy(out->artist, fg->artist, sizeof(out->artist));
            if (fg->album[0])
                strlcpy(out->album, fg->album, sizeof(out->album));
            if (fg->codec_name[0])
                strlcpy(out->codec_name, fg->codec_name, sizeof(out->codec_name));
            return true;
        }
        id3 = (struct mp3entry *)fb_id3;
    }
    else
    {
        uint32_t pos_ms = (uint32_t)id3->elapsed;
        uint32_t seek_target = __atomic_load_n(&s_last_seek_target_ms, __ATOMIC_ACQUIRE);
        uint64_t seek_ns     = __atomic_load_n(&s_last_seek_mono_ns, __ATOMIC_ACQUIRE);
        if (audio_is_codec_seeking())
        {
            pos_ms = seek_target;
        }
        else if (!(st & AUDIO_STATUS_PAUSE))
        {
            uint32_t hw_delay_ms =
                (pcm_alsa_output_delay_us() + tape_deck_fx_delay_us()) / 1000U;
            if (hw_delay_ms > 2000U)
                hw_delay_ms = 2000U;
            if (pos_ms >= hw_delay_ms)
                pos_ms -= hw_delay_ms;
            else
                pos_ms = 0U;

            if (seek_ns > 0 && (monotonic_ns() - seek_ns) < 500000000ULL &&
                pos_ms < seek_target && (uint32_t)id3->elapsed + 500U >= seek_target)
            {
                pos_ms = seek_target;
            }
        }
        out->elapsed_ms = pos_ms;
        out->length_ms  = (uint32_t)id3->length;
    }

    out->sample_rate_hz = (uint32_t)id3->frequency;
    out->bitrate_kbps   = (uint32_t)id3->bitrate;
    out->codec_id       = (int32_t)id3->codectype;

    strlcpy(out->path, id3->path, sizeof(out->path));
    if (id3->title && id3->title[0])
        strlcpy(out->title, id3->title, sizeof(out->title));
    if (id3->artist && id3->artist[0])
        strlcpy(out->artist, id3->artist, sizeof(out->artist));
    else if (id3->albumartist && id3->albumartist[0])
        strlcpy(out->artist, id3->albumartist, sizeof(out->artist));
    if (id3->album && id3->album[0])
        strlcpy(out->album, id3->album, sizeof(out->album));

    const char *cname = get_codec_string(id3->codectype);
    if (cname)
        strlcpy(out->codec_name, cname, sizeof(out->codec_name));

    return true;
}

size_t uipod_legacy_audio_read_viz_pcm(uint32_t ahead_ms, int16_t *out_stereo, size_t max_frames)
{
    if (!out_stereo || max_frames == 0 || !s_initialized)
        return 0;

    if (ahead_ms == 0)
    {
        unsigned got = pcm_viz_read_synced(out_stereo, (unsigned)max_frames, NULL);
        if (got > 0)
            return (size_t)got;
        got = pcm_viz_latest(out_stereo, (unsigned)max_frames);
        if (got > 0)
            return (size_t)got;
    }

    return pcmbuf_peek_ahead_s16(ahead_ms, out_stereo, max_frames);
}

void uipod_legacy_audio_apply_dsp(const struct uipod_legacy_dsp_params *params)
{
    if (!params)
        return;

    global_settings.volume         = params->volume_ddb;
    global_settings.volume_limit   = params->volume_limit_ddb;
    global_status.volume           = params->volume_ddb;
    global_settings.balance        = params->balance_pct;
    global_settings.channel_config = params->channels_idx;
    global_settings.crossfeed      = params->crossfeed_idx;

    global_settings.eq_enabled = params->eq_enabled;
    global_settings.eq_precut  = params->eq_precut_tenths_db;
    for (int i = 0; i < EQ_NUM_BANDS; i++)
    {
        global_settings.eq_band_settings[i].cutoff =
            params->eq_cutoff_hz[i] > 0 ? params->eq_cutoff_hz[i] : k_default_eq_cutoffs[i];
        global_settings.eq_band_settings[i].q =
            params->eq_q_tenths[i] > 0 ? params->eq_q_tenths[i] : k_default_eq_q[i];
        global_settings.eq_band_settings[i].gain = params->eq_gain_tenths_db[i];
    }

    global_settings.replaygain_settings.type   = params->rg_type;
    global_settings.replaygain_settings.noclip = params->rg_noclip;
    global_settings.replaygain_settings.preamp = params->rg_preamp_tenths_db;

    /* 0=Off, 1=Classic, 2=DjVinyl, 3=DjMasterTempo — all driven by `uipod_dj` (`DualDeckMixer`);
     * keep legacy Rockbox `pcmbuf` crossfader permanently disabled (`CROSSFADE_ENABLE_OFF`). */
    global_settings.dj_crossfade_mode =
        (params->crossfade_mode >= 1 && params->crossfade_mode <= 3)
            ? params->crossfade_mode
            : 0;
    global_settings.crossfade = CROSSFADE_ENABLE_OFF;

    global_settings.crossfade_fade_in_duration =
        params->crossfade_in_sec >= 0 ? params->crossfade_in_sec : 2;
    global_settings.crossfade_fade_out_duration =
        params->crossfade_out_sec >= 0 ? params->crossfade_out_sec : 4;
    global_settings.dj_transition_len     = params->dj_transition_len;
    global_settings.dj_max_stretch        = params->dj_max_stretch;
    global_settings.dj_keep_album_gapless = params->dj_keep_gapless;
    global_settings.dj_quick_cut_next     = params->dj_quick_cut;

    global_settings.repeat_mode      = params->repeat_mode;
    global_settings.playlist_shuffle = params->shuffle_enabled;
    global_settings.cuesheet         = params->cuesheet_enabled;

    global_settings.direct_dac_hw0 = params->direct_dac_hw0;
    global_settings.hp35_low_shelf = params->hp35_low_shelf;
    global_settings.menu_click     = (params->menu_click_mode != 0);

    global_settings.fx_enabled         = true;
    global_settings.tape_mode          = params->tape_enabled;
    global_settings.tape_wow           = params->tape_wow;
    global_settings.tape_hiss          = params->tape_hiss;
    global_settings.tape_crinkle       = params->tape_crinkle;
    global_settings.tape_saturation    = params->tape_sat;
    global_settings.tape_hf_rolloff    = params->tape_hf_rolloff;
    global_settings.tape_stop_start    = params->tape_stop_start;
    global_settings.tape_ff_sound      = params->tape_ff_sound;

    global_settings.fx_reverb          = params->reverb_enabled;
    global_settings.fx_reverb_size     = params->reverb_size;
    global_settings.fx_reverb_damp     = params->reverb_damp;
    global_settings.fx_reverb_predelay = params->reverb_predelay_ms;
    global_settings.fx_reverb_width    = params->reverb_width;
    global_settings.fx_reverb_mix      = params->reverb_mix;

    global_settings.fx_delay           = params->delay_enabled;
    global_settings.fx_delay_time      = params->delay_time_ms;
    global_settings.fx_delay_feedback  = params->delay_feedback;
    global_settings.fx_delay_tone      = params->delay_tone;
    global_settings.fx_delay_pingpong  = params->delay_pingpong;
    global_settings.fx_delay_mix       = params->delay_mix;

    global_settings.fx_chorus          = params->chorus_enabled;
    global_settings.fx_chorus_rate     = params->chorus_rate;
    global_settings.fx_chorus_depth    = params->chorus_depth;
    global_settings.fx_chorus_mix      = params->chorus_mix;

    global_settings.fx_flanger         = params->flanger_enabled;
    global_settings.fx_flanger_rate    = params->flanger_rate;
    global_settings.fx_flanger_depth   = params->flanger_depth;
    global_settings.fx_flanger_feedback= params->flanger_feedback;
    global_settings.fx_flanger_mix     = params->flanger_mix;

    int spd = params->speed_pct;
    if (spd <= 0)
        spd = 1000;
    else if (spd < 62)
        spd = 62;
    else if (spd > 1500)
        spd = 1500;
    global_settings.fx_speed = spd;

    strlcpy((char *)global_settings.lang_file,
            params->is_ukrainian ? "ukrainian" : "",
            sizeof(global_settings.lang_file));

    if (!s_initialized)
        return;

    sound_settings_apply();
    pcm_alsa_set_direct_hw(global_settings.direct_dac_hw0);
    tape_deck_fx_set_hp35_profile(global_settings.hp35_low_shelf);
    uipod_dj_apply_settings();
#ifdef HAVE_CROSSFADE
    audio_set_crossfade(global_settings.crossfade);
#endif
    setvol();
}

void uipod_legacy_audio_set_volume_ddb(int32_t ddb)
{
    global_settings.volume = ddb;
    global_status.volume   = ddb;
    if (s_initialized)
        setvol();
}

void uipod_legacy_audio_set_background_mode(bool headless)
{
#ifndef __ANDROID__
    if (headless)
    {
        pcm_alsa_set_background_shared(true);
        trimpod_alsa_set_background_mode(true);
    }
    else
    {
        trimpod_alsa_set_background_mode(false);
        pcm_alsa_set_background_shared(!global_settings.direct_dac_hw0);
    }
    if (s_initialized)
        setvol();
#else
    (void)headless;
#endif
}

void uipod_legacy_audio_adjust_bg_trim_ddb(int32_t delta_ddb)
{
#ifndef __ANDROID__
    int steps = delta_ddb / 10;
    if (steps == 0 && delta_ddb != 0)
        steps = (delta_ddb > 0) ? 1 : -1;
    trimpod_alsa_adjust_bg_volume(steps);
    if (s_initialized)
        setvol();
#else
    (void)delta_ddb;
#endif
}

int32_t uipod_legacy_audio_get_sink_kind(void)
{
    return (int32_t)trimpod_audio_sink();
}

void uipod_legacy_audio_set_hp35_jack(bool inserted)
{
    tape_deck_fx_set_hp35_jack(inserted);
}

void uipod_legacy_audio_notify_nextui_settings_changed(void)
{
    trimpod_alsa_volume_overwritten();
    if (s_initialized)
        setvol();
}

bool uipod_legacy_midi_set_soundfont(const char *sf2_path)
{
    return uipod_midi_apply_soundfont(sf2_path);
}

/* ============================================================================
 * Hardware Power, Backlight & Display Blanking
 * ============================================================================ */

void lcd_set_panel_dark(bool dark)
{
    __atomic_store_n(&s_panel_dark, dark ? 1 : 0, __ATOMIC_RELEASE);
}

bool sdl_window_is_headless(void)
{
    return uipod_rs_host_is_headless();
}

void backlight_notify_hw_woke(void)
{
    __atomic_store_n(&s_hw_woke, 1, __ATOMIC_RELEASE);
}

void sdl_gl_set_video_through(bool on, int overlay_rows)
{
    __atomic_store_n(&s_video_overlay_rows, overlay_rows, __ATOMIC_RELAXED);
    __atomic_store_n(&s_video_through, on ? 1 : 0, __ATOMIC_RELEASE);
}

unsigned long sdl_get_ms(void)
{
    return (unsigned long)SDL_GetTicks();
}

void uipod_legacy_hw_set_brightness(int step_1_to_17)
{
    if (step_1_to_17 < 1)
        step_1_to_17 = 1;
    if (step_1_to_17 > 17)
        step_1_to_17 = 17;
    backlight_hw_brightness(step_1_to_17);
}

void uipod_legacy_hw_backlight_on(void)
{
    if (!uipod_legacy_hw_is_panel_dark())
        return;
    backlight_hw_on();
}

void uipod_legacy_hw_backlight_off(void)
{
    backlight_hw_off();
}

void uipod_legacy_hw_complete_wake(void)
{
    backlight_hw_complete_wake();
}

bool uipod_legacy_hw_take_woke_flag(void)
{
    return __atomic_exchange_n(&s_hw_woke, 0, __ATOMIC_ACQ_REL) != 0;
}

bool uipod_legacy_hw_is_panel_dark(void)
{
    return __atomic_load_n(&s_panel_dark, __ATOMIC_ACQUIRE) != 0;
}

int uipod_legacy_hw_battery_percent(void)
{
    int lvl = battery_level();
    if (lvl < 0)
        lvl = (int)power_get_battery_capacity();
    return lvl;
}

bool uipod_legacy_hw_is_charging(void)
{
    return charging_state();
}

bool uipod_legacy_hw_usb_host_connected(void)
{
    return retrohh_usb_host_connected();
}

int uipod_legacy_hw_cpu_get_khz(void)
{
    return retrohh_cpu_get_choice();
}

void uipod_legacy_hw_cpu_set_khz(int khz)
{
    retrohh_cpu_set_choice(khz);
}

void uipod_legacy_hw_cpu_hold_dynamic(bool hold)
{
    if (hold && !s_cpu_dynamic_held)
    {
        s_cpu_dynamic_held = true;
        retrohh_cpu_hold_dynamic();
    }
    else if (!hold && s_cpu_dynamic_held)
    {
        s_cpu_dynamic_held = false;
        retrohh_cpu_release_dynamic();
    }
}

bool uipod_legacy_hw_charge_limit_hidden(void)
{
    return retrohh_charge_limit_hidden();
}

int uipod_legacy_hw_charge_limit_get(void)
{
    return retrohh_charge_limit_get_target();
}

void uipod_legacy_hw_charge_limit_cycle(int dir)
{
    retrohh_charge_limit_cycle(dir);
}

void uipod_legacy_hw_deep_sleep(void)
{
#ifdef HAVE_TRIMUI_DEEP_SLEEP
    trimui_deep_sleep();
#endif
}

void uipod_legacy_hw_safe_poweroff(void)
{
#ifdef HAVE_TRIMUI_SAFE_POWEROFF
    trimui_safe_poweroff();
#endif
}

/* ============================================================================
 * Hardware Video (`video-target.c` + `video-audio.c`)
 * ============================================================================ */

bool uipod_legacy_video_probe(const char *path, void *out_retrohh_video_info)
{
    if (!path || !out_retrohh_video_info)
        return false;
    return retrohh_video_probe(path, (struct retrohh_video_info *)out_retrohh_video_info);
}

bool uipod_legacy_video_start(const char *path_or_url, int start_ms)
{
    if (!path_or_url)
        return false;
    return retrohh_video_start(path_or_url, start_ms);
}

void uipod_legacy_video_stop(void)
{
    retrohh_video_stop();
}

bool uipod_legacy_video_running(void)
{
    return retrohh_video_running();
}

bool uipod_legacy_video_status(int *pos_ms, int *dur_ms, bool *playing)
{
    return retrohh_video_status(pos_ms, dur_ms, playing);
}

void uipod_legacy_video_pause(bool paused)
{
    retrohh_video_pause(paused);
}

void uipod_legacy_video_seek(int pos_ms)
{
    retrohh_video_seek(pos_ms);
}

void uipod_legacy_video_set_aspect(const void *info, int aspect)
{
    retrohh_video_set_aspect((const struct retrohh_video_info *)info,
                             (enum retrohh_video_aspect)aspect);
}

bool uipod_legacy_video_set_audio_track(int track_ordinal)
{
    return retrohh_video_set_audio_track(track_ordinal);
}

bool uipod_legacy_video_extract_srt(const char *video_path, int sub_ordinal,
                                    const void *info, char *out_srt, size_t cap)
{
    const struct retrohh_video_info *vi = (const struct retrohh_video_info *)info;
    if (!video_path || !vi || !out_srt || cap == 0)
        return false;
    if (sub_ordinal < 0 || sub_ordinal >= vi->sub_count)
        return false;
    return retrohh_video_extract_subtitle_srt(video_path,
                                              &vi->sub_tracks[sub_ordinal],
                                              out_srt, cap);
}

bool uipod_legacy_video_get_overlay(int *out_overlay_rows)
{
    int on = __atomic_load_n(&s_video_through, __ATOMIC_ACQUIRE);
    if (out_overlay_rows)
        *out_overlay_rows = __atomic_load_n(&s_video_overlay_rows, __ATOMIC_RELAXED);
    return on != 0;
}

/* ============================================================================
 * `playlist_*` Shims Delegating to `uipod_rs_host_queue_*`
 * ============================================================================ */

bool playlist_check(int steps)
{
    return uipod_rs_host_queue_check(steps);
}

const char *playlist_peek(int steps, char *buf, size_t buf_size)
{
    if (!buf || buf_size == 0)
        return uipod_rs_host_queue_check(steps) ? "" : NULL;
    buf[0] = '\0';
    if (!uipod_rs_host_queue_peek(steps, buf, buf_size) || buf[0] == '\0')
        return NULL;
    return buf;
}

int playlist_next(int steps)
{
    return uipod_rs_host_queue_advance(steps);
}

bool playlist_next_dir(int direction)
{
    return uipod_rs_host_queue_advance(direction < 0 ? -1 : 1) >= 0;
}

void playlist_skip_entry(struct playlist_info *playlist, int steps)
{
    (void)playlist;
    uipod_rs_host_queue_skip_broken(steps);
}

int playlist_get_display_index(void)
{
    int idx = uipod_rs_host_queue_index();
    return (idx >= 0) ? (idx + 1) : 0;
}

int playlist_amount(void)
{
    return uipod_rs_host_queue_len();
}

int playlist_get_track_info(struct playlist_info *playlist, int index,
                            struct playlist_track_info *info)
{
    (void)playlist;
    if (!info)
        return -1;
    memset(info, 0, sizeof(*info));
    if (!uipod_rs_host_queue_at(index, info->filename, sizeof(info->filename)) ||
        info->filename[0] == '\0')
    {
        return -1;
    }
    info->index         = index;
    info->display_index = index + 1;
    return 0;
}

int playlist_update_resume_info(const struct mp3entry *id3)
{
    if (id3 && id3->path[0])
    {
        global_status.resume_index   = uipod_rs_host_queue_index();
        global_status.resume_elapsed = (uint32_t)id3->elapsed;
        global_status.resume_offset  = (uint32_t)id3->offset;
        uipod_rs_host_on_resume_update(id3->path,
                                       (uint32_t)id3->elapsed,
                                       (uint32_t)id3->length);
    }
    return 0;
}

static char *bridge_append_id3_buf(char *buf, size_t cap, size_t *used, const char *src)
{
    if (!src || !src[0] || *used >= cap)
        return NULL;
    size_t rem = cap - *used;
    size_t len = strlen(src) + 1;
    if (len > rem)
        return NULL;
    char *dst = buf + *used;
    memcpy(dst, src, len);
    *used += len;
    return dst;
}

static size_t bridge_id3v2buf_used(const struct mp3entry *id3)
{
    const char *start = id3->id3v2buf;
    const char *end   = id3->id3v2buf + ID3V2_BUF_SIZE;
    const char *ptrs[] = {
        id3->title, id3->artist, id3->album, id3->genre_string,
        id3->disc_string, id3->track_string, id3->year_string,
        id3->composer, id3->comment, id3->albumartist, id3->grouping,
        id3->mb_track_id
    };
    size_t max_off = 0;
    for (size_t i = 0; i < sizeof(ptrs) / sizeof(ptrs[0]); i++)
    {
        const char *p = ptrs[i];
        if (p && p >= start && p < end)
        {
            size_t off = (size_t)(p - start) + strlen(p) + 1;
            if (off > max_off && off <= ID3V2_BUF_SIZE)
                max_off = off;
        }
    }
    return max_off;
}

bool uipod_legacy_fill_remote_id3(const char *uri, struct mp3entry *id3)
{
    if (!uri || !id3 || !uipod_rs_host_is_remote_uri(uri))
        return false;

    wipe_mp3entry(id3);
    strlcpy(id3->path, uri, sizeof(id3->path));
    id3->codectype = probe_file_format(uri);

    char     title[256]  = "";
    char     artist[256] = "";
    char     album[256]  = "";
    uint32_t length_ms   = 0;
    uint32_t bitrate     = 0;
    uint32_t freq_hz     = 0;

    if (!uipod_rs_host_fill_remote_metadata(uri,
                                            title, sizeof(title),
                                            artist, sizeof(artist),
                                            album, sizeof(album),
                                            &length_ms, &bitrate, &freq_hz))
    {
        return false;
    }

    size_t used  = 0;
    id3->title   = bridge_append_id3_buf(id3->id3v2buf, ID3V2_BUF_SIZE, &used, title);
    id3->artist  = bridge_append_id3_buf(id3->id3v2buf, ID3V2_BUF_SIZE, &used, artist);
    id3->album   = bridge_append_id3_buf(id3->id3v2buf, ID3V2_BUF_SIZE, &used, album);
    id3->length  = (unsigned long)length_ms;
    id3->bitrate = (unsigned int)bitrate;
    id3->frequency = (unsigned long)freq_hz;
    return true;
}

void uipod_legacy_enrich_remote_id3(struct mp3entry *id3)
{
    if (!id3 || !id3->path[0] || !uipod_rs_host_is_remote_uri(id3->path))
        return;

    char     title[256]  = "";
    char     artist[256] = "";
    char     album[256]  = "";
    uint32_t length_ms   = 0;
    uint32_t bitrate     = 0;
    uint32_t freq_hz     = 0;

    if (!uipod_rs_host_fill_remote_metadata(id3->path,
                                            title, sizeof(title),
                                            artist, sizeof(artist),
                                            album, sizeof(album),
                                            &length_ms, &bitrate, &freq_hz))
    {
        return;
    }

    size_t used = bridge_id3v2buf_used(id3);
    if ((!id3->title || !id3->title[0]) && title[0])
        id3->title = bridge_append_id3_buf(id3->id3v2buf, ID3V2_BUF_SIZE, &used, title);
    if ((!id3->artist || !id3->artist[0]) && artist[0])
        id3->artist = bridge_append_id3_buf(id3->id3v2buf, ID3V2_BUF_SIZE, &used, artist);
    if ((!id3->album || !id3->album[0]) && album[0])
        id3->album = bridge_append_id3_buf(id3->id3v2buf, ID3V2_BUF_SIZE, &used, album);
    if (id3->length == 0 && length_ms > 0)
        id3->length = (unsigned long)length_ms;
    if (id3->bitrate == 0 && bitrate > 0)
        id3->bitrate = (unsigned int)bitrate;
    if (id3->frequency == 0 && freq_hz > 0)
        id3->frequency = (unsigned long)freq_hz;
}
