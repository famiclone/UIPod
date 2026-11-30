/***************************************************************************
 * UIPod: TrimUI Brick (sunxi disp2 MIPI-DSI) & Android Window Backlight
 * Decoupled from Rockbox kernel/IRQ locks: uses POSIX pthread_mutex_t +
 * pthread_cond_t (CLOCK_MONOTONIC) and lock-free C11/GCC atomics.
 ****************************************************************************/
#include <stdbool.h>
#include "config.h"
#include "backlight-target.h"

extern bool uipod_hw_is_headless(void);

static volatile int s_panel_dark = 0;
static volatile int s_hw_woke    = 0;

static inline void set_panel_dark(bool dark)
{
    __atomic_store_n(&s_panel_dark, dark ? 1 : 0, __ATOMIC_RELEASE);
}

bool backlight_hw_is_panel_dark(void)
{
    return __atomic_load_n(&s_panel_dark, __ATOMIC_ACQUIRE) != 0;
}

bool backlight_hw_has_woke_flag(void)
{
    return __atomic_load_n(&s_hw_woke, __ATOMIC_ACQUIRE) != 0;
}

bool backlight_hw_take_woke_flag(void)
{
    return __atomic_exchange_n(&s_hw_woke, 0, __ATOMIC_ACQ_REL) != 0;
}

#ifdef __ANDROID__
#include <jni.h>
#include <SDL.h>

static void android_set_window_brightness(int step)
{
    JNIEnv *env = (JNIEnv *)SDL_AndroidGetJNIEnv();
    if (!env)
        return;
    jclass cls = (*env)->FindClass(env, "dev/famiclone/uipod/UIPodActivity");
    if (!cls)
    {
        (*env)->ExceptionClear(env);
        return;
    }
    jmethodID mid = (*env)->GetStaticMethodID(env, cls, "setAppBrightness", "(I)V");
    if (mid)
        (*env)->CallStaticVoidMethod(env, cls, mid, (jint)step);
    else
        (*env)->ExceptionClear(env);
    (*env)->DeleteLocalRef(env, cls);
}

static int s_saved_step = DEFAULT_BRIGHTNESS_SETTING;

bool backlight_hw_init(void)
{
    set_panel_dark(false);
    return true;
}

void backlight_hw_on(void)
{
    if (!backlight_hw_is_panel_dark())
        return;
    set_panel_dark(false);
    android_set_window_brightness(s_saved_step);
}

void backlight_hw_off(void)
{
    set_panel_dark(true);
    android_set_window_brightness(0);
}

void backlight_hw_brightness(int brightness)
{
    if (brightness > MAX_BRIGHTNESS_SETTING)
        brightness = MAX_BRIGHTNESS_SETTING;
    if (brightness < MIN_BRIGHTNESS_SETTING)
        brightness = MIN_BRIGHTNESS_SETTING;
    s_saved_step = brightness;
    android_set_window_brightness(brightness);
}

void backlight_hw_complete_wake(void)
{
}

#else /* !__ANDROID__ */

#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <time.h>
#include <unistd.h>
#include "sysfs.h"

typedef enum {
    BL_TYPE1 = 0,
    BL_TYPE2 = 1,
} backlight_t;

static char *get_bl_env(const char *env_key)
{
    char *p = getenv(env_key);
    return (p && *p) ? p : NULL;
}

static void set_type1_brightness(int value)
{
    sysfs_set_string(get_bl_env("SYSFS_BL_COMMAND"), get_bl_env("BL_COMMAND"));
    sysfs_set_string(get_bl_env("SYSFS_BL_NAME"), get_bl_env("BL_NAME"));
    sysfs_set_int(get_bl_env("SYSFS_BL_PARAM"), value);
    sysfs_set_int(get_bl_env("SYSFS_BL_START"), 1);
}

static void set_type1_lcd(const char *cmd_env)
{
    char *cmd = get_bl_env(cmd_env);
    if (!cmd)
        return;
    sysfs_set_string(get_bl_env("SYSFS_BL_COMMAND"), cmd);
    sysfs_set_string(get_bl_env("SYSFS_BL_NAME"), get_bl_env("BL_NAME"));
    sysfs_set_int(get_bl_env("SYSFS_BL_START"), 1);
}

