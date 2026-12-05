//! Direct Main-Thread SDL2 + OpenGL ES 3.0 Window, Input Translation, Raw BGR Blitter,
//! Screen Blanking / Power Key State Machine, and Linux `evdev` + `inotify` Hardware Watchers.

#[cfg_attr(
    any(test, not(any(target_os = "linux", target_os = "android"))),
    allow(unused_imports)
)]
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::{Path, PathBuf};

use uipod_core::btn;
use uipod_ui::{UiEngine, VizEngine};

#[cfg_attr(
    any(test, not(any(target_os = "linux", target_os = "android"))),
    allow(unused_imports)
)]
use crate::hw_bridge::{
    hw_backlight_off as c_hw_backlight_off, hw_backlight_on as c_hw_backlight_on,
    hw_complete_wake as c_hw_complete_wake, hw_has_woke_flag as c_hw_has_woke_flag,
    hw_is_panel_dark as c_hw_is_panel_dark, hw_take_woke_flag as c_hw_take_woke_flag,
    set_drawable_size_atomic,
};
#[cfg_attr(
    any(test, not(any(target_os = "linux", target_os = "android"))),
    allow(unused_imports)
)]
use crate::runtime_state::{active_engine, set_analog_sticks_atomic};
use crate::daemon::read_brick_hold_locked;

pub const LOGICAL_W: u32 = 1024;
pub const LOGICAL_H: u32 = 768;
pub const POWER_LONG_PRESS_MS: u64 = 1_500;
const STICK_PRESS_DEADZONE: i32 = 4500;
const STICK_RELEASE_DEADZONE: i32 = 2200;
#[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
const TRIGGER_THRESHOLD: i32 = 8000;

#[derive(Debug, Default)]
pub struct PolledInputBatch {
    pub quit_requested: bool,
    pub poweroff_requested: bool,
    pub minimize_requested: bool,
    pub power_sleep_requested: bool,
    pub power_wake_occurred: bool,
    pub app_backgrounded_change: Option<bool>,
    pub drawable_resized: Option<(u32, u32)>,
    pub hold_locked: bool,
    pub volume_delta_steps: i32,
    pub pressed_mask: u32,
    pub released_mask: u32,
    pub held_mask: u32,
    pub jack_unplugged_pause: bool,
    pub remote_play_pause: bool,
    pub remote_play: bool,
    pub remote_pause: bool,
    pub remote_next: bool,
    pub remote_prev: bool,
}

// Linux `<linux/input-event-codes.h>` & SDL2 USB HID media key constants (shared across Linux & tests)
pub const KEY_PAUSE_CODE: u16 = 119;
pub const KEY_NEXTSONG_CODE: u16 = 163;
pub const KEY_PLAYPAUSE_CODE: u16 = 164;
pub const KEY_PREVIOUSSONG_CODE: u16 = 165;
pub const KEY_PLAYCD_CODE: u16 = 200;
pub const KEY_PAUSECD_CODE: u16 = 201;
pub const KEY_PLAY_CODE: u16 = 207;

pub const SDL_SCANCODE_PAUSE_MEDIA: i32 = 72;
pub const SDL_SCANCODE_AUDIONEXT_MEDIA: i32 = 258;
pub const SDL_SCANCODE_AUDIOPREV_MEDIA: i32 = 259;
pub const SDL_SCANCODE_AUDIOPLAY_MEDIA: i32 = 261;

/// Cross-source deduplication window (`evdev` vs `SDL2` vs secondary composite HID interfaces).
pub const MEDIA_KEY_CROSS_SOURCE_DEDUP_MS: u64 = 250;
const STALE_MEDIA_HOLD_TIMEOUT_MS: u64 = 5_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKeyAction {
    TogglePlayPause,
    Play,
    Pause,
    NextTrack,
    PrevTrack,
}

impl MediaKeyAction {
    #[inline]
    pub fn apply_to_batch(self, out: &mut PolledInputBatch) {
        match self {
            Self::TogglePlayPause => out.remote_play_pause = true,
            Self::Play => out.remote_play = true,
            Self::Pause => out.remote_pause = true,
            Self::NextTrack => out.remote_next = true,
            Self::PrevTrack => out.remote_prev = true,
        }
    }

    #[inline]
    const fn dedup_slot(self) -> usize {
        match self {
            Self::TogglePlayPause | Self::Play | Self::Pause => 0,
            Self::NextTrack => 1,
            Self::PrevTrack => 2,
        }
    }

