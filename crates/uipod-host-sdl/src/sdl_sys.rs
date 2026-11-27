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
use crate::c_bridge::{
    c_audio_notify_nextui_settings_changed, c_audio_set_hp35_jack, c_hw_backlight_off,
    c_hw_backlight_on, c_hw_complete_wake, c_hw_is_panel_dark, c_hw_take_woke_flag,
    set_analog_sticks_atomic, set_drawable_size_atomic,
};
use crate::daemon::read_brick_hold_locked;

pub const LOGICAL_W: u32 = 1024;
pub const LOGICAL_H: u32 = 768;
const STICK_DEADZONE: i32 = 2500;
#[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
const TRIGGER_THRESHOLD: i32 = 8000;

#[derive(Debug, Default)]
pub struct PolledInputBatch {
    pub quit_requested: bool,
    pub poweroff_requested: bool,
    pub minimize_requested: bool,
    pub app_backgrounded_change: Option<bool>,
    pub drawable_resized: Option<(u32, u32)>,
    pub hold_locked: bool,
    pub volume_delta_steps: i32,
    pub pressed_mask: u32,
    pub released_mask: u32,
    pub jack_unplugged_pause: bool,
    pub remote_play_pause: bool,
    pub remote_next: bool,
    pub remote_prev: bool,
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
    pub const SDL_WINDOWPOS_CENTERED: c_int = 0x2FFF_0000;