static void set_type2_brightness(int value)
{
    sysfs_set_int(get_bl_env("SYSFS_BL_BRIGHTNESS"), value);
}

static int get_type2_bl_step(void)
{
    int max = 0;
    if (!sysfs_get_int(get_bl_env("SYSFS_BL_MAX"), &max))
        return 0;
    return max / 17;
}

static backlight_t get_type(void)
{
    char *bl_type = getenv("BL_TYPE");
    if (!bl_type)
        return BL_TYPE1;
    if (strcmp(bl_type, "TYPE2") == 0)
        return BL_TYPE2;
    return BL_TYPE1;
}

static pthread_mutex_t s_bl_mtx = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t  s_bl_cond;
static bool s_worker_ready = false;
static bool s_want_on      = true;
static bool s_hw_on_state  = true;
static int  s_want_step    = -1;
static bool s_present_done = true;
static int  last_bl        = 1;

static void hw_apply_brightness_sync(backlight_t type, int step)
{
    switch (type)
    {
        case BL_TYPE1: set_type1_brightness(step * 15); break;
        case BL_TYPE2: set_type2_brightness(step * get_type2_bl_step()); break;
    }
}

static void hw_apply_off_sync(backlight_t type)
{
    switch (type)
    {
        case BL_TYPE1: set_type1_brightness(0); break;
        case BL_TYPE2: sysfs_set_int(get_bl_env("SYSFS_BL_POWER"), 1); break;
    }
    if (type == BL_TYPE1)
        set_type1_lcd("LCD_OFF_COMMAND");
}

static void add_ms_to_timespec(struct timespec *ts, long add_ms)
{
    ts->tv_sec += add_ms / 1000;
    ts->tv_nsec += (add_ms % 1000) * 1000000L;
    if (ts->tv_nsec >= 1000000000L)
    {
        ts->tv_sec += 1;
        ts->tv_nsec -= 1000000000L;
    }
}

static void *bl_worker_fn(void *arg)
{
    (void)arg;
    bool hw_on   = true;
    int  hw_step = -1;

    for (;;)
    {
        pthread_mutex_lock(&s_bl_mtx);
        while (!((!s_want_on && hw_on) ||
                 (s_want_on && !hw_on) ||
                 (s_want_on && hw_on && s_want_step > 0 && s_want_step != hw_step)))
        {
            pthread_cond_wait(&s_bl_cond, &s_bl_mtx);
        }

        if (!s_want_on && hw_on)
        {
            s_hw_on_state = false;
            pthread_mutex_unlock(&s_bl_mtx);
            hw_apply_off_sync(get_type());
            hw_on   = false;
            hw_step = -1;
            continue;
        }

        if (s_want_on && !hw_on)
        {
            s_present_done = false;
            pthread_mutex_unlock(&s_bl_mtx);

            backlight_t type = get_type();
            if (type == BL_TYPE1)
                set_type1_lcd("LCD_ON_COMMAND");
            hw_on = true;

            pthread_mutex_lock(&s_bl_mtx);
            s_hw_on_state = true;
            if (!s_want_on)
            {
                pthread_mutex_unlock(&s_bl_mtx);
                continue;
            }
            pthread_mutex_unlock(&s_bl_mtx);

            /* Notify main GL thread to flip panel_dark=false and present Frame before lighting LED */
            __atomic_store_n(&s_hw_woke, 1, __ATOMIC_RELEASE);

            pthread_mutex_lock(&s_bl_mtx);
            struct timespec deadline;
            clock_gettime(CLOCK_MONOTONIC, &deadline);
            add_ms_to_timespec(&deadline, 50);
            while (s_want_on && !s_present_done)
            {
                if (pthread_cond_timedwait(&s_bl_cond, &s_bl_mtx, &deadline) == ETIMEDOUT)
                    break;
            }
            if (!s_want_on)
            {
                pthread_mutex_unlock(&s_bl_mtx);
                continue;
            }
            int step = (s_want_step > 0) ? s_want_step : DEFAULT_BRIGHTNESS_SETTING;
            pthread_mutex_unlock(&s_bl_mtx);

            if (type == BL_TYPE2)
                sysfs_set_int(get_bl_env("SYSFS_BL_POWER"), 0);
            hw_apply_brightness_sync(type, step);
            hw_step = step;
            continue;
        }

        int step = s_want_step;
        pthread_mutex_unlock(&s_bl_mtx);
        if (step > 0)
        {
            hw_apply_brightness_sync(get_type(), step);
            hw_step = step;
        }
    }
    return NULL;
}

