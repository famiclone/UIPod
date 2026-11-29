#ifndef RBCODECCONFIG_H_INCLUDED
#define RBCODECCONFIG_H_INCLUDED

/* Explicit path to avoid issues with name clashes (libopus) */
#include "../firmware/export/config.h"

#ifndef __ASSEMBLER__

/* NULL, offsetof, size_t */
#include <stddef.h>
#include <sys/types.h>
#include <unistd.h>
#include <fcntl.h>

/* {,u}int{8,16,32,64}_t, intptr_t, uintptr_t, bool, true, false, swap16,
 * swap32, hto{be,le}{16,32}, {be,le}toh{16,32}, ROCKBOX_{BIG,LITTLE}_ENDIAN,
 * {,U}INT{8,16,32,64}_{MIN,MAX} */
#include "system.h"

/* MAX_PATH */
#include "fs_defines.h"

#ifndef HZ
#define HZ 100
#endif

#endif

#define DSP_OUT_MIN_HZ      8000
#define DSP_OUT_MAX_HZ      192000
#define DSP_OUT_DEFAULT_HZ  48000

#endif
