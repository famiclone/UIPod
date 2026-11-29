//! Lock-free Android SDL2 Audio (`AAudio` / `OpenSLES` / `AudioTrack`) callback sink
//! (`48,000 Hz`, `allowed_changes = 0`, `1024`-frame period, hardware latency & `TrackIntel` tap).

use std::ffi::CString;
use std::os::raw::{c_char, c_int, c_uchar, c_ushort, c_void};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};

use crate::engine::{RenderCore, SharedEngineBridge};
use crate::sink::{ddb_to_linear_gain, monotonic_now_ms, quantize_f32_to_s16_dithered, AudioSink};

const SDL_INIT_AUDIO: u32 = 0x0000_0010;
const AUDIO_S16LSB: u16 = 0x8010;
const ANDROID_DEFAULT_RATE: u32 = 48_000;
const ANDROID_PERIOD_FRAMES: u16 = 1024;
const AAUDIO_PIPELINE_BASE_DELAY_US: u32 = 15_000;
const VOL_MIN_DDB: i32 = -600;
const VOL_MAX_DDB: i32 = 0;
const VOL_STEP_DDB: i32 = 10;

static ANDROID_VOL_FIXED: AtomicBool = AtomicBool::new(false);
static ANDROID_INITIAL_QUERIED: AtomicBool = AtomicBool::new(false);
static ANDROID_LAST_SYNCED_DDB: AtomicI32 = AtomicI32::new(i32::MIN);
static ANDROID_ENGINE_READY: AtomicBool = AtomicBool::new(false);
static ANDROID_VOL_HOOK: OnceLock<Arc<dyn Fn(i32) + Send + Sync>> = OnceLock::new();

/// Register host callback invoked when Android's hardware `STREAM_MUSIC` volume changes.
pub fn register_android_volume_callback(cb: Arc<dyn Fn(i32) + Send + Sync>) {
    let _ = ANDROID_VOL_HOOK.set(cb);
}

fn permille_from_ddb(vol_ddb: i32) -> i32 {
    if vol_ddb <= VOL_MIN_DDB {
        return 0;
    }
    if vol_ddb >= VOL_MAX_DDB {
        return 1000;
    }
    let min_norm = 10.0f64.powf(((VOL_MIN_DDB - VOL_MAX_DDB) as f64) / 600.0);
    let norm = 10.0f64.powf(((vol_ddb - VOL_MAX_DDB) as f64) / 600.0);
    let u = ((norm - min_norm) / (1.0 - min_norm)).clamp(0.0, 1.0);
    (u * 1000.0).round() as i32
}

pub fn ddb_from_android_steps(cur: i32, min_v: i32, max_v: i32) -> i32 {
    if max_v <= min_v || cur >= max_v {
        return VOL_MAX_DDB;
    }
    if cur <= min_v {
        return VOL_MIN_DDB;
    }
    let u = ((cur - min_v) as f64) / ((max_v - min_v) as f64);
    let min_norm = 10.0f64.powf(((VOL_MIN_DDB - VOL_MAX_DDB) as f64) / 600.0);
    let lin = min_norm + u * (1.0 - min_norm);
    let ddb_f = (VOL_MAX_DDB as f64) + 600.0 * lin.log10();
    let ddb = ((ddb_f / (VOL_STEP_DDB as f64)).round() as i32) * VOL_STEP_DDB;
    ddb.clamp(VOL_MIN_DDB + VOL_STEP_DDB, VOL_MAX_DDB)
}

/// Handle `UIPodActivity.nativeOnAndroidVolumeChanged(cur, min_v, max_v, is_fixed)` from JNI.
pub fn handle_android_system_volume_changed(cur: i32, min_v: i32, max_v: i32, is_fixed: bool) {
    ANDROID_VOL_FIXED.store(is_fixed, Ordering::Release);
    if is_fixed {
        return;
    }
    let ddb = ddb_from_android_steps(cur, min_v, max_v);
    ANDROID_LAST_SYNCED_DDB.store(ddb, Ordering::Release);
    if ANDROID_ENGINE_READY.load(Ordering::Acquire) {
        if let Some(cb) = ANDROID_VOL_HOOK.get() {
            cb(ddb);
        }
    }
}

type SdlAudioDeviceId = u32;
type SdlAudioCallback = Option<unsafe extern "C" fn(userdata: *mut c_void, stream: *mut u8, len: c_int)>;

