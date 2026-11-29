#![allow(clippy::missing_safety_doc)]

pub use uipod_audio as audio;
pub use uipod_codecs as codecs;
pub use uipod_core as shared_core;
pub use uipod_dj as dj;
pub use uipod_host_sdl as host_sdl;
pub use uipod_jellyfin as jellyfin;
pub use uipod_lastfm as lastfm;
pub use uipod_library as library;
pub use uipod_listenbrainz as listenbrainz;
pub use uipod_navidrome as navidrome;
pub use uipod_net as net;
pub use uipod_nsf as nsf;
pub use uipod_plugins as plugins;
pub use uipod_track_intel as track_intel;
pub use uipod_ui as ui;

pub mod library_ffi;
pub use library_ffi::*;

#[cfg_attr(
    any(test, not(any(target_os = "linux", target_os = "android"))),
    allow(unused_imports)
)]
use std::os::raw::{c_char, c_int, c_uchar, c_void};

#[cfg(all(not(test), any(target_os = "linux", target_os = "android")))]
fn install_uipod_panic_hook() {
    let main_tid = std::thread::current().id();
    std::panic::set_hook(Box::new(move |info| {
        let is_main = std::thread::current().id() == main_tid;
        let msg = if let Some(s) = info.payload().downcast_ref::<&str>() {
            *s
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.as_str()
        } else {
            "unknown panic payload"
        };
        if let Some(loc) = info.location() {
            let formatted = format!(
                "[PANIC] {}:{}:{}: {}",
                loc.file(),
                loc.line(),
                loc.column(),
                msg
            );
            uipod_host_sdl::daemon::boot_log(&formatted);
            eprintln!("{formatted}");
        } else {
            let formatted = format!("[PANIC] {msg}");
            uipod_host_sdl::daemon::boot_log(&formatted);
            eprintln!("{formatted}");
        }

        // If the main UI/daemon thread itself panics, unlink `/tmp/uipod.sock` + `/tmp/uipod.pid`
        // and terminate via `_exit(1)` immediately so NextUI regains control instead of wedging!
        if is_main {
            #[cfg(all(unix, not(target_os = "android")))]
            unsafe {
                use uipod_host_sdl::daemon::posix_ipc::{
                    _exit, resolve_env_path_raw, unlink_daemon_files_raw, DEFAULT_PID_PATH,
                    DEFAULT_SOCK_PATH, SUN_PATH_CAP,
                };
                let mut sock_p = [0u8; SUN_PATH_CAP];
                let mut pid_p = [0u8; SUN_PATH_CAP];
                resolve_env_path_raw(b"UIPOD_SOCK_PATH\0", DEFAULT_SOCK_PATH, &mut sock_p);
                resolve_env_path_raw(b"UIPOD_PID_PATH\0", DEFAULT_PID_PATH, &mut pid_p);
                unlink_daemon_files_raw(&sock_p, &pid_p);
                unlink_daemon_files_raw(DEFAULT_SOCK_PATH, DEFAULT_PID_PATH);
                _exit(1);
            }
            #[cfg(target_os = "android")]
            {
                std::process::abort();
            }
        }
    }));
}

#[cfg(all(not(test), target_os = "linux", not(target_os = "android")))]
#[no_mangle]
pub unsafe extern "C" fn main(argc: c_int, argv: *mut *mut c_char) -> c_int {
    // Fork-Before-Threads Rule: `early_main_posix` performs `fork()` + `setsid()`
    // for `--client` / `--daemon` using raw POSIX syscalls and MUST execute before
    // installing panic hooks or touching any Rust std globals, mutexes, or thread pools.
    if let Some(early_rc) = unsafe { uipod_host_sdl::daemon::early_main_posix(argc, argv) } {
        return early_rc;
    }
    install_uipod_panic_hook();
    unsafe { uipod_host_sdl::run_native_app(argc, argv) }
}

#[cfg(all(not(test), target_os = "android"))]
#[no_mangle]
pub unsafe extern "C" fn SDL_main(argc: c_int, argv: *mut *mut c_char) -> c_int {
    install_uipod_panic_hook();
    unsafe { uipod_host_sdl::run_native_app(argc, argv) }
}

#[cfg(target_os = "android")]
#[no_mangle]
pub unsafe extern "C" fn Java_dev_famiclone_uipod_UIPodActivity_nativeOnAndroidVolumeChanged(
    _env: *mut c_void,
    _cls: *mut c_void,
    cur: i32,
    min_v: i32,
    max_v: i32,
    is_fixed: c_uchar,
) {
    uipod_audio::sink::handle_android_system_volume_changed(cur, min_v, max_v, is_fixed != 0);
}