    #[inline]
    const fn bit_index(self) -> u8 {
        match self {
            Self::TogglePlayPause => 1 << 0,
            Self::Play => 1 << 1,
            Self::Pause => 1 << 2,
            Self::NextTrack => 1 << 3,
            Self::PrevTrack => 1 << 4,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKeySource {
    None,
    Evdev(u32),
    SdlKeyboard,
}

#[derive(Debug, Clone, Copy)]
struct SourceHeldEntry {
    source: MediaKeySource,
    held_bits: u8,
    last_down_ms: u64,
}

impl Default for SourceHeldEntry {
    fn default() -> Self {
        Self {
            source: MediaKeySource::None,
            held_bits: 0,
            last_down_ms: 0,
        }
    }
}

/// Edge-triggered, zero-repeat, cross-source deduplicated USB HID media transport key tracker.
#[derive(Debug, Clone)]
pub struct MediaKeyTracker {
    held_sources: [SourceHeldEntry; 8],
    last_dispatch: [(MediaKeySource, u64, bool); 3],
}

impl Default for MediaKeyTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl MediaKeyTracker {
    pub const fn new() -> Self {
        Self {
            held_sources: [SourceHeldEntry {
                source: MediaKeySource::None,
                held_bits: 0,
                last_down_ms: 0,
            }; 8],
            last_dispatch: [(MediaKeySource::None, 0, false); 3],
        }
    }

    pub fn reset_held(&mut self) {
        self.held_sources = [SourceHeldEntry::default(); 8];
    }

    pub fn clear_source(&mut self, src: MediaKeySource) {
        for slot in &mut self.held_sources {
            if slot.source == src {
                *slot = SourceHeldEntry::default();
            }
        }
    }

    #[inline]
    pub const fn map_evdev_code(code: u16) -> Option<MediaKeyAction> {
        match code {
            KEY_PLAYPAUSE_CODE => Some(MediaKeyAction::TogglePlayPause),
            KEY_PLAY_CODE | KEY_PLAYCD_CODE => Some(MediaKeyAction::Play),
            KEY_PAUSE_CODE | KEY_PAUSECD_CODE => Some(MediaKeyAction::Pause),
            KEY_NEXTSONG_CODE => Some(MediaKeyAction::NextTrack),
            KEY_PREVIOUSSONG_CODE => Some(MediaKeyAction::PrevTrack),
            _ => None,
        }
    }

    #[inline]
    pub const fn map_sdl_scancode(scancode: i32) -> Option<MediaKeyAction> {
        match scancode {
            SDL_SCANCODE_AUDIOPLAY_MEDIA => Some(MediaKeyAction::TogglePlayPause),
            SDL_SCANCODE_PAUSE_MEDIA => Some(MediaKeyAction::Pause),
            SDL_SCANCODE_AUDIONEXT_MEDIA => Some(MediaKeyAction::NextTrack),
            SDL_SCANCODE_AUDIOPREV_MEDIA => Some(MediaKeyAction::PrevTrack),
            _ => None,
        }
    }

    #[inline]
    pub const fn is_media_scancode(scancode: i32) -> bool {
        Self::map_sdl_scancode(scancode).is_some()
    }

    /// Process a Linux `evdev` `EV_KEY` event (`value == 1` press, `value == 2` kernel repeat, `value == 0` release).
    /// Fires **strictly** on initial physical press (`value == 1`), ignoring `value == 2` auto-repeats and `value == 0` releases.
    pub fn on_evdev_key(
        &mut self,
        dev_idx: u32,
        code: u16,
        value: i32,
        now_ms: u64,
    ) -> Option<MediaKeyAction> {
        let act = Self::map_evdev_code(code)?;
        let src = MediaKeySource::Evdev(dev_idx);
        if value == 0 {
            self.release_bit(src, act.bit_index());
            return None;
        }
        if value != 1 {
            // Explicitly ignore kernel `EV_REP` auto-repeat (`value == 2`)!
            return None;
        }
        self.accept_rising_edge(src, act, now_ms)
    }

    /// Process an SDL2 keyboard event (`SDL_KEYDOWN` / `SDL_KEYUP`).
    /// Fires **strictly** on initial physical press (`is_down && !is_repeat`), ignoring repeats and key-up.
    pub fn on_sdl_key(
        &mut self,
        scancode: i32,
        is_down: bool,
        is_repeat: bool,
        now_ms: u64,
    ) -> Option<MediaKeyAction> {
        let act = Self::map_sdl_scancode(scancode)?;
        let src = MediaKeySource::SdlKeyboard;
        if !is_down {
            self.release_bit(src, act.bit_index());
            return None;
        }
        if is_repeat {
            return None;
        }
        self.accept_rising_edge(src, act, now_ms)
    }

    fn release_bit(&mut self, src: MediaKeySource, bit: u8) {
        for slot in &mut self.held_sources {
            if slot.source == src {
                slot.held_bits &= !bit;
                if slot.held_bits == 0 {
                    slot.source = MediaKeySource::None;
                }
                return;
            }
        }
    }

    fn accept_rising_edge(
        &mut self,
        src: MediaKeySource,
        act: MediaKeyAction,
        now_ms: u64,
    ) -> Option<MediaKeyAction> {
        let bit = act.bit_index();
        let mut target_idx = None;
        let mut empty_idx = None;
        let mut oldest_idx = 0usize;
        let mut oldest_ms = u64::MAX;

        for (i, slot) in self.held_sources.iter().enumerate() {
            if slot.source == src {
                target_idx = Some(i);
                break;
            }
            if slot.source == MediaKeySource::None && empty_idx.is_none() {
                empty_idx = Some(i);
            }
            if slot.last_down_ms < oldest_ms {
                oldest_ms = slot.last_down_ms;
                oldest_idx = i;
            }
        }

        if let Some(i) = target_idx {
            let slot = &mut self.held_sources[i];
            if (slot.held_bits & bit) != 0
                && now_ms.saturating_sub(slot.last_down_ms) < STALE_MEDIA_HOLD_TIMEOUT_MS
            {
                // Already physically held down on this source without an intervening release!
                return None;
            }
            slot.held_bits |= bit;
            slot.last_down_ms = now_ms;
        } else {
            let idx = empty_idx.unwrap_or(oldest_idx);
            self.held_sources[idx] = SourceHeldEntry {
                source: src,
                held_bits: bit,
                last_down_ms: now_ms,
            };
        }

        let d_slot = act.dedup_slot();
        let (prev_src, prev_ms, valid) = self.last_dispatch[d_slot];
        if valid
            && prev_src != src
            && now_ms.saturating_sub(prev_ms) <= MEDIA_KEY_CROSS_SOURCE_DEDUP_MS
        {
            return None;
        }
        self.last_dispatch[d_slot] = (src, now_ms, true);
        Some(act)
    }
}

/// Returns `true` if a `96`-byte `EVIOCGBIT(EV_KEY, 96)` capability bitmap exposes any supported
/// USB HID media transport key (`KEY_PLAYPAUSE`, `KEY_PLAY`, `KEY_PAUSE`, `KEY_PLAYCD`, `KEY_PAUSECD`,
/// `KEY_NEXTSONG`, `KEY_PREVIOUSSONG`).
pub fn evdev_key_cap_has_media_key(key_cap: &[u8; 96]) -> bool {
    const CODES: [u16; 7] = [
        KEY_PLAYPAUSE_CODE,
        KEY_PLAY_CODE,
        KEY_PAUSE_CODE,
        KEY_PLAYCD_CODE,
        KEY_PAUSECD_CODE,
        KEY_NEXTSONG_CODE,
        KEY_PREVIOUSSONG_CODE,
    ];
    CODES.iter().any(|&code| {
        let byte_idx = (code as usize) / 8;
        let bit_idx = (code as usize) % 8;
        byte_idx < key_cap.len() && (key_cap[byte_idx] & (1u8 << bit_idx)) != 0
    })
}

// ============================================================================
// Raw SDL2 & GLES3 C ABI (`linux` / `android`, non-test)
// ============================================================================

#[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
mod raw_sdl {
    use super::*;

    pub const SDL_INIT_VIDEO: u32 = 0x0000_0020;
    pub const SDL_INIT_JOYSTICK: u32 = 0x0000_0200;
    pub const SDL_INIT_GAMECONTROLLER: u32 = 0x0000_2000;

    pub const SDL_WINDOW_OPENGL: u32 = 0x0000_0002;
    pub const SDL_WINDOW_SHOWN: u32 = 0x0000_0004;
    pub const SDL_WINDOW_RESIZABLE: u32 = 0x0000_0020;
    pub const SDL_WINDOW_FULLSCREEN_DESKTOP: u32 = 0x0000_1001;
    pub const SDL_WINDOW_ALLOW_HIGHDPI: u32 = 0x0000_2000;
    pub const SDL_WINDOWPOS_CENTERED: c_int = 0x2FFF_0000;

    pub const SDL_GL_ALPHA_SIZE: c_int = 3;
    pub const SDL_GL_DOUBLEBUFFER: c_int = 5;
    pub const SDL_GL_STENCIL_SIZE: c_int = 7;
    pub const SDL_GL_CONTEXT_MAJOR_VERSION: c_int = 17;
    pub const SDL_GL_CONTEXT_MINOR_VERSION: c_int = 18;
    pub const SDL_GL_CONTEXT_PROFILE_MASK: c_int = 21;
    pub const SDL_GL_CONTEXT_PROFILE_ES: c_int = 0x0004;

    // Event types
    pub const SDL_QUIT: u32 = 0x100;
    pub const SDL_APP_TERMINATING: u32 = 0x101;
    pub const SDL_APP_WILLENTERBACKGROUND: u32 = 0x103;
    pub const SDL_APP_DIDENTERBACKGROUND: u32 = 0x104;
    pub const SDL_APP_WILLENTERFOREGROUND: u32 = 0x105;
    pub const SDL_APP_DIDENTERFOREGROUND: u32 = 0x106;
    pub const SDL_WINDOWEVENT: u32 = 0x200;
    pub const SDL_KEYDOWN: u32 = 0x300;
    pub const SDL_KEYUP: u32 = 0x301;
    pub const SDL_JOYAXISMOTION: u32 = 0x600;
    pub const SDL_JOYHATMOTION: u32 = 0x602;
    pub const SDL_JOYBUTTONDOWN: u32 = 0x603;
    pub const SDL_JOYBUTTONUP: u32 = 0x604;
    pub const SDL_JOYDEVICEADDED: u32 = 0x605;
    pub const SDL_CONTROLLERAXISMOTION: u32 = 0x650;
    pub const SDL_CONTROLLERBUTTONDOWN: u32 = 0x651;
    pub const SDL_CONTROLLERBUTTONUP: u32 = 0x652;
    pub const SDL_CONTROLLERDEVICEADDED: u32 = 0x653;

    pub const SDL_WINDOWEVENT_RESIZED: u8 = 5;
    pub const SDL_WINDOWEVENT_SIZE_CHANGED: u8 = 6;

    pub const SDL_HAT_UP: u8 = 0x01;
    pub const SDL_HAT_RIGHT: u8 = 0x02;
    pub const SDL_HAT_DOWN: u8 = 0x04;
    pub const SDL_HAT_LEFT: u8 = 0x08;

    // USB HID Scancodes
    pub const SDL_SCANCODE_C: i32 = 6;
    pub const SDL_SCANCODE_Q: i32 = 20;
    pub const SDL_SCANCODE_X: i32 = 27;
    pub const SDL_SCANCODE_Y: i32 = 28;
    pub const SDL_SCANCODE_Z: i32 = 29;
    pub const SDL_SCANCODE_RETURN: i32 = 40;
    pub const SDL_SCANCODE_ESCAPE: i32 = 41;
    pub const SDL_SCANCODE_BACKSPACE: i32 = 42;
    pub const SDL_SCANCODE_TAB: i32 = 43;
    pub const SDL_SCANCODE_SPACE: i32 = 44;
    pub const SDL_SCANCODE_MINUS: i32 = 45;
    pub const SDL_SCANCODE_EQUALS: i32 = 46;
    pub const SDL_SCANCODE_LEFTBRACKET: i32 = 47;
    pub const SDL_SCANCODE_RIGHTBRACKET: i32 = 48;
    pub const SDL_SCANCODE_M: i32 = 16;
    pub const SDL_SCANCODE_RIGHT: i32 = 79;
    pub const SDL_SCANCODE_LEFT: i32 = 80;
    pub const SDL_SCANCODE_DOWN: i32 = 81;
    pub const SDL_SCANCODE_UP: i32 = 82;
    pub const SDL_SCANCODE_POWER: i32 = 102;
    pub const SDL_SCANCODE_MENU: i32 = 118;
    pub const SDL_SCANCODE_VOLUMEUP: i32 = 128;
    pub const SDL_SCANCODE_VOLUMEDOWN: i32 = 129;
    pub const SDL_SCANCODE_AC_BACK: i32 = 270;

    #[repr(C, align(8))]
    #[derive(Clone, Copy)]
    pub struct SdlEvent {
        pub bytes: [u8; 56],
    }

    impl Default for SdlEvent {
        fn default() -> Self {
            Self { bytes: [0u8; 56] }
        }
    }

    impl SdlEvent {
        #[inline]
        pub fn event_type(&self) -> u32 {
            u32::from_ne_bytes([self.bytes[0], self.bytes[1], self.bytes[2], self.bytes[3]])
        }
        #[inline]
        pub fn win_event_id(&self) -> u8 {
            self.bytes[12]
        }
        #[inline]
        pub fn win_data1_2(&self) -> (i32, i32) {
            let d1 = i32::from_ne_bytes(self.bytes[16..20].try_into().unwrap());
            let d2 = i32::from_ne_bytes(self.bytes[20..24].try_into().unwrap());
            (d1, d2)
        }
        #[inline]
        pub fn key_repeat(&self) -> u8 {
            self.bytes[13]
        }
        #[inline]
        pub fn key_scancode(&self) -> i32 {
            i32::from_ne_bytes(self.bytes[16..20].try_into().unwrap())
        }
        #[inline]
        pub fn joy_which(&self) -> i32 {
            i32::from_ne_bytes(self.bytes[8..12].try_into().unwrap())
        }
        #[inline]
        pub fn joy_code_u8(&self) -> u8 {
            self.bytes[12]
        }
        #[inline]
        pub fn joy_val_u8(&self) -> u8 {
            self.bytes[13]
        }
        #[inline]
        pub fn joy_axis_val(&self) -> i16 {
            i16::from_ne_bytes([self.bytes[16], self.bytes[17]])
        }
    }

    extern "C" {
        pub fn SDL_InitSubSystem(flags: u32) -> c_int;
        pub fn SDL_QuitSubSystem(flags: u32);
        pub fn SDL_GetError() -> *const c_char;
        pub fn SDL_SetHint(name: *const c_char, value: *const c_char) -> c_int;
        pub fn SDL_ShowCursor(toggle: c_int) -> c_int;
        pub fn SDL_GetTicks() -> u32;
        pub fn SDL_Delay(ms: u32);
        pub fn SDL_PollEvent(event: *mut SdlEvent) -> c_int;

        pub fn SDL_GL_ResetAttributes();
        pub fn SDL_GL_SetAttribute(attr: c_int, value: c_int) -> c_int;
        pub fn SDL_CreateWindow(
            title: *const c_char,
            x: c_int,
            y: c_int,
            w: c_int,
            h: c_int,
            flags: u32,
        ) -> *mut c_void;
        pub fn SDL_DestroyWindow(window: *mut c_void);
        pub fn SDL_GL_CreateContext(window: *mut c_void) -> *mut c_void;
        pub fn SDL_GL_DeleteContext(context: *mut c_void);
        pub fn SDL_GL_MakeCurrent(window: *mut c_void, context: *mut c_void) -> c_int;
        pub fn SDL_GL_SetSwapInterval(interval: c_int) -> c_int;
        pub fn SDL_GL_SwapWindow(window: *mut c_void);
        pub fn SDL_GL_GetDrawableSize(window: *mut c_void, w: *mut c_int, h: *mut c_int);
        pub fn SDL_GL_GetProcAddress(proc: *const c_char) -> *const c_void;

        pub fn SDL_NumJoysticks() -> c_int;
        pub fn SDL_JoystickEventState(state: c_int) -> c_int;
        pub fn SDL_JoystickOpen(device_index: c_int) -> *mut c_void;
        pub fn SDL_JoystickGetAttached(joystick: *mut c_void) -> c_int;
        pub fn SDL_JoystickClose(joystick: *mut c_void);
        pub fn SDL_IsGameController(joystick_index: c_int) -> c_int;
        pub fn SDL_GameControllerEventState(state: c_int) -> c_int;
        pub fn SDL_GameControllerOpen(joystick_index: c_int) -> *mut c_void;
        pub fn SDL_GameControllerClose(gamecontroller: *mut c_void);
    }

    // GLES 2.0-compatible `RawFbBlitter` (`1024x768` `{B, G, R}` -> Screen, 1:1 with `window-sdl.c`)
    const GL_COLOR_BUFFER_BIT: u32 = 0x4000;
    const GL_TEXTURE_2D: u32 = 0x0DE1;
    const GL_TEXTURE0: u32 = 0x84C0;
    const GL_RGB: u32 = 0x1907;
    const GL_UNSIGNED_BYTE: u32 = 0x1401;
    const GL_FLOAT: u32 = 0x1406;
    const GL_ARRAY_BUFFER: u32 = 0x8892;
    const GL_STATIC_DRAW: u32 = 0x88E4;
    const GL_TEXTURE_MIN_FILTER: u32 = 0x2801;
    const GL_TEXTURE_MAG_FILTER: u32 = 0x2800;
    const GL_TEXTURE_WRAP_S: u32 = 0x2802;
    const GL_TEXTURE_WRAP_T: u32 = 0x2803;
    const GL_LINEAR: i32 = 0x2601;
    const GL_NEAREST: i32 = 0x2600;
    const GL_CLAMP_TO_EDGE: i32 = 0x812F;
    const GL_UNPACK_ALIGNMENT: u32 = 0x0CF5;
    const GL_FRAMEBUFFER: u32 = 0x8D40;
    const GL_TRIANGLE_STRIP: u32 = 0x0005;
    const GL_VERTEX_SHADER: u32 = 0x8B31;
    const GL_FRAGMENT_SHADER: u32 = 0x8B30;
    const GL_DISABLE_CAPS: [u32; 5] = [0x0BE2, 0x0B71, 0x0B44, 0x0C11, 0x0B90]; // BLEND, DEPTH, CULL, SCISSOR, STENCIL

    pub unsafe fn clear_gl_screen_rgb(rgb: u32) {
        type ClearColorFn = unsafe extern "C" fn(f32, f32, f32, f32);
        type ClearFn = unsafe extern "C" fn(u32);
        if let (Some(cc_p), Some(cl_p)) = (
            load_gl_sym(b"glClearColor\0"),
            load_gl_sym(b"glClear\0"),
        ) {
            let gl_clear_color: ClearColorFn = std::mem::transmute(cc_p);
            let gl_clear: ClearFn = std::mem::transmute(cl_p);
            let r = ((rgb >> 16) & 0xFF) as f32 / 255.0;
            let g = ((rgb >> 8) & 0xFF) as f32 / 255.0;
            let b = (rgb & 0xFF) as f32 / 255.0;
            gl_clear_color(r, g, b, 1.0);
            gl_clear(GL_COLOR_BUFFER_BIT);
        }
    }

    pub struct RawFbBlitter {
        prog: u32,
        vbo: u32,
        tex: u32,
        u_tex: i32,
        gl_viewport: unsafe extern "C" fn(i32, i32, i32, i32),
        gl_bind_fbo: unsafe extern "C" fn(u32, u32),
        gl_disable: unsafe extern "C" fn(u32),
        gl_use_prog: unsafe extern "C" fn(u32),
        gl_bind_buffer: unsafe extern "C" fn(u32, u32),
        gl_enable_attrib: unsafe extern "C" fn(u32),
        gl_disable_attrib: unsafe extern "C" fn(u32),
        gl_attrib_ptr: unsafe extern "C" fn(u32, i32, u32, u8, i32, *const c_void),
        gl_active_tex: unsafe extern "C" fn(u32),
        gl_bind_tex: unsafe extern "C" fn(u32, u32),
        gl_tex_param_i: unsafe extern "C" fn(u32, u32, i32),
        gl_pixel_store_i: unsafe extern "C" fn(u32, i32),
        gl_tex_sub_image_2d:
            unsafe extern "C" fn(u32, i32, i32, i32, i32, i32, u32, u32, *const c_void),
        gl_uniform_1i: unsafe extern "C" fn(i32, i32),
        gl_draw_arrays: unsafe extern "C" fn(u32, i32, i32),
        gl_delete_prog: unsafe extern "C" fn(u32),
        gl_delete_buffers: unsafe extern "C" fn(i32, *const u32),
        gl_delete_texs: unsafe extern "C" fn(i32, *const u32),
    }

    unsafe fn load_gl_sym(name: &[u8]) -> Option<*const c_void> {
        let p = SDL_GL_GetProcAddress(name.as_ptr() as *const c_char);
        (!p.is_null()).then_some(p)
    }

    impl RawFbBlitter {
        pub unsafe fn new() -> Option<Self> {
            type CreateShaderFn = unsafe extern "C" fn(u32) -> u32;
            type ShaderSourceFn =
                unsafe extern "C" fn(u32, i32, *const *const c_char, *const i32);
            type CompileShaderFn = unsafe extern "C" fn(u32);
            type CreateProgFn = unsafe extern "C" fn() -> u32;
            type AttachShaderFn = unsafe extern "C" fn(u32, u32);
            type BindAttribLocFn = unsafe extern "C" fn(u32, u32, *const c_char);
            type LinkProgFn = unsafe extern "C" fn(u32);
            type DeleteShaderFn = unsafe extern "C" fn(u32);
            type GetUniformLocFn = unsafe extern "C" fn(u32, *const c_char) -> i32;
            type GenIdsFn = unsafe extern "C" fn(i32, *mut u32);
            type BufferDataFn = unsafe extern "C" fn(u32, isize, *const c_void, u32);
            type TexImage2DFn = unsafe extern "C" fn(
                u32,
                i32,
                i32,
                i32,
                i32,
                i32,
                u32,
                u32,
                *const c_void,
            );
            type TexParamIFn = unsafe extern "C" fn(u32, u32, i32);

            let create_shader: CreateShaderFn = std::mem::transmute(load_gl_sym(b"glCreateShader\0")?);
            let shader_source: ShaderSourceFn = std::mem::transmute(load_gl_sym(b"glShaderSource\0")?);
            let compile_shader: CompileShaderFn =
                std::mem::transmute(load_gl_sym(b"glCompileShader\0")?);
            let create_prog: CreateProgFn = std::mem::transmute(load_gl_sym(b"glCreateProgram\0")?);
            let attach_shader: AttachShaderFn =
                std::mem::transmute(load_gl_sym(b"glAttachShader\0")?);
            let bind_attrib_loc: BindAttribLocFn =
                std::mem::transmute(load_gl_sym(b"glBindAttribLocation\0")?);
            let link_prog: LinkProgFn = std::mem::transmute(load_gl_sym(b"glLinkProgram\0")?);
            let delete_shader: DeleteShaderFn =
                std::mem::transmute(load_gl_sym(b"glDeleteShader\0")?);
            let get_uloc: GetUniformLocFn =
                std::mem::transmute(load_gl_sym(b"glGetUniformLocation\0")?);
            let gen_buffers: GenIdsFn = std::mem::transmute(load_gl_sym(b"glGenBuffers\0")?);
            let buffer_data: BufferDataFn = std::mem::transmute(load_gl_sym(b"glBufferData\0")?);
            let gen_texs: GenIdsFn = std::mem::transmute(load_gl_sym(b"glGenTextures\0")?);
            let tex_image_2d: TexImage2DFn = std::mem::transmute(load_gl_sym(b"glTexImage2D\0")?);
            let gl_tex_param_i: TexParamIFn = std::mem::transmute(load_gl_sym(b"glTexParameteri\0")?);

            let gl_viewport = std::mem::transmute(load_gl_sym(b"glViewport\0")?);
            let gl_bind_fbo = std::mem::transmute(load_gl_sym(b"glBindFramebuffer\0")?);
            let gl_disable = std::mem::transmute(load_gl_sym(b"glDisable\0")?);
            let gl_use_prog = std::mem::transmute(load_gl_sym(b"glUseProgram\0")?);
            let gl_bind_buffer: unsafe extern "C" fn(u32, u32) =
                std::mem::transmute(load_gl_sym(b"glBindBuffer\0")?);
            let gl_enable_attrib =
                std::mem::transmute(load_gl_sym(b"glEnableVertexAttribArray\0")?);
            let gl_disable_attrib =
                std::mem::transmute(load_gl_sym(b"glDisableVertexAttribArray\0")?);
            let gl_attrib_ptr = std::mem::transmute(load_gl_sym(b"glVertexAttribPointer\0")?);
            let gl_active_tex = std::mem::transmute(load_gl_sym(b"glActiveTexture\0")?);
            let gl_bind_tex: unsafe extern "C" fn(u32, u32) =
                std::mem::transmute(load_gl_sym(b"glBindTexture\0")?);
            let gl_pixel_store_i: unsafe extern "C" fn(u32, i32) =
                std::mem::transmute(load_gl_sym(b"glPixelStorei\0")?);
            let gl_tex_sub_image_2d = std::mem::transmute(load_gl_sym(b"glTexSubImage2D\0")?);
            let gl_uniform_1i = std::mem::transmute(load_gl_sym(b"glUniform1i\0")?);
            let gl_draw_arrays = std::mem::transmute(load_gl_sym(b"glDrawArrays\0")?);
            let gl_delete_prog = std::mem::transmute(load_gl_sym(b"glDeleteProgram\0")?);
            let gl_delete_buffers = std::mem::transmute(load_gl_sym(b"glDeleteBuffers\0")?);
            let gl_delete_texs = std::mem::transmute(load_gl_sym(b"glDeleteTextures\0")?);

            const VS_SRC: &[u8] = b"attribute vec2 a_pos;\n\
                attribute vec2 a_uv;\n\
                varying vec2 v_uv;\n\
                void main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 1.0); }\0";
            const FS_SRC: &[u8] = b"precision mediump float;\n\
                varying vec2 v_uv;\n\
                uniform sampler2D u_tex;\n\
                void main() { gl_FragColor = vec4(texture2D(u_tex, v_uv).bgr, 1.0); }\0";

            let vs = create_shader(GL_VERTEX_SHADER);
            let vs_ptr = VS_SRC.as_ptr() as *const c_char;
            shader_source(vs, 1, &vs_ptr, core::ptr::null());
            compile_shader(vs);

            let fs = create_shader(GL_FRAGMENT_SHADER);
            let fs_ptr = FS_SRC.as_ptr() as *const c_char;
            shader_source(fs, 1, &fs_ptr, core::ptr::null());
            compile_shader(fs);

            let prog = create_prog();
            attach_shader(prog, vs);
            attach_shader(prog, fs);
            bind_attrib_loc(prog, 0, b"a_pos\0".as_ptr() as *const c_char);
            bind_attrib_loc(prog, 1, b"a_uv\0".as_ptr() as *const c_char);
            link_prog(prog);
            delete_shader(vs);
            delete_shader(fs);

            let u_tex = get_uloc(prog, b"u_tex\0".as_ptr() as *const c_char);

            const VERTS: [f32; 16] = [
                -1.0, -1.0, 0.0, 1.0,
                 1.0, -1.0, 1.0, 1.0,
                -1.0,  1.0, 0.0, 0.0,
                 1.0,  1.0, 1.0, 0.0,
            ];
            let mut vbo = 0u32;
            gen_buffers(1, &mut vbo);
            gl_bind_buffer(GL_ARRAY_BUFFER, vbo);
            buffer_data(
                GL_ARRAY_BUFFER,
                core::mem::size_of_val(&VERTS) as isize,
                VERTS.as_ptr() as *const c_void,
                GL_STATIC_DRAW,
            );
            gl_bind_buffer(GL_ARRAY_BUFFER, 0);

            let mut tex = 0u32;
            gen_texs(1, &mut tex);
            gl_bind_tex(GL_TEXTURE_2D, tex);
            gl_pixel_store_i(GL_UNPACK_ALIGNMENT, 1);
            gl_tex_param_i(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
            gl_tex_param_i(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
            gl_tex_param_i(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
            gl_tex_param_i(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
            tex_image_2d(
                GL_TEXTURE_2D,
                0,
                GL_RGB as i32,
                LOGICAL_W as i32,
                LOGICAL_H as i32,
                0,
                GL_RGB,
                GL_UNSIGNED_BYTE,
                core::ptr::null(),
            );
            gl_bind_tex(GL_TEXTURE_2D, 0);
            gl_pixel_store_i(GL_UNPACK_ALIGNMENT, 4);

            Some(Self {
                prog,
                vbo,
                tex,
                u_tex,
                gl_viewport,
                gl_bind_fbo,
                gl_disable,
                gl_use_prog,
                gl_bind_buffer,
                gl_enable_attrib,
                gl_disable_attrib,
                gl_attrib_ptr,
                gl_active_tex,
                gl_bind_tex,
                gl_tex_param_i,
                gl_pixel_store_i,
                gl_tex_sub_image_2d,
                gl_uniform_1i,
                gl_draw_arrays,
                gl_delete_prog,
                gl_delete_buffers,
                gl_delete_texs,
            })
        }

        pub unsafe fn blit_bgr_to_screen(&self, bgr_bytes: &[u8], win_w: u32, win_h: u32) {
            if bgr_bytes.len() < (LOGICAL_W as usize) * (LOGICAL_H as usize) * 3 {
                return;
            }
            let filt = if win_w > 0 && win_h > 0 && win_w % LOGICAL_W == 0 && win_h % LOGICAL_H == 0
            {
                GL_NEAREST
            } else {
                GL_LINEAR
            };
            (self.gl_bind_fbo)(GL_FRAMEBUFFER, 0);
            (self.gl_viewport)(0, 0, win_w.max(1) as i32, win_h.max(1) as i32);
            for cap in GL_DISABLE_CAPS {
                (self.gl_disable)(cap);
            }
            (self.gl_active_tex)(GL_TEXTURE0);
            (self.gl_bind_tex)(GL_TEXTURE_2D, self.tex);
            (self.gl_tex_param_i)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, filt);
            (self.gl_tex_param_i)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, filt);
            (self.gl_pixel_store_i)(GL_UNPACK_ALIGNMENT, 1);
            (self.gl_tex_sub_image_2d)(
                GL_TEXTURE_2D,
                0,
                0,
                0,
                LOGICAL_W as i32,
                LOGICAL_H as i32,
                GL_RGB,
                GL_UNSIGNED_BYTE,
                bgr_bytes.as_ptr() as *const c_void,
            );
            (self.gl_pixel_store_i)(GL_UNPACK_ALIGNMENT, 4);

            (self.gl_use_prog)(self.prog);
            (self.gl_uniform_1i)(self.u_tex, 0);
            (self.gl_bind_buffer)(GL_ARRAY_BUFFER, self.vbo);
            let stride = (4 * core::mem::size_of::<f32>()) as i32;
            (self.gl_enable_attrib)(0);
            (self.gl_attrib_ptr)(0, 2, GL_FLOAT, 0, stride, core::ptr::null());
            (self.gl_enable_attrib)(1);
            (self.gl_attrib_ptr)(
                1,
                2,
                GL_FLOAT,
                0,
                stride,
                (2 * core::mem::size_of::<f32>()) as *const c_void,
            );
            (self.gl_draw_arrays)(GL_TRIANGLE_STRIP, 0, 4);
            (self.gl_disable_attrib)(0);
            (self.gl_disable_attrib)(1);
            (self.gl_bind_buffer)(GL_ARRAY_BUFFER, 0);
            (self.gl_bind_tex)(GL_TEXTURE_2D, 0);
            (self.gl_use_prog)(0);
        }
    }

    impl Drop for RawFbBlitter {
        fn drop(&mut self) {
            unsafe {
                if self.prog != 0 {
                    (self.gl_delete_prog)(self.prog);
                }
                if self.vbo != 0 {
                    (self.gl_delete_buffers)(1, &self.vbo);
                }
                if self.tex != 0 {
                    (self.gl_delete_texs)(1, &self.tex);
                }
            }
        }
    }
}

// ============================================================================
// Foreground Linux `evdev` (Headphone Jack + USB-C Remote) & `inotify` Watcher
// ============================================================================

#[cfg(all(not(test), target_os = "linux", not(target_os = "android")))]
mod linux_hw_watch {
    use super::*;
    use std::mem::{size_of, zeroed};

    const O_RDONLY: c_int = 0;
    const O_NONBLOCK: c_int = 0o4000;
    const O_CLOEXEC: c_int = 0o2000000;

    const EV_KEY: u16 = 0x01;
    const EV_ABS: u16 = 0x03;
    const EV_SW: u16 = 0x05;
    const SW_HEADPHONE_INSERT: u16 = 0x02;
    const BUS_USB: u16 = 0x03;

    const IN_MODIFY: u32 = 0x0000_0002;
    const IN_CLOSE_WRITE: u32 = 0x0000_0008;
    const IN_MOVED_TO: u32 = 0x0000_0080;
    const IN_CREATE: u32 = 0x0000_0100;

    // `_IOC(_IOC_READ=2, 'E'=0x45, nr, size)` on aarch64/x86_64 Linux
    const EVIOCGID: std::os::raw::c_ulong = (2 << 30) | (8 << 16) | (0x45 << 8) | 0x02;
    const EVIOCGNAME_64: std::os::raw::c_ulong = (2 << 30) | (64 << 16) | (0x45 << 8) | 0x06;
    const EVIOCGSW_8: std::os::raw::c_ulong = (2 << 30) | (8 << 16) | (0x45 << 8) | 0x1b;
    const EVIOCGBIT_EV_4: std::os::raw::c_ulong = (2 << 30) | (4 << 16) | (0x45 << 8) | 0x20;
    const EVIOCGBIT_KEY_96: std::os::raw::c_ulong = (2 << 30) | (96 << 16) | (0x45 << 8) | 0x21;
    const EVIOCGBIT_SW_8: std::os::raw::c_ulong = (2 << 30) | (8 << 16) | (0x45 << 8) | 0x25;

    #[repr(C)]
    struct InputId {
        bustype: u16,
        vendor: u16,
        product: u16,
        version: u16,
    }

    #[repr(C)]
    struct InputEvent {
        tv_sec: i64,
        tv_usec: i64,
        type_: u16,
        code: u16,
        value: i32,
    }

    #[repr(C)]
    struct InotifyEventHdr {
        wd: c_int,
        mask: u32,
        cookie: u32,
        len: u32,
    }

    extern "C" {
        fn open(pathname: *const c_char, flags: c_int, ...) -> c_int;
        fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
        fn close(fd: c_int) -> c_int;
        fn ioctl(fd: c_int, request: std::os::raw::c_ulong, ...) -> c_int;
        fn inotify_init1(flags: c_int) -> c_int;
        fn inotify_add_watch(fd: c_int, pathname: *const c_char, mask: u32) -> c_int;
    }

    fn contains_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> bool {
        if needle_lower.is_empty() || haystack.len() < needle_lower.len() {
            return false;
        }
        haystack.windows(needle_lower.len()).any(|w| {
            w.iter()
                .zip(needle_lower.iter())
                .all(|(&a, &b)| a.to_ascii_lowercase() == b)
        })
    }

    pub struct LinuxForegroundWatcher {
        ev_fds: Vec<(u32, c_int)>,
        pub jack_plugged: bool,
        inotify_fd: c_int,
        settings_wd: c_int,
        dev_input_wd: c_int,
    }

    impl LinuxForegroundWatcher {
        pub fn new() -> Self {
            let mut w = Self {
                ev_fds: Vec::new(),
                jack_plugged: false,
                inotify_fd: -1,
                settings_wd: -1,
                dev_input_wd: -1,
            };
            w.setup_inotify();
            w.rescan_evdev();
            w
        }

        fn setup_inotify(&mut self) {
            unsafe {
                let ifd = inotify_init1(O_NONBLOCK | O_CLOEXEC);
                if ifd < 0 {
                    return;
                }
                self.inotify_fd = ifd;
                self.dev_input_wd = inotify_add_watch(
                    ifd,
                    b"/dev/input\0".as_ptr() as *const c_char,
                    IN_CREATE,
                );
                if let Some(ud) = std::env::var("USERDATA_PATH")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                {
                    if let Ok(c_dir) = CString::new(ud) {
                        self.settings_wd = inotify_add_watch(
                            ifd,
                            c_dir.as_ptr(),
                            IN_CLOSE_WRITE | IN_MODIFY | IN_MOVED_TO,
                        );
                    }
                }
            }
        }

        /// Mirrors pre-PR-1.4 `button-sdl.c` `add_node()`: ONLY keeps `/dev/input/event*` fds
        /// that expose `SW_HEADPHONE_INSERT` or USB-C headset media keys — NEVER keeping
        /// `axp20x-pek`/`axp2202-pek` (PMIC power key) or the gamepad open!
        pub fn rescan_evdev(&mut self) {
            for idx in 0..16u32 {
                if self.ev_fds.iter().any(|&(i, _)| i == idx) {
                    continue;
                }
                let p = format!("/dev/input/event{idx}\0");
                let fd = unsafe {
                    open(
                        p.as_ptr() as *const c_char,
                        O_RDONLY | O_NONBLOCK | O_CLOEXEC,
                    )
                };
                if fd < 0 {
                    continue;
                }

                let mut keep = false;
                unsafe {
                    let mut name_buf = [0u8; 64];
                    let nrc = ioctl(fd, EVIOCGNAME_64, name_buf.as_mut_ptr());
                    let is_pmic_power = if nrc > 0 {
                        let nul = name_buf
                            .iter()
                            .position(|&b| b == 0)
                            .unwrap_or(name_buf.len());
                        let nm = &name_buf[..nul];
                        contains_ascii_ci(nm, b"axp")
                            || contains_ascii_ci(nm, b"pek")
                            || contains_ascii_ci(nm, b"power")
                    } else {
                        false
                    };

                    if !is_pmic_power {
                        let mut sw_cap = [0u8; 8];
                        let has_hp_sw = ioctl(fd, EVIOCGBIT_SW_8, sw_cap.as_mut_ptr()) >= 0
                            && (sw_cap[0] & (1u8 << SW_HEADPHONE_INSERT)) != 0;
                        if has_hp_sw {
                            keep = true;
                            let mut sw_bits = [0u8; 8];
                            if ioctl(fd, EVIOCGSW_8, sw_bits.as_mut_ptr()) >= 0 {
                                let ins = (sw_bits[0] & (1u8 << SW_HEADPHONE_INSERT)) != 0;
                                self.jack_plugged = ins;
                                if let Some(eng) = active_engine() {
                                    eng.set_hp35_jack(ins);
                                }
                            }
                        }

                        let mut id = InputId {
                            bustype: 0,
                            vendor: 0,
                            product: 0,
                            version: 0,
                        };
                        let mut ev_cap = [0u8; 4];
                        let mut key_cap = [0u8; 96];
                        if !keep
                            && ioctl(fd, EVIOCGID, &mut id as *mut InputId) == 0
                            && id.bustype == BUS_USB
                            && ioctl(fd, EVIOCGBIT_EV_4, ev_cap.as_mut_ptr()) >= 0
                            && (ev_cap[0] & (1u8 << EV_ABS)) == 0
                            && ioctl(fd, EVIOCGBIT_KEY_96, key_cap.as_mut_ptr()) >= 0
                            && evdev_key_cap_has_media_key(&key_cap)
                        {
                            keep = true;
                        }
                    }

                    if keep {
                        self.ev_fds.push((idx, fd));
                    } else {
                        let _ = close(fd);
                    }
                }
            }
        }

        pub fn poll(
            &mut self,
            now_ms: u64,
            media_keys: &mut MediaKeyTracker,
            out: &mut PolledInputBatch,
        ) {
            // 1. Poll `msettings.bin` changes & `/dev/input` hotplug via `inotify` (zero 3s open loops!)
            if self.inotify_fd >= 0 {
                let mut buf = [0u8; 512];
                let mut changed = false;
                let mut need_input_rescan = false;
                loop {
                    let nr = unsafe {
                        read(
                            self.inotify_fd,
                            buf.as_mut_ptr() as *mut c_void,
                            buf.len(),
                        )
                    };
                    if nr <= 0 {
                        break;
                    }
                    let mut off = 0usize;
                    let total = nr as usize;
                    while off + size_of::<InotifyEventHdr>() <= total {
                        let hdr: InotifyEventHdr = unsafe {
                            core::ptr::read_unaligned(
                                buf.as_ptr().add(off) as *const InotifyEventHdr
                            )
                        };
                        let name_start = off + size_of::<InotifyEventHdr>();
                        let name_end = (name_start + hdr.len as usize).min(total);
                        if name_end > name_start {
                            let raw_name = &buf[name_start..name_end];
                            let nul = raw_name
                                .iter()
                                .position(|&b| b == 0)
                                .unwrap_or(raw_name.len());
                            let name = &raw_name[..nul];
                            if hdr.wd == self.settings_wd && name == b"msettings.bin" {
                                changed = true;
                            } else if hdr.wd == self.dev_input_wd && name.starts_with(b"event") {
                                need_input_rescan = true;
                            }
                        }
                        off = name_end;
                    }
                }
                if changed {
                    if let Some(eng) = active_engine() {
                        eng.notify_nextui_settings_changed();
                    }
                }
                if need_input_rescan {
                    self.rescan_evdev();
                }
            }

            // 2. Poll `SW_HEADPHONE_INSERT` and USB-C HID media keys (rising-edge only, zero repeat!)
            let mut dead = Vec::new();
            for (slot, &(dev_idx, fd)) in self.ev_fds.iter().enumerate() {
                loop {
                    let mut ev: InputEvent = unsafe { zeroed() };
                    let nr = unsafe {
                        read(
                            fd,
                            &mut ev as *mut InputEvent as *mut c_void,
                            size_of::<InputEvent>(),
                        )
                    };
                    if nr < size_of::<InputEvent>() as isize {
                        if nr == 0 {
                            dead.push(slot);
                        }
                        break;
                    }
                    if ev.type_ == EV_SW && ev.code == SW_HEADPHONE_INSERT {
                        let inserted = ev.value != 0;
                        let was_plugged = self.jack_plugged;
                        self.jack_plugged = inserted;
                        if let Some(eng) = active_engine() {
                            eng.set_hp35_jack(inserted);
                        }
                        if was_plugged && !inserted {
                            out.jack_unplugged_pause = true;
                        }
                    } else if ev.type_ == EV_KEY {
                        if let Some(act) =
                            media_keys.on_evdev_key(dev_idx, ev.code, ev.value, now_ms)
                        {
                            if !out.hold_locked {
                                act.apply_to_batch(out);
                            }
                        }
                    }
                }
            }
            for s in dead.into_iter().rev() {
                let (dev_idx, fd) = self.ev_fds.remove(s);
                media_keys.clear_source(MediaKeySource::Evdev(dev_idx));
                unsafe {
                    let _ = close(fd);
                }
            }
        }
    }

    impl Drop for LinuxForegroundWatcher {
        fn drop(&mut self) {
            for (_, fd) in self.ev_fds.drain(..) {
                unsafe {
                    let _ = close(fd);
                }
            }
            if self.inotify_fd >= 0 {
                unsafe {
                    let _ = close(self.inotify_fd);
                }
                self.inotify_fd = -1;
            }
        }
    }
}

// ============================================================================
// `SdlDisplayContext` — Window, GLES3 Context, `UiEngine` + `VizEngine` & Input
// ============================================================================

pub struct SdlDisplayContext {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    window: *mut c_void,
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    gl_ctx: *mut c_void,
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    raw_blitter: Option<raw_sdl::RawFbBlitter>,
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    joy_handles: Vec<(bool, *mut c_void)>,

    pub ui: Option<UiEngine>,
    pub viz: Option<VizEngine>,
    #[cfg_attr(
        any(test, not(any(target_os = "linux", target_os = "android"))),
        allow(dead_code)
    )]
    cjk_font_path: PathBuf,
    #[cfg_attr(
        any(test, not(any(target_os = "linux", target_os = "android"))),
        allow(dead_code)
    )]
    zoom_scale: f32,

    pub drawable_w: u32,
    pub drawable_h: u32,
    pub app_in_background: bool,

    // Unified physical button state across Keyboard, Hat, Axes, and Joy/Controller buttons
    kbd_mask: u32,
    joy_btn_mask: u32,
    hat_mask: u32,
    axis_dpad_mask: u32,
    trigger_mask: u32,
    combined_held: u32,
    suppressed_until_release: u32,
    analog_axes: [i32; 4], // LX, LY, RX, RY

    // Power button & Screen Blanking
    power_down_ms: Option<u64>,
    power_long_fired: bool,
    pub screen_blanked: bool,
    pub power_sleep_active: bool,
    swap_count: u64,
    pub last_activity_ms: u64,
    pub reattach_guard_until_ms: u64,
    minimize_chord_latched: bool,

    // Volume rocker repeat when held
    vol_held_dir: i32,
    last_vol_repeat_ms: u64,
    media_keys: MediaKeyTracker,

    #[cfg(test)]
    queued_power_events: std::collections::VecDeque<bool>,
    #[cfg(test)]
    queued_evdev_media_events: std::collections::VecDeque<(u32, u16, i32)>,
    #[cfg(test)]
    queued_sdl_media_events: std::collections::VecDeque<(i32, bool, bool)>,

    #[cfg(all(not(test), target_os = "linux", not(target_os = "android")))]
    fg_watcher: Option<linux_hw_watch::LinuxForegroundWatcher>,
}

impl SdlDisplayContext {
    pub fn new_uninitialized(cjk_font_path: PathBuf) -> Self {
        Self::new_uninitialized_with_zoom(cjk_font_path, 1.0)
    }