#[repr(C)]
struct SdlAudioSpec {
    freq: c_int,
    format: c_ushort,
    channels: c_uchar,
    silence: c_uchar,
    samples: c_ushort,
    padding: c_ushort,
    size: u32,
    callback: SdlAudioCallback,
    userdata: *mut c_void,
}

#[link(name = "SDL2")]
extern "C" {
    fn SDL_WasInit(flags: u32) -> u32;
    fn SDL_InitSubSystem(flags: u32) -> c_int;
    fn SDL_OpenAudioDevice(
        device: *const c_char,
        iscapture: c_int,
        desired: *const SdlAudioSpec,
        obtained: *mut SdlAudioSpec,
        allowed_changes: c_int,
    ) -> SdlAudioDeviceId;
    fn SDL_PauseAudioDevice(dev: SdlAudioDeviceId, pause_on: c_int);
    fn SDL_CloseAudioDevice(dev: SdlAudioDeviceId);
    fn SDL_AndroidGetJNIEnv() -> *mut *const *const c_void;
}

// Official Android NDK `<jni.h>` `JNINativeInterface` slot indices:
const JNI_FIND_CLASS: usize = 6;
const JNI_EXCEPTION_CLEAR: usize = 17;
const JNI_DELETE_LOCAL_REF: usize = 23;
const JNI_GET_STATIC_METHOD_ID: usize = 113;
const JNI_CALL_STATIC_VOID_METHOD_A: usize = 143;

#[repr(C)]
union JValue {
    i: c_int,
    j: i64,
    l: *mut c_void,
}

unsafe fn jni_call_activity_void(method: &str, sig: &str, int_arg: Option<c_int>) {
    let env = SDL_AndroidGetJNIEnv();
    if env.is_null() || (*env).is_null() {
        return;
    }
    let vtbl = *env;
    let find_class: unsafe extern "C" fn(*mut *const *const c_void, *const c_char) -> *mut c_void =
        std::mem::transmute(*vtbl.add(JNI_FIND_CLASS));
    let exception_clear: unsafe extern "C" fn(*mut *const *const c_void) =
        std::mem::transmute(*vtbl.add(JNI_EXCEPTION_CLEAR));
    let delete_local_ref: unsafe extern "C" fn(*mut *const *const c_void, *mut c_void) =
        std::mem::transmute(*vtbl.add(JNI_DELETE_LOCAL_REF));
    let get_static_mid: unsafe extern "C" fn(
        *mut *const *const c_void,
        *mut c_void,
        *const c_char,
        *const c_char,
    ) -> *mut c_void = std::mem::transmute(*vtbl.add(JNI_GET_STATIC_METHOD_ID));
    let call_static_void_a: unsafe extern "C" fn(
        *mut *const *const c_void,
        *mut c_void,
        *mut c_void,
        *const JValue,
    ) = std::mem::transmute(*vtbl.add(JNI_CALL_STATIC_VOID_METHOD_A));

    let Ok(cls_c) = CString::new("dev/famiclone/uipod/UIPodActivity") else {
        return;
    };
    let cls = find_class(env, cls_c.as_ptr());
    if cls.is_null() {
        exception_clear(env);
        return;
    }
    if let (Ok(m_c), Ok(s_c)) = (CString::new(method), CString::new(sig)) {
        let mid = get_static_mid(env, cls, m_c.as_ptr(), s_c.as_ptr());
        if !mid.is_null() {
            if let Some(v) = int_arg {
                let args = [JValue { i: v }];
                call_static_void_a(env, cls, mid, args.as_ptr());
            } else {
                call_static_void_a(env, cls, mid, std::ptr::null());
            }
        } else {
            exception_clear(env);
        }
    }
    delete_local_ref(env, cls);
}

struct CallbackContext {
    render_core: RenderCore,
    bridge: Arc<SharedEngineBridge>,
    sample_rate: u32,
    hw_latency_frames: Arc<AtomicU32>,
    sw_gain_l_bits: Arc<AtomicU32>,
    sw_gain_r_bits: Arc<AtomicU32>,
    f32_scratch: Vec<f32>,
    dither_rng: u32,
}

