/***************************************************************************
 *             __________               __   ___.
 *   Open      \______   \ ____   ____ |  | _\_ |__   _______  ___
 *   Source     |       _//  _ \_/ ___\|  |/ /| __ \ /  _ \  \/  /
 *   Jukebox    |    |   (  <_> )  \___|    < | \_\ (  <_> > <  <
 *   Firmware   |____|_  /\____/ \___  >__|_ \|___  /\____/__/\_ \
 *                     \/            \/     \/    \/            \/
 *
 * Copyright (C) 2002 by Daniel Stenberg
 *
 * Slimmed non-UI audio, perceptual volume, ReplayGain, file & string helpers.
 ****************************************************************************/
#include <ctype.h>
#include <errno.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>

#include "config.h"
#include "audio.h"
#include "debug.h"
#include "dsp_core.h"
#include "file.h"
#include "fixedpoint.h"
#include "general.h"
#include "iap-usb.h"
#include "kernel.h"
#include "metadata.h"
#include "misc.h"
#include "pcm_mixer.h"
#include "pcmbuf.h"
#include "playback.h"
#include "sound.h"
#include "string-extra.h"
#include "system.h"
#include "uipod_legacy_audio_bridge.h"

#ifndef DEFAULT_SKIP_THRESH
#define DEFAULT_SKIP_THRESH 3000ul
#endif

int fast_readline(int fd, char *buf, int buf_size, void *parameters,
                  int (*callback)(int n, char *buf, void *parameters))
{
    char *p, *next;
    int rc, pos = 0;
    int count = 0;

    while (1)
    {
        next = NULL;

        rc = read(fd, &buf[pos], buf_size - pos - 1);
        if (rc >= 0)
            buf[pos + rc] = '\0';

        if ((p = strchr(buf, '\n')) != NULL)
        {
            *p = '\0';
            next = ++p;
        }

        if ((p = strchr(buf, '\r')) != NULL)
        {
            *p = '\0';
            if (!next)
                next = ++p;
        }

        rc = callback(count, buf, parameters);
        if (rc < 0)
            return rc;

        count++;
        if (next)
        {
            pos = buf_size - ((intptr_t)next - (intptr_t)buf) - 1;
            memmove(buf, next, pos);
        }
        else
            break;
    }

    return 0;
}

bool settings_parseline(char *line, char **name, char **value)
{
    char *ptr;

    line = skip_whitespace(line);

    if (*line == '#')
        return false;

    ptr = strchr(line, ':');
    if (!ptr)
        return false;

    *name = line;
    *ptr = '\0';
    ptr++;
    ptr = skip_whitespace(ptr);
    *value = ptr;

    ptr += strlen(ptr);
    ptr--;
    while ((ptr > (*value) - 1) && isspace((unsigned char)*ptr))
    {
        *ptr = '\0';
        ptr--;
    }

    return true;
}

void audio_prev_or_restart(void)
{
    struct mp3entry *id3 = audio_current_track();

    if (!id3 || id3->elapsed < DEFAULT_SKIP_THRESH)
        audio_prev();
    else
    {
        if (audio_status() & AUDIO_STATUS_PAUSE)
            audio_pre_ff_rewind();
        else
            pcmbuf_seamless_seek_splice();
        audio_ff_rewind(0);
    }
}

void setvol(void)
{
    sound_set_volume(global_status.volume);
    iap_on_volume(global_status.volume);
    global_status.last_volume_change = current_tick;
}

#ifdef HAVE_PERCEPTUAL_VOLUME
static short norm_tab[MAX_NORM_VOLUME_STEPS + 2];
static int norm_tab_num_steps;
static int norm_tab_size;

