//! Complete safe ALSA output & hardware-split mixer sink for TrimUI Brick (`tg5040` / Linux).
//!
//! Preserves 100% of the 6 TrimUI Brick hardware & acoustic invariants from `pcm-alsa.c`
//! and `trimpod-alsa.c` on a real `2 MB` OS `std::thread` stack:
//! 1. Per-route explicit ALSA device naming:
//!    - Speaker/3.5mm Direct DAC: `"hw:0,0"` @ `48,000 Hz`, `512 x 4` (`2,048` frames), auto-switching
//!      to shared `"Playback"` (`dmix`, `1024 x 4` = `4,096` frames) when `background_mode == true`!
//!    - USB-C DAC: `/proc/asound/cards` first non-`audiocodec` card -> `"plughw:<card>,0"`.
//!    - Bluetooth A2DP: `$HOME/.asoundrc` `defaults.bluealsa.device "<MAC>"` -> out-of-process `aplay`!
//! 2. `snd_pcm_wait(50 ms)` writer thread pacing (no `SIGIO` / async handlers), `SIGPIPE` ignored.
//! 3. Non-fatal `-EPIPE` (`snd_pcm_recover`) & `-ESTRPIPE` (`25x` `snd_pcm_resume` + `snd_pcm_prepare`) recovery.
//! 4. Out-of-process BlueALSA `aplay` pipe (`F_SETPIPE_SZ = 1031`, `poll(POLLOUT)`) + hardware-split
//!    volume (`hw:audiocodec` `'digital volume'` `0..63` @ `1.16 dB/step` + `'DAC volume' = 160` +
//!    `/sys/class/speaker/mute = "0"`, `amixer` USB dB range, `amixer -M` BT A2DP loudness, TPDF SW remainder).
//! 5. Private-route (`USB-C` / `Bluetooth`) disconnect auto-pause callback (`on_private_route_lost`)
//!    fired BEFORE closing dead pipes so private audio never spills onto the internal speaker.
//! 6. Idle lifecycle split: speaker codec stays open to prevent power-up buzz; private routes close
//!    cleanly after `3,000 ms` of idle silence.

use std::ffi::{CStr, CString};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::raw::{c_char, c_int, c_long, c_short, c_uint, c_ulong, c_void};
use std::os::unix::io::AsRawFd;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle, Thread};
use std::time::{Duration, Instant};

use crate::engine::{RenderCore, SharedEngineBridge};
use crate::sink::{
    compute_bg_sw_gains_ddb, ddb_to_linear_gain, monotonic_now_ms, AudioSink, SinkGainController,
};

pub const TRIMPOD_SINK_SPEAKER: i32 = 0;
pub const TRIMPOD_SINK_BT: i32 = 1;
pub const TRIMPOD_SINK_USB: i32 = 2;

pub const SHM_SETTINGS_PATH: &str = "/dev/shm/SharedSettings";
pub const SHM_AUDIOSINK_OFFSET: u64 = 112;
pub const SPK_MUTE_PATH: &str = "/sys/class/speaker/mute";

const DV_CTL_CARD: &str = "hw:audiocodec";
const DV_CTL_NAME: &str = "digital volume";
const DAC_CTL_NAME: &str = "DAC volume";
const DAC_LEVEL: c_long = 160;
const DV_STEP_MDB: i32 = 1160;
const DV_MAX_STEPS: i32 = 63;

const DIRECT_HW_RATE: u32 = 48_000;
const DIRECT_HW_PERIOD: usize = 512;
const DIRECT_HW_PERIODS: usize = 4;
const SHARED_DMIX_PERIOD: usize = 1024;
const SHARED_DMIX_PERIODS: usize = 4;
const BT_BUFFER_PERIODS: usize = 8;
const BT_PIPE_PERIODS: usize = 2;
const DIRECT_BUSY_RETRIES: u32 = 4;

const WAIT_TIMEOUT_MS: c_int = 50;
const REOPEN_DELAY_MS: u64 = 500;
const ROUTE_POLL_MS: u64 = 500;
const PRIVATE_IDLE_CLOSE_MS: u64 = 3_000;
const F_SETPIPE_SZ: c_int = 1031;

const SND_PCM_STREAM_PLAYBACK: c_int = 0;
const SND_PCM_NONBLOCK: c_int = 1;
const SND_PCM_ACCESS_RW_INTERLEAVED: c_uint = 3;
const SND_PCM_FORMAT_S16_LE: c_int = 2;
const SND_PCM_STATE_PREPARED: c_int = 2;
const SND_CTL_ELEM_IFACE_MIXER: c_int = 2;

const EAGAIN_ERR: c_int = -11;
const EBUSY_ERR: c_int = -16;
const EINTR_ERR: c_int = -4;
const EPIPE_ERR: c_int = -32;
const ESTRPIPE_ERR: c_int = -86;

const POLLOUT: c_short = 0x0004;
const POLLERR: c_short = 0x0008;
const POLLHUP: c_short = 0x0010;
const POLLNVAL: c_short = 0x0020;
const SIGPIPE: c_int = 13;
const SIG_IGN: usize = 1;

#[repr(C)]
struct PollFd {
    fd: c_int,
    events: c_short,
    revents: c_short,
}

extern "C" {
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn poll(fds: *mut PollFd, nfds: c_ulong, timeout: c_int) -> c_int;
    fn fcntl(fd: c_int, cmd: c_int, arg: c_int) -> c_int;
    fn signal(signum: c_int, handler: usize) -> usize;
}

type SndPcm = c_void;
type SndPcmHwParams = c_void;
type SndPcmSwParams = c_void;
type SndCtl = c_void;
type SndCtlElemValue = c_void;

struct AlsaFns {
    pcm_open: unsafe extern "C" fn(*mut *mut SndPcm, *const c_char, c_int, c_int) -> c_int,
    pcm_close: unsafe extern "C" fn(*mut SndPcm) -> c_int,
    pcm_drop: unsafe extern "C" fn(*mut SndPcm) -> c_int,
    pcm_prepare: unsafe extern "C" fn(*mut SndPcm) -> c_int,
    pcm_start: unsafe extern "C" fn(*mut SndPcm) -> c_int,
    pcm_pause: Option<unsafe extern "C" fn(*mut SndPcm, c_int) -> c_int>,
    pcm_resume: unsafe extern "C" fn(*mut SndPcm) -> c_int,
    pcm_recover: unsafe extern "C" fn(*mut SndPcm, c_int, c_int) -> c_int,
    pcm_wait: unsafe extern "C" fn(*mut SndPcm, c_int) -> c_int,
    pcm_avail_update: unsafe extern "C" fn(*mut SndPcm) -> c_long,
    pcm_writei: unsafe extern "C" fn(*mut SndPcm, *const c_void, c_ulong) -> c_long,
    pcm_delay: unsafe extern "C" fn(*mut SndPcm, *mut c_long) -> c_int,
    pcm_state: unsafe extern "C" fn(*mut SndPcm) -> c_int,
    strerror: unsafe extern "C" fn(c_int) -> *const c_char,

    hw_malloc: unsafe extern "C" fn(*mut *mut SndPcmHwParams) -> c_int,
    hw_free: unsafe extern "C" fn(*mut SndPcmHwParams),
    hw_any: unsafe extern "C" fn(*mut SndPcm, *mut SndPcmHwParams) -> c_int,
    hw_set_access: unsafe extern "C" fn(*mut SndPcm, *mut SndPcmHwParams, c_uint) -> c_int,
    hw_set_format: unsafe extern "C" fn(*mut SndPcm, *mut SndPcmHwParams, c_int) -> c_int,
    hw_set_channels: unsafe extern "C" fn(*mut SndPcm, *mut SndPcmHwParams, c_uint) -> c_int,
    hw_set_rate_near:
        unsafe extern "C" fn(*mut SndPcm, *mut SndPcmHwParams, *mut c_uint, *mut c_int) -> c_int,
    hw_set_period_size_near:
        unsafe extern "C" fn(*mut SndPcm, *mut SndPcmHwParams, *mut c_ulong, *mut c_int) -> c_int,
    hw_set_buffer_size_near:
        unsafe extern "C" fn(*mut SndPcm, *mut SndPcmHwParams, *mut c_ulong) -> c_int,
    hw_params: unsafe extern "C" fn(*mut SndPcm, *mut SndPcmHwParams) -> c_int,

    sw_malloc: unsafe extern "C" fn(*mut *mut SndPcmSwParams) -> c_int,
    sw_free: unsafe extern "C" fn(*mut SndPcmSwParams),
    sw_current: unsafe extern "C" fn(*mut SndPcm, *mut SndPcmSwParams) -> c_int,
    sw_set_start_threshold:
        unsafe extern "C" fn(*mut SndPcm, *mut SndPcmSwParams, c_ulong) -> c_int,
    sw_set_avail_min: unsafe extern "C" fn(*mut SndPcm, *mut SndPcmSwParams, c_ulong) -> c_int,
    sw_params: unsafe extern "C" fn(*mut SndPcm, *mut SndPcmSwParams) -> c_int,

    ctl_open: unsafe extern "C" fn(*mut *mut SndCtl, *const c_char, c_int) -> c_int,
    ctl_close: unsafe extern "C" fn(*mut SndCtl) -> c_int,
    ctl_val_malloc: unsafe extern "C" fn(*mut *mut SndCtlElemValue) -> c_int,
    ctl_val_free: unsafe extern "C" fn(*mut SndCtlElemValue),
    ctl_val_set_iface: unsafe extern "C" fn(*mut SndCtlElemValue, c_int),
    ctl_val_set_name: unsafe extern "C" fn(*mut SndCtlElemValue, *const c_char),
    ctl_val_set_int: unsafe extern "C" fn(*mut SndCtlElemValue, c_uint, c_long),
    ctl_elem_write: unsafe extern "C" fn(*mut SndCtl, *mut SndCtlElemValue) -> c_int,
}

unsafe impl Send for AlsaFns {}
unsafe impl Sync for AlsaFns {}

static ALSA_FNS: OnceLock<Option<AlsaFns>> = OnceLock::new();
static ALSA_CFG_LOCK: Mutex<()> = Mutex::new(());