    pub fn new_uninitialized_with_zoom(cjk_font_path: PathBuf, zoom_scale: f32) -> Self {
        Self {
            #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
            window: core::ptr::null_mut(),
            #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
            gl_ctx: core::ptr::null_mut(),
            #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
            raw_blitter: None,
            #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
            joy_handles: Vec::new(),
            ui: None,
            viz: None,
            cjk_font_path,
            zoom_scale: if zoom_scale.is_finite() && zoom_scale > 0.1 {
                zoom_scale
            } else {
                1.0
            },
            drawable_w: LOGICAL_W,
            drawable_h: LOGICAL_H,
            app_in_background: false,
            kbd_mask: 0,
            joy_btn_mask: 0,
            hat_mask: 0,
            axis_dpad_mask: 0,
            trigger_mask: 0,
            combined_held: 0,
            suppressed_until_release: 0,
            analog_axes: [0; 4],
            power_down_ms: None,
            power_long_fired: false,
            screen_blanked: false,
            power_sleep_active: false,
            swap_count: 0,
            last_activity_ms: 0,
            reattach_guard_until_ms: 0,
            minimize_chord_latched: false,
            vol_held_dir: 0,
            last_vol_repeat_ms: 0,
            media_keys: MediaKeyTracker::new(),
            #[cfg(test)]
            queued_power_events: std::collections::VecDeque::new(),
            #[cfg(test)]
            queued_evdev_media_events: std::collections::VecDeque::new(),
            #[cfg(test)]
            queued_sdl_media_events: std::collections::VecDeque::new(),
            #[cfg(all(not(test), target_os = "linux", not(target_os = "android")))]
            fg_watcher: None,
        }
    }

