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
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle, Thread};
use std::time::{Duration, Instant};

use crate::engine::{RenderCore, SharedEngineBridge};
use crate::sink::{
    compute_bg_sw_gains_ddb, compute_route_sw_gains_ddb, compute_usb_raw_zero_db_fallback,
    ddb_to_linear_gain, monotonic_now_ms, resolve_usb_selem_unity_target,
    should_init_usb_playback_selem, AudioSink, PcmSampleFormat, SinkGainController,
    UsbUnityVolumeTarget,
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
const USB_WAIT_TIMEOUT_MS: c_int = 100;
const REOPEN_DELAY_MS: u64 = 500;
const ROUTE_POLL_MS: u64 = 500;
const PRIVATE_IDLE_CLOSE_MS: u64 = 3_000;
const F_SETPIPE_SZ: c_int = 1031;

const SND_PCM_STREAM_PLAYBACK: c_int = 0;
const SND_PCM_NONBLOCK: c_int = 1;
const SND_PCM_ACCESS_RW_INTERLEAVED: c_uint = 3;
const SND_PCM_FORMAT_S16_LE: c_int = 2;
const SND_PCM_STATE_PREPARED: c_int = 2;
const SND_PCM_STATE_XRUN: c_int = 4;
const SND_PCM_STATE_SUSPENDED: c_int = 7;
const SND_PCM_STATE_DISCONNECTED: c_int = 8;
const SND_CTL_ELEM_IFACE_MIXER: c_int = 2;

const EAGAIN_ERR: c_int = -11;
const EBUSY_ERR: c_int = -16;
const ENODEV_ERR: c_int = -19;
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
type SndMixer = c_void;
type SndMixerElem = c_void;

struct AlsaMixerFns {
    mixer_open: unsafe extern "C" fn(*mut *mut SndMixer, c_int) -> c_int,
    mixer_close: unsafe extern "C" fn(*mut SndMixer) -> c_int,
    mixer_attach: unsafe extern "C" fn(*mut SndMixer, *const c_char) -> c_int,
    selem_register: unsafe extern "C" fn(*mut SndMixer, *mut c_void, *mut *mut c_void) -> c_int,
    mixer_load: unsafe extern "C" fn(*mut SndMixer) -> c_int,
    first_elem: unsafe extern "C" fn(*mut SndMixer) -> *mut SndMixerElem,
    elem_next: unsafe extern "C" fn(*mut SndMixerElem) -> *mut SndMixerElem,
    selem_get_name: unsafe extern "C" fn(*mut SndMixerElem) -> *const c_char,
    selem_is_active: unsafe extern "C" fn(*mut SndMixerElem) -> c_int,
    has_playback_volume: unsafe extern "C" fn(*mut SndMixerElem) -> c_int,
    has_playback_switch: unsafe extern "C" fn(*mut SndMixerElem) -> c_int,
    set_playback_switch_all: unsafe extern "C" fn(*mut SndMixerElem, c_int) -> c_int,
    get_playback_db_range:
        Option<unsafe extern "C" fn(*mut SndMixerElem, *mut c_long, *mut c_long) -> c_int>,
    set_playback_db_all:
        Option<unsafe extern "C" fn(*mut SndMixerElem, c_long, c_int) -> c_int>,
    get_playback_volume_range:
        unsafe extern "C" fn(*mut SndMixerElem, *mut c_long, *mut c_long) -> c_int,
    set_playback_volume_all: unsafe extern "C" fn(*mut SndMixerElem, c_long) -> c_int,
}

struct AlsaFns {
    pcm_open: unsafe extern "C" fn(*mut *mut SndPcm, *const c_char, c_int, c_int) -> c_int,
    pcm_close: unsafe extern "C" fn(*mut SndPcm) -> c_int,
    pcm_nonblock: Option<unsafe extern "C" fn(*mut SndPcm, c_int) -> c_int>,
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
    mixer: Option<AlsaMixerFns>,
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
            macro_rules! opt_sym {
                ($name:literal) => {{
                    let c = CString::new($name).unwrap();
                    let p = dlsym(h, c.as_ptr());
                    if p.is_null() {
                        None
                    } else {
                        Some(std::mem::transmute(p))
                    }
                }};
            }
            let mixer = (|| {
                Some(AlsaMixerFns {
                    mixer_open: opt_sym!("snd_mixer_open")?,
                    mixer_close: opt_sym!("snd_mixer_close")?,
                    mixer_attach: opt_sym!("snd_mixer_attach")?,
                    selem_register: opt_sym!("snd_mixer_selem_register")?,
                    mixer_load: opt_sym!("snd_mixer_load")?,
                    first_elem: opt_sym!("snd_mixer_first_elem")?,
                    elem_next: opt_sym!("snd_mixer_elem_next")?,
                    selem_get_name: opt_sym!("snd_mixer_selem_get_name")?,
                    selem_is_active: opt_sym!("snd_mixer_selem_is_active")?,
                    has_playback_volume: opt_sym!("snd_mixer_selem_has_playback_volume")?,
                    has_playback_switch: opt_sym!("snd_mixer_selem_has_playback_switch")?,
                    set_playback_switch_all: opt_sym!("snd_mixer_selem_set_playback_switch_all")?,
                    get_playback_db_range: opt_sym!("snd_mixer_selem_get_playback_dB_range"),
                    set_playback_db_all: opt_sym!("snd_mixer_selem_set_playback_dB_all"),
                    get_playback_volume_range: opt_sym!(
                        "snd_mixer_selem_get_playback_volume_range"
                    )?,
                    set_playback_volume_all: opt_sym!("snd_mixer_selem_set_playback_volume_all")?,
                })
            })();
            Some(AlsaFns {
                pcm_open: sym!("snd_pcm_open"),
                pcm_close: sym!("snd_pcm_close"),
                pcm_nonblock: opt_sym!("snd_pcm_nonblock"),
                pcm_drop: sym!("snd_pcm_drop"),
                pcm_prepare: sym!("snd_pcm_prepare"),
                pcm_start: sym!("snd_pcm_start"),
                pcm_pause: opt_sym!("snd_pcm_pause"),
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
                mixer,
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

/// Discover an explicit `USB-Audio` (`card >= 1`) soundcard in `/proc/asound/cards`.
pub fn discover_usb_audio_card(cards_text: &str) -> Option<i32> {
    for line in cards_text.lines() {
        let trimmed = line.trim_start();
        let Some((num_part, rest)) = trimmed.split_once('[') else {
            continue;
        };
        let Ok(card) = num_part.trim().parse::<i32>() else {
            continue;
        };
        let Some((id_part, desc_part)) = rest.split_once(']') else {
            continue;
        };
        let id = id_part.trim();
        if card >= 1 && !id.is_empty() && id != "audiocodec" && desc_part.contains("USB-Audio") {
            return Some(card);
        }
    }
    None
}

/// Discover the first external USB DAC ALSA soundcard in `/proc/asound/cards` (`trimpod_usb_card`),
/// preferring explicit `USB-Audio` devices (`card >= 1`) before falling back to non-`audiocodec`.
pub fn discover_usb_dac_card(cards_text: &str) -> Option<i32> {
    if let Some(usb_card) = discover_usb_audio_card(cards_text) {
        return Some(usb_card);
    }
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

/// Resolve the active TrimUI Brick sink, handling BOTH live NextUI `/dev/shm/SharedSettings`
/// hotplug updates AND cold-boot launches where a USB-C DAC (`USB-Audio` card >= 1) is already
/// attached before `audiomon` updated `SharedSettings`.
fn detect_brick_active_sink() -> i32 {
    let shm_sink = read_brick_shared_sink_offset(SHM_SETTINGS_PATH);
    if shm_sink == TRIMPOD_SINK_BT {
        return TRIMPOD_SINK_BT;
    }
    let cards = std::fs::read_to_string("/proc/asound/cards").unwrap_or_default();
    if shm_sink == TRIMPOD_SINK_USB {
        return if discover_usb_dac_card(&cards).is_some() {
            TRIMPOD_SINK_USB
        } else {
            TRIMPOD_SINK_SPEAKER
        };
    }
    let is_brick_hw = std::path::Path::new(SHM_SETTINGS_PATH).exists()
        || std::path::Path::new(SPK_MUTE_PATH).exists();
    if is_brick_hw && discover_usb_audio_card(&cards).is_some() {
        return TRIMPOD_SINK_USB;
    }
    TRIMPOD_SINK_SPEAKER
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

/// Initialize an external USB UAC audio card's (`card >= 1`, `"hw:<card>"`) ALSA `snd_mixer_t`
/// playback switches (unmuted) and digital playback volume controls (`PCM`, `Master`, `Headphone`,
/// `Playback`, etc.) to `0 dB` digital unity:
/// - Clamps at `0 dB` when `max_dB > 0` so positive digital boost above `0 dB` never clips.
/// - Uses `100%` of `raw_min..raw_max` when `max_dB <= 0` or no dB TLV range is reported.
/// - Completely non-fatal: bit-perfect UAC DACs with zero ALSA mixer controls succeed silently.
///
/// Caller must already hold `ALSA_CFG_LOCK`.
fn init_usb_card_mixer_unity_locked(fns: &AlsaFns, card: i32) {
    if card < 1 {
        return;
    }
    let Some(ref mf) = fns.mixer else {
        return;
    };
    let Ok(c_dev) = CString::new(format!("hw:{card}")) else {
        return;
    };
    unsafe {
        let mut mix: *mut SndMixer = std::ptr::null_mut();
        if (mf.mixer_open)(&mut mix, 0) < 0 || mix.is_null() {
            return;
        }
        let attached = (mf.mixer_attach)(mix, c_dev.as_ptr()) >= 0
            && (mf.selem_register)(mix, std::ptr::null_mut(), std::ptr::null_mut()) >= 0
            && (mf.mixer_load)(mix) >= 0;
        if !attached {
            let _ = (mf.mixer_close)(mix);
            return;
        }

        let mut elem = (mf.first_elem)(mix);
        while !elem.is_null() {
            let next = (mf.elem_next)(elem);
            if (mf.selem_is_active)(elem) == 0 {
                elem = next;
                continue;
            }
            let has_vol = (mf.has_playback_volume)(elem) != 0;
            let has_sw = (mf.has_playback_switch)(elem) != 0;
            if !has_vol && !has_sw {
                elem = next;
                continue;
            }
            let name_ptr = (mf.selem_get_name)(elem);
            let name_ok = if name_ptr.is_null() {
                false
            } else {
                should_init_usb_playback_selem(&CStr::from_ptr(name_ptr).to_string_lossy())
            };
            if !name_ok {
                elem = next;
                continue;
            }

            if has_sw {
                let _ = (mf.set_playback_switch_all)(elem, 1);
            }

            if has_vol {
                let mut raw_min: c_long = 0;
                let mut raw_max: c_long = 0;
                let raw_range = ((mf.get_playback_volume_range)(elem, &mut raw_min, &mut raw_max)
                    >= 0
                    && raw_max > raw_min)
                    .then_some((raw_min as i64, raw_max as i64));

                let mut db_min: c_long = 0;
                let mut db_max: c_long = 0;
                let db_range = mf
                    .get_playback_db_range
                    .and_then(|get_db| {
                        (get_db(elem, &mut db_min, &mut db_max) >= 0 && db_max > db_min)
                            .then_some((db_min as i64, db_max as i64))
                    });

                match resolve_usb_selem_unity_target(db_range, raw_range) {
                    Some(UsbUnityVolumeTarget::DbZero) => {
                        let mut db_applied = false;
                        if let Some(set_db) = mf.set_playback_db_all {
                            if set_db(elem, 0, 0) >= 0 || set_db(elem, 0, -1) >= 0 {
                                db_applied = true;
                            }
                        }
                        if !db_applied {
                            if let (Some((dmin, dmax)), Some((rmin, rmax))) = (db_range, raw_range)
                            {
                                let step =
                                    compute_usb_raw_zero_db_fallback(dmin, dmax, rmin, rmax);
                                let _ = (mf.set_playback_volume_all)(elem, step as c_long);
                            } else if let Some((_, rmax)) = raw_range {
                                let _ = (mf.set_playback_volume_all)(elem, rmax as c_long);
                            }
                        }
                    }
                    Some(UsbUnityVolumeTarget::RawMax(rmax)) => {
                        let _ = (mf.set_playback_volume_all)(elem, rmax as c_long);
                    }
                    None => {}
                }
            }

            elem = next;
        }

        let _ = (mf.mixer_close)(mix);
    }
}

struct BrickMixerDriver {
    dv_ctl: *mut SndCtl,
    dv_val: *mut SndCtlElemValue,
    dac_val: *mut SndCtlElemValue,
    dv_open_tried: bool,
    last_sink: i32,
    overwritten: bool,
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
    /// Strictly bypassed when routed to USB-C DAC or Bluetooth!
    fn restore_codec_digital_volume_zero_silent(&mut self, active_sink: i32) {
        if active_sink != TRIMPOD_SINK_SPEAKER {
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
        self.usb_card = -1;
        self.bt_ctl_name = None;
    }

    /// Step 3 of the 5-step handoff (invoked ONLY while old PCM stream is silent and closed):
    /// switches `bg_mode`, updates `hw:audiocodec` mixer (if internal speaker), and returns `(target_sw_l, target_sw_r)`.
    /// Never applies internal `dmix` `bg_trim` attenuation when routed to `TRIMPOD_SINK_USB`.
    fn reconfigure_for_mode_switch(&mut self, target_bg_mode: bool, active_sink: i32) -> (f32, f32) {
        self.bg_mode = target_bg_mode;
        self.overwritten = true;
        if active_sink == TRIMPOD_SINK_USB {
            let (vl, vr) = (self.fg_vol_l_ddb, self.fg_vol_r_ddb);
            return self.apply_volume_compute_sw(vl, vr, active_sink);
        }
        if target_bg_mode {
            self.restore_codec_digital_volume_zero_silent(active_sink);
            self.compute_bg_sw_gains()
        } else {
            let (vl, vr) = (self.fg_vol_l_ddb, self.fg_vol_r_ddb);
            self.apply_volume_compute_sw(vl, vr, active_sink)
        }
    }

    fn apply_current_mode_hw_and_compute_sw(&mut self, active_sink: i32) -> (f32, f32) {
        let (vl, vr) = (self.fg_vol_l_ddb, self.fg_vol_r_ddb);
        self.apply_volume_compute_sw(vl, vr, active_sink)
    }

    fn apply_volume_compute_sw(
        &mut self,
        vol_l_ddb: i32,
        vol_r_ddb: i32,
        active_sink: i32,
    ) -> (f32, f32) {
        let vl = vol_l_ddb.clamp(-600, 0);
        let vr = vol_r_ddb.clamp(-600, 0);
        self.fg_vol_l_ddb = vl;
        self.fg_vol_r_ddb = vr;

        // External USB-C DAC (`TRIMPOD_SINK_USB`):
        // 1. NEVER apply internal `dmix` `bg_trim` attenuation (evaluated BEFORE `self.bg_mode`).
        // 2. Pin external USB UAC ALSA mixer (`hw:<card>`) to `0 dB` digital unity on route entry
        //    or external `msettings.bin` reloads so Linux boot defaults / NextUI never stack
        //    hardware attenuation on top of UIPod's `f32` software gain!
        if active_sink == TRIMPOD_SINK_USB {
            if self.last_sink != active_sink || self.overwritten {
                self.last_sink = active_sink;
                self.overwritten = false;
                self.forget_external_sinks();
                let cards = std::fs::read_to_string("/proc/asound/cards").unwrap_or_default();
                if let Some(card) = discover_usb_dac_card(&cards) {
                    self.usb_card = card;
                    let _cfg_guard = ALSA_CFG_LOCK.lock().unwrap();
                    if let Some(fns) = alsa_fns() {
                        init_usb_card_mixer_unity_locked(fns, card);
                    }
                }
            }
            return compute_route_sw_gains_ddb(true, self.bg_mode, vl, vr, self.bg_vol_ddb);
        }

        if self.bg_mode {
            return self.compute_bg_sw_gains();
        }

        let _cfg_guard = ALSA_CFG_LOCK.lock().unwrap();

        if active_sink != self.last_sink || self.overwritten {
            self.last_sink = active_sink;
            self.overwritten = false;
            self.forget_external_sinks();
            if active_sink == TRIMPOD_SINK_SPEAKER {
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

        if active_sink == TRIMPOD_SINK_SPEAKER {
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
        } else if common != i32::MAX && active_sink == TRIMPOD_SINK_BT {
            if self.apply_bt_attenuation(common) {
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
        format: PcmSampleFormat,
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
    want_vol_l_ddb: Arc<AtomicI32>,
    want_vol_r_ddb: Arc<AtomicI32>,
    vol_req_seq: Arc<AtomicU64>,
    pending_bg_vol_steps: Arc<AtomicI32>,
    ext_mixer_dirty: Arc<AtomicBool>,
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

        let init_sink = detect_brick_active_sink();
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
        let want_vol_l_ddb = Arc::new(AtomicI32::new(-180));
        let want_vol_r_ddb = Arc::new(AtomicI32::new(-180));
        let vol_req_seq = Arc::new(AtomicU64::new(1));
        let pending_bg_vol_steps = Arc::new(AtomicI32::new(0));
        let ext_mixer_dirty = Arc::new(AtomicBool::new(false));

        let bridge_w = Arc::clone(&bridge);
        let run_w = Arc::clone(&running);
        let direct_w = Arc::clone(&want_direct_hw0);
        let bg_w = Arc::clone(&background_mode);
        let susp_w = Arc::clone(&suspended);
        let susp_sync_w = Arc::clone(&suspend_sync);
        let delay_w = Arc::clone(&hw_delay_frames);
        let rate_w = Arc::clone(&active_rate);
        let sink_w = Arc::clone(&active_sink);
        let vol_l_w = Arc::clone(&want_vol_l_ddb);
        let vol_r_w = Arc::clone(&want_vol_r_ddb);
        let vol_seq_w = Arc::clone(&vol_req_seq);
        let bg_steps_w = Arc::clone(&pending_bg_vol_steps);
        let ext_dirty_w = Arc::clone(&ext_mixer_dirty);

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
                    vol_l_w,
                    vol_r_w,
                    vol_seq_w,
                    bg_steps_w,
                    ext_dirty_w,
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
            want_vol_l_ddb,
            want_vol_r_ddb,
            vol_req_seq,
            pending_bg_vol_steps,
            ext_mixer_dirty,
            writer_thread_handle,
            writer_thread: Some(writer_thread),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn sync_atomic_mixer_orders(
        cur_shm_sink: i32,
        in_handoff: bool,
        want_vol_l_ddb: &AtomicI32,
        want_vol_r_ddb: &AtomicI32,
        vol_req_seq: &AtomicU64,
        observed_vol_seq: &mut u64,
        pending_bg_vol_steps: &AtomicI32,
        ext_mixer_dirty: &AtomicBool,
        mixer: &mut BrickMixerDriver,
        gain_ctl: &mut SinkGainController,
    ) {
        let delta_steps = pending_bg_vol_steps.swap(0, Ordering::AcqRel);
        if delta_steps != 0 {
            mixer.bg_vol_ddb = (mixer.bg_vol_ddb + delta_steps * 20).clamp(-480, 0);
            if !in_handoff && mixer.bg_mode && cur_shm_sink != TRIMPOD_SINK_USB {
                let (tl, tr) = mixer.compute_bg_sw_gains();
                gain_ctl.update_target_gain_smooth(tl, tr);
            }
        }

        let live_vol_seq = vol_req_seq.load(Ordering::Acquire);
        if live_vol_seq != *observed_vol_seq {
            *observed_vol_seq = live_vol_seq;
            mixer.fg_vol_l_ddb = want_vol_l_ddb.load(Ordering::Acquire).clamp(-600, 0);
            mixer.fg_vol_r_ddb = want_vol_r_ddb.load(Ordering::Acquire).clamp(-600, 0);
            if !in_handoff {
                let (tl, tr) = mixer.apply_current_mode_hw_and_compute_sw(cur_shm_sink);
                gain_ctl.update_target_gain_smooth(tl, tr);
            }
        }

        if ext_mixer_dirty.swap(false, Ordering::AcqRel) {
            if in_handoff {
                gain_ctl.defer_external_reload();
            } else {
                mixer.overwritten = true;
                let (tl, tr) = mixer.apply_current_mode_hw_and_compute_sw(cur_shm_sink);
                gain_ctl.update_target_gain_smooth(tl, tr);
            }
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
        mixer: &mut BrickMixerDriver,
        gain_ctl: &mut SinkGainController,
        bridge: &SharedEngineBridge,
    ) {
        // Step 2: Clean close of previous ALSA handle while stream amplitude is 0.0
        Self::close_handle(handle);
        *pending_off = 0;
        *pending_rem = 0;

        // Step 3: Reconfigure `hw:audiocodec` mixer ONLY while silent and closed!
        let (target_l, target_r) = mixer.reconfigure_for_mode_switch(target_bg, cur_shm_sink);

        if !target_bg {
            *direct_hw_fallback = false;
            *direct_busy_retries = 0;
        }

        // Step 4: Open new ALSA handle with `current_sw_gain = (0.0, 0.0)` (NEVER `1.0`!)
        let want_open = audiodev_override.is_some()
            || cur_shm_sink == TRIMPOD_SINK_SPEAKER
            || cur_shm_sink == TRIMPOD_SINK_USB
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

        let had_deferred = gain_ctl.take_deferred_external_reload();
        let (eff_l, eff_r) = if had_deferred {
            mixer.overwritten = true;
            mixer.apply_current_mode_hw_and_compute_sw(cur_shm_sink)
        } else {
            (target_l, target_r)
        };
        gain_ctl.set_sample_rate(opened_sr);
        gain_ctl.complete_device_switch_and_begin_fade_in(target_bg, eff_l, eff_r);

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
        want_vol_l_ddb: Arc<AtomicI32>,
        want_vol_r_ddb: Arc<AtomicI32>,
        vol_req_seq: Arc<AtomicU64>,
        pending_bg_vol_steps: Arc<AtomicI32>,
        ext_mixer_dirty: Arc<AtomicBool>,
        on_private_route_lost: Option<Arc<dyn Fn() + Send + Sync>>,
    ) {
        let mut handle = ActiveAlsaHandle::None;
        let mut cur_shm_sink = active_sink.load(Ordering::Acquire);
        let mut mixer = BrickMixerDriver::new();
        let mut gain_ctl = SinkGainController::new(DIRECT_HW_RATE);

        let mut route_poll_at = Instant::now() + Duration::from_millis(ROUTE_POLL_MS);
        let mut retry_at = Instant::now();
        let mut last_active_at = Instant::now();
        let mut direct_hw_fallback = false;
        let mut direct_busy_retries = 0u32;
        let mut route_lost_sent = false;
        let mut dither_rng = 0xA5A5_5A5Au32;
        let mut observed_handoff_seq = 0u64;
        let mut observed_vol_seq = 0u64;
        let mut usb_stall_timeouts = 0u32;

        let mut f32_period = vec![0.0f32; 4096 * 2];
        let mut s16_period = vec![0i16; 4096 * 2];
        let mut pcm_bytes = vec![0u8; 4096 * 8];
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
                usb_stall_timeouts = 0;
                if !matches!(handle, ActiveAlsaHandle::None) {
                    Self::close_handle(&mut handle);
                    pending_off = 0;
                    pending_rem = 0;
                }
                gain_ctl.reset_to_zero_for_suspend();
                let pending_seq = bridge.handoff_req_seq();
                if pending_seq > observed_handoff_seq {
                    observed_handoff_seq = pending_seq;
                    let want_bg = bridge.is_background_mode();
                    background_mode.store(want_bg, Ordering::Release);
                    let (tl, tr) = mixer.reconfigure_for_mode_switch(want_bg, cur_shm_sink);
                    gain_ctl.complete_device_switch_and_begin_fade_in(want_bg, tl, tr);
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
                    mixer.overwritten = true;
                    let (tl, tr) = mixer.apply_current_mode_hw_and_compute_sw(cur_shm_sink);
                    let bg = gain_ctl.bg_mode();
                    gain_ctl.complete_device_switch_and_begin_fade_in(bg, tl, tr);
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
                    gain_ctl.begin_handoff(want_bg, req_seq, is_active && has_pcm, cur_pf);
                } else {
                    // USB DAC / Bluetooth A2DP / override: keep pipe open and slew smoothly
                    let (tl, tr) = mixer.reconfigure_for_mode_switch(want_bg, cur_shm_sink);
                    gain_ctl.set_bg_mode_and_slew(want_bg, tl, tr);
                    bridge.complete_mode_handoff_step4(req_seq);
                }
            }

            if let Some((target_bg, seq)) = gain_ctl.ready_switch_request() {
                Self::restore_idle_speaker_mute(&mut idle_muted_speaker_amp);
                pcm_idle_parked = false;
                pcm_hw_paused = false;
                silent_zero_periods = 0;
                just_woke_from_idle = false;
                usb_stall_timeouts = 0;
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
                    &mut mixer,
                    &mut gain_ctl,
                    &bridge,
                );
            }

            let in_handoff_top = gain_ctl.is_handoff_in_progress() || bridge.is_handoff_mute_gated();
            Self::sync_atomic_mixer_orders(
                cur_shm_sink,
                in_handoff_top,
                &want_vol_l_ddb,
                &want_vol_r_ddb,
                &vol_req_seq,
                &mut observed_vol_seq,
                &pending_bg_vol_steps,
                &ext_mixer_dirty,
                &mut mixer,
                &mut gain_ctl,
            );

            // 2. Poll active Brick route (`/dev/shm/SharedSettings` + `/proc/asound/cards`) every 500 ms
            if now >= route_poll_at {
                route_poll_at = now + Duration::from_millis(ROUTE_POLL_MS);
                let next_sink = detect_brick_active_sink();
                if next_sink != cur_shm_sink {
                    Self::restore_idle_speaker_mute(&mut idle_muted_speaker_amp);
                    pcm_idle_parked = false;
                    pcm_hw_paused = false;
                    silent_zero_periods = 0;
                    just_woke_from_idle = false;
                    usb_stall_timeouts = 0;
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
                    mixer.forget_external_sinks();
                    mixer.overwritten = true;
                    let (tl, tr) = mixer.apply_current_mode_hw_and_compute_sw(cur_shm_sink);
                    let bg = gain_ctl.bg_mode();
                    gain_ctl.complete_device_switch_and_begin_fade_in(bg, tl, tr);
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
                        if !gain_ctl.is_handoff_in_progress() {
                            gain_ctl.begin_handoff(
                                cur_bg,
                                0,
                                is_active && !pcm_idle_parked,
                                period_frames,
                            );
                            immediate_switch = gain_ctl.is_ready_to_switch_device();
                        }
                        if immediate_switch {
                            Self::restore_idle_speaker_mute(&mut idle_muted_speaker_amp);
                            pcm_idle_parked = false;
                            pcm_hw_paused = false;
                            silent_zero_periods = 0;
                            just_woke_from_idle = false;
                            usb_stall_timeouts = 0;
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
                                &mut mixer,
                                &mut gain_ctl,
                                &bridge,
                            );
                            continue;
                        }
                    }
                }
            }

            // 4. Open device if closed and needed:
            //    - Speaker AND external USB-C DAC open immediately and stay warm/running with
            //      continuous zero-fill while idle/paused so pressing `Play` never stalls on open!
            //    - Bluetooth A2DP opens on play and closes after 3s idle.
            if matches!(handle, ActiveAlsaHandle::None) {
                let want_open = audiodev_override.is_some()
                    || cur_shm_sink == TRIMPOD_SINK_SPEAKER
                    || cur_shm_sink == TRIMPOD_SINK_USB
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
                                    route,
                                    rate,
                                    buffer_frames,
                                    ..
                                } => {
                                    bridge.update_hp35_route_is_codec(!matches!(
                                        *route,
                                        AlsaRouteKind::UsbDac(_)
                                    ));
                                    (*rate, *buffer_frames)
                                }
                                ActiveAlsaHandle::BtPipe {
                                    rate,
                                    buffer_frames,
                                    ..
                                } => {
                                    bridge.update_hp35_route_is_codec(false);
                                    (*rate, *buffer_frames)
                                }
                                ActiveAlsaHandle::None => (DIRECT_HW_RATE, 2048),
                            };
                            active_rate.store(sr, Ordering::Release);
                            hw_delay_frames.store(bf as u32, Ordering::Release);
                            gain_ctl.set_sample_rate(sr);
                            let (tl, tr) = gain_ctl.target_gains();
                            gain_ctl.complete_device_switch_and_begin_fade_in(cur_bg, tl, tr);
                            pcm_idle_parked = false;
                            pcm_hw_paused = false;
                            silent_zero_periods = 0;
                            just_woke_from_idle = false;
                            usb_stall_timeouts = 0;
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
            if matches!(handle, ActiveAlsaHandle::BtPipe { .. })
                && !is_active
                && pending_rem == 0
                && now.duration_since(last_active_at) >= Duration::from_millis(PRIVATE_IDLE_CLOSE_MS)
            {
                Self::close_handle(&mut handle);
                continue;
            }

            // 6. Step writer (`BtPipe` vs `Pcm`)
            let in_handoff = gain_ctl.is_handoff_in_progress() || bridge.is_handoff_mute_gated();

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
                            gain_ctl.set_sample_rate(sr);
                            gain_ctl.quantize_f32_to_s16_with_envelope(
                                &f32_period[..pf * 2],
                                &mut s16_period[..pf * 2],
                                &mut dither_rng,
                            );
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
                        if prc <= 0 {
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
                        format,
                        rate,
                        period_frames,
                        buffer_frames,
                    } => {
                        let Some(fns) = alsa_fns() else {
                            break 'step false;
                        };
                        let pcm_ptr = *pcm;
                        let is_internal_codec = !matches!(*route, AlsaRouteKind::UsbDac(_));
                        let fmt = *format;
                        let bpf = fmt.bytes_per_stereo_frame();
                        let sr = *rate;
                        let pf = *period_frames;
                        let bf = *buffer_frames;
                        let idle_drain_periods = (bf / pf.max(1)).max(2);
                        let wait_timeout_ms = if is_internal_codec {
                            WAIT_TIMEOUT_MS
                        } else {
                            USB_WAIT_TIMEOUT_MS
                        };

                        if is_internal_codec && pcm_idle_parked {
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
                                gain_ctl.set_sample_rate(sr);
                                gain_ctl.begin_wake_micro_ramp_ms(4);
                            }
                        }

                        let st0 = unsafe { (fns.pcm_state)(pcm_ptr) };
                        if st0 == SND_PCM_STATE_DISCONNECTED {
                            break 'step false;
                        }
                        if st0 == SND_PCM_STATE_XRUN {
                            if !Self::recover_alsa(fns, pcm_ptr, EPIPE_ERR) {
                                break 'step false;
                            }
                        } else if st0 == SND_PCM_STATE_SUSPENDED
                            && !Self::recover_alsa(fns, pcm_ptr, ESTRPIPE_ERR)
                        {
                            break 'step false;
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
                            unsafe {
                                if (fns.pcm_state)(pcm_ptr) == SND_PCM_STATE_PREPARED {
                                    let _ = (fns.pcm_start)(pcm_ptr);
                                }
                            }
                            let wrc = unsafe { (fns.pcm_wait)(pcm_ptr, wait_timeout_ms) };
                            if wrc == 0 {
                                if !is_internal_codec {
                                    usb_stall_timeouts = usb_stall_timeouts.saturating_add(1);
                                    if usb_stall_timeouts >= 4 {
                                        break 'step false;
                                    }
                                    if usb_stall_timeouts >= 2 {
                                        unsafe {
                                            let _ = (fns.pcm_prepare)(pcm_ptr);
                                        }
                                        pending_off = 0;
                                        pending_rem = 0;
                                    }
                                }
                                break 'step true;
                            } else if wrc < 0 {
                                usb_stall_timeouts = 0;
                                break 'step Self::recover_alsa(fns, pcm_ptr, wrc);
                            }
                            usb_stall_timeouts = 0;
                            space = unsafe { (fns.pcm_avail_update)(pcm_ptr) };
                            if space < 0 {
                                break 'step Self::recover_alsa(fns, pcm_ptr, space as c_int);
                            }
                        }

                        let max_step_writes = if is_internal_codec {
                            (bf / pf.max(1)).clamp(1, 8)
                        } else {
                            2
                        };
                        let mut step_writes = 0usize;
                        let mut ok = true;
                        while running.load(Ordering::Acquire)
                            && step_writes < max_step_writes
                            && ((space as usize) >= pf || (pending_rem > 0 && space > 0))
                        {
                            if pending_rem == 0 {
                                // Re-check lock-free handoff gate & volume before rendering EVERY period!
                                let live_req = bridge.handoff_req_seq();
                                if live_req != observed_handoff_seq
                                    && audiodev_override.is_none()
                                    && cur_shm_sink == TRIMPOD_SINK_SPEAKER
                                {
                                    observed_handoff_seq = live_req;
                                    let want_bg = bridge.is_background_mode();
                                    background_mode.store(want_bg, Ordering::Release);
                                    gain_ctl.begin_handoff(want_bg, live_req, is_active, pf);
                                }
                                let cur_in_handoff =
                                    gain_ctl.is_handoff_in_progress() || bridge.is_handoff_mute_gated();
                                Self::sync_atomic_mixer_orders(
                                    cur_shm_sink,
                                    cur_in_handoff,
                                    &want_vol_l_ddb,
                                    &want_vol_r_ddb,
                                    &vol_req_seq,
                                    &mut observed_vol_seq,
                                    &pending_bg_vol_steps,
                                    &ext_mixer_dirty,
                                    &mut mixer,
                                    &mut gain_ctl,
                                );

                                if gain_ctl.is_ready_to_switch_device() {
                                    break;
                                }
                                let drain_silence = gain_ctl.is_draining_silence();

                                if f32_period.len() < pf * 2 {
                                    f32_period.resize(pf * 2, 0.0);
                                }
                                if pcm_bytes.len() < pf * bpf {
                                    pcm_bytes.resize(pf * bpf, 0);
                                }

                                if drain_silence {
                                    just_woke_from_idle = false;
                                    gain_ctl.set_sample_rate(sr);
                                    gain_ctl.fill_silent_drain_bytes(
                                        &mut pcm_bytes[..pf * bpf],
                                        pf,
                                        fmt,
                                    );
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
                                    gain_ctl.set_sample_rate(sr);
                                    let (_, all_zero) = gain_ctl.pack_f32_to_pcm_bytes_with_envelope(
                                        &f32_period[..pf * 2],
                                        &mut pcm_bytes[..pf * bpf],
                                        fmt,
                                        &mut dither_rng,
                                    );
                                    period_is_all_zero = all_zero;
                                }
                                pending_off = 0;
                                pending_rem = pf;
                            }

                            if !is_internal_codec {
                                let avail_now = unsafe { (fns.pcm_avail_update)(pcm_ptr) };
                                if avail_now >= 0 && (avail_now as usize) < pending_rem.min(pf) {
                                    unsafe {
                                        if (fns.pcm_state)(pcm_ptr) == SND_PCM_STATE_PREPARED {
                                            let _ = (fns.pcm_start)(pcm_ptr);
                                        }
                                    }
                                    let wrc =
                                        unsafe { (fns.pcm_wait)(pcm_ptr, USB_WAIT_TIMEOUT_MS) };
                                    if wrc == 0 {
                                        usb_stall_timeouts = usb_stall_timeouts.saturating_add(1);
                                        if usb_stall_timeouts >= 4 {
                                            ok = false;
                                        }
                                        break;
                                    } else if wrc < 0 {
                                        ok = Self::recover_alsa(fns, pcm_ptr, wrc);
                                        break;
                                    }
                                }
                            }

                            let src_ptr = unsafe {
                                pcm_bytes.as_ptr().add(pending_off * bpf) as *const c_void
                            };
                            let n =
                                unsafe { (fns.pcm_writei)(pcm_ptr, src_ptr, pending_rem as c_ulong) };
                            step_writes += 1;
                            if n > 0 {
                                usb_stall_timeouts = 0;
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
                                if !is_internal_codec && pending_rem == 0 {
                                    unsafe {
                                        if (fns.pcm_state)(pcm_ptr) == SND_PCM_STATE_PREPARED {
                                            let _ = (fns.pcm_start)(pcm_ptr);
                                        }
                                    }
                                }
                                if pending_rem == 0 {
                                    let switch_ready = gain_ctl.is_ready_to_switch_device();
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
                                if !is_internal_codec {
                                    unsafe {
                                        if (fns.pcm_state)(pcm_ptr) == SND_PCM_STATE_PREPARED {
                                            let _ = (fns.pcm_start)(pcm_ptr);
                                        }
                                        let _ = (fns.pcm_wait)(pcm_ptr, USB_WAIT_TIMEOUT_MS);
                                    }
                                }
                                break;
                            }
                            if Self::recover_alsa(fns, pcm_ptr, n as c_int) {
                                pending_off = 0;
                                pending_rem = 0;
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

                            // Only park internal Allwinner speaker codec (`hw:0,0` / `dmix`) when idle.
                            // External USB-C DAC streams MUST remain in `PREPARED`/`RUNNING` continuous
                            // zero-fill mode while paused/idle (zero relay clicks, zero wake hangs)!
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
            if let Some((target_bg, seq)) = gain_ctl.ready_switch_request() {
                Self::restore_idle_speaker_mute(&mut idle_muted_speaker_amp);
                pcm_idle_parked = false;
                pcm_hw_paused = false;
                silent_zero_periods = 0;
                just_woke_from_idle = false;
                usb_stall_timeouts = 0;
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
                    &mut mixer,
                    &mut gain_ctl,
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
                usb_stall_timeouts = 0;

                let private_disconnected = match &handle {
                    ActiveAlsaHandle::BtPipe { .. } => true,
                    ActiveAlsaHandle::Pcm {
                        route: AlsaRouteKind::UsbDac(card),
                        ..
                    } => {
                        let cards =
                            std::fs::read_to_string("/proc/asound/cards").unwrap_or_default();
                        discover_usb_dac_card(&cards) != Some(*card)
                            || detect_brick_active_sink() != TRIMPOD_SINK_USB
                    }
                    _ => false,
                };

                // Invariant 5: Notify private route loss BEFORE closing!
                if private_disconnected && !route_lost_sent {
                    route_lost_sent = true;
                    bridge.pause_immediately_hard();
                    if let Some(ref cb) = on_private_route_lost {
                        cb();
                    }
                }
                Self::close_handle(&mut handle);
                mixer.forget_external_sinks();
                gain_ctl.reset_to_zero_for_suspend();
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
        if err == ENODEV_ERR {
            return false;
        }
        unsafe {
            if err == ESTRPIPE_ERR {
                let mut r = EAGAIN_ERR;
                for _ in 0..5 {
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
                if (fns.pcm_recover)(pcm, err, 1) >= 0 {
                    return true;
                }
                return (fns.pcm_prepare)(pcm) >= 0;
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

        // External USB-C DAC (`UAC1` / `UAC2`) route:
        // Negotiate native hardware formats (`S32_LE`, `S24_3LE`, `S24_LE`, `S16_LE`) on `hw:<card>,0`
        // with `plughw:<card>,0` fallback, adaptive `near` buffer/period sizing, and `start_threshold = period_size`.
        if audiodev_override.is_none() && shm_sink == TRIMPOD_SINK_USB {
            let cards = std::fs::read_to_string("/proc/asound/cards").unwrap_or_default();
            let card = discover_usb_dac_card(&cards)?;
            return Self::open_usb_dac_pcm(fns, card, DIRECT_HW_RATE, want_direct_hw0);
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
                unsafe {
                    if let Some(nb) = fns.pcm_nonblock {
                        let _ = nb(pcm, 1);
                    }
                }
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
                        format: PcmSampleFormat::S16Le,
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

    fn open_usb_dac_pcm(
        fns: &AlsaFns,
        card: i32,
        want_rate: u32,
        want_direct_hw0: bool,
    ) -> Option<ActiveAlsaHandle> {
        let hw_dev = format!("hw:{card},0");
        let plughw_dev = format!("plughw:{card},0");
        let candidates = if want_direct_hw0 {
            [
                (hw_dev.as_str(), true),
                (plughw_dev.as_str(), true),
                (hw_dev.as_str(), false),
            ]
        } else {
            [
                (plughw_dev.as_str(), true),
                (hw_dev.as_str(), true),
                (hw_dev.as_str(), false),
            ]
        };

        for (dev_name, strict_rate) in candidates {
            let _cfg_guard = ALSA_CFG_LOCK.lock().unwrap();
            let Ok(c_name) = CString::new(dev_name) else {
                continue;
            };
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
                continue;
            }
            unsafe {
                if let Some(nb) = fns.pcm_nonblock {
                    let _ = nb(pcm, 1);
                }
            }

            for fmt in PcmSampleFormat::USB_DAC_CANDIDATES {
                if let Some((negotiated_rate, pf, bf)) =
                    Self::configure_usb_pcm_params(fns, pcm, fmt, want_rate, strict_rate)
                {
                    init_usb_card_mixer_unity_locked(fns, card);
                    return Some(ActiveAlsaHandle::Pcm {
                        pcm,
                        route: AlsaRouteKind::UsbDac(card),
                        format: fmt,
                        rate: negotiated_rate,
                        period_frames: pf,
                        buffer_frames: bf,
                    });
                }
            }

            unsafe {
                let _ = (fns.pcm_close)(pcm);
            }
        }
        eprintln!("uipod-audio: failed to negotiate USB-C DAC PCM on card {card}");
        None
    }

    fn configure_usb_pcm_params(
        fns: &AlsaFns,
        pcm: *mut SndPcm,
        fmt: PcmSampleFormat,
        want_rate: u32,
        strict_rate: bool,
    ) -> Option<(u32, usize, usize)> {
        unsafe {
            let mut hw: *mut SndPcmHwParams = std::ptr::null_mut();
            if (fns.hw_malloc)(&mut hw) < 0 || hw.is_null() {
                return None;
            }

            let mut negotiated: Option<(u32, c_ulong, c_ulong)> = None;
            for buffer_first in [true, false] {
                let mut srate = want_rate as c_uint;
                let base_ok = (fns.hw_any)(pcm, hw) >= 0
                    && (fns.hw_set_access)(pcm, hw, SND_PCM_ACCESS_RW_INTERLEAVED) >= 0
                    && (fns.hw_set_format)(pcm, hw, fmt.alsa_format_code()) >= 0
                    && (fns.hw_set_channels)(pcm, hw, 2) >= 0
                    && (fns.hw_set_rate_near)(pcm, hw, &mut srate, std::ptr::null_mut()) >= 0
                    && if strict_rate {
                        srate == (want_rate as c_uint)
                    } else {
                        (32_000..=192_000).contains(&srate)
                    };
                if !base_ok {
                    continue;
                }

                // Target ~21 ms period and ~85 ms total buffer, querying hardware `near` bounds cleanly
                let want_pf = (((srate as u64) * (SHARED_DMIX_PERIOD as u64)) / 48_000).max(256)
                    as c_ulong;
                let mut psize = want_pf;
                let mut bsize = want_pf * (SHARED_DMIX_PERIODS as c_ulong);

                let layout_ok = if buffer_first {
                    (fns.hw_set_buffer_size_near)(pcm, hw, &mut bsize) >= 0 && {
                        let max_p = (bsize / 2).max(64);
                        psize = (bsize / (SHARED_DMIX_PERIODS as c_ulong)).clamp(64, max_p);
                        (fns.hw_set_period_size_near)(pcm, hw, &mut psize, std::ptr::null_mut()) >= 0
                    }
                } else {
                    (fns.hw_set_period_size_near)(pcm, hw, &mut psize, std::ptr::null_mut()) >= 0
                        && {
                            bsize = (psize * (SHARED_DMIX_PERIODS as c_ulong)).max(psize * 2);
                            (fns.hw_set_buffer_size_near)(pcm, hw, &mut bsize) >= 0
                        }
                };

                if layout_ok && psize >= 32 && bsize >= psize * 2 && (fns.hw_params)(pcm, hw) >= 0 {
                    negotiated = Some((srate as u32, psize, bsize));
                    break;
                }
            }
            (fns.hw_free)(hw);

            let (actual_rate, psize, bsize) = negotiated?;

            let mut sw: *mut SndPcmSwParams = std::ptr::null_mut();
            if (fns.sw_malloc)(&mut sw) < 0 || sw.is_null() {
                return None;
            }
            // Start USB isochronous URBs immediately on the first period write (`<= buffer_size / 2`)!
            let start_thresh = psize.max(1).min((bsize / 2).max(1));
            let sw_ok = (fns.sw_current)(pcm, sw) >= 0
                && (fns.sw_set_start_threshold)(pcm, sw, start_thresh) >= 0
                && (fns.sw_set_avail_min)(pcm, sw, psize.max(1)) >= 0
                && (fns.sw_params)(pcm, sw) >= 0
                && (fns.pcm_prepare)(pcm) >= 0;
            (fns.sw_free)(sw);
            if sw_ok {
                Some((actual_rate, psize as usize, bsize as usize))
            } else {
                None
            }
        }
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
        unsafe {
            if let Some(nb) = fns.pcm_nonblock {
                let _ = nb(pcm, 1);
            }
        }
        if let Some((pf, bf)) = Self::configure_pcm_params(fns, pcm, rate, period_frames, periods) {
            Some(ActiveAlsaHandle::Pcm {
                pcm,
                route,
                format: PcmSampleFormat::S16Le,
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
        self.want_vol_l_ddb
            .store(vol_l_ddb.clamp(-600, 0), Ordering::Release);
        self.want_vol_r_ddb
            .store(vol_r_ddb.clamp(-600, 0), Ordering::Release);
        self.vol_req_seq.fetch_add(1, Ordering::AcqRel);
        self.writer_thread_handle.unpark();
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
        if delta_steps != 0 {
            self.pending_bg_vol_steps
                .fetch_add(delta_steps, Ordering::AcqRel);
            self.writer_thread_handle.unpark();
        }
    }

    fn set_direct_dac_hw0(&self, enabled: bool) {
        self.want_direct_hw0.store(enabled, Ordering::Release);
        self.writer_thread_handle.unpark();
    }

    fn set_suspended(&self, suspended: bool) {
        if !suspended {
            self.ext_mixer_dirty.store(true, Ordering::Release);
        }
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
        }
    }

    fn notify_external_mixer_changed(&self) {
        self.ext_mixer_dirty.store(true, Ordering::Release);
        self.writer_thread_handle.unpark();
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
        assert_eq!(discover_usb_audio_card(cards), Some(1));
        let cards_with_dummy_i2s = " 0 [audiocodec     ]: audiocodec - audiocodec\n 1 [snddaudio0     ]: snddaudio0 - snddaudio0\n 2 [KA15           ]: USB-Audio - FiiO KA15\n";
        assert_eq!(discover_usb_audio_card(cards_with_dummy_i2s), Some(2));
        assert_eq!(discover_usb_dac_card(cards_with_dummy_i2s), Some(2));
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