static void update_norm_tab(void)
{
    const int lim = global_settings.volume_adjust_norm_steps > 0
                  ? global_settings.volume_adjust_norm_steps
                  : 40;
    if (lim == norm_tab_num_steps)
        return;
    norm_tab_num_steps = lim;

    const int min  = sound_min(SOUND_VOLUME);
    const int max  = sound_max(SOUND_VOLUME);
    const int step = sound_steps(SOUND_VOLUME);

    norm_tab[0] = min;
    norm_tab_size = 1;

    for (int i = 1; i < lim; ++i)
    {
        int vol = from_normalized_volume(i, min, max, lim);
        int rem = vol % step;

        vol -= rem;
        if (abs(rem) > step / 2)
            vol += rem < 0 ? -step : step;

        if (vol != norm_tab[norm_tab_size - 1])
            norm_tab[norm_tab_size++] = vol;
    }

    if (norm_tab[norm_tab_size - 1] != max)
        norm_tab[norm_tab_size++] = max;
}

void set_normalized_volume(int vol)
{
    update_norm_tab();

    if (vol < 0)
        vol = 0;
    if (vol >= norm_tab_size)
        vol = norm_tab_size - 1;

    global_status.volume = norm_tab[vol];
}

int get_normalized_volume(void)
{
    update_norm_tab();

    int a = 0, b = norm_tab_size - 1;
    while (a != b)
    {
        int i = (a + b + 1) / 2;
        if (global_status.volume < norm_tab[i])
            b = i - 1;
        else
            a = i;
    }

    return a;
}

int get_normalized_volume_steps(void)
{
    update_norm_tab();
    return norm_tab_size - 1;
}
#else
void set_normalized_volume(int vol)
{
    global_status.volume = vol * sound_steps(SOUND_VOLUME);
}

int get_normalized_volume(void)
{
    return global_status.volume / sound_steps(SOUND_VOLUME);
}

int get_normalized_volume_steps(void)
{
    return (sound_max(SOUND_VOLUME) - sound_min(SOUND_VOLUME))
           / sound_steps(SOUND_VOLUME);
}
#endif

char *strrsplt(char *str, int c)
{
    char *s = strrchr(str, c);

    if (s != NULL)
        *s++ = '\0';
    else
        s = str;

    return s;
}

char *strip_extension(char *buffer, int buffer_size, const char *filename)
{
    if (!buffer || !filename || buffer_size <= 0)
        return NULL;

    const char *dot = strrchr(filename, '.');
    if (dot != NULL)
    {
        off_t dotpos = (dot - filename) + 1;
        if (dotpos > 1 && dotpos < buffer_size)
            buffer_size = (int)dotpos;
    }
    strmemccpy(buffer, filename, buffer_size);

    return buffer;
}

static int keyclick_level = 0;

void system_sound_play(enum system_sound sound)
{
    static const struct beep_params
    {
        int *setting;
        unsigned short frequency;
        unsigned short duration;
        unsigned short amplitude;
    } beep_params[] =
    {
        [SOUND_KEYCLICK] =
        { &keyclick_level, 4000, KEYCLICK_DURATION, 2500 },
        [SOUND_TRACK_SKIP] =
        { &global_settings.beep, 2000, 100, 2500 },
        [SOUND_TRACK_NO_MORE] =
        { &global_settings.beep, 1000, 100, 1500 },
        [SOUND_LIST_EDGE_BEEP_NOWRAP] =
        { &keyclick_level, 1000, 40, 1500 },
        [SOUND_LIST_EDGE_BEEP_WRAP] =
        { &keyclick_level, 2000, 20, 1500 },
    };

    const struct beep_params *params = &beep_params[sound];
    if (*params->setting)
    {
        beep_play(params->frequency, params->duration,
                  params->amplitude * *params->setting);
    }
}

extern bool pcm_alsa_menu_click(void);
extern const void *pcm_alsa_click_samples(size_t *byte_size_out);

void uipod_menu_click(void)
{
    if (!global_settings.menu_click)
        return;
    if (global_status.volume <= sound_min(SOUND_VOLUME))
        return;

    if (!pcm_alsa_menu_click())
    {
        size_t sz = 0;
        const void *buf = pcm_alsa_click_samples(&sz);
        if (buf && sz > 0)
        {
            mixer_channel_stop(PCM_MIXER_CHAN_BEEP);
            mixer_channel_set_amplitude(PCM_MIXER_CHAN_BEEP, MIX_AMP_UNITY);
            mixer_channel_play_data(PCM_MIXER_CHAN_BEEP, NULL, buf, sz);
        }
    }
}

