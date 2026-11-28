/***************************************************************************
 *             __________               __   ___.
 *   Open      \______   \ ____   ____ |  | _\_ |__   _______  ___
 *   Source     |       _//  _ \_/ ___\|  |/ /| __ \ /  _ \  \/  /
 *   Jukebox    |    |   (  <_> )  \___|    < | \_\ (  <_> > <  <
 *   Firmware   |____|_  /\____/ \___  >__|_ \|___  /\____/__/\_ \
 *                     \/            \/     \/    \/            \/
 *
 * Copyright (C) 2002 by wavey@wavey.org
 *
 * Headless stderr panic handler (Rockbox LCD panic dump removed in PR 1.4).
 ****************************************************************************/
#include "config.h"
#include <stdarg.h>
#include <stdio.h>
#include <string.h>
#include "debug.h"
#include "logf.h"
#include "panic.h"
#include "power.h"
#include "rbversion.h"
#include "system.h"
#ifdef HAVE_SDL
#include "system-sdl.h"
#endif

static char panic_buf[256];

void panicf(const char *fmt, ...)
{
    va_list ap;
    va_start(ap, fmt);
    vsnprintf(panic_buf, sizeof(panic_buf), fmt, ap);
    va_end(ap);

    fprintf(stderr, "\n*PANIC* (%s): %s\n", RBVERSION, panic_buf);
    fflush(stderr);

#ifdef ROCKBOX_HAS_LOGF
    int y = 0;
    logf_panic_dump(&y);
#endif

    DEBUGF("%s\n", panic_buf);

#ifdef HAVE_SDL
    sim_emergency_exit(1);
#else
    system_exception_wait();
    system_reboot();
    while (1)
        ;
#endif
}