    #[inline]
    pub fn is_open(&self) -> bool {
        self.ui.is_some()
    }

    pub fn jack_plugged(&self) -> bool {
        #[cfg(all(not(test), target_os = "linux", not(target_os = "android")))]
        {
            self.fg_watcher
                .as_ref()
                .map(|w| w.jack_plugged)
                .unwrap_or(false)
        }
        #[cfg(not(all(not(test), target_os = "linux", not(target_os = "android"))))]
        {
            true
        }
    }

    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe fn configure_window_sdl_gl_attrs(gles_major: c_int, gles_minor: c_int) {
        use raw_sdl::*;
        // Match proven `window-sdl.c` 1:1 — do NOT force `RED/GREEN/BLUE=8` or `DEPTH=0`
        // so EGL `AtLeast` config selection works identically across 16bpp & 32bpp fbdev!
        SDL_GL_ResetAttributes();
        let _ = SDL_GL_SetAttribute(SDL_GL_CONTEXT_MAJOR_VERSION, gles_major);
        let _ = SDL_GL_SetAttribute(SDL_GL_CONTEXT_MINOR_VERSION, gles_minor);
        let _ = SDL_GL_SetAttribute(SDL_GL_CONTEXT_PROFILE_MASK, SDL_GL_CONTEXT_PROFILE_ES);
        let _ = SDL_GL_SetAttribute(SDL_GL_DOUBLEBUFFER, 1);
        let _ = SDL_GL_SetAttribute(SDL_GL_ALPHA_SIZE, 8);
        let _ = SDL_GL_SetAttribute(SDL_GL_STENCIL_SIZE, 8);
    }