static int replaygain_setting_mode(int type)
{
    switch (type)
    {
    case REPLAYGAIN_SHUFFLE:
        type = global_settings.playlist_shuffle ?
            REPLAYGAIN_TRACK : REPLAYGAIN_ALBUM;
        /* fallthrough */
    case REPLAYGAIN_ALBUM:
    case REPLAYGAIN_TRACK:
    case REPLAYGAIN_OFF:
    default:
        break;
    }

    return type;
}

int id3_get_replaygain_mode(const struct mp3entry *id3)
{
    if (!id3)
        return -1;

    int type = replaygain_setting_mode(global_settings.replaygain_settings.type);
    return (type != REPLAYGAIN_TRACK && id3->album_gain != 0) ?
        REPLAYGAIN_ALBUM : (id3->track_gain != 0 ? REPLAYGAIN_TRACK : -1);
}

void replaygain_update(void)
{
    struct replaygain_settings settings = global_settings.replaygain_settings;
    settings.type = replaygain_setting_mode(settings.type);
    dsp_replaygain_set_settings(&settings);
}

void format_sound_value_ex(char *buf, size_t buf_sz, int snd, int val, bool skin_token)
{
    int numdec = sound_numdecimals(snd);
    const char *unit = sound_unit(snd);
    int physval = sound_val2phys(snd, val);

    unsigned int factor = ipow(10, numdec);
    if (factor == 0)
        factor = 1;

    unsigned int av = abs(physval);
    unsigned int i = av / factor;
    unsigned int d = av - i * factor;

    snprintf(buf, buf_sz, "%s%u%.*s%.*u%s%s", physval < 0 ? "-" : &" "[skin_token],
             i, numdec, ".", numdec, d, &" "[skin_token], skin_token ? "" : unit);
}

void format_sound_value(char *buf, size_t buf_sz, int snd, int val)
{
    format_sound_value_ex(buf, buf_sz, snd, val, false);
}

int read_line(int fd, char *buffer, int buffer_size)
{
    if (!buffer || buffer_size-- <= 0)
    {
        errno = EINVAL;
        return -1;
    }

    unsigned char rdbuf[32];
    off_t rdbufend = 0;
    int rdbufidx = 0;
    int count = 0;
    int num_read = 0;

    while (count < buffer_size)
    {
        if (rdbufidx >= rdbufend)
        {
            rdbufidx = 0;
            rdbufend = read(fd, rdbuf, sizeof(rdbuf));

            if (rdbufend <= 0)
                break;

            num_read += rdbufend;
        }

        int c = rdbuf[rdbufidx++];

        if (c == '\n')
            break;

        if (c == '\r')
            continue;

        buffer[count++] = c;
    }

    rdbufidx -= rdbufend;

    if (rdbufidx < 0)
    {
        num_read += rdbufidx;
        rdbufend = lseek(fd, rdbufidx, SEEK_CUR);
    }

    buffer[count] = '\0';

    return rdbufend >= 0 ? num_read : -1;
}

char *skip_whitespace(char *const str)
{
    char *s = str;
    while (isspace((unsigned char)*s))
        s++;
    return s;
}

int split_string(char *str, const char split_char, char *vector[], const int vector_length)
{
    int i;
    char sep[2] = { split_char, '\0' };
    char *e, *p = strtok_r(str, sep, &e);

    for (i = 0; i < vector_length; i++)
    {
        vector[i] = p;
        if (!p)
            break;
        p = strtok_r(NULL, sep, &e);
    }

    return i;
}

