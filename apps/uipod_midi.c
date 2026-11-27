/***************************************************************************
 * UIPod: MIDI SoundFont (.sf2) persistence (`soundfont.cfg` -> `uipod-codecs`).
 *
 * Bundled default SoundFont: `Mobile_0100_base.sf2` (embedded in `uipod-codecs`).
 * Custom `.sf2` selection UI lives in pure Rust (`uipod-core`); this module
 * handles early boot restore and live `.sf2` hot-swapping into `MidiDecoder`.
 ****************************************************************************/
#include "config.h"

#include <stdbool.h>
#include <stddef.h>
#include <stdio.h>
#include <string.h>
#include <strings.h>

#include "file.h"
#include "rbpaths.h"
#include "uipod_legacy_audio_bridge.h"
#include "uipod_midi.h"
#include "uipod_rs_codecs.h"

#define SOUNDFONT_CFG_PATH ROCKBOX_DIR "/soundfont.cfg"

bool uipod_midi_is_midi_path(const char *path)
{
    if (!path || !path[0])
        return false;
    const char *dot = strrchr(path, '.');
    if (!dot || !dot[1])
        return false;
    return strcasecmp(dot, ".mid") == 0 ||
           strcasecmp(dot, ".midi") == 0 ||
           strcasecmp(dot, ".kar") == 0 ||
           strcasecmp(dot, ".rmi") == 0;
}

static void save_soundfont_cfg(const char *sf2_path)
{
    if (!sf2_path || !sf2_path[0])
    {
        remove(SOUNDFONT_CFG_PATH);
        return;
    }
    int fd = open(SOUNDFONT_CFG_PATH, O_WRONLY | O_CREAT | O_TRUNC, 0666);
    if (fd >= 0)
    {
        size_t len = strlen(sf2_path);
        write(fd, sf2_path, len);
        write(fd, "\n", 1);
        close(fd);
    }
}

void uipod_midi_init(void)
{
    int fd = open(SOUNDFONT_CFG_PATH, O_RDONLY);
    if (fd < 0)
    {
        uipod_rs_midi_set_soundfont("");
        return;
    }

    char buf[MAX_PATH];
    ssize_t n = read(fd, buf, sizeof(buf) - 1);
    close(fd);
    if (n <= 0)
    {
        uipod_rs_midi_set_soundfont("");
        return;
    }
    buf[n] = '\0';
    for (ssize_t i = 0; i < n; i++)
    {
        if (buf[i] == '\r' || buf[i] == '\n')
        {
            buf[i] = '\0';
            break;
        }
    }

    if (!buf[0] || !file_exists(buf) || !uipod_rs_midi_set_soundfont(buf))
        uipod_rs_midi_set_soundfont("");
}

bool uipod_midi_apply_soundfont(const char *sf2_path)
{
    const char *target = sf2_path ? sf2_path : "";
    if (!uipod_rs_midi_set_soundfont(target))
    {
        uipod_rs_host_toast("Failed to load SoundFont");
        return false;
    }
    save_soundfont_cfg(target);
    return true;
}
