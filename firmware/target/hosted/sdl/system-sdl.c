/***************************************************************************
 *             __________               __   ___.
 *   Open      \______   \ ____   ____ |  | _\_ |__   _______  ___
 *   Source     |       _//  _ \_/ ___\|  |/ /| __ \ /  _ \  \/  /
 *   Jukebox    |    |   (  <_> )  \___|    < | \_\ (  <_> > <  <
 *   Firmware   |____|_  /\____/ \___  >__|_ \|___  /\____/__/\_ \
 *                     \/            \/     \/    \/            \/
 *
 * Copyright (C) 2006 by Daniel Everton <dan@iocaine.org>
 *
 * Slimmed headless SDL timer + crash handler runtime (`uipod-host-sdl` owns
 * SDL_INIT_VIDEO, the OpenGL ES 3.0 window, and SDL event polling).
 ****************************************************************************/
#include <SDL.h>
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#ifdef __unix__
#include <fcntl.h>
#include <signal.h>
#include <sys/syscall.h>
#include <ucontext.h>
#include <unistd.h>
#endif

#include "debug.h"
#include "kernel.h"
#include "panic.h"
#include "system-sdl.h"
#include "system.h"

#define SIMULATOR_DEFAULT_ROOT "simdisk"

const char *audiodev     = NULL;
const char *sim_root_dir = SIMULATOR_DEFAULT_ROOT;
bool        sim_alarm_wakeup = false;

void sdl_sys_quit(void)
{
    sys_poweroff();
}

void power_off(void)
{
    sim_do_exit();
}

void sim_emergency_exit(int code)
{
#ifdef __unix__
    const char *sock_env = getenv("UIPOD_SOCK_PATH");
    const char *pid_env  = getenv("UIPOD_PID_PATH");
    unlink((sock_env && sock_env[0]) ? sock_env : "/tmp/uipod.sock");
    unlink((pid_env && pid_env[0]) ? pid_env : "/tmp/uipod.pid");
    _exit(code);
#else
    exit(code);
#endif
}

void sim_do_exit(void)
{
    sim_kernel_shutdown();
    SDL_Quit();
    exit(EXIT_SUCCESS);
}

#ifdef __unix__
static void crash_handler(int sig, siginfo_t *info, void *ctx)
{
    unsigned long pc = 0;
    char buf[1024];
    ssize_t n;
    int fd;

#if defined(__aarch64__)
    pc = ((ucontext_t *)ctx)->uc_mcontext.pc;
#elif defined(__arm__)
    pc = ((ucontext_t *)ctx)->uc_mcontext.arm_pc;
#else
    (void)ctx;
#endif

    static volatile sig_atomic_t depth;

    dprintf(STDERR_FILENO,
            "\n*** signal %d (entry #%d)  si_code %d  addr/pid %p  pc 0x%lx  tid %ld ***\n",
            sig, (int)++depth, info->si_code, info->si_addr, pc,
            (long)syscall(SYS_gettid));

    if (depth > 1)
    {
        signal(sig, SIG_DFL);
        return;
    }

    fd = open("/proc/self/maps", O_RDONLY);
    if (fd >= 0)
    {
        dprintf(STDERR_FILENO, "--- maps ---\n");
        while ((n = read(fd, buf, sizeof buf)) > 0)
            if (write(STDERR_FILENO, buf, n) < 0)
                break;
        close(fd);
        dprintf(STDERR_FILENO, "--- end maps ---\n");
    }

    signal(sig, SIG_DFL);
}
#endif

uintptr_t *stackbegin;
uintptr_t *stackend;

void system_init(void)
{
    uintptr_t dummy_stack_anchor = 0;
    stackbegin = stackend = &dummy_stack_anchor;

#ifdef __unix__
    {
        sigset_t usr1_mask;
        sigemptyset(&usr1_mask);
        sigaddset(&usr1_mask, SIGUSR1);
        pthread_sigmask(SIG_BLOCK, &usr1_mask, NULL);
    }

    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_sigaction = crash_handler;
    sa.sa_flags = SA_SIGINFO;
    sigaction(SIGSEGV, &sa, NULL);
    sigaction(SIGBUS,  &sa, NULL);
    sigaction(SIGABRT, &sa, NULL);
#endif

#ifdef __ANDROID__
    /* Keep audio playing when the handheld screen turns off or app backgrounds */
    SDL_SetHint(SDL_HINT_ANDROID_BLOCK_ON_PAUSE, "0");
    SDL_SetHint(SDL_HINT_ANDROID_BLOCK_ON_PAUSE_PAUSEAUDIO, "0");
#endif
    SDL_SetHint("SDL_ACCELEROMETER_AS_JOYSTICK", "0");

    if (!(SDL_WasInit(SDL_INIT_TIMER) & SDL_INIT_TIMER))
    {
        if (SDL_InitSubSystem(SDL_INIT_TIMER))
            panicf("%s", SDL_GetError());
    }
}

void system_reboot(void)
{
    sim_do_exit();
}

void system_exception_wait(void)
{
    system_reboot();
}

int hostfs_init(void)
{
    return 0;
}

#ifdef HAVE_STORAGE_FLUSH
int hostfs_flush(void)
{
#ifdef __unix__
    sync();
#endif
    return 0;
}
#endif

void sys_handle_argv(int argc, char *argv[])
{
    if (argc <= 1 || !argv)
        return;

    for (int x = 1; x < argc; x++)
    {
        if (!argv[x])
            continue;

        if (!strcmp("--zoom", argv[x]))
        {
            if (x + 1 < argc)
                x++;
        }
        else if (!strcmp("--alarm", argv[x]))
        {
            sim_alarm_wakeup = true;
        }
        else if (!strcmp("--root", argv[x]))
        {
            if (x + 1 < argc)
                sim_root_dir = argv[++x];
        }
        else if (!strcmp("--audiodev", argv[x]))
        {
            if (x + 1 < argc)
                audiodev = argv[++x];
        }
        /* Ignore `--daemon`, `--client`, and any Rust-owned CLI flags without exiting */
    }
}