int string_option(const char *option, const char *const oplist[], bool ignore_case)
{
    const char *op;
    int (*cmp_fn)(const char *, const char *) = ignore_case ? &strcasecmp : &strcmp;
    for (int i = 0; (op = oplist[i]) != NULL; i++)
    {
        if (cmp_fn(op, option) == 0)
            return i;
    }
    return -1;
}

void fix_path_part(char *path, int offset, int count)
{
    static const char invalid_chars[] = "*/:<>?\\|";
    path += offset;

    for (int i = 0; i <= count; i++, path++)
    {
        if (*path == 0)
            return;
        if (*path == '"')
            *path = '\'';
        else if (strchr(invalid_chars, *path))
            *path = '_';
    }
}

int open_pathfmt(char *buf, size_t size, int oflag, const char *pathfmt, ...)
{
    va_list ap;
    va_start(ap, pathfmt);
    vsnprintf(buf, size, pathfmt, ap);
    va_end(ap);
    if ((oflag & O_PATH) == O_PATH)
        return -1;
    return open(buf, oflag, 0666);
}

int open_utf8(const char *pathname, int flags)
{
    ssize_t ret;
    int fd;
    unsigned char bom[BOM_UTF_8_SIZE];

    fd = open(pathname, flags, 0666);
    if (fd < 0)
        return fd;

    if (flags & (O_TRUNC | O_WRONLY))
    {
        ret = write(fd, BOM_UTF_8, BOM_UTF_8_SIZE);
    }
    else
    {
        ret = read(fd, bom, BOM_UTF_8_SIZE);
        if (ret == BOM_UTF_8_SIZE)
        {
            if (memcmp(bom, BOM_UTF_8, BOM_UTF_8_SIZE))
                lseek(fd, 0, SEEK_SET);
        }
    }

    if (ret < 0)
        close(fd);

    return ret >= 0 ? fd : -1;
}

#define NVOL_FRACBITS 16
#define NVOL_UNITY    (1L << NVOL_FRACBITS)

#define nvol_div(x, y) fp_div((x), (y), NVOL_FRACBITS)
#define nvol_mul(x, y) fp_mul((x), (y), NVOL_FRACBITS)
#define nvol_exp10(x)  fp_exp10((x), NVOL_FRACBITS)
#define nvol_log10(x)  fp_log10((x), NVOL_FRACBITS)

static long get_nvol_factor(void)
{
    long factor = 600L << NVOL_FRACBITS;
    long numdecimals = sound_numdecimals(SOUND_VOLUME);

    if (numdecimals == 0)
        factor /= 10;

    while (numdecimals-- > 1)
        factor *= 10;

    return factor;
}

long to_normalized_volume(long vol, long min_vol, long max_vol, long max_norm)
{
    long norm, min_norm;
    long factor = get_nvol_factor();

    vol      <<= NVOL_FRACBITS;
    min_vol  <<= NVOL_FRACBITS;
    max_vol  <<= NVOL_FRACBITS;
    max_norm <<= NVOL_FRACBITS;

    min_norm = nvol_exp10(nvol_div(min_vol - max_vol, factor));
    norm     = nvol_exp10(nvol_div(vol - max_vol, factor));
    norm     = nvol_div(norm - min_norm, NVOL_UNITY - min_norm);

    return nvol_mul(norm, max_norm) >> NVOL_FRACBITS;
}

long from_normalized_volume(long norm, long min_vol, long max_vol, long max_norm)
{
    long vol, min_norm;
    long factor = get_nvol_factor();

    norm     <<= NVOL_FRACBITS;
    min_vol  <<= NVOL_FRACBITS;
    max_vol  <<= NVOL_FRACBITS;
    max_norm <<= NVOL_FRACBITS;

    vol      = nvol_div(norm, max_norm);
    min_norm = nvol_exp10(nvol_div(min_vol - max_vol, factor));
    vol      = nvol_mul(vol, NVOL_UNITY - min_norm) + min_norm;
    vol      = nvol_mul(nvol_log10(vol), factor) + max_vol;

    return vol >> NVOL_FRACBITS;
}
