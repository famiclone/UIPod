//! Minimal board-support FFI bridge (`< 180 LOC`) for TrimUI Brick (`Linux`) & Android:
//! `backlight-target.c`, `power-target.c`, and `video-target.c` — zero Rockbox kernel/audio symbols.

#[cfg_attr(any(test, not(any(target_os = "linux", target_os = "android"))), allow(unused_imports))]
use std::ffi::{c_char, c_int, CStr, CString};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};

pub const RETROHH_VIDEO_MAX_CHAPTERS: usize = 99;
pub const RETROHH_VIDEO_MAX_TRACKS: usize = 16;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct RetrohhVideoTrack {
    pub stream_index: c_int,
    pub label: [c_char; 48],
    pub external: bool,
    pub ext_path: [c_char; 256],
}

impl Default for RetrohhVideoTrack {
    fn default() -> Self {
        Self { stream_index: -1, label: [0; 48], external: false, ext_path: [0; 256] }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct RetrohhVideoInfo {
    pub hevc: bool,
    pub width: c_int,
    pub height: c_int,
    pub ratio_num: c_int,
    pub ratio_den: c_int,
    pub chapter_ms: [c_int; RETROHH_VIDEO_MAX_CHAPTERS],
    pub chapters: c_int,
    pub audio_tracks: [RetrohhVideoTrack; RETROHH_VIDEO_MAX_TRACKS],
    pub audio_count: c_int,
    pub sub_tracks: [RetrohhVideoTrack; RETROHH_VIDEO_MAX_TRACKS],
    pub sub_count: c_int,
}

impl Default for RetrohhVideoInfo {
    fn default() -> Self {
        Self {
            hevc: false, width: 0, height: 0, ratio_num: 0, ratio_den: 0,
            chapter_ms: [0; RETROHH_VIDEO_MAX_CHAPTERS], chapters: 0,
            audio_tracks: [RetrohhVideoTrack::default(); RETROHH_VIDEO_MAX_TRACKS], audio_count: 0,
            sub_tracks: [RetrohhVideoTrack::default(); RETROHH_VIDEO_MAX_TRACKS], sub_count: 0,
        }
    }
}

static IS_HEADLESS: AtomicBool = AtomicBool::new(false);
static DRAWABLE_W: AtomicI32 = AtomicI32::new(1024);
static DRAWABLE_H: AtomicI32 = AtomicI32::new(768);
static VIDEO_THROUGH_ON: AtomicBool = AtomicBool::new(false);
static VIDEO_OVERLAY_ROWS: AtomicI32 = AtomicI32::new(0);
static STUB_PANEL_DARK: AtomicBool = AtomicBool::new(false);
static STUB_ASYNC_WAKE_MODE: AtomicBool = AtomicBool::new(false);
static STUB_WOKE_FLAG: AtomicBool = AtomicBool::new(false);
static STUB_BRIGHTNESS: AtomicI32 = AtomicI32::new(12);
static STUB_CPU_KHZ: AtomicI32 = AtomicI32::new(0);
static STUB_CHARGE_LIMIT: AtomicI32 = AtomicI32::new(80);
static STUB_BL_WRITES: AtomicU64 = AtomicU64::new(0);
static STUB_HW_READS: AtomicU64 = AtomicU64::new(0);

#[no_mangle]
pub extern "C" fn uipod_hw_is_headless() -> bool { IS_HEADLESS.load(Ordering::Acquire) }

#[no_mangle]
pub unsafe extern "C" fn uipod_hw_get_drawable_size(out_w: *mut c_int, out_h: *mut c_int) {
    if !out_w.is_null() { unsafe { *out_w = DRAWABLE_W.load(Ordering::Acquire) }; }
    if !out_h.is_null() { unsafe { *out_h = DRAWABLE_H.load(Ordering::Acquire) }; }
}

#[no_mangle]
pub extern "C" fn uipod_hw_set_video_through(on: bool, overlay_rows: c_int) {
    VIDEO_THROUGH_ON.store(on, Ordering::Release);
    VIDEO_OVERLAY_ROWS.store(overlay_rows, Ordering::Release);
}

pub fn set_headless_flag(h: bool) { IS_HEADLESS.store(h, Ordering::Release); }
pub fn set_drawable_size_atomic(w: i32, h: i32) {
    DRAWABLE_W.store(w.max(1), Ordering::Release);
    DRAWABLE_H.store(h.max(1), Ordering::Release);
}
pub fn reset_stub_hw_counters() {
    STUB_BL_WRITES.store(0, Ordering::Release);
    STUB_HW_READS.store(0, Ordering::Release);
    STUB_WOKE_FLAG.store(false, Ordering::Release);
}
pub fn stub_hw_counters() -> (u64, u64) { (STUB_BL_WRITES.load(Ordering::Acquire), STUB_HW_READS.load(Ordering::Acquire)) }
#[cfg(test)]
pub fn set_stub_async_wake_mode(on: bool) {
    STUB_ASYNC_WAKE_MODE.store(on, Ordering::Release);
    if !on {
        STUB_WOKE_FLAG.store(false, Ordering::Release);
    }
}

#[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
mod raw_hw {
    use super::*;
    extern "C" {
        pub fn backlight_hw_init() -> bool;
        pub fn backlight_hw_on();
        pub fn backlight_hw_off();
        pub fn backlight_hw_brightness(brightness: c_int);
        pub fn backlight_hw_complete_wake();
        pub fn backlight_hw_has_woke_flag() -> bool;
        pub fn backlight_hw_take_woke_flag() -> bool;
        pub fn backlight_hw_is_panel_dark() -> bool;
        pub fn retrohh_power_init();
        pub fn power_get_battery_capacity_int() -> c_int;
        pub fn charging_state() -> bool;
        pub fn retrohh_usb_host_connected() -> bool;
        pub fn retrohh_cpu_get_choice() -> c_int;
        pub fn retrohh_cpu_set_choice(khz: c_int);
        pub fn retrohh_cpu_hold_dynamic();
        pub fn retrohh_cpu_release_dynamic();
        pub fn retrohh_charge_limit_hidden() -> bool;
        pub fn retrohh_charge_limit_get_target() -> c_int;
        pub fn retrohh_charge_limit_cycle(dir: c_int);
        pub fn trimui_deep_sleep();
        pub fn trimui_safe_poweroff();
        pub fn retrohh_video_probe(path: *const c_char, info: *mut RetrohhVideoInfo) -> bool;
        pub fn retrohh_video_start(path: *const c_char, start_ms: c_int) -> bool;
        pub fn retrohh_video_stop();
        pub fn retrohh_video_running() -> bool;
        pub fn retrohh_video_status(pos_ms: *mut c_int, dur_ms: *mut c_int, playing: *mut bool) -> bool;
        pub fn retrohh_video_pause(paused: bool);
        pub fn retrohh_video_seek(pos_ms: c_int);
        pub fn retrohh_video_set_aspect(info: *const RetrohhVideoInfo, aspect: c_int);
        pub fn retrohh_video_set_audio_track(track_ordinal: c_int) -> bool;
        pub fn retrohh_video_extract_subtitle_srt(video_path: *const c_char, sub: *const RetrohhVideoTrack, out_srt: *mut c_char, cap: usize) -> bool;
    }
}

pub fn hw_init() {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe { let _ = raw_hw::backlight_hw_init(); raw_hw::retrohh_power_init(); }
}

pub fn hw_is_panel_dark() -> bool {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe { return raw_hw::backlight_hw_is_panel_dark(); }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    STUB_PANEL_DARK.load(Ordering::Acquire)
}

pub fn hw_backlight_on() {
    if !hw_is_panel_dark() { return; }
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe { raw_hw::backlight_hw_on(); }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        if STUB_ASYNC_WAKE_MODE.load(Ordering::Acquire) {
            STUB_WOKE_FLAG.store(true, Ordering::Release);
        } else {
            STUB_PANEL_DARK.store(false, Ordering::Release);
        }
        STUB_BL_WRITES.fetch_add(1, Ordering::AcqRel);
    }
}

pub fn hw_backlight_off() {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe { raw_hw::backlight_hw_off(); }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        STUB_WOKE_FLAG.store(false, Ordering::Release);
        STUB_PANEL_DARK.store(true, Ordering::Release);
    }
}