    pub fn open_window_and_gl(&mut self, now_ms: u64) -> Result<(), String> {
        if self.ui.is_some() {
            return Ok(());
        }

        #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
        unsafe {
            use raw_sdl::*;

            let _ = SDL_SetHint(
                b"SDL_ACCELEROMETER_AS_JOYSTICK\0".as_ptr() as *const c_char,
                b"0\0".as_ptr() as *const c_char,
            );

            // 1. Initialize `SDL_INIT_VIDEO` independently (matching `system-sdl.c` + `window-sdl.c`)
            if SDL_InitSubSystem(SDL_INIT_VIDEO) != 0 {
                let err = CStr::from_ptr(SDL_GetError()).to_string_lossy();
                let msg = format!("SDL_InitSubSystem(VIDEO) failed: {err}");
                crate::daemon::boot_log(&format!("[ERR] {msg}"));
                return Err(msg);
            }
            crate::daemon::boot_log("[02] sdl_video_init");

            let _ = SDL_SetHint(
                b"SDL_JOYSTICK_ALLOW_BACKGROUND_EVENTS\0".as_ptr() as *const c_char,
                b"1\0".as_ptr() as *const c_char,
            );

            let win_w = ((LOGICAL_W as f32 * self.zoom_scale).round() as c_int).max(1);
            let win_h = ((LOGICAL_H as f32 * self.zoom_scale).round() as c_int).max(1);
            let mut win_flags = SDL_WINDOW_ALLOW_HIGHDPI | SDL_WINDOW_OPENGL | SDL_WINDOW_SHOWN;
            if cfg!(target_os = "android") {
                win_flags |= SDL_WINDOW_FULLSCREEN_DESKTOP | SDL_WINDOW_RESIZABLE;
            }

            // 2. Create SDL2 Window + GLES 3.0 context (with GLES 2.0 fallback if driver rejects 3.0)
            Self::configure_window_sdl_gl_attrs(3, 0);
            let mut win = SDL_CreateWindow(
                b"UIPod\0".as_ptr() as *const c_char,
                SDL_WINDOWPOS_CENTERED,
                SDL_WINDOWPOS_CENTERED,
                win_w,
                win_h,
                win_flags,
            );
            let mut ctx = if !win.is_null() {
                SDL_GL_CreateContext(win)
            } else {
                core::ptr::null_mut()
            };

            if ctx.is_null() {
                if !win.is_null() {
                    SDL_DestroyWindow(win);
                }
                crate::daemon::boot_log("[WARN] GLES 3.0 context unavailable; retrying GLES 2.0");
                Self::configure_window_sdl_gl_attrs(2, 0);
                win = SDL_CreateWindow(
                    b"UIPod\0".as_ptr() as *const c_char,
                    SDL_WINDOWPOS_CENTERED,
                    SDL_WINDOWPOS_CENTERED,
                    win_w,
                    win_h,
                    win_flags,
                );
                if win.is_null() {
                    let err = CStr::from_ptr(SDL_GetError()).to_string_lossy();
                    SDL_QuitSubSystem(SDL_INIT_VIDEO);
                    let msg = format!("SDL_CreateWindow failed: {err}");
                    crate::daemon::boot_log(&format!("[ERR] {msg}"));
                    return Err(msg);
                }
                ctx = SDL_GL_CreateContext(win);
                if ctx.is_null() {
                    let err = CStr::from_ptr(SDL_GetError()).to_string_lossy();
                    SDL_DestroyWindow(win);
                    SDL_QuitSubSystem(SDL_INIT_VIDEO);
                    let msg = format!("SDL_GL_CreateContext failed: {err}");
                    crate::daemon::boot_log(&format!("[ERR] {msg}"));
                    return Err(msg);
                }
            }

            let _ = SDL_GL_MakeCurrent(win, ctx);
            let _ = SDL_GL_SetSwapInterval(1);
            let _ = SDL_ShowCursor(0);
            clear_gl_screen_rgb(uipod_ui::DEFAULT_BG_RGB);
            crate::daemon::boot_log("[03] gl_context_ok");

            let mut dw: c_int = LOGICAL_W as c_int;
            let mut dh: c_int = LOGICAL_H as c_int;
            SDL_GL_GetDrawableSize(win, &mut dw, &mut dh);
            self.drawable_w = dw.max(320) as u32;
            self.drawable_h = dh.max(240) as u32;
            set_drawable_size_atomic(self.drawable_w as i32, self.drawable_h as i32);

            // 3. Open joysticks non-fatally (matching `button-sdl.c`: `JOYSTICK` on Linux, `GAMECONTROLLER` on Android)
            self.open_all_joysticks();

            let cjk_opt = self.cjk_font_path.exists().then_some(self.cjk_font_path.as_path());
            let ui_engine = match UiEngine::new(|s| SDL_GL_GetProcAddress(s.as_ptr()), cjk_opt) {
                Ok(u) => u,
                Err(err) => {
                    self.close_all_joysticks();
                    SDL_GL_DeleteContext(ctx);
                    SDL_DestroyWindow(win);
                    SDL_QuitSubSystem(SDL_INIT_VIDEO);
                    crate::daemon::boot_log(&format!("[ERR] UiEngine::new failed: {err}"));
                    return Err(err);
                }
            };
            let viz_engine = match VizEngine::new(|s| SDL_GL_GetProcAddress(s.as_ptr())) {
                Ok(v) => v,
                Err(err) => {
                    drop(ui_engine);
                    self.close_all_joysticks();
                    SDL_GL_DeleteContext(ctx);
                    SDL_DestroyWindow(win);
                    SDL_QuitSubSystem(SDL_INIT_VIDEO);
                    crate::daemon::boot_log(&format!("[ERR] VizEngine::new failed: {err}"));
                    return Err(err);
                }
            };
            let blitter = RawFbBlitter::new();
            crate::daemon::boot_log("[04] ui_engine_ok");

            self.window = win;
            self.gl_ctx = ctx;
            self.ui = Some(ui_engine);
            self.viz = Some(viz_engine);
            self.raw_blitter = blitter;
        }

        #[cfg(all(not(test), target_os = "linux", not(target_os = "android")))]
        {
            self.fg_watcher = Some(linux_hw_watch::LinuxForegroundWatcher::new());
        }

        self.screen_blanked = false;
        self.power_sleep_active = false;
        self.last_activity_ms = now_ms;
        self.reset_held_inputs();
        if c_hw_is_panel_dark() {
            c_hw_backlight_on();
        }
        Ok(())
    }

    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe fn open_all_joysticks(&mut self) {
        use raw_sdl::*;
        self.close_all_joysticks();
        let joy_flags = if cfg!(target_os = "android") {
            SDL_INIT_JOYSTICK | SDL_INIT_GAMECONTROLLER
        } else {
            SDL_INIT_JOYSTICK
        };
        if SDL_InitSubSystem(joy_flags) != 0 {
            return;
        }
        let _ = SDL_JoystickEventState(1);
        if cfg!(target_os = "android") {
            let _ = SDL_GameControllerEventState(1);
        }
        let n = SDL_NumJoysticks();
        for i in 0..n {
            if cfg!(target_os = "android") && SDL_IsGameController(i) != 0 {
                let h = SDL_GameControllerOpen(i);
                if !h.is_null() {
                    self.joy_handles.push((true, h));
                }
            } else {
                let h = SDL_JoystickOpen(i);
                if !h.is_null() {
                    self.joy_handles.push((false, h));
                }
            }
        }
    }

    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe fn close_all_joysticks(&mut self) {
        use raw_sdl::*;
        for (is_gc, h) in self.joy_handles.drain(..) {
            if h.is_null() {
                continue;
            }
            if is_gc {
                SDL_GameControllerClose(h);
            } else if SDL_JoystickGetAttached(h) != 0 {
                SDL_JoystickClose(h);
            }
        }
        let joy_flags = if cfg!(target_os = "android") {
            SDL_INIT_JOYSTICK | SDL_INIT_GAMECONTROLLER
        } else {
            SDL_INIT_JOYSTICK
        };
        SDL_QuitSubSystem(joy_flags);
    }

