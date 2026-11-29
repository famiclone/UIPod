//! Standalone `LegacyCodecRunner` hosting Rockbox `.codec` / `lib*.so` binary plugins (`ABI v50`)
//! on a preemptive `std::thread` with ZERO Rockbox C headers or global symbol dependencies.
//!
//! Verified 1:1 against `lib/rbcodec/codecs/codecs.h` & `apps/codecs.c`:
//! - `CodecApi`: `34` LP64 slots (`272` bytes on 64-bit `aarch64` / `x86_64`).
//! - `Mp3Entry`: standalone `#[repr(C)]` tag/trim/ReplayGain block (`MAX_PATH = 260`, `ID3V2_BUF_SIZE = 1800`).
//! - Backed by POSIX `File` (`read` / `Seek` `256 KiB` sliding file cache), `4 MiB` aligned
//!   `codec_get_buffer` arena, no-op `yield_fn`, and `pcmbuf_insert` converting `s16` (`depth <= 16`)
//!   and `s32` (`depth > 16`, `scale = 1.0 / (1 << depth)`) directly into stereo `f32` frames!

use std::cell::Cell;
use std::collections::VecDeque;
use std::ffi::{CStr, CString};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::raw::{c_char, c_int, c_long, c_uchar, c_uint, c_ulong, c_ushort, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::decoder::StreamDecoder;

pub const CODEC_MAGIC: c_ulong = 0x5243_4F44; // "RCOD"
pub const CODEC_API_VERSION: c_ushort = 50;
pub const RETRO_HANDHELD_TARGET_ID: c_ushort = 122;

pub const CODEC_LOAD: c_int = 0;
pub const CODEC_UNLOAD: c_int = 1;

pub const CODEC_OK: c_int = 0;
pub const CODEC_ERROR: c_int = -1;

pub const CODEC_ACTION_HALT: c_long = -1;
pub const CODEC_ACTION_NULL: c_long = 0;
pub const CODEC_ACTION_SEEK_TIME: c_long = 1;

pub const DSP_RESET: c_int = 0;
pub const DSP_SET_FREQUENCY: c_int = 1;
pub const DSP_SET_SAMPLE_DEPTH: c_int = 2;
pub const DSP_SET_STEREO_MODE: c_int = 3;

pub const STEREO_INTERLEAVED: isize = 0;
pub const STEREO_NONINTERLEAVED: isize = 1;
pub const STEREO_MONO: isize = 2;

const CODEC_ARENA_BYTES: usize = 4 * 1024 * 1024; // 0x400000 (`CODEC_SIZE`)
const FILE_CACHE_BYTES: usize = 256 * 1024;
const PCM_FIFO_CAP_FRAMES: usize = 16_384;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct LcHeader {
    pub magic: c_ulong,
    pub target_id: c_ushort,
    pub api_version: c_ushort,
    pub load_addr: *mut u8,
    pub end_addr: *mut u8,
}

unsafe impl Send for LcHeader {}
unsafe impl Sync for LcHeader {}

#[repr(C)]
pub struct CodecHeader {
    pub lc_hdr: LcHeader,
    pub entry_point: unsafe extern "C" fn(reason: c_int) -> c_int,
    pub run_proc: unsafe extern "C" fn() -> c_int,
    pub api: *mut *mut CodecApi,
    pub api_size: usize,
}

unsafe impl Send for CodecHeader {}
unsafe impl Sync for CodecHeader {}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct EmbeddedCuesheet {
    pub size: c_int,
    pub pos: i64,
    pub encoding: c_int,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Mp3Entry {
    pub path: [c_char; 260],
    pub title: *mut c_char,
    pub artist: *mut c_char,
    pub album: *mut c_char,
    pub genre_string: *mut c_char,
    pub disc_string: *mut c_char,
    pub track_string: *mut c_char,
    pub year_string: *mut c_char,
    pub composer: *mut c_char,
    pub comment: *mut c_char,
    pub albumartist: *mut c_char,
    pub grouping: *mut c_char,
    pub discnum: c_int,
    pub tracknum: c_int,
    pub layer: c_int,
    pub year: c_int,
    pub id3version: c_uchar,
    pub codectype: c_uint,
    pub bitrate: c_uint,
    pub frequency: c_ulong,
    pub id3v2len: c_ulong,
    pub id3v1len: c_ulong,
    pub first_frame_offset: c_ulong,
    pub filesize: c_ulong,
    pub length: c_ulong,
    pub elapsed: c_ulong,
    pub lead_trim: c_int,
    pub tail_trim: c_int,
    pub samples: u64,
    pub frame_count: c_ulong,
    pub bytesperframe: c_ulong,
    pub vbr: bool,
    pub has_toc: bool,
    pub toc: [c_uchar; 100],
    pub needs_upsampling_correction: bool,
    pub id3v2buf: [c_char; 1800],
    pub id3v1buf: [[c_char; 92]; 4],
    pub offset: c_ulong,
    pub index: c_int,
    pub skip_resume_adjustments: bool,
    pub track_level: c_long,
    pub album_level: c_long,
    pub track_gain: c_long,
    pub album_gain: c_long,
    pub track_peak: c_long,
    pub album_peak: c_long,
    pub has_embedded_cuesheet: bool,
    pub embedded_cuesheet: EmbeddedCuesheet,
    pub cuesheet: *mut c_void,
    pub mb_track_id: *mut c_char,
    pub is_asf_stream: bool,
}

impl Default for Mp3Entry {
    fn default() -> Self {
        // SAFETY: All-zeros is valid for every integer, bool (`0`), array, and raw pointer field in `Mp3Entry`.
        unsafe { std::mem::zeroed() }
    }
}

/// Standalone `#[repr(C)]` mirror of Rockbox `struct codec_api` (`CODEC_API_VERSION = 50`).
#[repr(C)]
pub struct CodecApi {
    pub filesize: i64, // `off_t` on 64-bit Linux/Android/macOS
    pub curpos: i64,
    pub id3: *mut Mp3Entry,
    pub audio_hid: c_int,
    pub dsp: *mut c_void,

    pub codec_get_buffer: unsafe extern "C" fn(size: *mut usize) -> *mut c_void,
    pub pcmbuf_insert: unsafe extern "C" fn(ch1: *const c_void, ch2: *const c_void, count: c_int),
    pub set_elapsed: unsafe extern "C" fn(value: c_ulong),
    pub read_filebuf: unsafe extern "C" fn(ptr: *mut c_void, size: usize) -> usize,
    pub request_buffer: unsafe extern "C" fn(realsize: *mut usize, reqsize: usize) -> *mut c_void,
    pub advance_buffer: unsafe extern "C" fn(amount: usize),
    pub seek_buffer: unsafe extern "C" fn(newpos: usize) -> bool,
    pub seek_complete: unsafe extern "C" fn(),
    pub set_offset: unsafe extern "C" fn(value: usize),
    pub configure: unsafe extern "C" fn(setting: c_int, value: isize),
    pub get_command: unsafe extern "C" fn(param: *mut isize) -> c_long,
    pub loop_track: unsafe extern "C" fn() -> bool,
    pub strip_filesize: unsafe extern "C" fn(value: i64),

    pub sleep: unsafe extern "C" fn(ticks: c_uint) -> c_uint,
    pub yield_fn: unsafe extern "C" fn(),

    pub commit_dcache: unsafe extern "C" fn(),
    pub commit_discard_dcache: unsafe extern "C" fn(),
    pub commit_discard_idcache: unsafe extern "C" fn(),

    pub strcpy: unsafe extern "C" fn(dst: *mut c_char, src: *const c_char) -> *mut c_char,
    pub strlen: unsafe extern "C" fn(str_ptr: *const c_char) -> usize,
    pub strcmp: unsafe extern "C" fn(s1: *const c_char, s2: *const c_char) -> c_int,
    pub strcat: unsafe extern "C" fn(s1: *mut c_char, s2: *const c_char) -> *mut c_char,
    pub memset: unsafe extern "C" fn(dst: *mut c_void, c: c_int, length: usize) -> *mut c_void,
    pub memcpy: unsafe extern "C" fn(out: *mut c_void, inp: *const c_void, n: usize) -> *mut c_void,
    pub memmove: unsafe extern "C" fn(out: *mut c_void, inp: *const c_void, n: usize) -> *mut c_void,
    pub memcmp: unsafe extern "C" fn(s1: *const c_void, s2: *const c_void, n: usize) -> c_int,
    pub memchr: unsafe extern "C" fn(s1: *const c_void, c: c_int, n: usize) -> *mut c_void,

    pub qsort: unsafe extern "C" fn(
        base: *mut c_void,
        nmemb: usize,
        size: usize,
        compar: Option<unsafe extern "C" fn(*const c_void, *const c_void) -> c_int>,
    ),
    pub panicf: unsafe extern "C" fn(msg: *const c_char),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<CodecApi>() == 272);

#[cfg(unix)]
mod dl {
    use std::os::raw::{c_char, c_int, c_void};

    pub const RTLD_NOW: c_int = 2;
    #[cfg(target_os = "macos")]
    pub const RTLD_LOCAL: c_int = 4;
    #[cfg(not(target_os = "macos"))]
    pub const RTLD_LOCAL: c_int = 0;

    extern "C" {
        pub fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        pub fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        pub fn dlclose(handle: *mut c_void) -> c_int;
    }
}

extern "C" {
    fn qsort(
        base: *mut c_void,
        nmemb: usize,
        size: usize,
        compar: Option<unsafe extern "C" fn(*const c_void, *const c_void) -> c_int>,
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingCmd {
    None,
    SeekMs(u32),
    Halt,
}

struct SharedBridge {
    state: Mutex<BridgeState>,
    cv_space: Condvar,
    cv_data: Condvar,
    sample_rate: AtomicU32,
    elapsed_ms: AtomicU32,
    loop_enabled: AtomicBool,
    active_gen: AtomicU64,
}

struct BridgeState {
    pcm_fifo: VecDeque<f32>, // interleaved stereo f32
    pending_cmd: PendingCmd,
    worker_gen: u64,
    finished: bool,
    init_done: bool,
    init_ok: bool,
}

/// Per-instance host state owned exclusively by the `.codec` worker thread while `run_proc` executes.
struct CodecWorkerHost {
    ci: Box<CodecApi>,
    id3: Box<Mp3Entry>,
    arena: Vec<u64>, // 8-byte / 16-byte aligned 4 MiB pool
    file: Option<File>,
    file_len: i64,
    cache: Vec<u8>,
    cache_file_off: i64,
    cache_valid_len: usize,
    sample_depth: c_int,
    stereo_mode: isize,
    shared: Arc<SharedBridge>,
}

thread_local! {
    static TLS_HOST: Cell<*mut CodecWorkerHost> = const { Cell::new(std::ptr::null_mut()) };
}

#[inline]
unsafe fn with_host<R>(default: R, f: impl FnOnce(&mut CodecWorkerHost) -> R) -> R {
    let ptr = TLS_HOST.with(|c| c.get());
    if ptr.is_null() {
        default
    } else {
        f(unsafe { &mut *ptr })
    }
}

impl CodecWorkerHost {
    fn fill_cache_at(&mut self, file_pos: i64, min_want: usize) -> usize {
        if file_pos < 0 || file_pos >= self.file_len {
            return 0;
        }
        if file_pos >= self.cache_file_off {
            let rel = (file_pos - self.cache_file_off) as usize;
            if rel < self.cache_valid_len {
                let avail = self.cache_valid_len - rel;
                let rem_file = (self.file_len - file_pos) as usize;
                if avail >= min_want.min(rem_file).min(FILE_CACHE_BYTES / 2) {
                    return avail;
                }
            }
        }
        let Some(ref mut f) = self.file else {
            return 0;
        };
        if f.seek(SeekFrom::Start(file_pos as u64)).is_err() {
            return 0;
        }
        let mut total = 0usize;
        while total < self.cache.len() {
            match f.read(&mut self.cache[total..]) {
                Ok(0) => break,
                Ok(n) => total += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        self.cache_file_off = file_pos;
        self.cache_valid_len = total;
        total
    }
}

// ============================================================================
// Standalone `extern "C"` vtable callbacks for `CodecApi`
// ============================================================================

unsafe extern "C" fn cb_codec_get_buffer(size: *mut usize) -> *mut c_void {
    unsafe {
        with_host(std::ptr::null_mut(), |h| {
            let base = h.arena.as_mut_ptr() as usize;
            let aligned = (base + 15) & !15;
            let pad = aligned - base;
            let total_bytes = h.arena.len() * std::mem::size_of::<u64>();
            let usable = total_bytes.saturating_sub(pad);
            if !size.is_null() {
                *size = usable;
            }
            aligned as *mut c_void
        })
    }
}

unsafe extern "C" fn cb_pcmbuf_insert(ch1: *const c_void, ch2: *const c_void, count: c_int) {
    if ch1.is_null() || count <= 0 {
        return;
    }
    let frames = count as usize;
    unsafe {
        with_host((), |h| {
            let mut conv = Vec::with_capacity(frames * 2);
            let depth = h.sample_depth;
            let mode = h.stereo_mode;

            if depth <= 16 {
                let inv = 1.0 / 32_768.0f32;
                let p0 = ch1 as *const i16;
                match mode {
                    STEREO_INTERLEAVED => {
                        let sl = std::slice::from_raw_parts(p0, frames * 2);
                        for &s in sl {
                            conv.push((s as f32) * inv);
                        }
                    }
                    STEREO_MONO => {
                        let sl = std::slice::from_raw_parts(p0, frames);
                        for &s in sl {
                            let v = (s as f32) * inv;
                            conv.push(v);
                            conv.push(v);
                        }
                    }
                    _ => {
                        let sl = std::slice::from_raw_parts(p0, frames);
                        let sr = if ch2.is_null() {
                            sl
                        } else {
                            std::slice::from_raw_parts(ch2 as *const i16, frames)
                        };
                        for i in 0..frames {
                            conv.push((sl[i] as f32) * inv);
                            conv.push((sr[i] as f32) * inv);
                        }
                    }
                }
            } else {
                // Rockbox `sample_depth > 16`: signed 32-bit fixed point with `frac_bits = depth`
                let shift = (depth as u32).clamp(17, 31);
                let inv = 1.0 / ((1u64 << shift) as f32);
                let p0 = ch1 as *const i32;
                match mode {
                    STEREO_INTERLEAVED => {
                        let sl = std::slice::from_raw_parts(p0, frames * 2);
                        for &s in sl {
                            conv.push(((s as f32) * inv).clamp(-1.0, 1.0));
                        }
                    }
                    STEREO_MONO => {
                        let sl = std::slice::from_raw_parts(p0, frames);
                        for &s in sl {
                            let v = ((s as f32) * inv).clamp(-1.0, 1.0);
                            conv.push(v);
                            conv.push(v);
                        }
                    }
                    _ => {
                        let sl = std::slice::from_raw_parts(p0, frames);
                        let sr = if ch2.is_null() {
                            sl
                        } else {
                            std::slice::from_raw_parts(ch2 as *const i32, frames)
                        };
                        for i in 0..frames {
                            conv.push(((sl[i] as f32) * inv).clamp(-1.0, 1.0));
                            conv.push(((sr[i] as f32) * inv).clamp(-1.0, 1.0));
                        }
                    }
                }
            }

            let mut guard = h.shared.state.lock().unwrap();
            let mut offset = 0usize;
            while offset < conv.len() {
                if guard.pending_cmd != PendingCmd::None {
                    break;
                }
                let used_frames = guard.pcm_fifo.len() / 2;
                if used_frames >= PCM_FIFO_CAP_FRAMES {
                    guard = h.shared.cv_space.wait(guard).unwrap();
                    continue;
                }
                let space_samples = (PCM_FIFO_CAP_FRAMES - used_frames) * 2;
                let n = (conv.len() - offset).min(space_samples);
                guard.pcm_fifo.extend(&conv[offset..offset + n]);
                offset += n;
                h.shared.cv_data.notify_one();
            }
        });
    }
}

unsafe extern "C" fn cb_set_elapsed(value: c_ulong) {
    unsafe {
        with_host((), |h| {
            h.shared.elapsed_ms.store(value as u32, Ordering::Release);
            h.id3.elapsed = value;
        });
    }
}

unsafe extern "C" fn cb_read_filebuf(ptr: *mut c_void, size: usize) -> usize {
    if ptr.is_null() || size == 0 {
        return 0;
    }
    unsafe {
        with_host(0, |h| {
            let dst = std::slice::from_raw_parts_mut(ptr as *mut u8, size);
            let mut done = 0usize;
            while done < size && h.ci.curpos < h.file_len {
                let want = (size - done).min(FILE_CACHE_BYTES);
                let avail = h.fill_cache_at(h.ci.curpos, want);
                if avail == 0 {
                    break;
                }
                let rel = (h.ci.curpos - h.cache_file_off) as usize;
                let take = (h.cache_valid_len - rel).min(size - done);
                dst[done..done + take].copy_from_slice(&h.cache[rel..rel + take]);
                h.ci.curpos += take as i64;
                done += take;
            }
            done
        })
    }
}

unsafe extern "C" fn cb_request_buffer(realsize: *mut usize, reqsize: usize) -> *mut c_void {
    unsafe {
        with_host(std::ptr::null_mut(), |h| {
            if h.ci.curpos >= h.file_len || reqsize == 0 {
                if !realsize.is_null() {
                    *realsize = 0;
                }
                return std::ptr::null_mut();
            }
            let cap_req = reqsize.min(FILE_CACHE_BYTES);
            let avail = h.fill_cache_at(h.ci.curpos, cap_req);
            if avail == 0 {
                if !realsize.is_null() {
                    *realsize = 0;
                }
                return std::ptr::null_mut();
            }
            let rel = (h.ci.curpos - h.cache_file_off) as usize;
            let got = (h.cache_valid_len - rel).min(reqsize);
            if !realsize.is_null() {
                *realsize = got;
            }
            h.cache.as_mut_ptr().add(rel) as *mut c_void
        })
    }
}

unsafe extern "C" fn cb_advance_buffer(amount: usize) {
    unsafe {
        with_host((), |h| {
            let next = (h.ci.curpos + amount as i64).clamp(0, h.file_len);
            h.ci.curpos = next;
            h.id3.offset = next as c_ulong;
        });
    }
}

unsafe extern "C" fn cb_seek_buffer(newpos: usize) -> bool {
    unsafe {
        with_host(false, |h| {
            let pos = newpos as i64;
            if pos < 0 || pos > h.file_len {
                return false;
            }
            h.ci.curpos = pos;
            h.id3.offset = pos as c_ulong;
            true
        })
    }
}

unsafe extern "C" fn cb_seek_complete() {
    unsafe {
        with_host((), |h| {
            let mut guard = h.shared.state.lock().unwrap();
            guard.worker_gen = h.shared.active_gen.load(Ordering::Acquire);
            h.shared.cv_data.notify_all();
        });
    }
}

unsafe extern "C" fn cb_set_offset(value: usize) {
    unsafe {
        with_host((), |h| {
            h.id3.offset = value as c_ulong;
        });
    }
}

unsafe extern "C" fn cb_configure(setting: c_int, value: isize) {
    unsafe {
        with_host((), |h| match setting {
            DSP_RESET => {
                h.sample_depth = 16;
                h.stereo_mode = STEREO_NONINTERLEAVED;
            }
            DSP_SET_FREQUENCY => {
                if value > 0 {
                    h.shared
                        .sample_rate
                        .store((value as u32).clamp(8_000, 192_000), Ordering::Release);
                }
            }
            DSP_SET_SAMPLE_DEPTH => {
                h.sample_depth = (value as c_int).clamp(8, 31);
            }
            DSP_SET_STEREO_MODE => {
                h.stereo_mode = value;
            }
            _ => {}
        });
    }
}

unsafe extern "C" fn cb_get_command(param: *mut isize) -> c_long {
    unsafe {
        with_host(CODEC_ACTION_HALT, |h| {
            let mut guard = h.shared.state.lock().unwrap();
            match guard.pending_cmd {
                PendingCmd::None => CODEC_ACTION_NULL,
                PendingCmd::SeekMs(ms) => {
                    guard.pending_cmd = PendingCmd::None;
                    guard.pcm_fifo.clear();
                    if !param.is_null() {
                        *param = ms as isize;
                    }
                    CODEC_ACTION_SEEK_TIME
                }
                PendingCmd::Halt => CODEC_ACTION_HALT,
            }
        })
    }
}

unsafe extern "C" fn cb_loop_track() -> bool {
    unsafe { with_host(false, |h| h.shared.loop_enabled.load(Ordering::Relaxed)) }
}

unsafe extern "C" fn cb_strip_filesize(value: i64) {
    unsafe {
        with_host((), |h| {
            let stripped = (h.file_len - value).max(0);
            h.file_len = stripped;
            h.ci.filesize = stripped;
        });
    }
}

unsafe extern "C" fn cb_sleep(ticks: c_uint) -> c_uint {
    if ticks > 0 {
        let ms = (ticks as u64).saturating_mul(10).min(100);
        thread::sleep(Duration::from_millis(ms));
    }
    0
}

unsafe extern "C" fn cb_yield() {}
unsafe extern "C" fn cb_dcache_noop() {}

unsafe extern "C" fn cb_strcpy(dst: *mut c_char, src: *const c_char) -> *mut c_char {
    if dst.is_null() || src.is_null() {
        return dst;
    }
    unsafe {
        let len = CStr::from_ptr(src).to_bytes_with_nul().len();
        std::ptr::copy_nonoverlapping(src, dst, len);
    }
    dst
}

unsafe extern "C" fn cb_strlen(s: *const c_char) -> usize {
    if s.is_null() {
        0
    } else {
        unsafe { CStr::from_ptr(s).to_bytes().len() }
    }
}

unsafe extern "C" fn cb_strcmp(s1: *const c_char, s2: *const c_char) -> c_int {
    if s1.is_null() || s2.is_null() {
        return 0;
    }
    let b1 = unsafe { CStr::from_ptr(s1).to_bytes() };
    let b2 = unsafe { CStr::from_ptr(s2).to_bytes() };
    match b1.cmp(b2) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

unsafe extern "C" fn cb_strcat(s1: *mut c_char, s2: *const c_char) -> *mut c_char {
    if s1.is_null() || s2.is_null() {
        return s1;
    }
    unsafe {
        let off = CStr::from_ptr(s1).to_bytes().len();
        let src_bytes = CStr::from_ptr(s2).to_bytes_with_nul();
        std::ptr::copy_nonoverlapping(src_bytes.as_ptr() as *const c_char, s1.add(off), src_bytes.len());
    }
    s1
}

unsafe extern "C" fn cb_memset(dst: *mut c_void, c: c_int, length: usize) -> *mut c_void {
    if !dst.is_null() && length > 0 {
        unsafe {
            std::ptr::write_bytes(dst as *mut u8, c as u8, length);
        }
    }
    dst
}

unsafe extern "C" fn cb_memcpy(out: *mut c_void, inp: *const c_void, n: usize) -> *mut c_void {
    if !out.is_null() && !inp.is_null() && n > 0 {
        unsafe {
            std::ptr::copy_nonoverlapping(inp as *const u8, out as *mut u8, n);
        }
    }
    out
}

unsafe extern "C" fn cb_memmove(out: *mut c_void, inp: *const c_void, n: usize) -> *mut c_void {
    if !out.is_null() && !inp.is_null() && n > 0 {
        unsafe {
            std::ptr::copy(inp as *const u8, out as *mut u8, n);
        }
    }
    out
}

unsafe extern "C" fn cb_memcmp(s1: *const c_void, s2: *const c_void, n: usize) -> c_int {
    if s1.is_null() || s2.is_null() || n == 0 {
        return 0;
    }
    let a = unsafe { std::slice::from_raw_parts(s1 as *const u8, n) };
    let b = unsafe { std::slice::from_raw_parts(s2 as *const u8, n) };
    for i in 0..n {
        if a[i] != b[i] {
            return (a[i] as c_int) - (b[i] as c_int);
        }
    }
    0
}

unsafe extern "C" fn cb_memchr(s1: *const c_void, c: c_int, n: usize) -> *mut c_void {
    if s1.is_null() || n == 0 {
        return std::ptr::null_mut();
    }
    let needle = (c & 0xFF) as u8;
    let slice = unsafe { std::slice::from_raw_parts(s1 as *const u8, n) };
    if let Some(pos) = slice.iter().position(|&b| b == needle) {
        unsafe { (s1 as *mut u8).add(pos) as *mut c_void }
    } else {
        std::ptr::null_mut()
    }
}

unsafe extern "C" fn cb_qsort(
    base: *mut c_void,
    nmemb: usize,
    size: usize,
    compar: Option<unsafe extern "C" fn(*const c_void, *const c_void) -> c_int>,
) {
    if !base.is_null() && nmemb > 1 && size > 0 && compar.is_some() {
        unsafe {
            qsort(base, nmemb, size, compar);
        }
    }
}

unsafe extern "C" fn cb_panicf(msg: *const c_char) {
    let text = if msg.is_null() {
        "codec panic"
    } else {
        unsafe { CStr::from_ptr(msg).to_str().unwrap_or("codec panic") }
    };
    eprintln!("uipod-audio LegacyCodecRunner panicf: {text}");
}

fn build_codec_api(filesize: i64, id3: *mut Mp3Entry) -> CodecApi {
    CodecApi {
        filesize,
        curpos: 0,
        id3,
        audio_hid: -1,
        dsp: std::ptr::null_mut(),
        codec_get_buffer: cb_codec_get_buffer,
        pcmbuf_insert: cb_pcmbuf_insert,
        set_elapsed: cb_set_elapsed,
        read_filebuf: cb_read_filebuf,
        request_buffer: cb_request_buffer,
        advance_buffer: cb_advance_buffer,
        seek_buffer: cb_seek_buffer,
        seek_complete: cb_seek_complete,
        set_offset: cb_set_offset,
        configure: cb_configure,
        get_command: cb_get_command,
        loop_track: cb_loop_track,
        strip_filesize: cb_strip_filesize,
        sleep: cb_sleep,
        yield_fn: cb_yield,
        commit_dcache: cb_dcache_noop,
        commit_discard_dcache: cb_dcache_noop,
        commit_discard_idcache: cb_dcache_noop,
        strcpy: cb_strcpy,
        strlen: cb_strlen,
        strcmp: cb_strcmp,
        strcat: cb_strcat,
        memset: cb_memset,
        memcpy: cb_memcpy,
        memmove: cb_memmove,
        memcmp: cb_memcmp,
        memchr: cb_memchr,
        qsort: cb_qsort,
        panicf: cb_panicf,
    }
}

pub struct LegacyCodecRunner {
    shared: Arc<SharedBridge>,
    duration_ms: u32,
    bitrate_kbps: u32,
    worker: Option<JoinHandle<()>>,
}

impl LegacyCodecRunner {
    /// Discover and load `<codec_root>.codec` or `libcodec_<codec_root>.so` via `dlopen`.
    pub fn open_plugin(
        codec_root: &str,
        codec_dir: Option<&str>,
        track_path: &str,
        duration_hint_ms: u32,
    ) -> Result<Self, String> {
        #[cfg(not(unix))]
        {
            let _ = (codec_root, codec_dir, track_path, duration_hint_ms);
            Err("dlopen legacy codecs require unix".to_string())
        }
        #[cfg(unix)]
        {
            let candidates = Self::candidate_plugin_paths(codec_root, codec_dir);
            let mut dl_handle: *mut c_void = std::ptr::null_mut();
            let mut chosen_path = String::new();

            for cand in &candidates {
                if !cand.is_file() {
                    continue;
                }
                let Ok(cstr) = CString::new(cand.to_string_lossy().as_bytes()) else {
                    continue;
                };
                let h = unsafe { dl::dlopen(cstr.as_ptr(), dl::RTLD_NOW | dl::RTLD_LOCAL) };
                if !h.is_null() {
                    dl_handle = h;
                    chosen_path = cand.to_string_lossy().into_owned();
                    break;
                }
            }

            if dl_handle.is_null() {
                return Err(format!("Legacy codec plugin '{codec_root}' not found"));
            }

            let sym1 = CString::new("__header").unwrap();
            let sym2 = CString::new("___header").unwrap();
            let mut hdr_ptr = unsafe { dl::dlsym(dl_handle, sym1.as_ptr()) } as *const CodecHeader;
            if hdr_ptr.is_null() {
                hdr_ptr = unsafe { dl::dlsym(dl_handle, sym2.as_ptr()) } as *const CodecHeader;
            }
            if hdr_ptr.is_null() {
                unsafe {
                    dl::dlclose(dl_handle);
                }
                return Err(format!("Missing __header in {chosen_path}"));
            }

            unsafe { Self::spawn_with_header(hdr_ptr, dl_handle as usize, track_path, duration_hint_ms) }
        }
    }

    /// Open a `LegacyCodecRunner` directly from an in-memory `CodecHeader` pointer.
    ///
    /// # Safety
    /// `hdr_ptr` must point to a valid `CodecHeader` that outlives this `LegacyCodecRunner`.
    pub unsafe fn open_with_header(
        hdr_ptr: *const CodecHeader,
        track_path: &str,
        duration_hint_ms: u32,
    ) -> Result<Self, String> {
        unsafe { Self::spawn_with_header(hdr_ptr, 0, track_path, duration_hint_ms) }
    }

    fn candidate_plugin_paths(codec_root: &str, codec_dir: Option<&str>) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        if let Some(d) = codec_dir {
            dirs.push(PathBuf::from(d));
        }
        dirs.push(PathBuf::from("/tmp/uipod/codecs"));
        dirs.push(PathBuf::from("/data/data/dev.famiclone.uipod/files/uipod/codecs"));
        if let Ok(exe) = std::env::current_exe() {
            if let Some(parent) = exe.parent() {
                dirs.push(parent.to_path_buf());
                dirs.push(parent.join("codecs"));
            }
        }

        let mut out = Vec::new();
        for dir in dirs {
            out.push(dir.join(format!("{codec_root}.codec")));
            out.push(dir.join(format!("libcodec_{codec_root}.so")));
            out.push(dir.join(format!("lib{codec_root}.so")));
        }
        out
    }

    unsafe fn spawn_with_header(
        hdr_ptr: *const CodecHeader,
        dl_handle_addr: usize,
        track_path: &str,
        duration_hint_ms: u32,
    ) -> Result<Self, String> {
        if hdr_ptr.is_null() {
            return Err("Null CodecHeader pointer".to_string());
        }
        let hdr = unsafe { &*hdr_ptr };
        if hdr.lc_hdr.magic != CODEC_MAGIC {
            #[cfg(unix)]
            if dl_handle_addr != 0 {
                unsafe {
                    dl::dlclose(dl_handle_addr as *mut c_void);
                }
            }
            return Err(format!("Invalid codec magic: 0x{:08x}", hdr.lc_hdr.magic));
        }
        if hdr.lc_hdr.api_version != CODEC_API_VERSION
            || hdr.api_size > std::mem::size_of::<CodecApi>()
            || hdr.api.is_null()
        {
            #[cfg(unix)]
            if dl_handle_addr != 0 {
                unsafe {
                    dl::dlclose(dl_handle_addr as *mut c_void);
                }
            }
            return Err(format!(
                "Incompatible codec ABI (ver={}, size={})",
                hdr.lc_hdr.api_version, hdr.api_size
            ));
        }

        let mut detected_freq: u32 = 44_100;
        let mut file_opt = if !track_path.is_empty() && Path::new(track_path).is_file() {
            File::open(track_path).ok()
        } else {
            None
        };
        if let Some(ref mut f) = file_opt {
            let mut hdr_probe = [0u8; 24];
            if let Ok(n) = f.read(&mut hdr_probe) {
                if n >= 12 && hdr_probe[0] == 0x80 {
                    let sr = u32::from_be_bytes([
                        hdr_probe[8],
                        hdr_probe[9],
                        hdr_probe[10],
                        hdr_probe[11],
                    ]);
                    if (8_000..=192_000).contains(&sr) {
                        detected_freq = sr;
                    }
                } else if n >= 14 && &hdr_probe[0..4] == b"TTA1" {
                    let sr = u32::from_le_bytes([
                        hdr_probe[10],
                        hdr_probe[11],
                        hdr_probe[12],
                        hdr_probe[13],
                    ]);
                    if (8_000..=192_000).contains(&sr) {
                        detected_freq = sr;
                    }
                }
            }
            let _ = f.seek(SeekFrom::Start(0));
        }
        let file_len = file_opt
            .as_ref()
            .and_then(|f| f.metadata().ok())
            .map(|m| m.len() as i64)
            .unwrap_or(0);
        let bitrate_kbps = if duration_hint_ms > 0 && file_len > 0 {
            (((file_len as u64) * 8) / (duration_hint_ms as u64)) as u32
        } else {
            0
        };

        let shared = Arc::new(SharedBridge {
            state: Mutex::new(BridgeState {
                pcm_fifo: VecDeque::with_capacity(PCM_FIFO_CAP_FRAMES * 2),
                pending_cmd: PendingCmd::None,
                worker_gen: 1,
                finished: false,
                init_done: false,
                init_ok: false,
            }),
            cv_space: Condvar::new(),
            cv_data: Condvar::new(),
            sample_rate: AtomicU32::new(44_100),
            elapsed_ms: AtomicU32::new(0),
            loop_enabled: AtomicBool::new(false),
            active_gen: AtomicU64::new(1),
        });

        let shared_w = Arc::clone(&shared);
        let hdr_addr = hdr_ptr as usize;
        let path_owned = track_path.to_string();

        let worker = thread::Builder::new()
            .name("uipod-legacy-codec".to_string())
            .stack_size(2 * 1024 * 1024)
            .spawn(move || {
                let c_hdr = unsafe { &*(hdr_addr as *const CodecHeader) };
                let mut id3 = Box::new(Mp3Entry::default());
                let path_bytes = path_owned.as_bytes();
                let copy_n = path_bytes.len().min(id3.path.len() - 1);
                for i in 0..copy_n {
                    id3.path[i] = path_bytes[i] as c_char;
                }
                id3.path[copy_n] = 0;
                id3.filesize = file_len.max(0) as c_ulong;
                id3.length = duration_hint_ms as c_ulong;
                id3.frequency = detected_freq as c_ulong;

                let ci = Box::new(build_codec_api(file_len, &mut *id3));
                let arena_words = (CODEC_ARENA_BYTES + 32) / std::mem::size_of::<u64>();
                let mut host = Box::new(CodecWorkerHost {
                    ci,
                    id3,
                    arena: vec![0u64; arena_words],
                    file: file_opt,
                    file_len,
                    cache: vec![0u8; FILE_CACHE_BYTES],
                    cache_file_off: -1,
                    cache_valid_len: 0,
                    sample_depth: 16,
                    stereo_mode: STEREO_NONINTERLEAVED,
                    shared: Arc::clone(&shared_w),
                });

                TLS_HOST.with(|tls| tls.set(&mut *host));
                unsafe {
                    *(c_hdr.api) = &mut *host.ci;
                }

                let load_rc = unsafe { (c_hdr.entry_point)(CODEC_LOAD) };
                {
                    let mut g = shared_w.state.lock().unwrap();
                    g.init_done = true;
                    g.init_ok = load_rc == CODEC_OK;
                    if !g.init_ok {
                        g.finished = true;
                    }
                    shared_w.cv_data.notify_all();
                }

                if load_rc == CODEC_OK {
                    let _ = unsafe { (c_hdr.run_proc)() };
                    let _ = unsafe { (c_hdr.entry_point)(CODEC_UNLOAD) };
                }

                TLS_HOST.with(|tls| tls.set(std::ptr::null_mut()));
                drop(host);

                #[cfg(unix)]
                if dl_handle_addr != 0 {
                    unsafe {
                        dl::dlclose(dl_handle_addr as *mut c_void);
                    }
                }

                let mut g = shared_w.state.lock().unwrap();
                g.finished = true;
                shared_w.cv_data.notify_all();
            })
            .map_err(|e| format!("Failed to spawn legacy codec thread: {e}"))?;

        // Wait for `entry_point(CODEC_LOAD)` handshake AND initial `DSP_SET_FREQUENCY` / first PCM frames
        let mut g = shared.state.lock().unwrap();
        while !g.init_done && !g.finished {
            g = shared.cv_data.wait(g).unwrap();
        }
        if !g.init_ok {
            drop(g);
            let _ = worker.join();
            return Err("Codec entry_point(CODEC_LOAD) failed".to_string());
        }
        while g.pcm_fifo.is_empty() && !g.finished {
            g = shared.cv_data.wait(g).unwrap();
        }
        drop(g);

        Ok(Self {
            shared,
            duration_ms: duration_hint_ms,
            bitrate_kbps,
            worker: Some(worker),
        })
    }
}

impl StreamDecoder for LegacyCodecRunner {
    #[inline]
    fn sample_rate(&self) -> u32 {
        self.shared.sample_rate.load(Ordering::Acquire).max(8_000)
    }

    #[inline]
    fn duration_ms(&self) -> u32 {
        self.duration_ms
    }

    #[inline]
    fn bitrate_kbps(&self) -> u32 {
        self.bitrate_kbps
    }

    #[inline]
    fn is_eof(&self) -> bool {
        let g = self.shared.state.lock().unwrap();
        g.finished && g.pcm_fifo.is_empty()
    }

    fn seek_ms(&mut self, target_ms: u32) {
        let next_gen = self.shared.active_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let mut g = self.shared.state.lock().unwrap();
        if g.finished {
            return;
        }
        g.pcm_fifo.clear();
        g.pending_cmd = PendingCmd::SeekMs(target_ms);
        self.shared.cv_space.notify_all();
        while !g.finished && g.worker_gen < next_gen {
            g = self.shared.cv_data.wait(g).unwrap();
        }
        g.pcm_fifo.clear();
        self.shared.cv_space.notify_all();
    }

    fn decode_f32(&mut self, dst_interleaved: &mut [f32], loop_forever: bool) -> usize {
        self.shared.loop_enabled.store(loop_forever, Ordering::Relaxed);
        let want_frames = dst_interleaved.len() / 2;
        if want_frames == 0 {
            return 0;
        }

        let mut written = 0usize;
        let mut g = self.shared.state.lock().unwrap();
        while written < want_frames {
            let avail_frames = g.pcm_fifo.len() / 2;
            if avail_frames > 0 {
                let take = avail_frames.min(want_frames - written);
                let (s1, s2) = g.pcm_fifo.as_slices();
                let need_samples = take * 2;
                let dst = &mut dst_interleaved[written * 2..(written + take) * 2];
                if s1.len() >= need_samples {
                    dst.copy_from_slice(&s1[..need_samples]);
                } else {
                    let n1 = s1.len();
                    dst[..n1].copy_from_slice(s1);
                    dst[n1..need_samples].copy_from_slice(&s2[..need_samples - n1]);
                }
                g.pcm_fifo.drain(..need_samples);
                written += take;
                self.shared.cv_space.notify_one();
                continue;
            }
            if g.finished {
                break;
            }
            g = self.shared.cv_data.wait(g).unwrap();
        }
        written
    }
}

impl Drop for LegacyCodecRunner {
    fn drop(&mut self) {
        {
            let mut g = self.shared.state.lock().unwrap();
            g.pending_cmd = PendingCmd::Halt;
            g.pcm_fifo.clear();
        }
        self.shared.cv_space.notify_all();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}