unsafe extern "C" fn sdl_rt_audio_callback(userdata: *mut c_void, stream: *mut u8, len: c_int) {
    if userdata.is_null() || stream.is_null() || len <= 0 {
        return;
    }
    let ctx = unsafe { &mut *(userdata as *mut CallbackContext) };
    let want_frames = (len as usize) / 4;
    if want_frames == 0 {
        unsafe {
            std::ptr::write_bytes(stream, 0, len as usize);
        }
        return;
    }

    if ctx.f32_scratch.len() < want_frames * 2 {
        ctx.f32_scratch.resize(want_frames * 2, 0.0);
    }

    let base_hw_frames =
        ((AAUDIO_PIPELINE_BASE_DELAY_US as u64 * ctx.sample_rate as u64) / 1_000_000) as usize
            + want_frames;
    ctx.hw_latency_frames
        .store(base_hw_frames as u32, Ordering::Release);

    ctx.render_core.render_f32(
        &mut ctx.f32_scratch[..want_frames * 2],
        ctx.sample_rate,
        base_hw_frames,
        monotonic_now_ms(),
    );
    ctx.bridge.wake_decode_worker();

    let out_s16 = unsafe { std::slice::from_raw_parts_mut(stream as *mut i16, want_frames * 2) };
    let gl = f32::from_bits(ctx.sw_gain_l_bits.load(Ordering::Acquire));
    let gr = f32::from_bits(ctx.sw_gain_r_bits.load(Ordering::Acquire));
    quantize_f32_to_s16_dithered(
        &ctx.f32_scratch[..want_frames * 2],
        out_s16,
        gl,
        gr,
        &mut ctx.dither_rng,
    );

    let tail_bytes = (len as usize).saturating_sub(want_frames * 4);
    if tail_bytes > 0 {
        unsafe {
            std::ptr::write_bytes(stream.add(want_frames * 4), 0, tail_bytes);
        }
    }
}

pub struct SdlAndroidSink {
    dev_id: SdlAudioDeviceId,
    sample_rate: u32,
    hw_latency_frames: Arc<AtomicU32>,
    vol_l_ddb: AtomicI32,
    vol_r_ddb: AtomicI32,
    sw_gain_l_bits: Arc<AtomicU32>,
    sw_gain_r_bits: Arc<AtomicU32>,
    ctx_ptr: *mut CallbackContext,
}

unsafe impl Send for SdlAndroidSink {}
unsafe impl Sync for SdlAndroidSink {}

impl SdlAndroidSink {
    pub fn open(render_core: RenderCore, bridge: Arc<SharedEngineBridge>) -> Result<Self, String> {
        unsafe {
            if (SDL_WasInit(SDL_INIT_AUDIO) & SDL_INIT_AUDIO) == 0 && SDL_InitSubSystem(SDL_INIT_AUDIO) < 0 {
                return Err("SDL_InitSubSystem(SDL_INIT_AUDIO) failed".to_string());
            }
        }

        let hw_latency_frames = Arc::new(AtomicU32::new(ANDROID_PERIOD_FRAMES as u32 * 2));
        let sw_gain_l_bits = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let sw_gain_r_bits = Arc::new(AtomicU32::new(1.0f32.to_bits()));

        let ctx = Box::new(CallbackContext {
            render_core,
            bridge,
            sample_rate: ANDROID_DEFAULT_RATE,
            hw_latency_frames: Arc::clone(&hw_latency_frames),
            sw_gain_l_bits: Arc::clone(&sw_gain_l_bits),
            sw_gain_r_bits: Arc::clone(&sw_gain_r_bits),
            f32_scratch: vec![0.0f32; (ANDROID_PERIOD_FRAMES as usize) * 4 * 2],
            dither_rng: 0xC3A5_F00D,
        });
        let ctx_ptr = Box::into_raw(ctx);

        let desired = SdlAudioSpec {
            freq: ANDROID_DEFAULT_RATE as c_int,
            format: AUDIO_S16LSB,
            channels: 2,
            silence: 0,
            samples: ANDROID_PERIOD_FRAMES,
            padding: 0,
            size: 0,
            callback: Some(sdl_rt_audio_callback),
            userdata: ctx_ptr as *mut c_void,
        };
        let mut obtained: SdlAudioSpec = unsafe { std::mem::zeroed() };

        let dev_id = unsafe {
            SDL_OpenAudioDevice(std::ptr::null(), 0, &desired, &mut obtained, 0)
        };
        if dev_id == 0 {
            unsafe {
                drop(Box::from_raw(ctx_ptr));
            }
            return Err("SDL_OpenAudioDevice failed".to_string());
        }

        let actual_sr = if obtained.freq > 0 {
            obtained.freq as u32
        } else {
            ANDROID_DEFAULT_RATE
        };
        unsafe {
            (*ctx_ptr).sample_rate = actual_sr;
            SDL_PauseAudioDevice(dev_id, 0);
        }

        Ok(Self {
            dev_id,
            sample_rate: actual_sr,
            hw_latency_frames,
            vol_l_ddb: AtomicI32::new(0),
            vol_r_ddb: AtomicI32::new(0),
            sw_gain_l_bits,
            sw_gain_r_bits,
            ctx_ptr,
        })
    }
}