fn alsa_fns() -> Option<&'static AlsaFns> {
    ALSA_FNS
        .get_or_init(|| unsafe {
            let lib_name = CString::new("libasound.so.2").unwrap();
            let mut h = dlopen(lib_name.as_ptr(), 2);
            if h.is_null() {
                let alt = CString::new("libasound.so").unwrap();
                h = dlopen(alt.as_ptr(), 2);
            }
            if h.is_null() {
                return None;
            }
            macro_rules! sym {
                ($name:literal) => {{
                    let c = CString::new($name).unwrap();
                    let p = dlsym(h, c.as_ptr());
                    if p.is_null() {
                        return None;
                    }
                    std::mem::transmute(p)
                }};
            }
            Some(AlsaFns {
                pcm_open: sym!("snd_pcm_open"),
                pcm_close: sym!("snd_pcm_close"),
                pcm_drop: sym!("snd_pcm_drop"),
                pcm_prepare: sym!("snd_pcm_prepare"),
                pcm_start: sym!("snd_pcm_start"),
                pcm_pause: {
                    let c = CString::new("snd_pcm_pause").unwrap();
                    let p = dlsym(h, c.as_ptr());
                    if p.is_null() {
                        None
                    } else {
                        Some(std::mem::transmute(p))
                    }
                },
                pcm_resume: sym!("snd_pcm_resume"),
                pcm_recover: sym!("snd_pcm_recover"),
                pcm_wait: sym!("snd_pcm_wait"),
                pcm_avail_update: sym!("snd_pcm_avail_update"),
                pcm_writei: sym!("snd_pcm_writei"),
                pcm_delay: sym!("snd_pcm_delay"),
                pcm_state: sym!("snd_pcm_state"),
                strerror: sym!("snd_strerror"),
                hw_malloc: sym!("snd_pcm_hw_params_malloc"),
                hw_free: sym!("snd_pcm_hw_params_free"),
                hw_any: sym!("snd_pcm_hw_params_any"),
                hw_set_access: sym!("snd_pcm_hw_params_set_access"),
                hw_set_format: sym!("snd_pcm_hw_params_set_format"),
                hw_set_channels: sym!("snd_pcm_hw_params_set_channels"),
                hw_set_rate_near: sym!("snd_pcm_hw_params_set_rate_near"),
                hw_set_period_size_near: sym!("snd_pcm_hw_params_set_period_size_near"),
                hw_set_buffer_size_near: sym!("snd_pcm_hw_params_set_buffer_size_near"),
                hw_params: sym!("snd_pcm_hw_params"),
                sw_malloc: sym!("snd_pcm_sw_params_malloc"),
                sw_free: sym!("snd_pcm_sw_params_free"),
                sw_current: sym!("snd_pcm_sw_params_current"),
                sw_set_start_threshold: sym!("snd_pcm_sw_params_set_start_threshold"),
                sw_set_avail_min: sym!("snd_pcm_sw_params_set_avail_min"),
                sw_params: sym!("snd_pcm_sw_params"),
                ctl_open: sym!("snd_ctl_open"),
                ctl_close: sym!("snd_ctl_close"),
                ctl_val_malloc: sym!("snd_ctl_elem_value_malloc"),
                ctl_val_free: sym!("snd_ctl_elem_value_free"),
                ctl_val_set_iface: sym!("snd_ctl_elem_value_set_interface"),
                ctl_val_set_name: sym!("snd_ctl_elem_value_set_name"),
                ctl_val_set_int: sym!("snd_ctl_elem_value_set_integer"),
                ctl_elem_write: sym!("snd_ctl_elem_write"),
            })
        })
        .as_ref()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlsaRouteKind {
    SpeakerDirectHw0,
    SpeakerSharedDmix,
    UsbDac(i32),
    BluetoothA2dp,
}

/// Read NextUI's active audio sink (`i32` at byte offset `112` of `/dev/shm/SharedSettings`).
pub fn read_brick_shared_sink_offset(path: &str) -> i32 {
    let Ok(mut f) = File::open(path) else {
        return TRIMPOD_SINK_SPEAKER;
    };
    if f.seek(SeekFrom::Start(SHM_AUDIOSINK_OFFSET)).is_err() {
        return TRIMPOD_SINK_SPEAKER;
    }
    let mut b = [0u8; 4];
    if f.read_exact(&mut b).is_err() {
        return TRIMPOD_SINK_SPEAKER;
    }
    i32::from_le_bytes(b)
}

/// Discover the first non-`audiocodec` ALSA soundcard in `/proc/asound/cards` (`trimpod_usb_card`).
pub fn discover_usb_dac_card(cards_text: &str) -> Option<i32> {
    for line in cards_text.lines() {
        let trimmed = line.trim_start();
        let Some((num_part, rest)) = trimmed.split_once('[') else {
            continue;
        };
        let Ok(card) = num_part.trim().parse::<i32>() else {
            continue;
        };
        let Some((id_part, _)) = rest.split_once(']') else {
            continue;
        };
        let id = id_part.trim();
        if !id.is_empty() && id != "audiocodec" {
            return Some(card);
        }
    }
    None
}

/// Extract `defaults.bluealsa.device "<MAC>"` from `~/.asoundrc` as plain text (never via cached alsa-lib).
pub fn parse_bt_mac_from_asoundrc(text: &str) -> Option<String> {
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("defaults.bluealsa.device") {
            let rest = rest.trim();
            if let Some(q1) = rest.strip_prefix('"') {
                if let Some((mac, _)) = q1.split_once('"') {
                    if !mac.is_empty()
                        && mac.len() < 32
                        && !mac.contains('\'')
                        && !mac.contains('\\')
                    {
                        return Some(mac.to_string());
                    }
                }
            }
        }
    }
    None
}

/// Parse ALSA `"-60.00dB"` into milli-dB (`-60_000`), preserving negative sign on `"-0.50dB"`.
pub fn parse_alsa_db_mdb(s: &str) -> Option<i32> {
    let trimmed = s.trim();
    let (sign, rest) = if let Some(r) = trimmed.strip_prefix('-') {
        (-1, r)
    } else if let Some(r) = trimmed.strip_prefix('+') {
        (1, r)
    } else {
        (1, trimmed)
    };
    let db_end = rest.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(rest.len());
    let num_s = &rest[..db_end];
    let (whole_s, cents_s) = num_s.split_once('.')?;
    let whole = whole_s.parse::<i32>().ok()?;
    if cents_s.len() < 2 {
        return None;
    }
    let cents = cents_s[..2].parse::<i32>().ok()?;
    Some(sign * (whole * 1000 + cents * 10))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsbMixerControl {
    pub name: String,
    pub raw_min: i32,
    pub raw_max: i32,
    pub min_mdb: i32,
    pub max_mdb: i32,
}

/// Parse `amixer -c <card> contents` output for the primary USB Playback Volume element + dB range.
pub fn parse_amixer_usb_control(contents: &str) -> Option<UsbMixerControl> {
    let mut cand_name = String::new();
    let mut raw_min = 0i32;
    let mut raw_max = 0i32;
    let mut typed = false;

    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("numid=") && trimmed.contains("iface=MIXER,name='") {
            typed = false;
            cand_name.clear();
            if let Some((_, after)) = trimmed.split_once("name='") {
                if let Some((name, _)) = after.split_once('\'') {
                    let has_pb = name.contains("Playback") || name.contains("PCM");
                    let has_vol = name.contains("Volume") || name.contains("volume");
                    if has_pb && has_vol && !name.contains("Capture") && !name.contains('\'') {
                        cand_name = name.to_string();
                    }
                }
            }
            continue;
        }
        if cand_name.is_empty() {
            continue;
        }
        if trimmed.starts_with("; type=INTEGER,") {
            if let (Some(min_p), Some(max_p)) = (
                trimmed.split("min=").nth(1),
                trimmed.split("max=").nth(1),
            ) {
                let lo_s = min_p.split(',').next().unwrap_or("");
                let hi_s = max_p.split(',').next().unwrap_or("");
                if let (Ok(lo), Ok(hi)) = (lo_s.parse::<i32>(), hi_s.parse::<i32>()) {
                    raw_min = lo;
                    raw_max = hi;
                    typed = hi > lo;
                }
            }
            continue;
        }
        if typed {
            if let Some(after_min) = trimmed.split("dBminmax-min=").nth(1) {
                if let Some((min_part, max_part)) = after_min.split_once(",max=") {
                    if let (Some(mindb), Some(maxdb)) =
                        (parse_alsa_db_mdb(min_part), parse_alsa_db_mdb(max_part))
                    {
                        if maxdb > mindb {
                            return Some(UsbMixerControl {
                                name: cand_name,
                                raw_min,
                                raw_max,
                                min_mdb: mindb,
                                max_mdb: maxdb,
                            });
                        }
                    }
                }
            }
        }
    }
    None
}

struct BrickMixerDriver {
    dv_ctl: *mut SndCtl,
    dv_val: *mut SndCtlElemValue,
    dac_val: *mut SndCtlElemValue,
    dv_open_tried: bool,
    last_sink: i32,
    overwritten: bool,
    usb_ctl: Option<Option<UsbMixerControl>>,
    usb_card: i32,
    bt_ctl_name: Option<Option<String>>,
    fg_vol_l_ddb: i32,
    fg_vol_r_ddb: i32,
    bg_vol_ddb: i32,
    bg_mode: bool,
}

unsafe impl Send for BrickMixerDriver {}
unsafe impl Sync for BrickMixerDriver {}

impl BrickMixerDriver {
    fn new() -> Self {
        Self {
            dv_ctl: std::ptr::null_mut(),
            dv_val: std::ptr::null_mut(),
            dac_val: std::ptr::null_mut(),
            dv_open_tried: false,
            last_sink: -1,
            overwritten: true,
            usb_ctl: None,
            usb_card: -1,
            bt_ctl_name: None,
            fg_vol_l_ddb: -180,
            fg_vol_r_ddb: -180,
            bg_vol_ddb: 0,
            bg_mode: false,
        }
    }