    pub fn reset_held_inputs(&mut self) {
        self.kbd_mask = 0;
        self.joy_btn_mask = 0;
        self.hat_mask = 0;
        self.axis_dpad_mask = 0;
        self.trigger_mask = 0;
        self.combined_held = 0;
        self.suppressed_until_release = 0;
        self.analog_axes = [0; 4];
        self.vol_held_dir = 0;
        self.minimize_chord_latched = false;
        self.media_keys.reset_held();
        set_analog_sticks_atomic(0, 0, 0, 0);
    }

    /// Drains any pending SDL/evdev events, latches currently held physical buttons into
    /// `suppressed_until_release` so held `A`/`B`/`START`/`MENU` cannot fire inside or after
    /// modal plugin execution, and arms a `guard_ms` input debounce window.
    pub fn drain_and_suppress_held_inputs(&mut self, now_ms: u64, guard_ms: u64) {
        let _ = self.poll_input(now_ms, false);
        self.suppress_currently_held(now_ms, guard_ms);
    }

    pub fn suppress_currently_held(&mut self, now_ms: u64, guard_ms: u64) {
        let raw_now = self.kbd_mask
            | self.joy_btn_mask
            | self.hat_mask
            | self.axis_dpad_mask
            | self.trigger_mask;
        self.suppressed_until_release = raw_now;
        self.combined_held = 0;
        self.vol_held_dir = 0;
        self.minimize_chord_latched = false;
        self.reattach_guard_until_ms = now_ms.saturating_add(guard_ms);
    }

    #[cfg(test)]
    pub(crate) fn set_test_joy_mask(&mut self, mask: u32) {
        self.joy_btn_mask = mask;
    }

    #[cfg(test)]
    pub(crate) fn queue_test_power_key_event(&mut self, is_down: bool) {
        self.queued_power_events.push_back(is_down);
    }

    #[cfg(test)]
    pub(crate) fn queue_test_power_short_press(&mut self) {
        self.queued_power_events.push_back(true);
        self.queued_power_events.push_back(false);
    }

    #[cfg(test)]
    pub(crate) fn queue_test_evdev_media_key(&mut self, dev_idx: u32, code: u16, value: i32) {
        self.queued_evdev_media_events
            .push_back((dev_idx, code, value));
    }

    #[cfg(test)]
    pub(crate) fn queue_test_sdl_media_key(&mut self, scancode: i32, is_down: bool, repeat: bool) {
        self.queued_sdl_media_events
            .push_back((scancode, is_down, repeat));
    }

    /// Tears down the SDL2 Window, GLES3 context, `UiEngine`, `VizEngine`, and foreground `evdev`
    /// handles when minimizing UIPod into headless background playback on TrimUI Brick.
    pub fn destroy_for_headless(&mut self) {
        self.ui = None;
        self.viz = None;

        #[cfg(all(not(test), target_os = "linux", not(target_os = "android")))]
        {
            self.fg_watcher = None;
        }

        #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
        unsafe {
            self.raw_blitter = None;
            self.close_all_joysticks();
            if !self.window.is_null() && !self.gl_ctx.is_null() {
                let _ = raw_sdl::SDL_GL_MakeCurrent(self.window, core::ptr::null_mut());
            }
            if !self.gl_ctx.is_null() {
                raw_sdl::SDL_GL_DeleteContext(self.gl_ctx);
                self.gl_ctx = core::ptr::null_mut();
            }
            if !self.window.is_null() {
                raw_sdl::SDL_DestroyWindow(self.window);
                self.window = core::ptr::null_mut();
            }
            raw_sdl::SDL_QuitSubSystem(raw_sdl::SDL_INIT_VIDEO);
        }

        self.reset_held_inputs();
    }

    /// Drains physical button releases for up to `max_ms` before detaching to NextUI so NextUI
    /// doesn't immediately receive residual `MENU + START` releases.
    pub fn drain_release_before_minimize(&mut self, max_ms: u32) {
        #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
        unsafe {
            use raw_sdl::*;
            let start = SDL_GetTicks();
            while SDL_GetTicks().wrapping_sub(start) < max_ms {
                let mut ev = SdlEvent::default();
                while SDL_PollEvent(&mut ev) != 0 {
                    if ev.event_type() == SDL_JOYBUTTONUP {
                        let bit = map_brick_joy_button(ev.joy_code_u8());
                        self.joy_btn_mask &= !bit;
                    }
                }
                if (self.joy_btn_mask & (btn::MENU | btn::START)) == 0 {
                    break;
                }
                SDL_Delay(10);
            }
        }
        #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
        {
            let _ = max_ms;
        }
    }

    #[inline]
    pub fn swap_count(&self) -> u64 {
        self.swap_count
    }

    #[inline]
    pub fn can_render_gl(&self) -> bool {
        !self.app_in_background
            && !self.screen_blanked
            && (!c_hw_is_panel_dark() || c_hw_has_woke_flag())
    }

    pub fn swap_buffers(&mut self) {
        if self.app_in_background || self.screen_blanked {
            return;
        }
        let woke = c_hw_take_woke_flag();
        if c_hw_is_panel_dark() && !woke {
            return;
        }
        self.swap_count = self.swap_count.wrapping_add(1);
        #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
        unsafe {
            if !self.window.is_null() {
                raw_sdl::SDL_GL_SwapWindow(self.window);
            }
        }
        if woke {
            c_hw_complete_wake();
            self.screen_blanked = false;
            self.power_sleep_active = false;
        }
    }