bool backlight_hw_init(void)
{
    set_panel_dark(false);
    s_want_on      = true;
    s_hw_on_state  = true;
    s_want_step    = -1;
    s_present_done = true;

    pthread_condattr_t attr;
    pthread_condattr_init(&attr);
    pthread_condattr_setclock(&attr, CLOCK_MONOTONIC);
    if (pthread_cond_init(&s_bl_cond, &attr) == 0)
    {
        pthread_t tid;
        pthread_attr_t tattr;
        pthread_attr_init(&tattr);
        pthread_attr_setdetachstate(&tattr, PTHREAD_CREATE_DETACHED);
        if (pthread_create(&tid, &tattr, bl_worker_fn, NULL) == 0)
            s_worker_ready = true;
        pthread_attr_destroy(&tattr);
    }
    pthread_condattr_destroy(&attr);
    return true;
}

void backlight_hw_complete_wake(void)
{
    if (!s_worker_ready)
        return;

    bool should_present = false;
    pthread_mutex_lock(&s_bl_mtx);
    if (s_want_on)
        should_present = true;
    pthread_mutex_unlock(&s_bl_mtx);

    if (should_present)
        set_panel_dark(false);

    pthread_mutex_lock(&s_bl_mtx);
    s_present_done = true;
    pthread_cond_signal(&s_bl_cond);
    pthread_mutex_unlock(&s_bl_mtx);
}

void backlight_hw_on(void)
{
    if (uipod_hw_is_headless())
        return;
    if (!backlight_hw_is_panel_dark())
        return;

    if (!s_worker_ready)
    {
        if (last_bl != 1)
        {
            backlight_t type = get_type();
            if (type == BL_TYPE1)
                set_type1_lcd("LCD_ON_COMMAND");
            set_panel_dark(false);
            switch (type)
            {
                case BL_TYPE1:
                    set_type1_brightness(((s_want_step > 0) ? s_want_step : DEFAULT_BRIGHTNESS_SETTING) * 15);
                    break;
                case BL_TYPE2:
                    sysfs_set_int(get_bl_env("SYSFS_BL_POWER"), 0);
                    break;
            }
            last_bl = 1;
        }
        return;
    }

    bool already_awake = false;
    bool notify_woke   = false;
    pthread_mutex_lock(&s_bl_mtx);
    if (s_hw_on_state)
    {
        if (s_present_done)
            already_awake = true;
        else
            notify_woke = true;
    }
    s_want_on = true;
    pthread_cond_signal(&s_bl_cond);
    pthread_mutex_unlock(&s_bl_mtx);

    if (already_awake)
        set_panel_dark(false);
    else if (notify_woke)
        __atomic_store_n(&s_hw_woke, 1, __ATOMIC_RELEASE);
}

void backlight_hw_off(void)
{
    if (uipod_hw_is_headless())
        return;
    __atomic_store_n(&s_hw_woke, 0, __ATOMIC_RELEASE);
    set_panel_dark(true);

    if (!s_worker_ready)
    {
        if (last_bl != 0)
        {
            hw_apply_off_sync(get_type());
            last_bl = 0;
        }
        return;
    }

    pthread_mutex_lock(&s_bl_mtx);
    s_want_on = false;
    pthread_cond_signal(&s_bl_cond);
    pthread_mutex_unlock(&s_bl_mtx);
}

void backlight_hw_brightness(int brightness)
{
    if (uipod_hw_is_headless())
        return;
    if (brightness > MAX_BRIGHTNESS_SETTING)
        brightness = MAX_BRIGHTNESS_SETTING;
    if (brightness < MIN_BRIGHTNESS_SETTING)
        brightness = MIN_BRIGHTNESS_SETTING;

    if (!s_worker_ready)
    {
        hw_apply_brightness_sync(get_type(), brightness);
        return;
    }

    pthread_mutex_lock(&s_bl_mtx);
    s_want_step = brightness;
    pthread_cond_signal(&s_bl_cond);
    pthread_mutex_unlock(&s_bl_mtx);
}

#endif /* !__ANDROID__ */