    #[inline]
    fn compute_bg_sw_gains(&self) -> (f32, f32) {
        compute_bg_sw_gains_ddb(self.fg_vol_l_ddb, self.fg_vol_r_ddb, self.bg_vol_ddb)
    }

    fn ensure_codec_ctl_open(&mut self, fns: &AlsaFns) {
        if self.dv_open_tried {
            return;
        }
        self.dv_open_tried = true;
        unsafe {
            let card = CString::new(DV_CTL_CARD).unwrap();
            if (fns.ctl_open)(&mut self.dv_ctl, card.as_ptr(), 0) < 0 {
                self.dv_ctl = std::ptr::null_mut();
                return;
            }
            if (fns.ctl_val_malloc)(&mut self.dv_val) < 0
                || (fns.ctl_val_malloc)(&mut self.dac_val) < 0
            {
                if !self.dv_val.is_null() {
                    (fns.ctl_val_free)(self.dv_val);
                    self.dv_val = std::ptr::null_mut();
                }
                (fns.ctl_close)(self.dv_ctl);
                self.dv_ctl = std::ptr::null_mut();
                return;
            }
            let dv_name = CString::new(DV_CTL_NAME).unwrap();
            let dac_name = CString::new(DAC_CTL_NAME).unwrap();
            (fns.ctl_val_set_iface)(self.dv_val, SND_CTL_ELEM_IFACE_MIXER);
            (fns.ctl_val_set_name)(self.dv_val, dv_name.as_ptr());
            (fns.ctl_val_set_iface)(self.dac_val, SND_CTL_ELEM_IFACE_MIXER);
            (fns.ctl_val_set_name)(self.dac_val, dac_name.as_ptr());
            (fns.ctl_val_set_int)(self.dac_val, 0, DAC_LEVEL);
            (fns.ctl_val_set_int)(self.dac_val, 1, DAC_LEVEL);
        }
    }

    fn restore_speaker_baseline(&mut self, fns: &AlsaFns) {
        if !self.dv_ctl.is_null() {
            unsafe {
                let _ = (fns.ctl_elem_write)(self.dv_ctl, self.dac_val);
            }
        }
        if let Ok(mut f) = File::create(SPK_MUTE_PATH) {
            let _ = f.write_all(b"0");
        }
    }

    /// Restore `hw:audiocodec` `'digital volume'` to `0` (`0 dB`, NextUI baseline) ONLY while the
    /// old PCM handle is closed and silent (Step 3 of `Foreground -> Background` handoff).
    fn restore_codec_digital_volume_zero_silent(&mut self) {
        let sink = read_brick_shared_sink_offset(SHM_SETTINGS_PATH);
        if sink != TRIMPOD_SINK_SPEAKER {
            return;
        }
        let _cfg_guard = ALSA_CFG_LOCK.lock().unwrap();
        if let Some(fns) = alsa_fns() {
            self.ensure_codec_ctl_open(fns);
            if !self.dv_ctl.is_null() {
                unsafe {
                    (fns.ctl_val_set_int)(self.dv_val, 0, 0);
                    let _ = (fns.ctl_elem_write)(self.dv_ctl, self.dv_val);
                }
            }
        }
    }

    fn forget_external_sinks(&mut self) {
        self.usb_ctl = None;
        self.bt_ctl_name = None;
    }

    /// Step 3 of the 5-step handoff (invoked ONLY while old PCM stream is silent and closed):
    /// switches `bg_mode`, updates `hw:audiocodec` mixer, and returns `(target_sw_l, target_sw_r)`.
    fn reconfigure_for_mode_switch(&mut self, target_bg_mode: bool) -> (f32, f32) {
        self.bg_mode = target_bg_mode;
        if target_bg_mode {
            self.overwritten = true;
            self.restore_codec_digital_volume_zero_silent();
            self.compute_bg_sw_gains()
        } else {
            self.overwritten = true;
            let (vl, vr) = (self.fg_vol_l_ddb, self.fg_vol_r_ddb);
            self.apply_volume_compute_sw(vl, vr)
        }
    }

    fn apply_current_mode_hw_and_compute_sw(&mut self) -> (f32, f32) {
        let (vl, vr) = (self.fg_vol_l_ddb, self.fg_vol_r_ddb);
        self.apply_volume_compute_sw(vl, vr)
    }

    fn apply_volume_compute_sw(&mut self, vol_l_ddb: i32, vol_r_ddb: i32) -> (f32, f32) {
        let vl = vol_l_ddb.clamp(-600, 0);
        let vr = vol_r_ddb.clamp(-600, 0);
        self.fg_vol_l_ddb = vl;
        self.fg_vol_r_ddb = vr;

        if self.bg_mode {
            return self.compute_bg_sw_gains();
        }

        let sink = read_brick_shared_sink_offset(SHM_SETTINGS_PATH);
        let _cfg_guard = ALSA_CFG_LOCK.lock().unwrap();

        if sink != self.last_sink || self.overwritten {
            self.last_sink = sink;
            self.overwritten = false;
            self.forget_external_sinks();
            if sink == TRIMPOD_SINK_SPEAKER {
                if let Some(fns) = alsa_fns() {
                    self.ensure_codec_ctl_open(fns);
                    self.restore_speaker_baseline(fns);
                }
            }
        }

        let att_l = if vl <= -600 { i32::MAX } else { -vl * 100 };
        let att_r = if vr <= -600 { i32::MAX } else { -vr * 100 };
        let common = att_l.min(att_r);
        let mut hw_mdb = 0i32;

        if sink == TRIMPOD_SINK_SPEAKER {
            if let Some(fns) = alsa_fns() {
                self.ensure_codec_ctl_open(fns);
                if !self.dv_ctl.is_null() {
                    let steps = if common == i32::MAX {
                        DV_MAX_STEPS
                    } else {
                        (common / DV_STEP_MDB).min(DV_MAX_STEPS)
                    };
                    unsafe {
                        (fns.ctl_val_set_int)(self.dv_val, 0, steps as c_long);
                        let _ = (fns.ctl_elem_write)(self.dv_ctl, self.dv_val);
                    }
                    hw_mdb = steps * DV_STEP_MDB;
                }
            }
        } else if common != i32::MAX {
            if sink == TRIMPOD_SINK_USB {
                if let Some(got) = self.apply_usb_attenuation(common) {
                    hw_mdb = got;
                }
            } else if self.apply_bt_attenuation(common) {
                hw_mdb = common;
            }
        }

        drop(_cfg_guard);

        let rem_l = if att_l == i32::MAX {
            -600
        } else {
            -((att_l - hw_mdb + 50) / 100)
        };
        let rem_r = if att_r == i32::MAX {
            -600
        } else {
            -((att_r - hw_mdb + 50) / 100)
        };
        (ddb_to_linear_gain(rem_l), ddb_to_linear_gain(rem_r))
    }