    pub fn present_raw_bgr(&mut self, fb_bgr: &[u8]) {
        if !self.can_render_gl() {
            return;
        }
        #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
        unsafe {
            if let Some(ref blitter) = self.raw_blitter {
                blitter.blit_bgr_to_screen(fb_bgr, self.drawable_w, self.drawable_h);
            }
        }
        #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
        {
            let _ = fb_bgr;
        }
    }

    pub fn wake_screen(&mut self, now_ms: u64) {
        self.screen_blanked = false;
        self.power_sleep_active = false;
        self.last_activity_ms = now_ms;
        c_hw_backlight_on();
    }

    pub fn blank_screen(&mut self) {
        if !self.screen_blanked {
            self.screen_blanked = true;
            c_hw_backlight_off();
        }
    }

    pub fn enter_power_sleep(&mut self) {
        self.power_sleep_active = true;
        self.screen_blanked = true;
        c_hw_backlight_off();
    }

    pub fn tick_backlight_timeout(
        &mut self,
        now_ms: u64,
        timeout_sec: u16,
        inhibit_blanking: bool,
    ) {
        if inhibit_blanking {
            self.last_activity_ms = now_ms;
            return;
        }
        if timeout_sec > 0 && !self.screen_blanked {
            let limit_ms = (timeout_sec as u64) * 1000;
            if now_ms.saturating_sub(self.last_activity_ms) >= limit_ms {
                self.blank_screen();
            }
        }
    }