    pub const SDL_GL_RED_SIZE: c_int = 0;
    pub const SDL_GL_GREEN_SIZE: c_int = 1;
    pub const SDL_GL_BLUE_SIZE: c_int = 2;
    pub const SDL_GL_ALPHA_SIZE: c_int = 3;
    pub const SDL_GL_DOUBLEBUFFER: c_int = 5;
    pub const SDL_GL_DEPTH_SIZE: c_int = 6;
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
    pub const SDL_SCANCODE_AUDIONEXT: i32 = 258;
    pub const SDL_SCANCODE_AUDIOPREV: i32 = 259;
    pub const SDL_SCANCODE_AUDIOPLAY: i32 = 261;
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
        pub fn SDL_JoystickOpen(device_index: c_int) -> *mut c_void;
        pub fn SDL_IsGameController(joystick_index: c_int) -> c_int;
        pub fn SDL_GameControllerOpen(joystick_index: c_int) -> *mut c_void;
    }

    // Minimal GLES 3.0 function pointers for `RawFbBlitter` (`1024x768` `{B, G, R}` -> Screen)
    const GL_TEXTURE_2D: u32 = 0x0DE1;
    const GL_TEXTURE0: u32 = 0x84C0;
    const GL_RGB: u32 = 0x1907;
    const GL_UNSIGNED_BYTE: u32 = 0x1401;
    const GL_TEXTURE_MIN_FILTER: u32 = 0x2801;
    const GL_TEXTURE_MAG_FILTER: u32 = 0x2800;
    const GL_TEXTURE_WRAP_S: u32 = 0x2802;
    const GL_TEXTURE_WRAP_T: u32 = 0x2803;
    const GL_LINEAR: i32 = 0x2601;
    const GL_CLAMP_TO_EDGE: i32 = 0x812F;
    const GL_UNPACK_ALIGNMENT: u32 = 0x0CF5;
    const GL_FRAMEBUFFER: u32 = 0x8D40;
    const GL_TRIANGLE_STRIP: u32 = 0x0005;
    const GL_VERTEX_SHADER: u32 = 0x8B31;
    const GL_FRAGMENT_SHADER: u32 = 0x8B30;
    const GL_DISABLE_CAPS: [u32; 5] = [0x0BE2, 0x0B71, 0x0B44, 0x0C11, 0x0B90]; // BLEND, DEPTH, CULL, SCISSOR, STENCIL

    pub struct RawFbBlitter {
        prog: u32,
        vao: u32,
        tex: u32,
        u_tex: i32,
        gl_viewport: unsafe extern "C" fn(i32, i32, i32, i32),
        gl_bind_fbo: unsafe extern "C" fn(u32, u32),
        gl_disable: unsafe extern "C" fn(u32),
        gl_use_prog: unsafe extern "C" fn(u32),
        gl_bind_vao: unsafe extern "C" fn(u32),
        gl_active_tex: unsafe extern "C" fn(u32),
        gl_bind_tex: unsafe extern "C" fn(u32, u32),
        gl_pixel_store_i: unsafe extern "C" fn(u32, i32),
        gl_tex_sub_image_2d:
            unsafe extern "C" fn(u32, i32, i32, i32, i32, i32, u32, u32, *const c_void),
        gl_uniform_1i: unsafe extern "C" fn(i32, i32),
        gl_draw_arrays: unsafe extern "C" fn(u32, i32, i32),
        gl_delete_prog: unsafe extern "C" fn(u32),
        gl_delete_vaos: unsafe extern "C" fn(i32, *const u32),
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
            type LinkProgFn = unsafe extern "C" fn(u32);
            type DeleteShaderFn = unsafe extern "C" fn(u32);
            type GetUniformLocFn = unsafe extern "C" fn(u32, *const c_char) -> i32;
            type GenIdsFn = unsafe extern "C" fn(i32, *mut u32);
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
            let link_prog: LinkProgFn = std::mem::transmute(load_gl_sym(b"glLinkProgram\0")?);
            let delete_shader: DeleteShaderFn =
                std::mem::transmute(load_gl_sym(b"glDeleteShader\0")?);
            let get_uloc: GetUniformLocFn =
                std::mem::transmute(load_gl_sym(b"glGetUniformLocation\0")?);
            let gen_vaos: GenIdsFn = std::mem::transmute(load_gl_sym(b"glGenVertexArrays\0")?);
            let gen_texs: GenIdsFn = std::mem::transmute(load_gl_sym(b"glGenTextures\0")?);
            let tex_image_2d: TexImage2DFn = std::mem::transmute(load_gl_sym(b"glTexImage2D\0")?);
            let tex_param_i: TexParamIFn = std::mem::transmute(load_gl_sym(b"glTexParameteri\0")?);

            let gl_viewport = std::mem::transmute(load_gl_sym(b"glViewport\0")?);
            let gl_bind_fbo = std::mem::transmute(load_gl_sym(b"glBindFramebuffer\0")?);
            let gl_disable = std::mem::transmute(load_gl_sym(b"glDisable\0")?);
            let gl_use_prog = std::mem::transmute(load_gl_sym(b"glUseProgram\0")?);
            let gl_bind_vao: unsafe extern "C" fn(u32) =
                std::mem::transmute(load_gl_sym(b"glBindVertexArray\0")?);
            let gl_active_tex = std::mem::transmute(load_gl_sym(b"glActiveTexture\0")?);
            let gl_bind_tex: unsafe extern "C" fn(u32, u32) =
                std::mem::transmute(load_gl_sym(b"glBindTexture\0")?);
            let gl_pixel_store_i: unsafe extern "C" fn(u32, i32) =
                std::mem::transmute(load_gl_sym(b"glPixelStorei\0")?);
            let gl_tex_sub_image_2d = std::mem::transmute(load_gl_sym(b"glTexSubImage2D\0")?);
            let gl_uniform_1i = std::mem::transmute(load_gl_sym(b"glUniform1i\0")?);
            let gl_draw_arrays = std::mem::transmute(load_gl_sym(b"glDrawArrays\0")?);
            let gl_delete_prog = std::mem::transmute(load_gl_sym(b"glDeleteProgram\0")?);
            let gl_delete_vaos = std::mem::transmute(load_gl_sym(b"glDeleteVertexArrays\0")?);
            let gl_delete_texs = std::mem::transmute(load_gl_sym(b"glDeleteTextures\0")?);

            const VS_SRC: &[u8] = b"#version 300 es\n\
                out vec2 v_uv;\n\
                void main() {\n\
                    vec2 p = vec2((gl_VertexID & 1) != 0 ? 1.0 : -1.0,\n\
                                  (gl_VertexID & 2) != 0 ? 1.0 : -1.0);\n\
                    v_uv = vec2(p.x * 0.5 + 0.5, 0.5 - p.y * 0.5);\n\
                    gl_Position = vec4(p, 0.0, 1.0);\n\
                }\0";
            const FS_SRC: &[u8] = b"#version 300 es\n\
                precision mediump float;\n\
                in vec2 v_uv;\n\
                uniform sampler2D u_tex;\n\
                out vec4 fragColor;\n\
                void main() {\n\
                    vec3 bgr = texture(u_tex, v_uv).rgb;\n\
                    fragColor = vec4(bgr.bgr, 1.0);\n\
                }\0";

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
            link_prog(prog);
            delete_shader(vs);
            delete_shader(fs);

            let u_tex = get_uloc(prog, b"u_tex\0".as_ptr() as *const c_char);

            let mut vao = 0u32;
            gen_vaos(1, &mut vao);

            let mut tex = 0u32;
            gen_texs(1, &mut tex);
            gl_bind_tex(GL_TEXTURE_2D, tex);
            gl_pixel_store_i(GL_UNPACK_ALIGNMENT, 1);
            tex_param_i(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
            tex_param_i(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
            tex_param_i(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
            tex_param_i(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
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
                vao,
                tex,
                u_tex,
                gl_viewport,
                gl_bind_fbo,
                gl_disable,
                gl_use_prog,
                gl_bind_vao,
                gl_active_tex,
                gl_bind_tex,
                gl_pixel_store_i,
                gl_tex_sub_image_2d,
                gl_uniform_1i,
                gl_draw_arrays,
                gl_delete_prog,
                gl_delete_vaos,
                gl_delete_texs,
            })
        }

        pub unsafe fn blit_bgr_to_screen(&self, bgr_bytes: &[u8], win_w: u32, win_h: u32) {
            if bgr_bytes.len() < (LOGICAL_W as usize) * (LOGICAL_H as usize) * 3 {
                return;
            }
            (self.gl_bind_fbo)(GL_FRAMEBUFFER, 0);
            (self.gl_viewport)(0, 0, win_w.max(1) as i32, win_h.max(1) as i32);
            for cap in GL_DISABLE_CAPS {
                (self.gl_disable)(cap);
            }
            (self.gl_active_tex)(GL_TEXTURE0);
            (self.gl_bind_tex)(GL_TEXTURE_2D, self.tex);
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
            (self.gl_bind_vao)(self.vao);
            (self.gl_draw_arrays)(GL_TRIANGLE_STRIP, 0, 4);
            (self.gl_bind_vao)(0);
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
                if self.vao != 0 {
                    (self.gl_delete_vaos)(1, &self.vao);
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
    const EV_SW: u16 = 0x05;
    const SW_HEADPHONE_INSERT: u16 = 0x02;

    const KEY_NEXTSONG: u16 = 163;
    const KEY_PLAYPAUSE: u16 = 164;
    const KEY_PREVIOUSSONG: u16 = 165;

    const IN_MODIFY: u32 = 0x0000_0002;
    const IN_CLOSE_WRITE: u32 = 0x0000_0008;
    const IN_MOVED_TO: u32 = 0x0000_0080;

    // `_IOC(_IOC_READ=2, 'E'=0x45, 0x1b, 8)` on aarch64/x86_64 Linux
    const EVIOCGSW_8: std::os::raw::c_ulong = (2 << 30) | (8 << 16) | (0x45 << 8) | 0x1b;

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

    pub struct LinuxForegroundWatcher {
        ev_fds: Vec<(u32, c_int)>,
        last_rescan_ms: u64,
        pub jack_plugged: bool,
        inotify_fd: c_int,
        playpause_taps: u8,
        last_playpause_ms: u64,
    }

    impl LinuxForegroundWatcher {
        pub fn new() -> Self {
            let mut w = Self {
                ev_fds: Vec::new(),
                last_rescan_ms: 0,
                jack_plugged: false,
                inotify_fd: -1,
                playpause_taps: 0,
                last_playpause_ms: 0,
            };
            w.setup_inotify();
            w.rescan_evdev(1);
            w
        }

        fn setup_inotify(&mut self) {
            let Some(ud) = std::env::var("USERDATA_PATH")
                .ok()
                .filter(|s| !s.trim().is_empty())
            else {
                return;
            };
            let Ok(c_dir) = CString::new(ud) else {
                return;
            };
            unsafe {
                let ifd = inotify_init1(O_NONBLOCK | O_CLOEXEC);
                if ifd >= 0 {
                    let _ = inotify_add_watch(
                        ifd,
                        c_dir.as_ptr(),
                        IN_CLOSE_WRITE | IN_MODIFY | IN_MOVED_TO,
                    );
                    self.inotify_fd = ifd;
                }
            }
        }

        pub fn rescan_evdev(&mut self, now_ms: u64) {
            self.last_rescan_ms = now_ms;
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
                if fd >= 0 {
                    // Probe initial 3.5mm jack state via `EVIOCGSW`
                    let mut sw_bits = [0u8; 8];
                    let rc = unsafe { ioctl(fd, EVIOCGSW_8, sw_bits.as_mut_ptr()) };
                    if rc >= 0 && (sw_bits[0] & (1 << SW_HEADPHONE_INSERT)) != 0 {
                        self.jack_plugged = true;
                        c_audio_set_hp35_jack(true);
                    }
                    self.ev_fds.push((idx, fd));
                }
            }
        }

        pub fn poll(&mut self, now_ms: u64, out: &mut PolledInputBatch) {
            if now_ms.saturating_sub(self.last_rescan_ms) >= 3_000 {
                self.rescan_evdev(now_ms);
            }

            // 1. Poll `msettings.bin` changes via `inotify`
            if self.inotify_fd >= 0 {
                let mut buf = [0u8; 512];
                let mut changed = false;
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
                            if &raw_name[..nul] == b"msettings.bin" {
                                changed = true;
                            }
                        }
                        off = name_end;
                    }
                }
                if changed {
                    c_audio_notify_nextui_settings_changed();
                }
            }

            // 2. Poll `SW_HEADPHONE_INSERT` and USB-C inline media keys
            let mut dead = Vec::new();
            for (slot, &(_, fd)) in self.ev_fds.iter().enumerate() {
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
                        c_audio_set_hp35_jack(inserted);
                        if was_plugged && !inserted {
                            out.jack_unplugged_pause = true;
                        }
                    } else if ev.type_ == EV_KEY && ev.value == 1 {
                        match ev.code {
                            KEY_PLAYPAUSE => {
                                if self.playpause_taps > 0
                                    && now_ms.saturating_sub(self.last_playpause_ms) <= 320
                                {
                                    self.playpause_taps = (self.playpause_taps + 1).min(3);
                                } else {
                                    self.playpause_taps = 1;
                                }
                                self.last_playpause_ms = now_ms;
                            }
                            KEY_NEXTSONG => out.remote_next = true,
                            KEY_PREVIOUSSONG => out.remote_prev = true,
                            _ => {}
                        }
                    }
                }
            }
            for s in dead.into_iter().rev() {
                let (_, fd) = self.ev_fds.remove(s);
                unsafe {
                    let _ = close(fd);
                }
            }

            if self.playpause_taps > 0 && now_ms.saturating_sub(self.last_playpause_ms) > 320 {
                match self.playpause_taps {
                    1 => out.remote_play_pause = true,
                    2 => out.remote_next = true,
                    _ => out.remote_prev = true,
                }
                self.playpause_taps = 0;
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

    pub ui: Option<UiEngine>,
    pub viz: Option<VizEngine>,
    #[cfg_attr(
        any(test, not(any(target_os = "linux", target_os = "android"))),
        allow(dead_code)
    )]
    cjk_font_path: PathBuf,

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
    pub last_activity_ms: u64,
    pub reattach_guard_until_ms: u64,
    minimize_chord_latched: bool,

    // Volume rocker repeat when held
    vol_held_dir: i32,
    last_vol_repeat_ms: u64,

    #[cfg(all(not(test), target_os = "linux", not(target_os = "android")))]
    fg_watcher: Option<linux_hw_watch::LinuxForegroundWatcher>,
}

