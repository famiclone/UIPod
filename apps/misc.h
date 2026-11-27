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
 * Slimmed non-UI audio/file/string helpers retained after Rockbox UI decommission.
 ****************************************************************************/
#ifndef MISC_H
#define MISC_H

#include <inttypes.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include "config.h"

int  read_line(int fd, char *buffer, int buffer_size);
int  fast_readline(int fd, char *buf, int buf_size, void *parameters,
                   int (*callback)(int n, char *buf, void *parameters));
bool settings_parseline(char *line, char **name, char **value);

#define BOM_UTF_8      "\xef\xbb\xbf"
#define BOM_UTF_8_SIZE 3
#define BOM_UTF_16_LE  "\xff\xfe"
#define BOM_UTF_16_BE  "\xfe\xff"
#define BOM_UTF_16_SIZE 2

int split_string(char *str, const char needle, char *vector[], int vector_length);
#ifndef O_PATH
#define O_PATH 0x2000
#endif

void fix_path_part(char *path, int offset, int count);
int  open_pathfmt(char *buf, size_t size, int oflag, const char *pathfmt, ...);
int  open_utf8(const char *pathname, int flags);
int  string_option(const char *option, const char *const oplist[], bool ignore_case);

#ifndef UIPOD_VOLUME_ADJUST_MODE_DEFINED
#define UIPOD_VOLUME_ADJUST_MODE_DEFINED
enum volume_adjust_mode
{
    VOLUME_ADJUST_DIRECT = 0,
    VOLUME_ADJUST_PERCEPTUAL
};
#endif

#define MIN_NORM_VOLUME_STEPS 10
#define MAX_NORM_VOLUME_STEPS 100

void setvol(void);
void set_normalized_volume(int vol);
int  get_normalized_volume(void);
int  get_normalized_volume_steps(void);
long to_normalized_volume(long vol, long min_vol, long max_vol, long max_norm);
long from_normalized_volume(long norm, long min_vol, long max_vol, long max_norm);

char *strrsplt(char *str, int c);
char *skip_whitespace(char *const str);
char *strip_extension(char *buffer, int buffer_size, const char *filename);

void beep_play(unsigned int frequency, unsigned int duration,
               unsigned int amplitude);

enum system_sound
{
    SOUND_KEYCLICK = 0,
    SOUND_TRACK_SKIP,
    SOUND_TRACK_NO_MORE,
    SOUND_LIST_EDGE_BEEP_WRAP,
    SOUND_LIST_EDGE_BEEP_NOWRAP,
};

void system_sound_play(enum system_sound sound);
void uipod_menu_click(void);

struct mp3entry;
int  id3_get_replaygain_mode(const struct mp3entry *id3);
void replaygain_update(void);

void format_sound_value(char *buf, size_t buf_sz, int snd, int val);
void format_sound_value_ex(char *buf, size_t buf_sz, int snd, int val, bool skin_token);

void audio_prev_or_restart(void);

#endif /* MISC_H */