impl AudioSink for SdlAndroidSink {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn hardware_latency_frames(&self) -> usize {
        self.hw_latency_frames.load(Ordering::Acquire) as usize
    }

    fn set_volume_ddb(&self, vol_l_ddb: i32, vol_r_ddb: i32) {
        let vl = vol_l_ddb.clamp(VOL_MIN_DDB, VOL_MAX_DDB);
        let vr = vol_r_ddb.clamp(VOL_MIN_DDB, VOL_MAX_DDB);
        self.vol_l_ddb.store(vl, Ordering::Release);
        self.vol_r_ddb.store(vr, Ordering::Release);

        ANDROID_ENGINE_READY.store(true, Ordering::Release);
        if !ANDROID_INITIAL_QUERIED.swap(true, Ordering::AcqRel) {
            unsafe {
                jni_call_activity_void("queryAndPushStreamVolume", "()V", None);
            }
            if !ANDROID_VOL_FIXED.load(Ordering::Acquire)
                && ANDROID_LAST_SYNCED_DDB.load(Ordering::Acquire) != i32::MIN
            {
                return;
            }
        }

        if ANDROID_VOL_FIXED.load(Ordering::Acquire) {
            let gl = ddb_to_linear_gain(vl);
            let gr = ddb_to_linear_gain(vr);
            self.sw_gain_l_bits.store(gl.to_bits(), Ordering::Release);
            self.sw_gain_r_bits.store(gr.to_bits(), Ordering::Release);
            return;
        }

        // Preserve L/R balance offset in software while Android `STREAM_MUSIC` handles coarse loudness
        let common = vl.max(vr);
        let (gl, gr) = if common <= VOL_MIN_DDB {
            (0.0, 0.0)
        } else {
            let bl = if vl <= VOL_MIN_DDB {
                0.0
            } else {
                ddb_to_linear_gain(vl - common)
            };
            let br = if vr <= VOL_MIN_DDB {
                0.0
            } else {
                ddb_to_linear_gain(vr - common)
            };
            (bl, br)
        };
        self.sw_gain_l_bits.store(gl.to_bits(), Ordering::Release);
        self.sw_gain_r_bits.store(gr.to_bits(), Ordering::Release);

        if common <= VOL_MIN_DDB {
            if ANDROID_LAST_SYNCED_DDB.swap(VOL_MIN_DDB, Ordering::AcqRel) != VOL_MIN_DDB {
                unsafe {
                    jni_call_activity_void("setStreamVolumePermille", "(I)V", Some(0));
                }
            }
            return;
        }

        let prev = ANDROID_LAST_SYNCED_DDB.load(Ordering::Acquire);
        if prev == i32::MIN || (common - prev).abs() >= VOL_STEP_DDB {
            ANDROID_LAST_SYNCED_DDB.store(common, Ordering::Release);
            let permille = permille_from_ddb(common);
            unsafe {
                jni_call_activity_void("setStreamVolumePermille", "(I)V", Some(permille));
            }
        }
    }

    fn set_background_mode(&self, _background: bool) {}

    fn adjust_background_volume_steps(&self, _delta_steps: i32) {}

    fn set_direct_dac_hw0(&self, _enabled: bool) {}

    fn set_suspended(&self, suspended: bool) {
        if self.dev_id != 0 {
            unsafe {
                SDL_PauseAudioDevice(self.dev_id, if suspended { 1 } else { 0 });
            }
        }
    }

    fn shutdown(&mut self) {
        if self.dev_id != 0 {
            unsafe {
                SDL_CloseAudioDevice(self.dev_id);
            }
            self.dev_id = 0;
        }
        if !self.ctx_ptr.is_null() {
            unsafe {
                drop(Box::from_raw(self.ctx_ptr));
            }
            self.ctx_ptr = std::ptr::null_mut();
        }
    }
}

impl Drop for SdlAndroidSink {
    fn drop(&mut self) {
        self.shutdown();
    }
}