    fn apply_usb_attenuation(&mut self, att_mdb: i32) -> Option<i32> {
        if self.usb_ctl.is_none() {
            let cards = std::fs::read_to_string("/proc/asound/cards").unwrap_or_default();
            let Some(card) = discover_usb_dac_card(&cards) else {
                self.usb_ctl = Some(None);
                return None;
            };
            self.usb_card = card;
            let out = Command::new("amixer")
                .args(["-c", &card.to_string(), "contents"])
                .output()
                .ok();
            let parsed = out
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .and_then(|s| parse_amixer_usb_control(&s));
            self.usb_ctl = Some(parsed);
        }
        let ctl = self.usb_ctl.as_ref()?.as_ref()?;
        let span_db = (ctl.max_mdb - ctl.min_mdb) as i64;
        let span_raw = (ctl.raw_max - ctl.raw_min) as i64;
        if span_db <= 0 || span_raw <= 0 {
            return None;
        }
        // Truncate so hardware never overshoots into negative software remainder!
        let raw = (ctl.raw_max - (((att_mdb as i64) * span_raw / span_db) as i32))
            .clamp(ctl.raw_min, ctl.raw_max);
        let status = Command::new("amixer")
            .args([
                "-c",
                &self.usb_card.to_string(),
                "cset",
                &format!("name='{}'", ctl.name),
                &raw.to_string(),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .ok()?;
        if !status.success() {
            return None;
        }
        let achieved = ((((ctl.raw_max - raw) as i64) * span_db) / span_raw) as i32;
        Some(achieved)
    }

    fn apply_bt_attenuation(&mut self, common_mdb: i32) -> bool {
        if self.bt_ctl_name.is_none() {
            let out = Command::new("amixer").arg("scontrols").output().ok();
            let found = out
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .and_then(|s| {
                    for line in s.lines() {
                        let Some((_, a)) = line.split_once('\'') else {
                            continue;
                        };
                        let Some((name, _)) = a.rsplit_once('\'') else {
                            continue;
                        };
                        if name.contains("A2DP") && !name.contains('"') {
                            return Some(name.to_string());
                        }
                    }
                    None
                });
            self.bt_ctl_name = Some(found);
        }
        let Some(Some(ref ctl_name)) = self.bt_ctl_name else {
            return false;
        };
        let loudness_db = -((common_mdb as f64) * 0.602 / 1000.0);
        let pct = (10.0f64.powf(loudness_db / 20.0) * 100.0)
            .round()
            .clamp(0.0, 100.0) as i32;
        Command::new("amixer")
            .args(["-M", "sset", ctl_name, &format!("{pct}%")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
}

impl Drop for BrickMixerDriver {
    fn drop(&mut self) {
        if let Some(fns) = alsa_fns() {
            unsafe {
                if !self.dv_val.is_null() {
                    (fns.ctl_val_free)(self.dv_val);
                }
                if !self.dac_val.is_null() {
                    (fns.ctl_val_free)(self.dac_val);
                }
                if !self.dv_ctl.is_null() {
                    (fns.ctl_close)(self.dv_ctl);
                }
            }
        }
    }
}

enum ActiveAlsaHandle {
    None,
    Pcm {
        pcm: *mut SndPcm,
        route: AlsaRouteKind,
        rate: u32,
        period_frames: usize,
        buffer_frames: usize,
    },
    BtPipe {
        child: Child,
        rate: u32,
        period_frames: usize,
        buffer_frames: usize,
    },
}

unsafe impl Send for ActiveAlsaHandle {}

struct SuspendSync {
    mtx: Mutex<bool>, // `true` = handle currently closed/released while suspended
    cv: Condvar,
}

pub struct AlsaSink {
    bridge: Arc<SharedEngineBridge>,
    running: Arc<AtomicBool>,
    want_direct_hw0: Arc<AtomicBool>,
    background_mode: Arc<AtomicBool>,
    suspended: Arc<AtomicBool>,
    suspend_sync: Arc<SuspendSync>,
    hw_delay_frames: Arc<AtomicU32>,
    active_rate: Arc<AtomicU32>,
    active_sink: Arc<AtomicI32>,
    mixer: Arc<Mutex<BrickMixerDriver>>,
    gain_ctl: Arc<Mutex<SinkGainController>>,
    writer_thread_handle: Thread,
    writer_thread: Option<JoinHandle<()>>,
}

impl AlsaSink {
    pub fn start(
        audiodev_override: Option<String>,
        render_core: RenderCore,
        bridge: Arc<SharedEngineBridge>,
        on_private_route_lost: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Self {
        unsafe {
            let _ = signal(SIGPIPE, SIG_IGN);
        }

        let init_sink = read_brick_shared_sink_offset(SHM_SETTINGS_PATH);
        bridge.update_hp35_route_is_codec(init_sink == TRIMPOD_SINK_SPEAKER);

        let running = Arc::new(AtomicBool::new(true));
        let want_direct_hw0 = Arc::new(AtomicBool::new(true));
        let background_mode = Arc::new(AtomicBool::new(false));
        let suspended = Arc::new(AtomicBool::new(false));
        let suspend_sync = Arc::new(SuspendSync {
            mtx: Mutex::new(false),
            cv: Condvar::new(),
        });
        let hw_delay_frames = Arc::new(AtomicU32::new(2048));
        let active_rate = Arc::new(AtomicU32::new(DIRECT_HW_RATE));
        let active_sink = Arc::new(AtomicI32::new(init_sink));
        let mixer = Arc::new(Mutex::new(BrickMixerDriver::new()));
        let gain_ctl = Arc::new(Mutex::new(SinkGainController::new(DIRECT_HW_RATE)));

        let bridge_w = Arc::clone(&bridge);
        let run_w = Arc::clone(&running);
        let direct_w = Arc::clone(&want_direct_hw0);
        let bg_w = Arc::clone(&background_mode);
        let susp_w = Arc::clone(&suspended);
        let susp_sync_w = Arc::clone(&suspend_sync);
        let delay_w = Arc::clone(&hw_delay_frames);
        let rate_w = Arc::clone(&active_rate);
        let sink_w = Arc::clone(&active_sink);
        let mixer_w = Arc::clone(&mixer);
        let gain_w = Arc::clone(&gain_ctl);

        // Real 2 MB OS thread stack so alsa-lib mixer/config calls never overflow!
        let writer_thread = thread::Builder::new()
            .name("uipod-alsa-sink".to_string())
            .stack_size(2 * 1024 * 1024)
            .spawn(move || {
                Self::writer_loop(
                    audiodev_override,
                    render_core,
                    bridge_w,
                    run_w,
                    direct_w,
                    bg_w,
                    susp_w,
                    susp_sync_w,
                    delay_w,
                    rate_w,
                    sink_w,
                    mixer_w,
                    gain_w,
                    on_private_route_lost,
                );
            })
            .expect("Failed to spawn uipod-alsa-sink OS thread");
        let writer_thread_handle = writer_thread.thread().clone();
        bridge.register_sink_thread(writer_thread_handle.clone());

        Self {
            bridge,
            running,
            want_direct_hw0,
            background_mode,
            suspended,
            suspend_sync,
            hw_delay_frames,
            active_rate,
            active_sink,
            mixer,
            gain_ctl,
            writer_thread_handle,
            writer_thread: Some(writer_thread),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_handoff_steps_2_to_4(
        handle: &mut ActiveAlsaHandle,
        pending_off: &mut usize,
        pending_rem: &mut usize,
        audiodev_override: Option<&str>,
        cur_shm_sink: i32,
        want_direct_hw0: bool,
        target_bg: bool,
        req_seq: u64,
        is_active: bool,
        direct_hw_fallback: &mut bool,
        direct_busy_retries: &mut u32,
        retry_at: &mut Instant,
        route_lost_sent: &mut bool,
        active_rate: &AtomicU32,
        hw_delay_frames: &AtomicU32,
        mixer: &Mutex<BrickMixerDriver>,
        gain_ctl: &Mutex<SinkGainController>,
        bridge: &SharedEngineBridge,
    ) {
        // Step 2: Clean close of previous ALSA handle while stream amplitude is 0.0
        Self::close_handle(handle);
        *pending_off = 0;
        *pending_rem = 0;

        // Step 3: Reconfigure `hw:audiocodec` mixer ONLY while silent and closed!
        let (target_l, target_r) = mixer
            .lock()
            .map(|mut m| m.reconfigure_for_mode_switch(target_bg))
            .unwrap_or((0.0, 0.0));

        if !target_bg {
            *direct_hw_fallback = false;
            *direct_busy_retries = 0;
        }

        // Step 4: Open new ALSA handle with `current_sw_gain = (0.0, 0.0)` (NEVER `1.0`!)
        let want_open = audiodev_override.is_some()
            || cur_shm_sink == TRIMPOD_SINK_SPEAKER
            || is_active;
        let mut opened_sr = DIRECT_HW_RATE;
        if want_open {
            match Self::try_open_handle(
                audiodev_override,
                cur_shm_sink,
                want_direct_hw0,
                target_bg,
                direct_hw_fallback,
                direct_busy_retries,
            ) {
                Some(opened) => {
                    let (sr, bf) = match &opened {
                        ActiveAlsaHandle::Pcm {
                            rate,
                            buffer_frames,
                            ..
                        } => (*rate, *buffer_frames),
                        ActiveAlsaHandle::BtPipe {
                            rate,
                            buffer_frames,
                            ..
                        } => (*rate, *buffer_frames),
                        ActiveAlsaHandle::None => (DIRECT_HW_RATE, 2048),
                    };
                    opened_sr = sr;
                    active_rate.store(sr, Ordering::Release);
                    hw_delay_frames.store(bf as u32, Ordering::Release);
                    *route_lost_sent = false;
                    *handle = opened;
                }
                None => {
                    let dly = if *direct_busy_retries > 0 && !*direct_hw_fallback {
                        150
                    } else {
                        REOPEN_DELAY_MS
                    };
                    *retry_at = Instant::now() + Duration::from_millis(dly);
                }
            }
        }

        if let Ok(mut g) = gain_ctl.lock() {
            g.set_sample_rate(opened_sr);
            g.complete_device_switch_and_begin_fade_in(target_bg, target_l, target_r);
        }

        if req_seq > 0 {
            bridge.complete_mode_handoff_step4(req_seq);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn writer_loop(
        audiodev_override: Option<String>,
        mut render_core: RenderCore,
        bridge: Arc<SharedEngineBridge>,
        running: Arc<AtomicBool>,
        want_direct_hw0: Arc<AtomicBool>,
        background_mode: Arc<AtomicBool>,
        suspended: Arc<AtomicBool>,
        suspend_sync: Arc<SuspendSync>,
        hw_delay_frames: Arc<AtomicU32>,
        active_rate: Arc<AtomicU32>,
        active_sink: Arc<AtomicI32>,
        mixer: Arc<Mutex<BrickMixerDriver>>,
        gain_ctl: Arc<Mutex<SinkGainController>>,
        on_private_route_lost: Option<Arc<dyn Fn() + Send + Sync>>,
    ) {
        let mut handle = ActiveAlsaHandle::None;
        let mut cur_shm_sink = read_brick_shared_sink_offset(SHM_SETTINGS_PATH);
        active_sink.store(cur_shm_sink, Ordering::Release);
        let mut route_poll_at = Instant::now() + Duration::from_millis(ROUTE_POLL_MS);
        let mut retry_at = Instant::now();
        let mut last_active_at = Instant::now();
        let mut direct_hw_fallback = false;
        let mut direct_busy_retries = 0u32;
        let mut route_lost_sent = false;
        let mut dither_rng = 0xA5A5_5A5Au32;
        let mut observed_handoff_seq = 0u64;

        let mut f32_period = vec![0.0f32; 4096 * 2];
        let mut s16_period = vec![0i16; 4096 * 2];
        let mut pending_off = 0usize;
        let mut pending_rem = 0usize;
        let mut silent_zero_periods = 0usize;
        let mut pcm_idle_parked = false;
        let mut pcm_hw_paused = false;
        let mut idle_muted_speaker_amp = false;
        let mut just_woke_from_idle = false;
        let mut period_is_all_zero = false;

        while running.load(Ordering::Acquire) {
            if suspended.load(Ordering::Acquire) {
                Self::restore_idle_speaker_mute(&mut idle_muted_speaker_amp);
                pcm_idle_parked = false;
                pcm_hw_paused = false;
                silent_zero_periods = 0;
                just_woke_from_idle = false;
                if !matches!(handle, ActiveAlsaHandle::None) {
                    Self::close_handle(&mut handle);
                    pending_off = 0;
                    pending_rem = 0;
                }
                if let Ok(mut g) = gain_ctl.lock() {
                    g.reset_to_zero_for_suspend();
                }
                let pending_seq = bridge.handoff_req_seq();
                if pending_seq > observed_handoff_seq {
                    observed_handoff_seq = pending_seq;
                    let want_bg = bridge.is_background_mode();
                    background_mode.store(want_bg, Ordering::Release);
                    let (tl, tr) = mixer
                        .lock()
                        .map(|mut m| m.reconfigure_for_mode_switch(want_bg))
                        .unwrap_or((0.0, 0.0));
                    if let Ok(mut g) = gain_ctl.lock() {
                        g.complete_device_switch_and_begin_fade_in(want_bg, tl, tr);
                    }
                    bridge.complete_mode_handoff_step4(pending_seq);
                }
                if let Ok(mut g) = suspend_sync.mtx.lock() {
                    if !*g {
                        *g = true;
                        suspend_sync.cv.notify_all();
                    }
                }
                thread::park_timeout(Duration::from_millis(20));
                continue;
            } else if let Ok(mut g) = suspend_sync.mtx.lock() {
                if *g {
                    *g = false;
                    direct_hw_fallback = false;
                    direct_busy_retries = 0;
                }
            }

            let now = Instant::now();
            let is_active = bridge.is_audio_active();
            if is_active {
                last_active_at = now;
            }

            // 1. Lock-free RT pre-gate check on EVERY quantum (`handoff_mute_gate` + `bg_mode_flag`)
            let req_seq = bridge.handoff_req_seq();
            if req_seq != observed_handoff_seq {
                observed_handoff_seq = req_seq;
                let want_bg = bridge.is_background_mode();
                background_mode.store(want_bg, Ordering::Release);

                if audiodev_override.is_none() && cur_shm_sink == TRIMPOD_SINK_SPEAKER {
                    let (cur_pf, has_pcm) = match &handle {
                        ActiveAlsaHandle::Pcm { period_frames, .. } => {
                            (*period_frames, !pcm_idle_parked)
                        }
                        _ => (DIRECT_HW_PERIOD, false),
                    };
                    if let Ok(mut g) = gain_ctl.lock() {
                        g.begin_handoff(want_bg, req_seq, is_active && has_pcm, cur_pf);
                    }
                } else {
                    // USB DAC / Bluetooth A2DP / override: keep pipe open and slew smoothly
                    let (tl, tr) = mixer
                        .lock()
                        .map(|mut m| m.reconfigure_for_mode_switch(want_bg))
                        .unwrap_or((0.0, 0.0));
                    if let Ok(mut g) = gain_ctl.lock() {
                        g.set_bg_mode_and_slew(want_bg, tl, tr);
                    }
                    bridge.complete_mode_handoff_step4(req_seq);
                }
            }

            if let Some((target_bg, seq)) = gain_ctl.lock().ok().and_then(|g| g.ready_switch_request())
            {
                Self::restore_idle_speaker_mute(&mut idle_muted_speaker_amp);
                pcm_idle_parked = false;
                pcm_hw_paused = false;
                silent_zero_periods = 0;
                just_woke_from_idle = false;
                Self::execute_handoff_steps_2_to_4(
                    &mut handle,
                    &mut pending_off,
                    &mut pending_rem,
                    audiodev_override.as_deref(),
                    cur_shm_sink,
                    want_direct_hw0.load(Ordering::Acquire),
                    target_bg,
                    seq,
                    is_active,
                    &mut direct_hw_fallback,
                    &mut direct_busy_retries,
                    &mut retry_at,
                    &mut route_lost_sent,
                    &active_rate,
                    &hw_delay_frames,
                    &mixer,
                    &gain_ctl,
                    &bridge,
                );
            }

            // 2. Poll `/dev/shm/SharedSettings` offset 112 every 500 ms
            if now >= route_poll_at {
                route_poll_at = now + Duration::from_millis(ROUTE_POLL_MS);
                let next_sink = read_brick_shared_sink_offset(SHM_SETTINGS_PATH);
                if next_sink != cur_shm_sink {
                    Self::restore_idle_speaker_mute(&mut idle_muted_speaker_amp);
                    pcm_idle_parked = false;
                    pcm_hw_paused = false;
                    silent_zero_periods = 0;
                    just_woke_from_idle = false;
                    let was_private = matches!(
                        handle,
                        ActiveAlsaHandle::Pcm {
                            route: AlsaRouteKind::UsbDac(_),
                            ..
                        } | ActiveAlsaHandle::BtPipe { .. }
                    );
                    cur_shm_sink = next_sink;
                    active_sink.store(cur_shm_sink, Ordering::Release);
                    bridge.update_hp35_route_is_codec(cur_shm_sink == TRIMPOD_SINK_SPEAKER);
                    if was_private && !route_lost_sent {
                        route_lost_sent = true;
                        bridge.pause_immediately_hard();
                        if let Some(ref cb) = on_private_route_lost {
                            cb();
                        }
                    }
                    Self::close_handle(&mut handle);
                    let gains = mixer.lock().ok().map(|mut m| {
                        m.forget_external_sinks();
                        m.overwritten = true;
                        m.apply_current_mode_hw_and_compute_sw()
                    });
                    if let (Some((tl, tr)), Ok(mut g)) = (gains, gain_ctl.lock()) {
                        let bg = g.bg_mode();
                        g.complete_device_switch_and_begin_fade_in(bg, tl, tr);
                    }
                    pending_off = 0;
                    pending_rem = 0;
                }
            }

            // 3. Check live `Direct DAC` (`want_direct_hw0`) toggle in foreground Sound menu
            if let ActiveAlsaHandle::Pcm {
                route,
                period_frames,
                ..
            } = handle
            {
                if audiodev_override.is_none() && cur_shm_sink == TRIMPOD_SINK_SPEAKER {
                    let cur_bg = background_mode.load(Ordering::Acquire);
                    let want_direct =
                        want_direct_hw0.load(Ordering::Acquire) && !cur_bg && !direct_hw_fallback;
                    let is_direct = route == AlsaRouteKind::SpeakerDirectHw0;
                    if want_direct != is_direct {
                        let mut immediate_switch = false;
                        if let Ok(mut g) = gain_ctl.lock() {
                            if !g.is_handoff_in_progress() {
                                g.begin_handoff(
                                    cur_bg,
                                    0,
                                    is_active && !pcm_idle_parked,
                                    period_frames,
                                );
                                immediate_switch = g.is_ready_to_switch_device();
                            }
                        }
                        if immediate_switch {
                            Self::restore_idle_speaker_mute(&mut idle_muted_speaker_amp);
                            pcm_idle_parked = false;
                            pcm_hw_paused = false;
                            silent_zero_periods = 0;
                            just_woke_from_idle = false;
                            Self::execute_handoff_steps_2_to_4(
                                &mut handle,
                                &mut pending_off,
                                &mut pending_rem,
                                audiodev_override.as_deref(),
                                cur_shm_sink,
                                want_direct_hw0.load(Ordering::Acquire),
                                cur_bg,
                                0,
                                is_active,
                                &mut direct_hw_fallback,
                                &mut direct_busy_retries,
                                &mut retry_at,
                                &mut route_lost_sent,
                                &active_rate,
                                &hw_delay_frames,
                                &mixer,
                                &gain_ctl,
                                &bridge,
                            );
                            continue;
                        }
                    }
                }
            }

            // 4. Open device if closed and needed (speaker stays warm; private opens only on play)
            if matches!(handle, ActiveAlsaHandle::None) {
                let want_open = audiodev_override.is_some()
                    || cur_shm_sink == TRIMPOD_SINK_SPEAKER
                    || is_active;
                if !want_open {
                    thread::park_timeout(Duration::from_millis(25));
                    continue;
                }
                if now >= retry_at {
                    let cur_bg = background_mode.load(Ordering::Acquire);
                    match Self::try_open_handle(
                        audiodev_override.as_deref(),
                        cur_shm_sink,
                        want_direct_hw0.load(Ordering::Acquire),
                        cur_bg,
                        &mut direct_hw_fallback,
                        &mut direct_busy_retries,
                    ) {
                        Some(opened) => {
                            let (sr, bf) = match &opened {
                                ActiveAlsaHandle::Pcm {
                                    rate,
                                    buffer_frames,
                                    ..
                                } => (*rate, *buffer_frames),
                                ActiveAlsaHandle::BtPipe {
                                    rate,
                                    buffer_frames,
                                    ..
                                } => (*rate, *buffer_frames),
                                ActiveAlsaHandle::None => (DIRECT_HW_RATE, 2048),
                            };
                            active_rate.store(sr, Ordering::Release);
                            hw_delay_frames.store(bf as u32, Ordering::Release);
                            if let Ok(mut g) = gain_ctl.lock() {
                                g.set_sample_rate(sr);
                                let (tl, tr) = g.target_gains();
                                g.complete_device_switch_and_begin_fade_in(cur_bg, tl, tr);
                            }
                            pcm_idle_parked = false;
                            pcm_hw_paused = false;
                            silent_zero_periods = 0;
                            just_woke_from_idle = false;
                            route_lost_sent = false;
                            handle = opened;
                        }
                        None => {
                            let dly = if direct_busy_retries > 0 && !direct_hw_fallback {
                                150
                            } else {
                                REOPEN_DELAY_MS
                            };
                            retry_at = Instant::now() + Duration::from_millis(dly);
                            thread::park_timeout(Duration::from_millis(20));
                            continue;
                        }
                    }
                } else {
                    thread::park_timeout(Duration::from_millis(20));
                    continue;
                }
            }

            // 5. Private route lifecycle:
            //    - Bluetooth A2DP child pipe closes after 3s idle silence.
            //    - External USB-C DACs (`AlsaRouteKind::UsbDac`) keep streaming pure bit-zero (`0`)
            //      frames while paused/idle so external DAC relays never click or enter standby.
            let is_private = matches!(
                handle,
                ActiveAlsaHandle::Pcm {
                    route: AlsaRouteKind::UsbDac(_),
                    ..
                } | ActiveAlsaHandle::BtPipe { .. }
            );
            if matches!(handle, ActiveAlsaHandle::BtPipe { .. })
                && !is_active
                && pending_rem == 0
                && now.duration_since(last_active_at) >= Duration::from_millis(PRIVATE_IDLE_CLOSE_MS)
            {
                Self::close_handle(&mut handle);
                continue;
            }

            // 6. Step writer (`BtPipe` vs `Pcm`)
            let in_handoff = gain_ctl
                .lock()
                .map(|g| g.is_handoff_in_progress())
                .unwrap_or(false)
                || bridge.is_handoff_mute_gated();

            let step_ok = 'step: {
                match &mut handle {
                    ActiveAlsaHandle::None => true,
                    ActiveAlsaHandle::BtPipe {
                        child,
                        rate,
                        period_frames,
                        buffer_frames,
                    } => {
                        let pf = *period_frames;
                        let sr = *rate;
                        let dly_frames = *buffer_frames + BT_PIPE_PERIODS * pf;
                        hw_delay_frames.store(dly_frames as u32, Ordering::Release);

                        if pending_rem == 0 {
                            if f32_period.len() < pf * 2 {
                                f32_period.resize(pf * 2, 0.0);
                                s16_period.resize(pf * 2, 0);
                            }
                            render_core.render_f32(
                                &mut f32_period[..pf * 2],
                                sr,
                                dly_frames,
                                monotonic_now_ms(),
                            );
                            bridge.wake_decode_worker();
                            if let Ok(mut g) = gain_ctl.lock() {
                                g.set_sample_rate(sr);
                                g.quantize_f32_to_s16_with_envelope(
                                    &f32_period[..pf * 2],
                                    &mut s16_period[..pf * 2],
                                    &mut dither_rng,
                                );
                            }
                            pending_off = 0;
                            pending_rem = pf;
                        }

                        let Some(ref mut stdin) = child.stdin else {
                            break 'step false;
                        };
                        let mut pfd = PollFd {
                            fd: stdin.as_raw_fd(),
                            events: POLLOUT,
                            revents: 0,
                        };
                        let prc = unsafe { poll(&mut pfd, 1, WAIT_TIMEOUT_MS) };
                        if prc == 0 {
                            true
                        } else if prc < 0 {
                            true
                        } else if (pfd.revents & (POLLERR | POLLHUP | POLLNVAL)) != 0 {
                            false
                        } else {
                            let byte_slice = unsafe {
                                std::slice::from_raw_parts(
                                    s16_period.as_ptr() as *const u8,
                                    pf * 4,
                                )
                            };
                            if stdin.write_all(byte_slice).is_ok() {
                                pending_off = 0;
                                pending_rem = 0;
                                true
                            } else {
                                false
                            }
                        }
                    }
                    ActiveAlsaHandle::Pcm {
                        pcm,
                        route,
                        rate,
                        period_frames,
                        buffer_frames,
                    } => {
                        let Some(fns) = alsa_fns() else {
                            break 'step false;
                        };
                        let pcm_ptr = *pcm;
                        let is_internal_codec = !matches!(*route, AlsaRouteKind::UsbDac(_));
                        let sr = *rate;
                        let pf = *period_frames;
                        let bf = *buffer_frames;
                        let idle_drain_periods = (bf / pf.max(1)).max(2);

                        if pcm_idle_parked {
                            if !is_active && !in_handoff {
                                // Internal codec (`hw:0,0` / `dmix`) is parked silent with PCM handle
                                // kept warm and DMA halted; `wake_sink_worker()` wakes in `< 1 ms`!
                                thread::park_timeout(Duration::from_millis(20));
                                break 'step true;
                            }

                            // Instantaneous (`< 3 ms`) wake with 4 ms `0.0 -> target_gain` micro-ramp
                            Self::restore_idle_speaker_mute(&mut idle_muted_speaker_amp);
                            unsafe {
                                if pcm_hw_paused {
                                    let unpaused =
                                        fns.pcm_pause.map(|f| f(pcm_ptr, 0) == 0).unwrap_or(false);
                                    if !unpaused {
                                        let _ = (fns.pcm_prepare)(pcm_ptr);
                                    }
                                } else if (fns.pcm_state)(pcm_ptr) != SND_PCM_STATE_PREPARED {
                                    let _ = (fns.pcm_prepare)(pcm_ptr);
                                }
                            }
                            pcm_idle_parked = false;
                            pcm_hw_paused = false;
                            silent_zero_periods = 0;
                            if !in_handoff {
                                just_woke_from_idle = true;
                                if let Ok(mut g) = gain_ctl.lock() {
                                    g.set_sample_rate(sr);
                                    g.begin_wake_micro_ramp_ms(4);
                                }
                            }
                        }

                        let mut space = unsafe { (fns.pcm_avail_update)(pcm_ptr) };
                        if space < 0 {
                            if !Self::recover_alsa(fns, pcm_ptr, space as c_int) {
                                break 'step false;
                            }
                            space = unsafe { (fns.pcm_avail_update)(pcm_ptr) };
                            if space < 0 {
                                break 'step false;
                            }
                        }

                        if (space as usize) < pf && !(pending_rem > 0 && space > 0) {
                            let wrc = unsafe { (fns.pcm_wait)(pcm_ptr, WAIT_TIMEOUT_MS) };
                            if wrc == 0 {
                                break 'step true;
                            } else if wrc < 0 {
                                break 'step Self::recover_alsa(fns, pcm_ptr, wrc);
                            }
                            space = unsafe { (fns.pcm_avail_update)(pcm_ptr) };
                            if space < 0 {
                                break 'step Self::recover_alsa(fns, pcm_ptr, space as c_int);
                            }
                        }

                        let mut ok = true;
                        while running.load(Ordering::Acquire)
                            && ((space as usize) >= pf || (pending_rem > 0 && space > 0))
                        {
                            if pending_rem == 0 {
                                // Re-check lock-free handoff gate before rendering EVERY period!
                                let live_req = bridge.handoff_req_seq();
                                if live_req != observed_handoff_seq
                                    && audiodev_override.is_none()
                                    && cur_shm_sink == TRIMPOD_SINK_SPEAKER
                                {
                                    observed_handoff_seq = live_req;
                                    let want_bg = bridge.is_background_mode();
                                    background_mode.store(want_bg, Ordering::Release);
                                    if let Ok(mut g) = gain_ctl.lock() {
                                        g.begin_handoff(want_bg, live_req, is_active, pf);
                                    }
                                }

                                let (ready_switch, drain_silence) = gain_ctl
                                    .lock()
                                    .map(|g| (g.is_ready_to_switch_device(), g.is_draining_silence()))
                                    .unwrap_or((false, false));
                                if ready_switch {
                                    break;
                                }

                                if f32_period.len() < pf * 2 {
                                    f32_period.resize(pf * 2, 0.0);
                                    s16_period.resize(pf * 2, 0);
                                }

                                if drain_silence {
                                    just_woke_from_idle = false;
                                    if let Ok(mut g) = gain_ctl.lock() {
                                        g.set_sample_rate(sr);
                                        g.fill_silent_drain_s16(&mut s16_period[..pf * 2]);
                                    }
                                    period_is_all_zero = true;
                                } else {
                                    let cur_dly = hw_delay_frames.load(Ordering::Relaxed) as usize;
                                    if just_woke_from_idle {
                                        just_woke_from_idle = false;
                                        if !bridge.is_transport_or_dj_active()
                                            && bridge.click_synth.is_active()
                                        {
                                            let lead = (((sr as usize) * 4) / 1000).min(pf / 2);
                                            f32_period[..lead * 2].fill(0.0);
                                            render_core.render_f32(
                                                &mut f32_period[lead * 2..pf * 2],
                                                sr,
                                                cur_dly.max(bf / 2),
                                                monotonic_now_ms(),
                                            );
                                        } else {
                                            render_core.render_f32(
                                                &mut f32_period[..pf * 2],
                                                sr,
                                                cur_dly.max(bf / 2),
                                                monotonic_now_ms(),
                                            );
                                        }
                                    } else {
                                        render_core.render_f32(
                                            &mut f32_period[..pf * 2],
                                            sr,
                                            cur_dly.max(bf / 2),
                                            monotonic_now_ms(),
                                        );
                                    }
                                    bridge.wake_decode_worker();
                                    if let Ok(mut g) = gain_ctl.lock() {
                                        g.set_sample_rate(sr);
                                        g.quantize_f32_to_s16_with_envelope(
                                            &f32_period[..pf * 2],
                                            &mut s16_period[..pf * 2],
                                            &mut dither_rng,
                                        );
                                    }
                                    period_is_all_zero =
                                        s16_period[..pf * 2].iter().all(|&s| s == 0);
                                }
                                pending_off = 0;
                                pending_rem = pf;
                            }

                            let src_ptr =
                                unsafe { s16_period.as_ptr().add(pending_off * 2) as *const c_void };
                            let n =
                                unsafe { (fns.pcm_writei)(pcm_ptr, src_ptr, pending_rem as c_ulong) };
                            if n > 0 {
                                let wrote = n as usize;
                                if wrote >= pending_rem {
                                    pending_off = 0;
                                    pending_rem = 0;
                                    if !bridge.is_audio_active() && !in_handoff && period_is_all_zero {
                                        silent_zero_periods = silent_zero_periods.saturating_add(1);
                                    } else {
                                        silent_zero_periods = 0;
                                    }
                                } else {
                                    pending_off += wrote;
                                    pending_rem -= wrote;
                                }
                                space -= n;
                                if pending_rem == 0 {
                                    let switch_ready = gain_ctl
                                        .lock()
                                        .map(|g| g.is_ready_to_switch_device())
                                        .unwrap_or(false);
                                    let idle_ready = is_internal_codec
                                        && !bridge.is_audio_active()
                                        && !in_handoff
                                        && silent_zero_periods >= idle_drain_periods;
                                    if switch_ready || idle_ready {
                                        break;
                                    }
                                }
                                continue;
                            }
                            if n == 0 || (n as c_int) == EAGAIN_ERR {
                                break;
                            }
                            if Self::recover_alsa(fns, pcm_ptr, n as c_int) {
                                break;
                            }
                            ok = false;
                            break;
                        }

                        if ok {
                            unsafe {
                                if (fns.pcm_state)(pcm_ptr) == SND_PCM_STATE_PREPARED {
                                    let _ = (fns.pcm_start)(pcm_ptr);
                                }
                                let mut dly: c_long = 0;
                                if (fns.pcm_delay)(pcm_ptr, &mut dly) == 0 && dly > 0 {
                                    hw_delay_frames.store(dly as u32, Ordering::Release);
                                }
                            }

                            if is_internal_codec
                                && !bridge.is_audio_active()
                                && !in_handoff
                                && pending_rem == 0
                                && silent_zero_periods >= idle_drain_periods
                            {
                                if audiodev_override.is_none()
                                    && cur_shm_sink == TRIMPOD_SINK_SPEAKER
                                {
                                    Self::engage_idle_speaker_mute(&mut idle_muted_speaker_amp);
                                }
                                unsafe {
                                    let hw_paused =
                                        fns.pcm_pause.map(|f| f(pcm_ptr, 1) == 0).unwrap_or(false);
                                    if hw_paused {
                                        pcm_hw_paused = true;
                                    } else {
                                        let _ = (fns.pcm_drop)(pcm_ptr);
                                        let _ = (fns.pcm_prepare)(pcm_ptr);
                                        pcm_hw_paused = false;
                                    }
                                }
                                hw_delay_frames.store(0, Ordering::Release);
                                pcm_idle_parked = true;
                            }
                        }
                        ok
                    }
                }
            };

            // Immediately execute Steps 2 -> 3 -> 4 as soon as Step 1's silent period finishes!
            if let Some((target_bg, seq)) = gain_ctl.lock().ok().and_then(|g| g.ready_switch_request())
            {
                Self::restore_idle_speaker_mute(&mut idle_muted_speaker_amp);
                pcm_idle_parked = false;
                pcm_hw_paused = false;
                silent_zero_periods = 0;
                just_woke_from_idle = false;
                Self::execute_handoff_steps_2_to_4(
                    &mut handle,
                    &mut pending_off,
                    &mut pending_rem,
                    audiodev_override.as_deref(),
                    cur_shm_sink,
                    want_direct_hw0.load(Ordering::Acquire),
                    target_bg,
                    seq,
                    is_active,
                    &mut direct_hw_fallback,
                    &mut direct_busy_retries,
                    &mut retry_at,
                    &mut route_lost_sent,
                    &active_rate,
                    &hw_delay_frames,
                    &mixer,
                    &gain_ctl,
                    &bridge,
                );
                continue;
            }

            if !step_ok {
                Self::restore_idle_speaker_mute(&mut idle_muted_speaker_amp);
                pcm_idle_parked = false;
                pcm_hw_paused = false;
                silent_zero_periods = 0;
                just_woke_from_idle = false;
                // Invariant 5: Notify private route loss BEFORE closing!
                if is_private && !route_lost_sent {
                    route_lost_sent = true;
                    bridge.pause_immediately();
                    if let Some(ref cb) = on_private_route_lost {
                        cb();
                    }
                }
                Self::close_handle(&mut handle);
                if let Ok(mut m) = mixer.lock() {
                    m.forget_external_sinks();
                }
                if let Ok(mut g) = gain_ctl.lock() {
                    g.reset_to_zero_for_suspend();
                }
                pending_off = 0;
                pending_rem = 0;
                retry_at = Instant::now() + Duration::from_millis(REOPEN_DELAY_MS);
            }
        }

        Self::restore_idle_speaker_mute(&mut idle_muted_speaker_amp);
        Self::close_handle(&mut handle);
    }

    fn engage_idle_speaker_mute(idle_muted_speaker_amp: &mut bool) {
        if *idle_muted_speaker_amp {
            return;
        }
        if let Ok(cur) = std::fs::read_to_string(SPK_MUTE_PATH) {
            if cur.trim() == "0" {
                if let Ok(mut f) = File::create(SPK_MUTE_PATH) {
                    if f.write_all(b"1").is_ok() {
                        *idle_muted_speaker_amp = true;
                    }
                }
            }
        }
    }

    fn restore_idle_speaker_mute(idle_muted_speaker_amp: &mut bool) {
        if !*idle_muted_speaker_amp {
            return;
        }
        if let Ok(mut f) = File::create(SPK_MUTE_PATH) {
            let _ = f.write_all(b"0");
        }
        *idle_muted_speaker_amp = false;
    }

    fn recover_alsa(fns: &AlsaFns, pcm: *mut SndPcm, err: c_int) -> bool {
        unsafe {
            if err == ESTRPIPE_ERR {
                let mut r = EAGAIN_ERR;
                for _ in 0..25 {
                    r = (fns.pcm_resume)(pcm);
                    if r != EAGAIN_ERR {
                        break;
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                if r < 0 {
                    r = (fns.pcm_prepare)(pcm);
                }
                return r >= 0;
            }
            if err == EPIPE_ERR || err == EINTR_ERR {
                return (fns.pcm_recover)(pcm, err, 1) >= 0;
            }
            false
        }
    }

    fn try_open_handle(
        audiodev_override: Option<&str>,
        shm_sink: i32,
        want_direct_hw0: bool,
        bg_mode: bool,
        direct_hw_fallback: &mut bool,
        direct_busy_retries: &mut u32,
    ) -> Option<ActiveAlsaHandle> {
        // Bluetooth A2DP out-of-process `aplay` child pipe
        if audiodev_override.is_none() && shm_sink == TRIMPOD_SINK_BT {
            if let Some(home) = std::env::var_os("HOME") {
                let rc_path = std::path::Path::new(&home).join(".asoundrc");
                if let Ok(text) = std::fs::read_to_string(rc_path) {
                    if let Some(mac) = parse_bt_mac_from_asoundrc(&text) {
                        let pf = SHARED_DMIX_PERIOD;
                        let bf = pf * BT_BUFFER_PERIODS;
                        let sr = DIRECT_HW_RATE;
                        let cmd_str = format!(
                            "exec aplay -q -t raw -f S16_LE -c 2 -r {sr} --period-size={pf} --buffer-size={bf} -D 'bluealsa:DEV={mac},PROFILE=a2dp' -"
                        );
                        if let Ok(child) = Command::new("sh")
                            .args(["-c", &cmd_str])
                            .stdin(Stdio::piped())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .spawn()
                        {
                            if let Some(ref stdin) = child.stdin {
                                unsafe {
                                    let _ = fcntl(
                                        stdin.as_raw_fd(),
                                        F_SETPIPE_SZ,
                                        (BT_PIPE_PERIODS * pf * 4) as c_int,
                                    );
                                }
                            }
                            return Some(ActiveAlsaHandle::BtPipe {
                                child,
                                rate: sr,
                                period_frames: pf,
                                buffer_frames: bf,
                            });
                        }
                    }
                }
            }
            return None;
        }

        let fns = alsa_fns()?;

        // USB-C DAC route
        if audiodev_override.is_none() && shm_sink == TRIMPOD_SINK_USB {
            let cards = std::fs::read_to_string("/proc/asound/cards").unwrap_or_default();
            let card = discover_usb_dac_card(&cards)?;
            let dev_name = format!("plughw:{card},0");
            return Self::open_alsa_pcm_named(
                fns,
                &dev_name,
                AlsaRouteKind::UsbDac(card),
                DIRECT_HW_RATE,
                SHARED_DMIX_PERIOD,
                SHARED_DMIX_PERIODS,
            );
        }

        if let Some(ovr) = audiodev_override {
            return Self::open_alsa_pcm_named(
                fns,
                ovr,
                AlsaRouteKind::SpeakerSharedDmix,
                DIRECT_HW_RATE,
                SHARED_DMIX_PERIOD,
                SHARED_DMIX_PERIODS,
            );
        }

        // Speaker / 3.5mm Direct `hw:0,0` at native 48 kHz (`512 x 4`)
        if want_direct_hw0 && !bg_mode && !*direct_hw_fallback {
            let _cfg_guard = ALSA_CFG_LOCK.lock().unwrap();
            let mut pcm: *mut SndPcm = std::ptr::null_mut();
            let hw0 = CString::new("hw:0,0").unwrap();
            let err = unsafe {
                (fns.pcm_open)(&mut pcm, hw0.as_ptr(), SND_PCM_STREAM_PLAYBACK, SND_PCM_NONBLOCK)
            };
            if err == EBUSY_ERR && *direct_busy_retries < DIRECT_BUSY_RETRIES {
                *direct_busy_retries += 1;
                return None;
            }
            if err == 0 && !pcm.is_null() {
                if let Some((pf, bf)) = Self::configure_pcm_params(
                    fns,
                    pcm,
                    DIRECT_HW_RATE,
                    DIRECT_HW_PERIOD,
                    DIRECT_HW_PERIODS,
                ) {
                    *direct_busy_retries = 0;
                    return Some(ActiveAlsaHandle::Pcm {
                        pcm,
                        route: AlsaRouteKind::SpeakerDirectHw0,
                        rate: DIRECT_HW_RATE,
                        period_frames: pf,
                        buffer_frames: bf,
                    });
                }
                unsafe {
                    let _ = (fns.pcm_close)(pcm);
                }
            }
            drop(_cfg_guard);
            *direct_hw_fallback = true;
        }

        // Shared `"Playback"` (`dmix`, `1024 x 4` = `>= 85 ms` SD I/O headroom)
        Self::open_alsa_pcm_named(
            fns,
            "Playback",
            AlsaRouteKind::SpeakerSharedDmix,
            DIRECT_HW_RATE,
            SHARED_DMIX_PERIOD,
            SHARED_DMIX_PERIODS,
        )
    }

    fn open_alsa_pcm_named(
        fns: &AlsaFns,
        name: &str,
        route: AlsaRouteKind,
        rate: u32,
        period_frames: usize,
        periods: usize,
    ) -> Option<ActiveAlsaHandle> {
        let _cfg_guard = ALSA_CFG_LOCK.lock().unwrap();
        let c_name = CString::new(name).ok()?;
        let mut pcm: *mut SndPcm = std::ptr::null_mut();
        let err = unsafe {
            (fns.pcm_open)(
                &mut pcm,
                c_name.as_ptr(),
                SND_PCM_STREAM_PLAYBACK,
                SND_PCM_NONBLOCK,
            )
        };
        if err < 0 || pcm.is_null() {
            if let Some(msg) = unsafe {
                let p = (fns.strerror)(err);
                if p.is_null() {
                    None
                } else {
                    CStr::from_ptr(p).to_str().ok()
                }
            } {
                eprintln!("uipod-audio: snd_pcm_open({name}) failed: {msg}");
            }
            return None;
        }
        if let Some((pf, bf)) = Self::configure_pcm_params(fns, pcm, rate, period_frames, periods) {
            Some(ActiveAlsaHandle::Pcm {
                pcm,
                route,
                rate,
                period_frames: pf,
                buffer_frames: bf,
            })
        } else {
            unsafe {
                let _ = (fns.pcm_close)(pcm);
            }
            None
        }
    }

    fn configure_pcm_params(
        fns: &AlsaFns,
        pcm: *mut SndPcm,
        want_rate: u32,
        want_period: usize,
        periods: usize,
    ) -> Option<(usize, usize)> {
        unsafe {
            let mut hw: *mut SndPcmHwParams = std::ptr::null_mut();
            if (fns.hw_malloc)(&mut hw) < 0 || hw.is_null() {
                return None;
            }
            let mut srate = want_rate as c_uint;
            let mut psize = want_period as c_ulong;
            let mut bsize = (want_period * periods) as c_ulong;

            let ok = (fns.hw_any)(pcm, hw) >= 0
                && (fns.hw_set_access)(pcm, hw, SND_PCM_ACCESS_RW_INTERLEAVED) >= 0
                && (fns.hw_set_format)(pcm, hw, SND_PCM_FORMAT_S16_LE) >= 0
                && (fns.hw_set_channels)(pcm, hw, 2) >= 0
                && (fns.hw_set_rate_near)(pcm, hw, &mut srate, std::ptr::null_mut()) >= 0
                && srate == (want_rate as c_uint)
                && (fns.hw_set_period_size_near)(pcm, hw, &mut psize, std::ptr::null_mut()) >= 0
                && {
                    bsize = psize * (periods as c_ulong);
                    (fns.hw_set_buffer_size_near)(pcm, hw, &mut bsize) >= 0
                }
                && (fns.hw_params)(pcm, hw) >= 0;
            (fns.hw_free)(hw);
            if !ok {
                return None;
            }

            let mut sw: *mut SndPcmSwParams = std::ptr::null_mut();
            if (fns.sw_malloc)(&mut sw) < 0 || sw.is_null() {
                return None;
            }
            let sw_ok = (fns.sw_current)(pcm, sw) >= 0
                && (fns.sw_set_start_threshold)(pcm, sw, (bsize / 2).max(1)) >= 0
                && (fns.sw_set_avail_min)(pcm, sw, psize.max(1)) >= 0
                && (fns.sw_params)(pcm, sw) >= 0
                && (fns.pcm_prepare)(pcm) >= 0;
            (fns.sw_free)(sw);
            if sw_ok {
                Some((psize as usize, bsize as usize))
            } else {
                None
            }
        }
    }

    fn close_handle(handle: &mut ActiveAlsaHandle) {
        match std::mem::replace(handle, ActiveAlsaHandle::None) {
            ActiveAlsaHandle::None => {}
            ActiveAlsaHandle::BtPipe { mut child, .. } => {
                drop(child.stdin.take());
                let _ = child.wait();
            }
            ActiveAlsaHandle::Pcm { pcm, .. } => {
                if let Some(fns) = alsa_fns() {
                    let _cfg_guard = ALSA_CFG_LOCK.lock().unwrap();
                    unsafe {
                        let _ = (fns.pcm_drop)(pcm);
                        let _ = (fns.pcm_close)(pcm);
                    }
                }
            }
        }
    }
}

impl AudioSink for AlsaSink {
    fn sample_rate(&self) -> u32 {
        self.active_rate.load(Ordering::Acquire)
    }

    fn hardware_latency_frames(&self) -> usize {
        self.hw_delay_frames.load(Ordering::Acquire) as usize
    }

    fn set_volume_ddb(&self, vol_l_ddb: i32, vol_r_ddb: i32) {
        let in_handoff = self
            .gain_ctl
            .lock()
            .map(|g| g.is_handoff_in_progress())
            .unwrap_or(false)
            || self.bridge.is_handoff_mute_gated();

        let target_opt = self.mixer.lock().ok().and_then(|mut m| {
            m.fg_vol_l_ddb = vol_l_ddb.clamp(-600, 0);
            m.fg_vol_r_ddb = vol_r_ddb.clamp(-600, 0);
            if in_handoff {
                None
            } else {
                Some(m.apply_current_mode_hw_and_compute_sw())
            }
        });

        if let (Some((tl, tr)), Ok(mut g)) = (target_opt, self.gain_ctl.lock()) {
            g.update_target_gain_smooth(tl, tr);
        }
    }

    fn begin_background_handoff(&self, background: bool, _req_seq: u64) {
        self.background_mode.store(background, Ordering::Release);
        self.writer_thread_handle.unpark();
    }

    fn supports_async_handoff(&self) -> bool {
        true
    }

    fn set_background_mode(&self, background: bool) {
        if self.background_mode.load(Ordering::Acquire) == background
            && self.bridge.handoff_ack_seq() >= self.bridge.handoff_req_seq()
        {
            return;
        }
        let req_seq = self.bridge.request_mode_handoff(background);
        self.begin_background_handoff(background, req_seq);
        if !self
            .bridge
            .wait_mode_handoff_step4(req_seq, Duration::from_millis(35))
        {
            self.bridge.complete_mode_handoff_step4(req_seq);
        }
    }

    fn adjust_background_volume_steps(&self, delta_steps: i32) {
        let in_handoff = self
            .gain_ctl
            .lock()
            .map(|g| g.is_handoff_in_progress())
            .unwrap_or(false)
            || self.bridge.is_handoff_mute_gated();

        let target_opt = self.mixer.lock().ok().and_then(|mut m| {
            m.bg_vol_ddb = (m.bg_vol_ddb + delta_steps * 20).clamp(-480, 0);
            if !in_handoff && m.bg_mode {
                Some(m.compute_bg_sw_gains())
            } else {
                None
            }
        });

        if let (Some((tl, tr)), Ok(mut g)) = (target_opt, self.gain_ctl.lock()) {
            g.update_target_gain_smooth(tl, tr);
        }
    }

    fn set_direct_dac_hw0(&self, enabled: bool) {
        self.want_direct_hw0.store(enabled, Ordering::Release);
        self.writer_thread_handle.unpark();
    }

    fn set_suspended(&self, suspended: bool) {
        self.suspended.store(suspended, Ordering::Release);
        self.writer_thread_handle.unpark();
        if suspended {
            if let Ok(mut g) = self.suspend_sync.mtx.lock() {
                let deadline = Instant::now() + Duration::from_millis(250);
                while !*g && self.running.load(Ordering::Acquire) {
                    let now = Instant::now();
                    if now >= deadline {
                        break;
                    }
                    let (ng, _) = self
                        .suspend_sync
                        .cv
                        .wait_timeout(g, deadline.duration_since(now))
                        .unwrap();
                    g = ng;
                }
            }
        } else {
            let gains = self.mixer.lock().ok().map(|mut m| {
                m.overwritten = true;
                m.apply_current_mode_hw_and_compute_sw()
            });
            if let (Some((tl, tr)), Ok(mut g)) = (gains, self.gain_ctl.lock()) {
                let bg = g.bg_mode();
                g.complete_device_switch_and_begin_fade_in(bg, tl, tr);
            }
        }
    }

    fn notify_external_mixer_changed(&self) {
        // Guard against mid-handoff `msettings.bin` `inotify` races: coalesce until Step 4 completes!
        if let Ok(mut g) = self.gain_ctl.lock() {
            if g.is_handoff_in_progress() || self.bridge.is_handoff_mute_gated() {
                g.defer_external_reload();
                return;
            }
        }

        let gains = self.mixer.lock().ok().map(|mut m| {
            m.overwritten = true;
            m.apply_current_mode_hw_and_compute_sw()
        });
        if let (Some((tl, tr)), Ok(mut g)) = (gains, self.gain_ctl.lock()) {
            g.update_target_gain_smooth(tl, tr);
        }
    }

    fn active_sink_kind(&self) -> i32 {
        self.active_sink.load(Ordering::Acquire)
    }

    fn shutdown(&mut self) {
        self.suspended.store(false, Ordering::Release);
        self.running.store(false, Ordering::Release);
        self.writer_thread_handle.unpark();
        if let Some(th) = self.writer_thread.take() {
            let _ = th.join();
        }
    }
}

impl Drop for AlsaSink {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brick_alsa_parsers_handle_usb_cards_db_ranges_and_bluealsa_mac() {
        let cards = " 0 [audiocodec     ]: audiocodec - audiocodec\n                      audiocodec\n 1 [earphones      ]: USB-Audio - onn. USB-C earphones\n";
        assert_eq!(discover_usb_dac_card(cards), Some(1));
        assert_eq!(
            discover_usb_dac_card(" 0 [audiocodec ]: audiocodec\n"),
            None
        );

        assert_eq!(parse_alsa_db_mdb("-60.00dB"), Some(-60_000));
        assert_eq!(parse_alsa_db_mdb("-0.50dB"), Some(-500));
        assert_eq!(parse_alsa_db_mdb("0.00dB"), Some(0));

        let amixer_txt = "\
numid=5,iface=MIXER,name='PCM Capture Volume'
  ; type=INTEGER,access=rw---R--,values=1,min=0,max=100,step=0
  | dBminmax-min=-50.00dB,max=0.00dB
numid=6,iface=MIXER,name='Headset Playback Volume'
  ; type=INTEGER,access=rw---R--,values=1,min=0,max=120,step=0
  : values=60
  | dBminmax-min=-60.00dB,max=0.00dB
";
        let ctl = parse_amixer_usb_control(amixer_txt).expect("valid usb playback ctl");
        assert_eq!(ctl.name, "Headset Playback Volume");
        assert_eq!(ctl.raw_min, 0);
        assert_eq!(ctl.raw_max, 120);
        assert_eq!(ctl.min_mdb, -60_000);
        assert_eq!(ctl.max_mdb, 0);

        let asoundrc = "defaults.bluealsa.service \"org.bluealsa\"\ndefaults.bluealsa.device \"AA:BB:CC:11:22:33\"\n";
        assert_eq!(
            parse_bt_mac_from_asoundrc(asoundrc).as_deref(),
            Some("AA:BB:CC:11:22:33")
        );
    }
}