pub fn hw_set_brightness(step: i32) {
    let clamped = step.clamp(1, 17);
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe { raw_hw::backlight_hw_brightness(clamped); }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    STUB_BRIGHTNESS.store(clamped, Ordering::Release);
}

pub fn hw_complete_wake() {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe { raw_hw::backlight_hw_complete_wake(); }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    STUB_PANEL_DARK.store(false, Ordering::Release);
}
pub fn hw_has_woke_flag() -> bool {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe { return raw_hw::backlight_hw_has_woke_flag(); }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    STUB_WOKE_FLAG.load(Ordering::Acquire)
}
pub fn hw_take_woke_flag() -> bool {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe { return raw_hw::backlight_hw_take_woke_flag(); }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    STUB_WOKE_FLAG.swap(false, Ordering::AcqRel)
}
pub fn hw_battery_status() -> (u8, bool) { #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))] unsafe { return (raw_hw::power_get_battery_capacity_int().clamp(0, 100) as u8, raw_hw::charging_state()); } #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))] { STUB_HW_READS.fetch_add(1, Ordering::AcqRel); (87, false) } }
pub fn hw_usb_host_connected() -> bool { #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))] unsafe { return raw_hw::retrohh_usb_host_connected(); } #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))] { STUB_HW_READS.fetch_add(1, Ordering::AcqRel); false } }
pub fn hw_cpu_get_khz() -> i32 { #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))] unsafe { return raw_hw::retrohh_cpu_get_choice(); } #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))] STUB_CPU_KHZ.load(Ordering::Acquire) }
pub fn hw_cpu_set_khz(khz: i32) { #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))] unsafe { raw_hw::retrohh_cpu_set_choice(khz); } #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))] STUB_CPU_KHZ.store(khz, Ordering::Release); }
pub fn hw_cpu_hold_dynamic(hold: bool) { #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))] unsafe { if hold { raw_hw::retrohh_cpu_hold_dynamic(); } else { raw_hw::retrohh_cpu_release_dynamic(); } } let _ = hold; }
pub fn hw_charge_limit_pct() -> Option<u8> { #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))] unsafe { if raw_hw::retrohh_charge_limit_hidden() { return None; } let v = raw_hw::retrohh_charge_limit_get_target(); return (v > 0).then_some(v.clamp(50, 100) as u8); } #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))] { STUB_HW_READS.fetch_add(1, Ordering::AcqRel); Some(STUB_CHARGE_LIMIT.load(Ordering::Acquire).clamp(50, 100) as u8) } }
pub fn hw_charge_limit_cycle(dir: i8) { #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))] unsafe { raw_hw::retrohh_charge_limit_cycle(dir as c_int); } #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))] { let _ = dir; STUB_CHARGE_LIMIT.store(90, Ordering::Release); } }
pub fn hw_deep_sleep() { #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))] unsafe { raw_hw::trimui_deep_sleep(); } }
pub fn hw_safe_poweroff() { #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))] unsafe { raw_hw::trimui_safe_poweroff(); } }
pub fn hw_video_probe(path: &str) -> Option<RetrohhVideoInfo> { #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))] unsafe { let cs = CString::new(path).ok()?; let mut info = RetrohhVideoInfo::default(); return raw_hw::retrohh_video_probe(cs.as_ptr(), &mut info).then_some(info); } #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))] { let _ = path; None } }
pub fn hw_video_start(target: &str, start_ms: i32) -> bool { #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))] unsafe { return CString::new(target).ok().is_some_and(|cs| raw_hw::retrohh_video_start(cs.as_ptr(), start_ms)); } #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))] { let _ = (target, start_ms); false } }
pub fn hw_video_stop() { #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))] unsafe { raw_hw::retrohh_video_stop(); } }
pub fn hw_video_status() -> Option<(u32, u32, bool)> { #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))] unsafe { if !raw_hw::retrohh_video_running() { return None; } let (mut p, mut d, mut pl) = (0, 0, false); return if raw_hw::retrohh_video_status(&mut p, &mut d, &mut pl) { Some((p.max(0) as u32, d.max(0) as u32, pl)) } else { Some((0, 0, true)) }; } #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))] None }
pub fn hw_video_pause(paused: bool) { #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))] unsafe { raw_hw::retrohh_video_pause(paused); } let _ = paused; }
pub fn hw_video_seek(pos_ms: i32) { #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))] unsafe { raw_hw::retrohh_video_seek(pos_ms); } let _ = pos_ms; }
pub fn hw_video_set_aspect(info: &RetrohhVideoInfo, stretch: bool) { #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))] unsafe { raw_hw::retrohh_video_set_aspect(info, i32::from(stretch)); } let _ = (info, stretch); }
pub fn hw_video_set_audio_track(ord: i32) -> bool { #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))] unsafe { return raw_hw::retrohh_video_set_audio_track(ord); } #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))] { let _ = ord; false } }
pub fn hw_video_extract_srt(video_path: &str, sub_ord: i32, info: &RetrohhVideoInfo) -> Option<String> { #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))] unsafe { let idx = usize::try_from(sub_ord).ok().filter(|&i| i < (info.sub_count as usize).min(RETROHH_VIDEO_MAX_TRACKS))?; let vp = CString::new(video_path).ok()?; let mut out = [0 as c_char; 512]; return raw_hw::retrohh_video_extract_subtitle_srt(vp.as_ptr(), &info.sub_tracks[idx], out.as_mut_ptr(), out.len()).then(|| CStr::from_ptr(out.as_ptr()).to_string_lossy().into_owned()); } #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))] { let _ = (video_path, sub_ord, info); None } }