    #[cfg_attr(
        not(any(test, target_os = "linux", target_os = "android")),
        allow(dead_code)
    )]
    #[inline]
    fn handle_power_key_down(&mut self, now_ms: u64) {
        if self.power_down_ms.is_none() {
            self.power_down_ms = Some(now_ms);
            self.power_long_fired = false;
        }
    }

    #[cfg_attr(
        not(any(test, target_os = "linux", target_os = "android")),
        allow(dead_code)
    )]
    #[inline]
    fn handle_power_key_up(
        &mut self,
        now_ms: u64,
        defer_blank: bool,
        batch: &mut PolledInputBatch,
    ) {
        if self.power_down_ms.take().is_some() && !self.power_long_fired {
            let panel_asleep = self.screen_blanked
                || self.power_sleep_active
                || (c_hw_is_panel_dark() && !c_hw_has_woke_flag());
            if panel_asleep {
                self.wake_screen(now_ms);
                batch.power_wake_occurred = true;
            } else if defer_blank {
                batch.power_sleep_requested = true;
            } else {
                self.enter_power_sleep();
                batch.power_sleep_requested = true;
            }
        }
        self.power_long_fired = false;
    }

    pub fn poll_input(&mut self, now_ms: u64, suppress_analog_dpad: bool) -> PolledInputBatch {
        self.poll_input_ex(now_ms, suppress_analog_dpad, false)
    }

    #[cfg_attr(
        not(any(test, target_os = "linux", target_os = "android")),
        allow(unused_variables)
    )]
    pub fn poll_input_ex(
        &mut self,
        now_ms: u64,
        suppress_analog_dpad: bool,
        defer_power_blank: bool,
    ) -> PolledInputBatch {
        let mut batch = PolledInputBatch {
            hold_locked: read_brick_hold_locked(),
            ..Default::default()
        };

        #[cfg(all(not(test), target_os = "linux", not(target_os = "android")))]
        if let Some(ref mut fw) = self.fg_watcher {
            fw.poll(now_ms, &mut self.media_keys, &mut batch);
        }

        #[cfg(test)]
        while let Some((dev_idx, code, value)) = self.queued_evdev_media_events.pop_front() {
            if let Some(act) = self.media_keys.on_evdev_key(dev_idx, code, value, now_ms) {
                if !batch.hold_locked {
                    act.apply_to_batch(&mut batch);
                }
            }
        }

        #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
        unsafe {
            use raw_sdl::*;

            let mut ev = SdlEvent::default();
            while SDL_PollEvent(&mut ev) != 0 {
                match ev.event_type() {
                    SDL_QUIT | SDL_APP_TERMINATING => {
                        batch.quit_requested = true;
                    }
                    SDL_APP_WILLENTERBACKGROUND | SDL_APP_DIDENTERBACKGROUND => {
                        self.app_in_background = true;
                        batch.app_backgrounded_change = Some(true);
                    }
                    SDL_APP_WILLENTERFOREGROUND | SDL_APP_DIDENTERFOREGROUND => {
                        self.app_in_background = false;
                        if !self.window.is_null() && !self.gl_ctx.is_null() {
                            let _ = SDL_GL_MakeCurrent(self.window, self.gl_ctx);
                            let mut dw: c_int = self.drawable_w as c_int;
                            let mut dh: c_int = self.drawable_h as c_int;
                            SDL_GL_GetDrawableSize(self.window, &mut dw, &mut dh);
                            self.drawable_w = dw.max(320) as u32;
                            self.drawable_h = dh.max(240) as u32;
                            set_drawable_size_atomic(
                                self.drawable_w as i32,
                                self.drawable_h as i32,
                            );
                        }
                        batch.app_backgrounded_change = Some(false);
                    }
                    SDL_WINDOWEVENT => {
                        let wid = ev.win_event_id();
                        if wid == SDL_WINDOWEVENT_RESIZED || wid == SDL_WINDOWEVENT_SIZE_CHANGED {
                            let mut dw: c_int = 0;
                            let mut dh: c_int = 0;
                            if !self.window.is_null() {
                                SDL_GL_GetDrawableSize(self.window, &mut dw, &mut dh);
                            }
                            if dw <= 0 || dh <= 0 {
                                let (d1, d2) = ev.win_data1_2();
                                dw = d1;
                                dh = d2;
                            }
                            if dw > 0 && dh > 0 {
                                self.drawable_w = dw as u32;
                                self.drawable_h = dh as u32;
                                set_drawable_size_atomic(dw, dh);
                                batch.drawable_resized = Some((self.drawable_w, self.drawable_h));
                            }
                        }
                    }
                    SDL_JOYDEVICEADDED | SDL_CONTROLLERDEVICEADDED => {
                        let idx = ev.joy_which();
                        if cfg!(target_os = "android") && SDL_IsGameController(idx) != 0 {
                            let h = SDL_GameControllerOpen(idx);
                            if !h.is_null() {
                                self.joy_handles.push((true, h));
                            }
                        } else if idx >= self.joy_handles.len() as i32 {
                            let h = SDL_JoystickOpen(idx);
                            if !h.is_null() {
                                self.joy_handles.push((false, h));
                            }
                        }
                    }
                    SDL_KEYDOWN => {
                        let sc = ev.key_scancode();
                        let repeat = ev.key_repeat() != 0;
                        // Power button is ALWAYS evaluated, even while Hold is locked!
                        if sc == SDL_SCANCODE_POWER {
                            if !repeat {
                                self.handle_power_key_down(now_ms);
                            }
                        } else if sc == SDL_SCANCODE_VOLUMEUP {
                            if !batch.hold_locked {
                                batch.volume_delta_steps += 1;
                                self.vol_held_dir = 1;
                                self.last_vol_repeat_ms = now_ms;
                            }
                        } else if sc == SDL_SCANCODE_VOLUMEDOWN {
                            if !batch.hold_locked {
                                batch.volume_delta_steps -= 1;
                                self.vol_held_dir = -1;
                                self.last_vol_repeat_ms = now_ms;
                            }
                        } else if MediaKeyTracker::is_media_scancode(sc) {
                            if let Some(act) = self.media_keys.on_sdl_key(sc, true, repeat, now_ms)
                            {
                                if !batch.hold_locked {
                                    act.apply_to_batch(&mut batch);
                                }
                            }
                        } else if !repeat {
                            self.kbd_mask |= map_scancode_to_btn(sc);
                        }
                    }
                    SDL_KEYUP => {
                        let sc = ev.key_scancode();
                        if sc == SDL_SCANCODE_POWER {
                            self.handle_power_key_up(now_ms, defer_power_blank, &mut batch);
                        } else if sc == SDL_SCANCODE_VOLUMEUP || sc == SDL_SCANCODE_VOLUMEDOWN {
                            self.vol_held_dir = 0;
                        } else if MediaKeyTracker::is_media_scancode(sc) {
                            let _ = self.media_keys.on_sdl_key(sc, false, false, now_ms);
                        } else {
                            self.kbd_mask &= !map_scancode_to_btn(sc);
                        }
                    }
                    SDL_JOYBUTTONDOWN => {
                        if cfg!(not(target_os = "android")) {
                            let code = ev.joy_code_u8();
                            if code == 14 {
                                if !batch.hold_locked {
                                    batch.volume_delta_steps += 1;
                                    self.vol_held_dir = 1;
                                    self.last_vol_repeat_ms = now_ms;
                                }
                            } else if code == 13 {
                                if !batch.hold_locked {
                                    batch.volume_delta_steps -= 1;
                                    self.vol_held_dir = -1;
                                    self.last_vol_repeat_ms = now_ms;
                                }
                            } else {
                                self.joy_btn_mask |= map_brick_joy_button(code);
                            }
                        }
                    }
                    SDL_JOYBUTTONUP => {
                        if cfg!(not(target_os = "android")) {
                            let code = ev.joy_code_u8();
                            if code == 14 || code == 13 {
                                self.vol_held_dir = 0;
                            } else {
                                self.joy_btn_mask &= !map_brick_joy_button(code);
                            }
                        }
                    }
                    SDL_JOYHATMOTION => {
                        let hv = ev.joy_val_u8();
                        let mut hm = 0u32;
                        if (hv & SDL_HAT_UP) != 0 {
                            hm |= btn::UP;
                        }
                        if (hv & SDL_HAT_DOWN) != 0 {
                            hm |= btn::DOWN;
                        }
                        if (hv & SDL_HAT_LEFT) != 0 {
                            hm |= btn::LEFT;
                        }
                        if (hv & SDL_HAT_RIGHT) != 0 {
                            hm |= btn::RIGHT;
                        }
                        self.hat_mask = hm;
                    }
                    SDL_JOYAXISMOTION => {
                        if cfg!(not(target_os = "android")) {
                            let axis = ev.joy_code_u8();
                            let val = ev.joy_axis_val() as i32;
                            match axis {
                                0 => self.analog_axes[0] = val,
                                1 => self.analog_axes[1] = val,
                                2 => {
                                    if val > TRIGGER_THRESHOLD {
                                        self.trigger_mask |= btn::L2;
                                    } else {
                                        self.trigger_mask &= !btn::L2;
                                    }
                                }
                                3 => self.analog_axes[2] = val,
                                4 => self.analog_axes[3] = val,
                                5 => {
                                    if val > TRIGGER_THRESHOLD {
                                        self.trigger_mask |= btn::R2;
                                    } else {
                                        self.trigger_mask &= !btn::R2;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    SDL_CONTROLLERBUTTONDOWN => {
                        if cfg!(target_os = "android") {
                            self.joy_btn_mask |= map_android_controller_button(ev.joy_code_u8());
                        }
                    }
                    SDL_CONTROLLERBUTTONUP => {
                        if cfg!(target_os = "android") {
                            self.joy_btn_mask &= !map_android_controller_button(ev.joy_code_u8());
                        }
                    }
                    SDL_CONTROLLERAXISMOTION => {
                        if cfg!(target_os = "android") {
                            let axis = ev.joy_code_u8();
                            let val = ev.joy_axis_val() as i32;
                            match axis {
                                0..=3 => self.analog_axes[axis as usize] = val,
                                4 => {
                                    if val > TRIGGER_THRESHOLD {
                                        self.trigger_mask |= btn::L2;
                                    } else {
                                        self.trigger_mask &= !btn::L2;
                                    }
                                }
                                5 => {
                                    if val > TRIGGER_THRESHOLD {
                                        self.trigger_mask |= btn::R2;
                                    } else {
                                        self.trigger_mask &= !btn::R2;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        #[cfg(test)]
        while let Some((sc, is_down, repeat)) = self.queued_sdl_media_events.pop_front() {
            if let Some(act) = self.media_keys.on_sdl_key(sc, is_down, repeat, now_ms) {
                if !batch.hold_locked {
                    act.apply_to_batch(&mut batch);
                }
            }
        }

        #[cfg(test)]
        while let Some(is_down) = self.queued_power_events.pop_front() {
            if is_down {
                self.handle_power_key_down(now_ms);
            } else {
                self.handle_power_key_up(now_ms, defer_power_blank, &mut batch);
            }
        }

        // Check long-press Power (`>= 1.5s` -> safe hardware poweroff, even when Hold is locked!)
        if let Some(down_ms) = self.power_down_ms {
            if !self.power_long_fired && now_ms.saturating_sub(down_ms) >= POWER_LONG_PRESS_MS {
                self.power_long_fired = true;
                batch.poweroff_requested = true;
            }
        }

        // Held volume rocker auto-repeat (every 120ms after initial 320ms delay)
        if self.vol_held_dir != 0
            && !batch.hold_locked
            && now_ms.saturating_sub(self.last_vol_repeat_ms) >= 150
        {
            self.last_vol_repeat_ms = now_ms;
            batch.volume_delta_steps += self.vol_held_dir;
        }

        set_analog_sticks_atomic(
            self.analog_axes[0],
            self.analog_axes[1],
            self.analog_axes[2],
            self.analog_axes[3],
        );

        self.axis_dpad_mask = if suppress_analog_dpad {
            0
        } else {
            compute_stick_dpad_mask(&self.analog_axes, self.axis_dpad_mask)
        };

        let raw_now =
            self.kbd_mask | self.joy_btn_mask | self.hat_mask | self.axis_dpad_mask | self.trigger_mask;

        // Clear suppression bits once physically released
        self.suppressed_until_release &= raw_now;

        if batch.hold_locked {
            self.combined_held = 0;
            return batch;
        }

        // While manually asleep via POWER (or on the wake POWER key release itself), ignore all
        // face/D-pad/shoulder buttons and chords so gameplay cannot fire while the panel is dark.
        if self.power_sleep_active || batch.power_wake_occurred {
            self.suppressed_until_release |= raw_now;
            self.combined_held = 0;
            return batch;
        }

        // TrimUI Brick `MENU + START` Minimize-to-Background chord
        let chord_bits = btn::MENU | btn::START;
        let chord_down = (raw_now & chord_bits) == chord_bits;
        if cfg!(all(target_os = "linux", not(target_os = "android"))) {
            if chord_down {
                if !self.minimize_chord_latched && now_ms >= self.reattach_guard_until_ms {
                    self.minimize_chord_latched = true;
                    self.suppressed_until_release |= chord_bits;
                    batch.minimize_requested = true;
                    batch.released_mask = self.combined_held;
                    self.combined_held = 0;
                    return batch;
                }
            } else {
                self.minimize_chord_latched = false;
            }
        }

        let effective_now = if now_ms < self.reattach_guard_until_ms {
            self.suppressed_until_release |= raw_now;
            0
        } else {
            raw_now & !self.suppressed_until_release
        };

        let newly_pressed = effective_now & !self.combined_held;
        let newly_released = self.combined_held & !effective_now;

        // If screen is idle-blanked, the first non-volume button press wakes the panel WITHOUT firing UI action!
        if self.screen_blanked && newly_pressed != 0 {
            self.wake_screen(now_ms);
            batch.power_wake_occurred = true;
            self.suppressed_until_release |= effective_now;
            self.combined_held = 0;
            return batch;
        }

        if effective_now != 0 || newly_pressed != 0 || newly_released != 0 {
            self.last_activity_ms = now_ms;
        }

        self.combined_held = effective_now;
        batch.pressed_mask = newly_pressed;
        batch.released_mask = newly_released;
        batch.held_mask = effective_now;
        batch
    }
}

impl Drop for SdlDisplayContext {
    fn drop(&mut self) {
        self.destroy_for_headless();
    }
}

fn compute_stick_dpad_mask(axes: &[i32; 4], prev: u32) -> u32 {
    let mut m = 0u32;
    let left_thresh = if (prev & btn::LEFT) != 0 {
        -STICK_RELEASE_DEADZONE
    } else {
        -STICK_PRESS_DEADZONE
    };
    let right_thresh = if (prev & btn::RIGHT) != 0 {
        STICK_RELEASE_DEADZONE
    } else {
        STICK_PRESS_DEADZONE
    };
    let up_thresh = if (prev & btn::UP) != 0 {
        -STICK_RELEASE_DEADZONE
    } else {
        -STICK_PRESS_DEADZONE
    };
    let down_thresh = if (prev & btn::DOWN) != 0 {
        STICK_RELEASE_DEADZONE
    } else {
        STICK_PRESS_DEADZONE
    };
    for &(ax, ay) in &[(axes[0], axes[1]), (axes[2], axes[3])] {
        if ax < left_thresh {
            m |= btn::LEFT;
        } else if ax > right_thresh {
            m |= btn::RIGHT;
        }
        if ay < up_thresh {
            m |= btn::UP;
        } else if ay > down_thresh {
            m |= btn::DOWN;
        }
    }
    m
}

/// Exact TrimUI Brick SDL joystick button mapping (`0=B, 1=A, 2=Y, 3=X, 4=L1, 5=R1, 6=SELECT, 7=START, 8=MENU`).
pub const fn map_brick_joy_button(code: u8) -> u32 {
    match code {
        0 => btn::B,
        1 => btn::A,
        2 => btn::Y,
        3 => btn::X,
        4 => btn::L1,
        5 => btn::R1,
        6 => btn::SELECT,
        7 => btn::START,
        8 => btn::MENU,
        _ => 0,
    }
}

/// Android SDL GameController button mapping (`SDL_GameControllerButton`).
pub const fn map_android_controller_button(code: u8) -> u32 {
    match code {
        0 => btn::A,
        1 => btn::B,
        2 => btn::X,
        3 => btn::Y,
        4 => btn::SELECT,
        5 => btn::MENU,
        6 => btn::START,
        9 => btn::L1,
        10 => btn::R1,
        11 => btn::UP,
        12 => btn::DOWN,
        13 => btn::LEFT,
        14 => btn::RIGHT,
        _ => 0,
    }
}

#[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
fn map_scancode_to_btn(sc: i32) -> u32 {
    use raw_sdl::*;
    match sc {
        SDL_SCANCODE_RETURN | SDL_SCANCODE_Z => btn::A,
        SDL_SCANCODE_BACKSPACE | SDL_SCANCODE_ESCAPE | SDL_SCANCODE_X | SDL_SCANCODE_AC_BACK => {
            btn::B
        }
        SDL_SCANCODE_C => btn::X,
        SDL_SCANCODE_Y => btn::Y,
        SDL_SCANCODE_UP => btn::UP,
        SDL_SCANCODE_DOWN => btn::DOWN,
        SDL_SCANCODE_LEFT => btn::LEFT,
        SDL_SCANCODE_RIGHT => btn::RIGHT,
        SDL_SCANCODE_SPACE => btn::START,
        SDL_SCANCODE_TAB => btn::SELECT,
        SDL_SCANCODE_LEFTBRACKET => btn::L1,
        SDL_SCANCODE_RIGHTBRACKET => btn::R1,
        SDL_SCANCODE_MINUS => btn::L2,
        SDL_SCANCODE_EQUALS => btn::R2,
        SDL_SCANCODE_MENU | SDL_SCANCODE_M | SDL_SCANCODE_Q => btn::MENU,
        _ => 0,
    }
}

#[cfg(test)]
static TEST_VIRTUAL_CLOCK_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(u64::MAX);

#[cfg(test)]
fn test_sleep_hook_slot() -> &'static std::sync::Mutex<Option<Box<dyn FnMut(u32) + Send>>> {
    static HOOK: std::sync::OnceLock<std::sync::Mutex<Option<Box<dyn FnMut(u32) + Send>>>> =
        std::sync::OnceLock::new();
    HOOK.get_or_init(|| std::sync::Mutex::new(None))
}

#[cfg(test)]
pub(crate) fn set_test_virtual_clock_ms(ms: Option<u64>) {
    TEST_VIRTUAL_CLOCK_MS.store(
        ms.unwrap_or(u64::MAX),
        std::sync::atomic::Ordering::SeqCst,
    );
}

#[cfg(test)]
pub(crate) fn advance_test_virtual_clock_ms(delta_ms: u64) {
    let cur = TEST_VIRTUAL_CLOCK_MS.load(std::sync::atomic::Ordering::SeqCst);
    if cur != u64::MAX {
        TEST_VIRTUAL_CLOCK_MS.store(
            cur.saturating_add(delta_ms),
            std::sync::atomic::Ordering::SeqCst,
        );
    }
}

#[cfg(test)]
pub(crate) fn set_test_sleep_hook(hook: Option<Box<dyn FnMut(u32) + Send>>) {
    if let Ok(mut slot) = test_sleep_hook_slot().lock() {
        *slot = hook;
    }
}

pub fn sdl_ticks_ms() -> u64 {
    #[cfg(test)]
    {
        let v = TEST_VIRTUAL_CLOCK_MS.load(std::sync::atomic::Ordering::SeqCst);
        if v != u64::MAX {
            return v;
        }
    }
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_sdl::SDL_GetTicks() as u64
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        static T0: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        T0.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
    }
}

pub fn sdl_sleep_ms(ms: u32) {
    #[cfg(test)]
    {
        let v = TEST_VIRTUAL_CLOCK_MS.load(std::sync::atomic::Ordering::SeqCst);
        if v != u64::MAX {
            advance_test_virtual_clock_ms(ms as u64);
            if let Ok(mut slot) = test_sleep_hook_slot().lock() {
                if let Some(ref mut cb) = *slot {
                    cb(ms);
                }
            }
            return;
        }
    }
    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe {
        raw_sdl::SDL_Delay(ms);
    }
    #[cfg(any(test, not(any(target_os = "linux", target_os = "android"))))]
    {
        std::thread::sleep(std::time::Duration::from_millis(ms as u64));
    }
}

///Resolves the bundled `NotoSansCJK-Regular.ttf` fallback font path (`NotoSerifCJK-Regular.ttf`
/// sits alongside it in the same `fonts/` directory and is loaded automatically by `UiEngine::new`).
pub fn resolve_cjk_font_path(rb_dir: &Path) -> PathBuf {
    let candidate = rb_dir.join("fonts/NotoSansCJK-Regular.ttf");
    if candidate.exists() {
        return candidate;
    }
    PathBuf::from("assets/fonts/NotoSansCJK-Regular.ttf")
}