impl SdlDisplayContext {
    pub fn new_uninitialized(cjk_font_path: PathBuf) -> Self {
        Self {
            #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
            window: core::ptr::null_mut(),
            #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
            gl_ctx: core::ptr::null_mut(),
            #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
            raw_blitter: None,
            ui: None,
            viz: None,
            cjk_font_path,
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
            last_activity_ms: 0,
            reattach_guard_until_ms: 0,
            minimize_chord_latched: false,
            vol_held_dir: 0,
            last_vol_repeat_ms: 0,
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

    pub fn open_window_and_gl(&mut self, now_ms: u64) -> Result<(), String> {
        if self.ui.is_some() {
            return Ok(());
        }

        #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
        unsafe {
            use raw_sdl::*;

            let sub_flags = SDL_INIT_VIDEO | SDL_INIT_JOYSTICK | SDL_INIT_GAMECONTROLLER;
            if SDL_InitSubSystem(sub_flags) != 0 {
                let err = CStr::from_ptr(SDL_GetError()).to_string_lossy();
                return Err(format!("SDL_InitSubSystem failed: {err}"));
            }
            let _ = SDL_SetHint(
                b"SDL_JOYSTICK_ALLOW_BACKGROUND_EVENTS\0".as_ptr() as *const c_char,
                b"1\0".as_ptr() as *const c_char,
            );

            let _ = SDL_GL_SetAttribute(SDL_GL_CONTEXT_PROFILE_MASK, SDL_GL_CONTEXT_PROFILE_ES);
            let _ = SDL_GL_SetAttribute(SDL_GL_CONTEXT_MAJOR_VERSION, 3);
            let _ = SDL_GL_SetAttribute(SDL_GL_CONTEXT_MINOR_VERSION, 0);
            let _ = SDL_GL_SetAttribute(SDL_GL_RED_SIZE, 8);
            let _ = SDL_GL_SetAttribute(SDL_GL_GREEN_SIZE, 8);
            let _ = SDL_GL_SetAttribute(SDL_GL_BLUE_SIZE, 8);
            let _ = SDL_GL_SetAttribute(SDL_GL_ALPHA_SIZE, 8);
            let _ = SDL_GL_SetAttribute(SDL_GL_DEPTH_SIZE, 0);
            let _ = SDL_GL_SetAttribute(SDL_GL_STENCIL_SIZE, 8);
            let _ = SDL_GL_SetAttribute(SDL_GL_DOUBLEBUFFER, 1);

            let mut win_flags = SDL_WINDOW_OPENGL | SDL_WINDOW_SHOWN;
            if cfg!(target_os = "android") {
                win_flags |= SDL_WINDOW_FULLSCREEN_DESKTOP | SDL_WINDOW_RESIZABLE;
            }

            let win = SDL_CreateWindow(
                b"UIPod\0".as_ptr() as *const c_char,
                SDL_WINDOWPOS_CENTERED,
                SDL_WINDOWPOS_CENTERED,
                LOGICAL_W as c_int,
                LOGICAL_H as c_int,
                win_flags,
            );
            if win.is_null() {
                let err = CStr::from_ptr(SDL_GetError()).to_string_lossy();
                return Err(format!("SDL_CreateWindow failed: {err}"));
            }

            let ctx = SDL_GL_CreateContext(win);
            if ctx.is_null() {
                let err = CStr::from_ptr(SDL_GetError()).to_string_lossy();
                SDL_DestroyWindow(win);
                return Err(format!("SDL_GL_CreateContext failed: {err}"));
            }
            let _ = SDL_GL_MakeCurrent(win, ctx);
            let _ = SDL_GL_SetSwapInterval(1);
            let _ = SDL_ShowCursor(0);

            let mut dw: c_int = LOGICAL_W as c_int;
            let mut dh: c_int = LOGICAL_H as c_int;
            SDL_GL_GetDrawableSize(win, &mut dw, &mut dh);
            self.drawable_w = dw.max(320) as u32;
            self.drawable_h = dh.max(240) as u32;
            set_drawable_size_atomic(self.drawable_w as i32, self.drawable_h as i32);

            self.open_all_joysticks();

            let cjk_opt = self.cjk_font_path.exists().then_some(self.cjk_font_path.as_path());
            let ui_engine = UiEngine::new(|s| SDL_GL_GetProcAddress(s.as_ptr()), cjk_opt)?;
            let viz_engine = VizEngine::new(|s| SDL_GL_GetProcAddress(s.as_ptr()))?;
            let blitter = RawFbBlitter::new();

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
        self.last_activity_ms = now_ms;
        self.reset_held_inputs();
        c_hw_backlight_on();
        Ok(())
    }

    #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
    unsafe fn open_all_joysticks(&self) {
        use raw_sdl::*;
        let n = SDL_NumJoysticks();
        for i in 0..n {
            if cfg!(target_os = "android") && SDL_IsGameController(i) != 0 {
                let _ = SDL_GameControllerOpen(i);
            } else {
                let _ = SDL_JoystickOpen(i);
            }
        }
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
        set_analog_sticks_atomic(0, 0, 0, 0);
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
            if !self.gl_ctx.is_null() {
                raw_sdl::SDL_GL_DeleteContext(self.gl_ctx);
                self.gl_ctx = core::ptr::null_mut();
            }
            if !self.window.is_null() {
                raw_sdl::SDL_DestroyWindow(self.window);
                self.window = core::ptr::null_mut();
            }
            raw_sdl::SDL_QuitSubSystem(
                raw_sdl::SDL_INIT_VIDEO
                    | raw_sdl::SDL_INIT_JOYSTICK
                    | raw_sdl::SDL_INIT_GAMECONTROLLER,
            );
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

    pub fn swap_buffers(&mut self) {
        if self.app_in_background {
            return;
        }
        let woke = c_hw_take_woke_flag();
        if c_hw_is_panel_dark() && !woke {
            return;
        }
        #[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
        unsafe {
            if !self.window.is_null() {
                raw_sdl::SDL_GL_SwapWindow(self.window);
            }
        }
        if woke {
            c_hw_complete_wake();
            self.screen_blanked = false;
        }
    }

    pub fn present_raw_bgr(&mut self, fb_bgr: &[u8]) {
        if self.app_in_background {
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
        self.last_activity_ms = now_ms;
        c_hw_backlight_on();
    }

    pub fn blank_screen(&mut self) {
        if !self.screen_blanked {
            self.screen_blanked = true;
            c_hw_backlight_off();
        }
    }

    pub fn tick_backlight_timeout(
        &mut self,
        now_ms: u64,
        timeout_sec: u16,
        inhibit_blanking: bool,
    ) {
        if inhibit_blanking {
            self.last_activity_ms = now_ms;
            if self.screen_blanked {
                self.wake_screen(now_ms);
            }
            return;
        }
        if timeout_sec > 0 && !self.screen_blanked {
            let limit_ms = (timeout_sec as u64) * 1000;
            if now_ms.saturating_sub(self.last_activity_ms) >= limit_ms {
                self.blank_screen();
            }
        }
    }

    pub fn poll_input(&mut self, now_ms: u64, suppress_analog_dpad: bool) -> PolledInputBatch {
        let mut batch = PolledInputBatch {
            hold_locked: read_brick_hold_locked(),
            ..Default::default()
        };

        #[cfg(all(not(test), target_os = "linux", not(target_os = "android")))]
        if let Some(ref mut fw) = self.fg_watcher {
            fw.poll(now_ms, &mut batch);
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
                            let _ = SDL_GameControllerOpen(idx);
                        } else {
                            let _ = SDL_JoystickOpen(idx);
                        }
                    }
                    SDL_KEYDOWN => {
                        let sc = ev.key_scancode();
                        let repeat = ev.key_repeat() != 0;
                        // Power button is ALWAYS evaluated, even while Hold is locked!
                        if sc == SDL_SCANCODE_POWER {
                            if !repeat && self.power_down_ms.is_none() {
                                self.power_down_ms = Some(now_ms);
                                self.power_long_fired = false;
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
                        } else if sc == SDL_SCANCODE_AUDIOPLAY && !repeat && !batch.hold_locked {
                            batch.remote_play_pause = true;
                        } else if sc == SDL_SCANCODE_AUDIONEXT && !repeat && !batch.hold_locked {
                            batch.remote_next = true;
                        } else if sc == SDL_SCANCODE_AUDIOPREV && !repeat && !batch.hold_locked {
                            batch.remote_prev = true;
                        } else if !repeat {
                            self.kbd_mask |= map_scancode_to_btn(sc);
                        }
                    }
                    SDL_KEYUP => {
                        let sc = ev.key_scancode();
                        if sc == SDL_SCANCODE_POWER {
                            if self.power_down_ms.take().is_some() && !self.power_long_fired {
                                if self.screen_blanked || c_hw_is_panel_dark() {
                                    self.wake_screen(now_ms);
                                } else {
                                    self.blank_screen();
                                }
                            }
                            self.power_long_fired = false;
                        } else if sc == SDL_SCANCODE_VOLUMEUP || sc == SDL_SCANCODE_VOLUMEDOWN {
                            self.vol_held_dir = 0;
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

        // Check long-press Power (`>= 1000ms` -> safe hardware poweroff, even when Hold is locked!)
        if let Some(down_ms) = self.power_down_ms {
            if !self.power_long_fired && now_ms.saturating_sub(down_ms) >= 1_000 {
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
            compute_stick_dpad_mask(&self.analog_axes)
        };

        let raw_now =
            self.kbd_mask | self.joy_btn_mask | self.hat_mask | self.axis_dpad_mask | self.trigger_mask;

        // Clear suppression bits once physically released
        self.suppressed_until_release &= raw_now;

        if batch.hold_locked {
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
            0
        } else {
            raw_now & !self.suppressed_until_release
        };

        let newly_pressed = effective_now & !self.combined_held;
        let newly_released = self.combined_held & !effective_now;

        // If screen is blanked, the first non-volume button press wakes the panel WITHOUT firing UI action!
        if (self.screen_blanked || c_hw_is_panel_dark()) && newly_pressed != 0 {
            self.wake_screen(now_ms);
            self.suppressed_until_release |= effective_now;
            self.combined_held = 0;
            return batch;
        }

        if newly_pressed != 0 || newly_released != 0 {
            self.last_activity_ms = now_ms;
        }

        self.combined_held = effective_now;
        batch.pressed_mask = newly_pressed;
        batch.released_mask = newly_released;
        batch
    }
}

impl Drop for SdlDisplayContext {
    fn drop(&mut self) {
        self.destroy_for_headless();
    }
}

fn compute_stick_dpad_mask(axes: &[i32; 4]) -> u32 {
    let mut m = 0u32;
    for &(ax, ay) in &[(axes[0], axes[1]), (axes[2], axes[3])] {
        if ax < -STICK_DEADZONE {
            m |= btn::LEFT;
        } else if ax > STICK_DEADZONE {
            m |= btn::RIGHT;
        }
        if ay < -STICK_DEADZONE {
            m |= btn::UP;
        } else if ay > STICK_DEADZONE {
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

pub fn sdl_ticks_ms() -> u64 {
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
