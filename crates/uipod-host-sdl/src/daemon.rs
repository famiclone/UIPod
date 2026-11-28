//! Fork-Before-Threads POSIX Daemon (`--client` / `--daemon` over `/tmp/uipod.sock`),
//! Step-Flushed Boot Breadcrumb Logger (`$PAK_DIR/uipod_boot.log` / `/tmp/uipod.log`),
//! and Headless Linux `/dev/input/event*` Background Media Chord Poller.
//!
//! CRITICAL SAFETY RULE:
//! `early_main_posix(argc, argv)` executes BEFORE installing Rust panic hooks or touching
//! any Rust `std` heap allocator, `Mutex`, `OnceLock`, `println!`, or thread pool so `fork()`
//! is 100% async-signal / multi-thread clean.

use std::ffi::{c_char, c_int};

/// Default handshake timeout (`connect` + `"ATTACH_UI_ACK\n"`) for `--client` in milliseconds.
pub const DEFAULT_HANDSHAKE_TIMEOUT_MS: u64 = 3_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonCmd {
    None,
    AttachUi,
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeadlessChordAction {
    TogglePlayPause,
    NextTrack,
    PrevTrack,
    AdjustBgTrimDdb(i32),
}

// ============================================================================
// Raw-Syscall Step-Flushed Boot Breadcrumb Logger + POSIX IPC Primitives
// (`linux` + `macos`/unix for host integration tests; excluded on `android`)
// ============================================================================

#[cfg(all(unix, not(target_os = "android")))]
pub mod posix_ipc {
    use std::ffi::{c_char, c_int, c_ulong, c_void};
    use std::mem::size_of;
    use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};

    pub const DEFAULT_SOCK_PATH: &[u8] = b"/tmp/uipod.sock\0";
    pub const DEFAULT_PID_PATH: &[u8] = b"/tmp/uipod.pid\0";
    const FALLBACK_LOG_PATH: &[u8] = b"/tmp/uipod.log\0";
    const DEV_NULL_BYTES: &[u8] = b"/dev/null\0";

    const AF_UNIX: c_int = 1;
    const SOCK_STREAM: c_int = 1;

    const O_RDONLY: c_int = 0;
    const O_WRONLY: c_int = 1;
    const O_RDWR: c_int = 2;

    #[cfg(target_os = "macos")]
    const O_CREAT: c_int = 0x0200;
    #[cfg(not(target_os = "macos"))]
    const O_CREAT: c_int = 0o100;

    #[cfg(target_os = "macos")]
    const O_TRUNC: c_int = 0x0400;
    #[cfg(not(target_os = "macos"))]
    const O_TRUNC: c_int = 0o1000;

    #[cfg(target_os = "macos")]
    const O_APPEND: c_int = 0x0008;
    #[cfg(not(target_os = "macos"))]
    const O_APPEND: c_int = 0o2000;

    #[cfg(target_os = "macos")]
    const O_NONBLOCK: c_int = 0x0004;
    #[cfg(not(target_os = "macos"))]
    const O_NONBLOCK: c_int = 0o4000;

    #[cfg(target_os = "macos")]
    const O_CLOEXEC: c_int = 0x0100_0000;
    #[cfg(not(target_os = "macos"))]
    const O_CLOEXEC: c_int = 0o2000000;

    const F_DUPFD_CLOEXEC: c_int = 1030;
    #[cfg(target_os = "macos")]
    const F_DUPFD_CLOEXEC_PORTABLE: c_int = 67;
    #[cfg(not(target_os = "macos"))]
    const F_DUPFD_CLOEXEC_PORTABLE: c_int = F_DUPFD_CLOEXEC;

    const F_SETFD: c_int = 2;
    const F_GETFL: c_int = 3;
    const F_SETFL: c_int = 4;
    const FD_CLOEXEC: c_int = 1;

    pub const POLLIN: i16 = 0x0001;
    pub const POLLERR: i16 = 0x0008;
    pub const POLLHUP: i16 = 0x0010;
    pub const POLLNVAL: i16 = 0x0020;

    pub const SIGHUP: c_int = 1;
    pub const SIGINT: c_int = 2;
    pub const SIGKILL: c_int = 9;
    pub const SIGPIPE: c_int = 13;
    pub const SIGTERM: c_int = 15;
    pub const SIG_IGN: usize = 1;

    #[cfg(target_os = "macos")]
    const CLOCK_MONOTONIC_ID: c_int = 6;
    #[cfg(not(target_os = "macos"))]
    const CLOCK_MONOTONIC_ID: c_int = 1;

    #[cfg(target_os = "macos")]
    const SC_OPEN_MAX: c_int = 5;
    #[cfg(not(target_os = "macos"))]
    const SC_OPEN_MAX: c_int = 4;

    #[cfg(target_os = "macos")]
    pub const SUN_PATH_CAP: usize = 104;
    #[cfg(not(target_os = "macos"))]
    pub const SUN_PATH_CAP: usize = 108;

    #[cfg(target_os = "macos")]
    #[repr(C)]
    pub struct SockAddrUn {
        pub sun_len: u8,
        pub sun_family: u8,
        pub sun_path: [u8; SUN_PATH_CAP],
    }

    #[cfg(not(target_os = "macos"))]
    #[repr(C)]
    pub struct SockAddrUn {
        pub sun_family: u16,
        pub sun_path: [u8; SUN_PATH_CAP],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct PollFd {
        pub fd: c_int,
        pub events: i16,
        pub revents: i16,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct Timespec {
        pub tv_sec: i64,
        pub tv_nsec: i64,
    }

    extern "C" {
        pub fn socket(domain: c_int, ty: c_int, protocol: c_int) -> c_int;
        pub fn bind(sockfd: c_int, addr: *const SockAddrUn, addrlen: u32) -> c_int;
        pub fn listen(sockfd: c_int, backlog: c_int) -> c_int;
        pub fn accept(sockfd: c_int, addr: *mut c_void, addrlen: *mut u32) -> c_int;
        pub fn connect(sockfd: c_int, addr: *const SockAddrUn, addrlen: u32) -> c_int;
        pub fn fork() -> c_int;
        pub fn _exit(status: c_int) -> !;
        pub fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
        pub fn kill(pid: c_int, sig: c_int) -> c_int;
        pub fn setsid() -> c_int;
        pub fn getpid() -> c_int;
        pub fn open(pathname: *const c_char, flags: c_int, ...) -> c_int;
        pub fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
        pub fn pread(fd: c_int, buf: *mut c_void, count: usize, offset: i64) -> isize;
        pub fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
        pub fn fsync(fd: c_int) -> c_int;
        pub fn close(fd: c_int) -> c_int;
        pub fn dup2(oldfd: c_int, newfd: c_int) -> c_int;
        pub fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
        pub fn unlink(pathname: *const c_char) -> c_int;
        pub fn poll(fds: *mut PollFd, nfds: c_ulong, timeout: c_int) -> c_int;
        pub fn nanosleep(req: *const Timespec, rem: *mut Timespec) -> c_int;
        pub fn clock_gettime(clk_id: c_int, tp: *mut Timespec) -> c_int;
        pub fn signal(signum: c_int, handler: usize) -> usize;
        pub fn getenv(name: *const c_char) -> *const c_char;
        pub fn sysconf(name: c_int) -> std::os::raw::c_long;
    }

    static BOOT_LOG_FD: AtomicI32 = AtomicI32::new(-1);
    static BOOT_T0_MS: AtomicU64 = AtomicU64::new(0);
    static mut CLIENT_GOT_TERM_SIG: c_int = 0;

    extern "C" fn client_sig_handler(_sig: c_int) {
        unsafe {
            core::ptr::write_volatile(&raw mut CLIENT_GOT_TERM_SIG, 1);
        }
    }

    #[inline]
    pub unsafe fn monotonic_ms_raw() -> u64 {
        let mut ts = Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        if clock_gettime(CLOCK_MONOTONIC_ID, &mut ts) == 0 {
            (ts.tv_sec.max(0) as u64)
                .saturating_mul(1000)
                .saturating_add((ts.tv_nsec.max(0) as u64) / 1_000_000)
        } else {
            0
        }
    }

    #[inline]
    pub unsafe fn sleep_ms_raw(ms: u32) {
        let ts = Timespec {
            tv_sec: (ms / 1000) as i64,
            tv_nsec: ((ms % 1000) as i64) * 1_000_000,
        };
        let _ = nanosleep(&ts, core::ptr::null_mut());
    }

    #[inline]
    pub unsafe fn set_cloexec_and_nonblock(fd: c_int, nonblock: bool) {
        if fd < 0 {
            return;
        }
        let _ = fcntl(fd, F_SETFD, FD_CLOEXEC);
        if nonblock {
            let fl = fcntl(fd, F_GETFL, 0);
            if fl >= 0 {
                let _ = fcntl(fd, F_SETFL, fl | O_NONBLOCK);
            }
        }
    }

    /// Formats a `u64` decimal into `dst` without heap allocation, returning bytes written.
    fn fmt_u64_raw(mut val: u64, dst: &mut [u8]) -> usize {
        if dst.is_empty() {
            return 0;
        }
        if val == 0 {
            dst[0] = b'0';
            return 1;
        }
        let mut rev = [0u8; 20];
        let mut n = 0usize;
        while val > 0 && n < rev.len() {
            rev[n] = b'0' + (val % 10) as u8;
            val /= 10;
            n += 1;
        }
        let copy_n = n.min(dst.len());
        for i in 0..copy_n {
            dst[i] = rev[n - 1 - i];
        }
        copy_n
    }

    /// Copies NUL-terminated C string `src` (or `default_nul` if NULL/empty) into `out` with trailing `\0`.
    pub unsafe fn resolve_env_path_raw(
        env_name_nul: &[u8],
        default_nul: &[u8],
        out: &mut [u8; SUN_PATH_CAP],
    ) {
        *out = [0u8; SUN_PATH_CAP];
        let p = getenv(env_name_nul.as_ptr() as *const c_char);
        if !p.is_null() && *p != 0 {
            let mut i = 0usize;
            while i + 1 < SUN_PATH_CAP {
                let c = *p.add(i) as u8;
                if c == 0 {
                    break;
                }
                out[i] = c;
                i += 1;
            }
            out[i] = 0;
            if i > 0 {
                return;
            }
        }
        let n = default_nul.len().min(SUN_PATH_CAP);
        out[..n].copy_from_slice(&default_nul[..n]);
        out[SUN_PATH_CAP - 1] = 0;
    }

    unsafe fn resolve_boot_log_path_raw(out: &mut [u8; 512]) {
        *out = [0u8; 512];
        let explicit = getenv(b"UIPOD_BOOT_LOG\0".as_ptr() as *const c_char);
        if !explicit.is_null() && *explicit != 0 {
            let mut i = 0usize;
            while i + 1 < out.len() {
                let b = *explicit.add(i) as u8;
                if b == 0 {
                    break;
                }
                out[i] = b;
                i += 1;
            }
            out[i] = 0;
            return;
        }

        let pak = getenv(b"PAK_DIR\0".as_ptr() as *const c_char);
        if !pak.is_null() && *pak != 0 {
            let suffix = b"/uipod_boot.log\0";
            let mut i = 0usize;
            while i + suffix.len() < out.len() {
                let b = *pak.add(i) as u8;
                if b == 0 {
                    break;
                }
                out[i] = b;
                i += 1;
            }
            if i > 0 {
                if out[i - 1] == b'/' {
                    i -= 1;
                }
                out[i..i + suffix.len()].copy_from_slice(suffix);
                return;
            }
        }

        out[..FALLBACK_LOG_PATH.len()].copy_from_slice(FALLBACK_LOG_PATH);
    }

    /// Opens `$PAK_DIR/uipod_boot.log` (with fallback `/tmp/uipod.log`) using raw POSIX syscalls.
    pub unsafe fn init_boot_log_raw(truncate: bool, redirect_stdio: bool) -> c_int {
        if BOOT_T0_MS.load(Ordering::Relaxed) == 0 {
            BOOT_T0_MS.store(monotonic_ms_raw().max(1), Ordering::Relaxed);
        }

        let prev = BOOT_LOG_FD.swap(-1, Ordering::AcqRel);
        if prev > 2 {
            let _ = close(prev);
        }

        let flags = O_WRONLY
            | O_CREAT
            | O_CLOEXEC
            | if truncate { O_TRUNC } else { O_APPEND };

        let mut path_buf = [0u8; 512];
        resolve_boot_log_path_raw(&mut path_buf);
        let mut fd = open(path_buf.as_ptr() as *const c_char, flags, 0o644 as c_int);
        if fd < 0 {
            fd = open(
                FALLBACK_LOG_PATH.as_ptr() as *const c_char,
                flags,
                0o644 as c_int,
            );
        }

        if redirect_stdio {
            let devnull = open(DEV_NULL_BYTES.as_ptr() as *const c_char, O_RDONLY | O_CLOEXEC, 0);
            if devnull >= 0 {
                let _ = dup2(devnull, 0);
                if devnull > 2 {
                    let _ = close(devnull);
                }
            }
            if fd >= 0 {
                let _ = dup2(fd, 1);
                let _ = dup2(fd, 2);
            }
        }

        if fd >= 0 && fd <= 2 {
            let duped = fcntl(fd, F_DUPFD_CLOEXEC_PORTABLE, 3 as c_int);
            if duped >= 3 {
                set_cloexec_and_nonblock(duped, false);
                fd = duped;
            }
        } else if fd >= 3 {
            set_cloexec_and_nonblock(fd, false);
        }

        BOOT_LOG_FD.store(fd, Ordering::Release);
        fd
    }

    /// Writes a timestamped boot checkpoint line and immediately `fsync`s it to storage.
    pub fn boot_log_impl(msg: &str) {
        unsafe {
            let mut fd = BOOT_LOG_FD.load(Ordering::Acquire);
            if fd < 0 {
                fd = init_boot_log_raw(false, false);
                if fd < 0 {
                    return;
                }
            }
            let now = monotonic_ms_raw();
            let t0 = BOOT_T0_MS.load(Ordering::Relaxed);
            let rel_ms = if t0 > 0 { now.saturating_sub(t0) } else { 0 };
            let pid = getpid().max(0) as u64;

            let mut line = [0u8; 384];
            let mut p = 0usize;
            let push = |buf: &mut [u8], pos: &mut usize, src: &[u8]| {
                let avail = buf.len().saturating_sub(*pos);
                let n = src.len().min(avail);
                buf[*pos..*pos + n].copy_from_slice(&src[..n]);
                *pos += n;
            };

            push(&mut line, &mut p, b"[+");
            p += fmt_u64_raw(rel_ms, &mut line[p..]);
            push(&mut line, &mut p, b"ms pid=");
            p += fmt_u64_raw(pid, &mut line[p..]);
            push(&mut line, &mut p, b"] ");
            push(&mut line, &mut p, msg.as_bytes());
            if p == 0 || line[p - 1] != b'\n' {
                push(&mut line, &mut p, b"\n");
            }

            let _ = write_all_raw(fd, &line[..p]);
            let _ = fsync(fd);
        }
    }

    /// Closes all inherited file descriptors `>= min_fd` except `keep_a` and `keep_b`
    /// so `nextui.elf` / `launch.sh` subshell pipes, `/dev/fb0`, `/dev/disp`, and ALSA FDs
    /// never leak into the detached daemon process.
    pub unsafe fn close_inherited_fds_except(min_fd: c_int, keep_a: c_int, keep_b: c_int) {
        let raw_max = sysconf(SC_OPEN_MAX);
        let max_fd = if (64..=4096).contains(&raw_max) {
            raw_max as c_int
        } else {
            1024
        };
        let mut fd = min_fd;
        while fd < max_fd {
            if fd != keep_a && fd != keep_b {
                let _ = close(fd);
            }
            fd += 1;
        }
    }

    pub fn make_sock_addr(sock_path_nul: &[u8]) -> SockAddrUn {
        #[cfg(target_os = "macos")]
        let mut addr = SockAddrUn {
            sun_len: size_of::<SockAddrUn>() as u8,
            sun_family: AF_UNIX as u8,
            sun_path: [0u8; SUN_PATH_CAP],
        };
        #[cfg(not(target_os = "macos"))]
        let mut addr = SockAddrUn {
            sun_family: AF_UNIX as u16,
            sun_path: [0u8; SUN_PATH_CAP],
        };
        let nul_pos = sock_path_nul
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(sock_path_nul.len());
        let n = nul_pos.min(SUN_PATH_CAP - 1);
        addr.sun_path[..n].copy_from_slice(&sock_path_nul[..n]);
        addr.sun_path[n] = 0;
        addr
    }

    pub unsafe fn write_all_raw(fd: c_int, bytes: &[u8]) -> bool {
        if fd < 0 {
            return false;
        }
        let mut off = 0usize;
        while off < bytes.len() {
            let nw = write(
                fd,
                bytes.as_ptr().add(off) as *const c_void,
                bytes.len() - off,
            );
            if nw <= 0 {
                return false;
            }
            off += nw as usize;
        }
        true
    }

    pub unsafe fn write_pid_file_for(pid_path_nul: &[u8], pid: c_int) {
        if pid <= 0 {
            return;
        }
        let mut buf = [0u8; 24];
        let len = fmt_u64_raw(pid as u64, &mut buf[..20]);
        buf[len] = b'\n';
        let fd = open(
            pid_path_nul.as_ptr() as *const c_char,
            O_RDWR | O_CREAT | O_TRUNC | O_CLOEXEC,
            0o644 as c_int,
        );
        if fd >= 0 {
            let _ = write_all_raw(fd, &buf[..len + 1]);
            let _ = close(fd);
        }
    }

    pub unsafe fn read_pid_file_raw(pid_path_nul: &[u8]) -> c_int {
        let fd = open(
            pid_path_nul.as_ptr() as *const c_char,
            O_RDONLY | O_CLOEXEC,
            0,
        );
        if fd < 0 {
            return -1;
        }
        let mut buf = [0u8; 32];
        let nr = read(fd, buf.as_mut_ptr() as *mut c_void, buf.len());
        let _ = close(fd);
        if nr <= 0 {
            return -1;
        }
        let mut acc: i64 = 0;
        let mut digits = 0usize;
        for &b in &buf[..nr as usize] {
            if b.is_ascii_digit() {
                acc = acc.saturating_mul(10).saturating_add((b - b'0') as i64);
                digits += 1;
            } else if digits > 0 {
                break;
            }
        }
        if digits > 0 && acc > 1 && acc <= (c_int::MAX as i64) {
            acc as c_int
        } else {
            -1
        }
    }

    #[inline]
    pub unsafe fn is_pid_alive_raw(pid: c_int) -> bool {
        pid > 1 && kill(pid, 0) == 0
    }

    pub unsafe fn unlink_daemon_files_raw(sock_path_nul: &[u8], pid_path_nul: &[u8]) {
        let _ = unlink(sock_path_nul.as_ptr() as *const c_char);
        let _ = unlink(pid_path_nul.as_ptr() as *const c_char);
    }

    pub unsafe fn bind_daemon_socket_at(sock_path_nul: &[u8]) -> c_int {
        let _ = unlink(sock_path_nul.as_ptr() as *const c_char);
        let fd = socket(AF_UNIX, SOCK_STREAM, 0);
        if fd < 0 {
            return -1;
        }
        set_cloexec_and_nonblock(fd, true);
        let addr = make_sock_addr(sock_path_nul);
        if bind(fd, &addr, size_of::<SockAddrUn>() as u32) != 0 || listen(fd, 4) != 0 {
            let _ = close(fd);
            let _ = unlink(sock_path_nul.as_ptr() as *const c_char);
            return -1;
        }
        fd
    }

    pub unsafe fn accept_nonblocking(listen_fd: c_int) -> c_int {
        if listen_fd < 0 {
            return -1;
        }
        let cfd = accept(listen_fd, core::ptr::null_mut(), core::ptr::null_mut());
        if cfd >= 0 {
            set_cloexec_and_nonblock(cfd, true);
        }
        cfd
    }

    pub unsafe fn connect_client_socket_at(sock_path_nul: &[u8]) -> c_int {
        let fd = socket(AF_UNIX, SOCK_STREAM, 0);
        if fd < 0 {
            return -1;
        }
        set_cloexec_and_nonblock(fd, false);
        let addr = make_sock_addr(sock_path_nul);
        if connect(fd, &addr, size_of::<SockAddrUn>() as u32) != 0 {
            let _ = close(fd);
            return -1;
        }
        fd
    }

    /// Sends `"ATTACH_UI\n"`, enforces a strict bounded `handshake_timeout_ms` (`3000 ms`)
    /// waiting for `"ATTACH_UI_ACK\n"` (checking `kill(daemon_pid, 0)` every `50 ms`), and
    /// then waits for `"DETACHED\n"` (`0`) or `"EXITED\n"` (`0`).
    ///
    /// Returns `1` (cleaning up stale `/tmp/uipod.sock` + `/tmp/uipod.pid`) if the daemon
    /// fails GL/SDL init (`"ATTACH_UI_ERR\n"`), crashes/exits early, or times out.
    pub unsafe fn client_handshake_and_session_loop(
        sock_fd: c_int,
        mut daemon_pid: c_int,
        sock_path_nul: &[u8],
        pid_path_nul: &[u8],
        handshake_timeout_ms: u64,
        kill_on_handshake_timeout: bool,
    ) -> c_int {
        let _ = signal(SIGPIPE, SIG_IGN);

        if !write_all_raw(sock_fd, b"ATTACH_UI\n") {
            let _ = close(sock_fd);
            if daemon_pid <= 1 {
                daemon_pid = read_pid_file_raw(pid_path_nul);
            }
            if daemon_pid <= 1 || !is_pid_alive_raw(daemon_pid) {
                unlink_daemon_files_raw(sock_path_nul, pid_path_nul);
            }
            return 1;
        }

        core::ptr::write_volatile(&raw mut CLIENT_GOT_TERM_SIG, 0);
        let handler_ptr = client_sig_handler as *const () as usize;
        let _ = signal(SIGINT, handler_ptr);
        let _ = signal(SIGTERM, handler_ptr);
        let _ = signal(SIGHUP, handler_ptr);

        let deadline_ms = monotonic_ms_raw().saturating_add(handshake_timeout_ms.max(50));
        let mut got_ack = false;
        let mut sent_quit = false;
        let mut line_buf = [0u8; 128];
        let mut line_len = 0usize;

        // ---- Phase 1: Bounded `ATTACH_UI_ACK` Handshake (`<= 3000 ms`, `50 ms` PID check) ----
        while !got_ack {
            if core::ptr::read_volatile(&raw const CLIENT_GOT_TERM_SIG) != 0 {
                let _ = write_all_raw(sock_fd, b"QUIT\n");
                let _ = close(sock_fd);
                return 1;
            }

            if daemon_pid <= 1 {
                daemon_pid = read_pid_file_raw(pid_path_nul);
            }
            if daemon_pid > 1 && !is_pid_alive_raw(daemon_pid) {
                let _ = close(sock_fd);
                unlink_daemon_files_raw(sock_path_nul, pid_path_nul);
                return 1;
            }

            let now_ms = monotonic_ms_raw();
            if now_ms >= deadline_ms {
                break;
            }
            let wait_slice_ms = (deadline_ms - now_ms).min(50) as c_int;

            let mut pfd = PollFd {
                fd: sock_fd,
                events: POLLIN,
                revents: 0,
            };
            let prc = poll(&mut pfd, 1, wait_slice_ms);
            if prc < 0 {
                continue;
            }
            if prc == 0 {
                continue;
            }

            if (pfd.revents & POLLIN) != 0 {
                let mut chunk = [0u8; 64];
                let nr = read(sock_fd, chunk.as_mut_ptr() as *mut c_void, chunk.len());
                if nr <= 0 {
                    let _ = close(sock_fd);
                    unlink_daemon_files_raw(sock_path_nul, pid_path_nul);
                    return 1;
                }
                for &b in &chunk[..nr as usize] {
                    if b == b'\n' {
                        let msg = &line_buf[..line_len];
                        if msg == b"ATTACH_UI_ACK" {
                            got_ack = true;
                        } else if msg == b"ATTACH_UI_ERR" {
                            let _ = close(sock_fd);
                            unlink_daemon_files_raw(sock_path_nul, pid_path_nul);
                            return 1;
                        } else if msg == b"DETACHED" && got_ack {
                            let _ = close(sock_fd);
                            return 0;
                        } else if msg == b"EXITED" {
                            let _ = close(sock_fd);
                            if got_ack {
                                return 0;
                            } else {
                                unlink_daemon_files_raw(sock_path_nul, pid_path_nul);
                                return 1;
                            }
                        }
                        line_len = 0;
                    } else if b != b'\r' && line_len + 1 < line_buf.len() {
                        line_buf[line_len] = b;
                        line_len += 1;
                    }
                }
            }

            if !got_ack && (pfd.revents & (POLLHUP | POLLERR | POLLNVAL)) != 0 {
                let _ = close(sock_fd);
                unlink_daemon_files_raw(sock_path_nul, pid_path_nul);
                return 1;
            }
        }

        if !got_ack {
            boot_log_impl("[ERR] client ATTACH_UI_ACK timeout; cleaning up stale socket");
            let _ = write_all_raw(sock_fd, b"QUIT\n");
            let _ = close(sock_fd);
            if daemon_pid <= 1 {
                daemon_pid = read_pid_file_raw(pid_path_nul);
            }
            if kill_on_handshake_timeout && daemon_pid > 1 {
                let _ = kill(daemon_pid, SIGKILL);
            }
            unlink_daemon_files_raw(sock_path_nul, pid_path_nul);
            return 1;
        }

        // ---- Phase 2: Active Foreground UI Session (after `ATTACH_UI_ACK`) ----
        loop {
            if !sent_quit && core::ptr::read_volatile(&raw const CLIENT_GOT_TERM_SIG) != 0 {
                sent_quit = true;
                let _ = write_all_raw(sock_fd, b"QUIT\n");
            }

            if daemon_pid > 1 && !is_pid_alive_raw(daemon_pid) {
                let _ = close(sock_fd);
                unlink_daemon_files_raw(sock_path_nul, pid_path_nul);
                return if sent_quit { 0 } else { 1 };
            }

            let mut pfd = PollFd {
                fd: sock_fd,
                events: POLLIN,
                revents: 0,
            };
            let prc = poll(&mut pfd, 1, 50);
            if prc < 0 {
                continue;
            }
            if prc == 0 {
                continue;
            }

            if (pfd.revents & POLLIN) != 0 {
                let mut chunk = [0u8; 64];
                let nr = read(sock_fd, chunk.as_mut_ptr() as *mut c_void, chunk.len());
                if nr <= 0 {
                    break;
                }
                for &b in &chunk[..nr as usize] {
                    if b == b'\n' {
                        let msg = &line_buf[..line_len];
                        if msg == b"DETACHED" {
                            let _ = close(sock_fd);
                            return 0;
                        }
                        if msg == b"EXITED" {
                            let _ = close(sock_fd);
                            for _ in 0..20 {
                                if daemon_pid <= 1 || !is_pid_alive_raw(daemon_pid) {
                                    break;
                                }
                                sleep_ms_raw(10);
                            }
                            return 0;
                        }
                        if msg == b"ATTACH_UI_ERR" {
                            let _ = close(sock_fd);
                            return 1;
                        }
                        line_len = 0;
                    } else if b != b'\r' && line_len + 1 < line_buf.len() {
                        line_buf[line_len] = b;
                        line_len += 1;
                    }
                }
            }

            if (pfd.revents & (POLLHUP | POLLERR | POLLNVAL)) != 0 {
                break;
            }
        }

        let _ = close(sock_fd);
        for _ in 0..5 {
            if daemon_pid <= 1 || !is_pid_alive_raw(daemon_pid) {
                break;
            }
            sleep_ms_raw(10);
        }
        if daemon_pid <= 1 || !is_pid_alive_raw(daemon_pid) {
            unlink_daemon_files_raw(sock_path_nul, pid_path_nul);
        }
        if sent_quit { 0 } else { 1 }
    }

    /// Connects `--client` to an existing or newly-started daemon at `sock_path_nul` within
    /// `timeout_ms` (`50 ms` `kill(daemon_pid, 0)` checks) and runs the handshake/wait loop.
    pub unsafe fn connect_and_wait_existing_or_spawned(
        sock_path_nul: &[u8],
        pid_path_nul: &[u8],
        mut daemon_pid: c_int,
        timeout_ms: u64,
        kill_on_timeout: bool,
    ) -> c_int {
        let _ = signal(SIGPIPE, SIG_IGN);
        let start_ms = monotonic_ms_raw();
        let deadline_ms = start_ms.saturating_add(timeout_ms.max(50));
        let mut last_pid_check_ms = 0u64;

        loop {
            let cfd = connect_client_socket_at(sock_path_nul);
            if cfd >= 0 {
                let elapsed = monotonic_ms_raw().saturating_sub(start_ms);
                let rem = timeout_ms.saturating_sub(elapsed).max(50);
                return client_handshake_and_session_loop(
                    cfd,
                    daemon_pid,
                    sock_path_nul,
                    pid_path_nul,
                    rem,
                    kill_on_timeout,
                );
            }

            let now_ms = monotonic_ms_raw();
            if now_ms >= deadline_ms {
                break;
            }

            if now_ms.saturating_sub(last_pid_check_ms) >= 50 {
                last_pid_check_ms = now_ms;
                if daemon_pid <= 1 {
                    daemon_pid = read_pid_file_raw(pid_path_nul);
                }
                if daemon_pid > 1 && !is_pid_alive_raw(daemon_pid) {
                    unlink_daemon_files_raw(sock_path_nul, pid_path_nul);
                    return 1;
                }
            }

            sleep_ms_raw(20);
        }

        if daemon_pid <= 1 {
            daemon_pid = read_pid_file_raw(pid_path_nul);
        }
        if kill_on_timeout && daemon_pid > 1 {
            let _ = kill(daemon_pid, SIGKILL);
        }
        unlink_daemon_files_raw(sock_path_nul, pid_path_nul);
        1
    }
}

// ============================================================================
// Linux Brick POSIX Socket Daemon + Headless `evdev` Chords
// ============================================================================

#[cfg(all(target_os = "linux", not(target_os = "android")))]
mod linux_impl {
    use super::posix_ipc::*;
    use super::*;
    use std::ffi::c_void;
    use std::mem::{size_of, zeroed};

    const HOLD_GPIO_BYTES: &[u8] = b"/sys/class/gpio/gpio243/value\0";
    const O_RDONLY: c_int = 0;
    const O_NONBLOCK: c_int = 0o4000;
    const O_CLOEXEC: c_int = 0o2000000;

    // Linux input event types & codes (`<linux/input-event-codes.h>`)
    const EV_KEY: u16 = 0x01;
    const EV_ABS: u16 = 0x03;

    const KEY_UP: u16 = 103;
    const KEY_DOWN: u16 = 108;
    const KEY_MENU: u16 = 139;
    const KEY_NEXTSONG: u16 = 163;
    const KEY_PLAYPAUSE: u16 = 164;
    const KEY_PREVIOUSSONG: u16 = 165;

    const BTN_X: u16 = 0x133;
    const BTN_Y: u16 = 0x134;
    const BTN_TL2: u16 = 0x138;
    const BTN_TR2: u16 = 0x139;
    const BTN_START: u16 = 0x13b;
    const BTN_MODE: u16 = 0x13c;
    const BTN_DPAD_UP: u16 = 0x220;
    const BTN_DPAD_DOWN: u16 = 0x221;

    const ABS_Z: u16 = 0x02;
    const ABS_RZ: u16 = 0x05;
    const ABS_HAT0Y: u16 = 0x11;

    #[repr(C)]
    struct InputEvent {
        tv_sec: i64,
        tv_usec: i64,
        type_: u16,
        code: u16,
        value: i32,
    }

    static mut EARLY_LISTEN_FD: c_int = -1;
    static mut EARLY_CLIENT_FD: c_int = -1;
    static mut EARLY_START_HEADLESS: bool = false;
    static mut EARLY_SOCK_PATH: [u8; SUN_PATH_CAP] = [0u8; SUN_PATH_CAP];
    static mut EARLY_PID_PATH: [u8; SUN_PATH_CAP] = [0u8; SUN_PATH_CAP];

    #[inline]
    unsafe fn c_streq(a: *const c_char, lit: &[u8]) -> bool {
        if a.is_null() {
            return false;
        }
        let mut i = 0usize;
        while i < lit.len() {
            let ca = *a.add(i) as u8;
            let cb = lit[i];
            if ca != cb {
                return false;
            }
            if ca == 0 {
                return true;
            }
            i += 1;
        }
        false
    }

    pub unsafe fn early_main_posix_impl(argc: c_int, argv: *mut *mut c_char) -> Option<c_int> {
        let _ = signal(SIGPIPE, SIG_IGN);

        let mut mode_client = false;
        let mut mode_daemon = false;
        let mut mode_no_daemon = false;
        let mut mode_smoke = false;

        if argc > 1 && !argv.is_null() {
            let mut i = 1;
            while i < argc {
                let arg = *argv.add(i as usize);
                if c_streq(arg, b"--client\0") {
                    mode_client = true;
                } else if c_streq(arg, b"--daemon\0") {
                    mode_daemon = true;
                } else if c_streq(arg, b"--no-daemon\0") {
                    mode_no_daemon = true;
                } else if c_streq(arg, b"--smoke-audio-pump\0") {
                    mode_smoke = true;
                }
                i += 1;
            }
        }

        if mode_smoke {
            return None;
        }

        let env_no_daemon = {
            let p = getenv(b"UIPOD_NO_DAEMON\0".as_ptr() as *const c_char);
            !p.is_null() && *p as u8 == b'1'
        };
        if mode_no_daemon || env_no_daemon {
            let _ = init_boot_log_raw(true, false);
            boot_log_impl("[01] early_main (--no-daemon)");
            return None;
        }

        let mut sock_path = [0u8; SUN_PATH_CAP];
        let mut pid_path = [0u8; SUN_PATH_CAP];
        resolve_env_path_raw(b"UIPOD_SOCK_PATH\0", DEFAULT_SOCK_PATH, &mut sock_path);
        resolve_env_path_raw(b"UIPOD_PID_PATH\0", DEFAULT_PID_PATH, &mut pid_path);

        if mode_daemon && !mode_client {
            let _ = setsid();
            let _ = signal(SIGHUP, SIG_IGN);
            let log_fd = init_boot_log_raw(true, true);
            let lfd = bind_daemon_socket_at(&sock_path);
            if lfd < 0 {
                boot_log_impl("[ERR] --daemon bind_daemon_socket failed");
                return Some(1);
            }
            close_inherited_fds_except(3, lfd, log_fd);
            write_pid_file_for(&pid_path, getpid());
            EARLY_LISTEN_FD = lfd;
            EARLY_CLIENT_FD = -1;
            EARLY_START_HEADLESS = true;
            EARLY_SOCK_PATH = sock_path;
            EARLY_PID_PATH = pid_path;
            boot_log_impl("[01] early_main (--daemon)");
            return None;
        }

        if !mode_client {
            let _ = init_boot_log_raw(true, false);
            boot_log_impl("[01] early_main (direct)");
            return None;
        }

        // 1. Try attaching to an already-running background daemon (with bounded 3000ms ACK fail-safe!)
        let existing_fd = connect_client_socket_at(&sock_path);
        if existing_fd >= 0 {
            let existing_pid = read_pid_file_raw(&pid_path);
            return Some(client_handshake_and_session_loop(
                existing_fd,
                existing_pid,
                &sock_path,
                &pid_path,
                DEFAULT_HANDSHAKE_TIMEOUT_MS,
                false,
            ));
        }

        // Clean up any stale socket/pid files left by a dead daemon before cold launch
        let old_pid = read_pid_file_raw(&pid_path);
        if old_pid <= 1 || !is_pid_alive_raw(old_pid) {
            unlink_daemon_files_raw(&sock_path, &pid_path);
        }

        // 2. Cold launch: bind listening socket BEFORE fork so `--client` connects with zero race!
        let listen_fd = bind_daemon_socket_at(&sock_path);
        if listen_fd < 0 {
            return Some(1);
        }

        // Double-fork (`--client` -> `mid_pid` -> `setsid()` -> `daemon_pid`) so the daemon is
        // reparented to PID 1 (`init`), never becomes a zombie, and cleanly detaches from NextUI.
        let mid_pid = fork();
        if mid_pid < 0 {
            let _ = close(listen_fd);
            unlink_daemon_files_raw(&sock_path, &pid_path);
            return Some(1);
        }

        if mid_pid == 0 {
            let _ = setsid();
            let _ = signal(SIGHUP, SIG_IGN);
            let daemon_pid = fork();
            if daemon_pid < 0 {
                let _ = close(listen_fd);
                _exit(1);
            }
            if daemon_pid > 0 {
                write_pid_file_for(&pid_path, daemon_pid);
                let _ = close(listen_fd);
                _exit(0);
            }

            // Grandchild (`uipod` persistent daemon process):
            // Redirect stdin -> `/dev/null`, stdout & stderr -> `$PAK_DIR/uipod_boot.log`,
            // and close ALL inherited pipe/device descriptors (`fd >= 3`)!
            let log_fd = init_boot_log_raw(true, true);
            close_inherited_fds_except(3, listen_fd, log_fd);

            EARLY_LISTEN_FD = listen_fd;
            EARLY_CLIENT_FD = -1;
            EARLY_START_HEADLESS = false;
            EARLY_SOCK_PATH = sock_path;
            EARLY_PID_PATH = pid_path;

            boot_log_impl("[01] early_main");

            // Accept the parent `--client`'s initial `ATTACH_UI\n` connection (up to 500ms here;
            // if `--client` connects slightly later, `accept_initial_client_if_needed` catches it).
            let mut pfd = PollFd {
                fd: listen_fd,
                events: POLLIN,
                revents: 0,
            };
            if poll(&mut pfd, 1, 500) > 0 && (pfd.revents & POLLIN) != 0 {
                let cfd = accept_nonblocking(listen_fd);
                if cfd >= 0 {
                    let mut drain = [0u8; 64];
                    let _ = read(cfd, drain.as_mut_ptr() as *mut c_void, drain.len());
                    EARLY_CLIENT_FD = cfd;
                }
            }
            return None;
        }

        // Parent (`--client` foreground waiter kept alive for NextUI `launch.sh`)
        let _ = close(listen_fd);
        let mut status: c_int = 0;
        let _ = waitpid(mid_pid, &mut status, 0);
        if status != 0 {
            unlink_daemon_files_raw(&sock_path, &pid_path);
            return Some(1);
        }

        let daemon_pid = read_pid_file_raw(&pid_path);
        Some(connect_and_wait_existing_or_spawned(
            &sock_path,
            &pid_path,
            daemon_pid,
            DEFAULT_HANDSHAKE_TIMEOUT_MS,
            true,
        ))
    }

    pub struct DaemonController {
        listen_fd: c_int,
        client_fd: c_int,
        start_headless: bool,
        sock_path: [u8; SUN_PATH_CAP],
        pid_path: [u8; SUN_PATH_CAP],
    }

    impl DaemonController {
        pub fn take_from_early_boot() -> Self {
            unsafe {
                let lfd = EARLY_LISTEN_FD;
                let cfd = EARLY_CLIENT_FD;
                let sh = EARLY_START_HEADLESS;
                let sp = EARLY_SOCK_PATH;
                let pp = EARLY_PID_PATH;
                EARLY_LISTEN_FD = -1;
                EARLY_CLIENT_FD = -1;
                EARLY_START_HEADLESS = false;
                Self {
                    listen_fd: lfd,
                    client_fd: cfd,
                    start_headless: sh,
                    sock_path: sp,
                    pid_path: pp,
                }
            }
        }

        #[inline]
        pub fn is_daemon_active(&self) -> bool {
            self.listen_fd >= 0
        }

        #[inline]
        pub fn should_start_headless(&self) -> bool {
            self.start_headless
        }

        /// Ensures a pending cold-boot `--client` connection is accepted before sending `ACK` / `ERR`.
        fn ensure_client_accepted(&mut self, timeout_ms: c_int) {
            if self.listen_fd < 0 || self.client_fd >= 0 {
                return;
            }
            unsafe {
                let mut pfd = PollFd {
                    fd: self.listen_fd,
                    events: POLLIN,
                    revents: 0,
                };
                if poll(&mut pfd, 1, timeout_ms) > 0 && (pfd.revents & POLLIN) != 0 {
                    let cfd = accept_nonblocking(self.listen_fd);
                    if cfd >= 0 {
                        let mut drain = [0u8; 64];
                        let _ = read(cfd, drain.as_mut_ptr() as *mut c_void, drain.len());
                        self.client_fd = cfd;
                    }
                }
            }
        }

        /// Sends `"ATTACH_UI_ACK\n"` to `--client` ONLY after SDL2 Window + GLES context succeed.
        pub fn ack_attach_ui(&mut self) {
            if self.listen_fd < 0 {
                return;
            }
            self.ensure_client_accepted(250);
            if self.client_fd >= 0 {
                unsafe {
                    let _ = write_all_raw(self.client_fd, b"ATTACH_UI_ACK\n");
                }
            }
        }

        /// Notifies `--client` (`"ATTACH_UI_ERR\n"`), closes sockets, and unlinks `/tmp/uipod.sock`
        /// + `/tmp/uipod.pid` when SDL2 Window or GLES context creation fails.
        pub fn fail_attach_ui_and_exit(&mut self) {
            if self.listen_fd >= 0 {
                self.ensure_client_accepted(100);
            }
            unsafe {
                if self.client_fd >= 0 {
                    let _ = write_all_raw(self.client_fd, b"ATTACH_UI_ERR\n");
                    let _ = close(self.client_fd);
                    self.client_fd = -1;
                }
                if self.listen_fd >= 0 {
                    let _ = close(self.listen_fd);
                    self.listen_fd = -1;
                    unlink_daemon_files_raw(&self.sock_path, &self.pid_path);
                }
            }
        }

        pub fn detach_client(&mut self) {
            if self.client_fd >= 0 {
                unsafe {
                    let _ = write_all_raw(self.client_fd, b"DETACHED\n");
                    let _ = close(self.client_fd);
                }
                self.client_fd = -1;
            }
        }

        pub fn poll_ipc(&mut self) -> DaemonCmd {
            if self.listen_fd < 0 {
                return DaemonCmd::None;
            }
            let mut cmd_out = DaemonCmd::None;

            unsafe {
                loop {
                    let cfd = accept_nonblocking(self.listen_fd);
                    if cfd < 0 {
                        break;
                    }
                    if self.client_fd >= 0 {
                        let _ = close(self.client_fd);
                    }
                    self.client_fd = cfd;
                }

                if self.client_fd >= 0 {
                    let mut buf = [0u8; 128];
                    let nr = read(self.client_fd, buf.as_mut_ptr() as *mut c_void, buf.len());
                    if nr > 0 {
                        let text = String::from_utf8_lossy(&buf[..nr as usize]);
                        for line in text.lines() {
                            let trimmed = line.trim();
                            if trimmed == "ATTACH_UI" {
                                cmd_out = DaemonCmd::AttachUi;
                            } else if trimmed == "QUIT" {
                                return DaemonCmd::Quit;
                            } else if trimmed == "PING" {
                                let _ = write_all_raw(self.client_fd, b"PONG\n");
                            }
                        }
                    } else if nr == 0 {
                        let _ = close(self.client_fd);
                        self.client_fd = -1;
                    }
                }
            }

            cmd_out
        }

        pub fn on_exit(&mut self) {
            unsafe {
                if self.client_fd >= 0 {
                    let _ = write_all_raw(self.client_fd, b"EXITED\n");
                    let _ = close(self.client_fd);
                    self.client_fd = -1;
                }
                if self.listen_fd >= 0 {
                    let _ = close(self.listen_fd);
                    self.listen_fd = -1;
                    unlink_daemon_files_raw(&self.sock_path, &self.pid_path);
                }
            }
        }
    }

    // `_IOC(_IOC_READ=2, 'E'=0x45, 0x06, 64)` (`EVIOCGNAME(64)`) & `EVIOCGBIT(EV_KEY=1, 96)`
    const EVIOCGNAME_64: std::os::raw::c_ulong = (2 << 30) | (64 << 16) | (0x45 << 8) | 0x06;
    const EVIOCGBIT_KEY_96: std::os::raw::c_ulong = (2 << 30) | (96 << 16) | (0x45 << 8) | 0x21;

    extern "C" {
        fn ioctl(fd: c_int, request: std::os::raw::c_ulong, ...) -> c_int;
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

    fn is_safe_chord_evdev_fd(fd: c_int) -> bool {
        unsafe {
            let mut name_buf = [0u8; 64];
            let nrc = ioctl(fd, EVIOCGNAME_64, name_buf.as_mut_ptr());
            if nrc > 0 {
                let nul = name_buf
                    .iter()
                    .position(|&b| b == 0)
                    .unwrap_or(name_buf.len());
                let name = &name_buf[..nul];
                // NEVER keep open the PMIC hardware power key (`axp20x-pek` / `axp2202-pek`)!
                if contains_ascii_ci(name, b"axp")
                    || contains_ascii_ci(name, b"pek")
                    || contains_ascii_ci(name, b"power")
                {
                    return false;
                }
            }

            let mut key_bits = [0u8; 96];
            if ioctl(fd, EVIOCGBIT_KEY_96, key_bits.as_mut_ptr()) < 0 {
                return false;
            }
            let has_key = |code: u16| -> bool {
                let byte_idx = (code as usize) / 8;
                let bit_idx = (code as usize) % 8;
                byte_idx < key_bits.len() && (key_bits[byte_idx] & (1u8 << bit_idx)) != 0
            };
            has_key(BTN_MODE) || has_key(KEY_MENU) || has_key(KEY_PLAYPAUSE)
        }
    }

    static HOLD_GPIO_FD: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-2);
    static HOLD_LAST_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static HOLD_CACHED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    pub fn read_brick_hold_locked() -> bool {
        use std::sync::atomic::Ordering;
        unsafe {
            let mut fd = HOLD_GPIO_FD.load(Ordering::Acquire);
            if fd == -1 {
                return false;
            }
            let now_ms = monotonic_ms_raw();
            let last_ms = HOLD_LAST_MS.load(Ordering::Relaxed);
            if fd >= 0 && last_ms != 0 && now_ms.saturating_sub(last_ms) < 500 {
                return HOLD_CACHED.load(Ordering::Relaxed);
            }
            if fd == -2 {
                let opened = open(
                    HOLD_GPIO_BYTES.as_ptr() as *const c_char,
                    O_RDONLY | O_NONBLOCK | O_CLOEXEC,
                );
                if opened < 0 {
                    HOLD_GPIO_FD.store(-1, Ordering::Release);
                    return false;
                }
                HOLD_GPIO_FD.store(opened, Ordering::Release);
                fd = opened;
            }
            HOLD_LAST_MS.store(now_ms.max(1), Ordering::Relaxed);
            let mut b = [0u8; 4];
            let nr = pread(fd, b.as_mut_ptr() as *mut c_void, 1, 0);
            let locked = nr > 0 && b[0] == b'1';
            HOLD_CACHED.store(locked, Ordering::Relaxed);
            locked
        }
    }

    fn is_panel_suspended_sysfs() -> bool {
        if let Ok(bl_pwr_path) = std::env::var("SYSFS_BL_POWER") {
            if let Ok(s) = std::fs::read_to_string(&bl_pwr_path) {
                if s.trim() != "0" && !s.trim().is_empty() {
                    return true;
                }
            }
        }
        false
    }

    pub struct HeadlessChordPoller {
        fds: Vec<(u32, c_int)>,
        rejected_mask: u32,
        last_rescan_ms: u64,
        last_panel_poll_ms: u64,
        cached_panel_suspended: bool,
        menu_held: bool,
        up_held: bool,
        down_held: bool,
        l2_axis_active: bool,
        r2_axis_active: bool,
        hat_y: i32,
        last_vol_repeat_ms: u64,
    }

    impl Default for HeadlessChordPoller {
        fn default() -> Self {
            Self {
                fds: Vec::new(),
                rejected_mask: 0,
                last_rescan_ms: 0,
                last_panel_poll_ms: 0,
                cached_panel_suspended: false,
                menu_held: false,
                up_held: false,
                down_held: false,
                l2_axis_active: false,
                r2_axis_active: false,
                hat_y: 0,
                last_vol_repeat_ms: 0,
            }
        }
    }

    impl HeadlessChordPoller {
        pub fn open_devices(&mut self, now_ms: u64) {
            self.last_rescan_ms = now_ms;
            for idx in 0..16u32 {
                if (self.rejected_mask & (1u32 << idx)) != 0
                    || self.fds.iter().any(|&(i, _)| i == idx)
                {
                    continue;
                }
                let path = format!("/dev/input/event{idx}\0");
                let fd = unsafe {
                    open(
                        path.as_ptr() as *const c_char,
                        O_RDONLY | O_NONBLOCK | O_CLOEXEC,
                    )
                };
                if fd >= 0 {
                    if is_safe_chord_evdev_fd(fd) {
                        self.fds.push((idx, fd));
                    } else {
                        self.rejected_mask |= 1u32 << idx;
                        unsafe {
                            let _ = close(fd);
                        }
                    }
                }
            }
        }

        pub fn close_all(&mut self) {
            for (_, fd) in self.fds.drain(..) {
                unsafe {
                    let _ = close(fd);
                }
            }
            self.rejected_mask = 0;
            self.menu_held = false;
            self.up_held = false;
            self.down_held = false;
            self.l2_axis_active = false;
            self.r2_axis_active = false;
            self.hat_y = 0;
        }

        pub fn poll_actions(&mut self, now_ms: u64) -> Vec<HeadlessChordAction> {
            if self.fds.is_empty() && now_ms.saturating_sub(self.last_rescan_ms) >= 5_000 {
                self.open_devices(now_ms);
            } else if self.last_rescan_ms == 0 {
                self.open_devices(now_ms);
            }

            if self.last_panel_poll_ms == 0
                || now_ms.saturating_sub(self.last_panel_poll_ms) >= 2_500
            {
                self.last_panel_poll_ms = now_ms.max(1);
                self.cached_panel_suspended = is_panel_suspended_sysfs();
            }

            let suppressed = read_brick_hold_locked() || self.cached_panel_suspended;
            let mut actions = Vec::new();
            let mut dead_indices = Vec::new();

            for (slot_idx, &(_, fd)) in self.fds.iter().enumerate() {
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
                            dead_indices.push(slot_idx);
                        }
                        break;
                    }

                    if ev.type_ == EV_KEY {
                        let down = ev.value == 1;
                        let up = ev.value == 0;
                        if !down && !up {
                            continue;
                        }
                        match ev.code {
                            BTN_MODE | KEY_MENU => {
                                self.menu_held = down;
                            }
                            BTN_START | BTN_X | BTN_Y if down && self.menu_held && !suppressed => {
                                actions.push(HeadlessChordAction::TogglePlayPause);
                            }
                            BTN_TR2 if down && self.menu_held && !suppressed => {
                                actions.push(HeadlessChordAction::NextTrack);
                            }
                            BTN_TL2 if down && self.menu_held && !suppressed => {
                                actions.push(HeadlessChordAction::PrevTrack);
                            }
                            BTN_DPAD_UP | KEY_UP => {
                                self.up_held = down;
                                if down && self.menu_held && !suppressed {
                                    self.last_vol_repeat_ms = now_ms;
                                    actions.push(HeadlessChordAction::AdjustBgTrimDdb(20));
                                }
                            }
                            BTN_DPAD_DOWN | KEY_DOWN => {
                                self.down_held = down;
                                if down && self.menu_held && !suppressed {
                                    self.last_vol_repeat_ms = now_ms;
                                    actions.push(HeadlessChordAction::AdjustBgTrimDdb(-20));
                                }
                            }
                            KEY_PLAYPAUSE if down && !suppressed => {
                                actions.push(HeadlessChordAction::TogglePlayPause);
                            }
                            KEY_NEXTSONG if down && !suppressed => {
                                actions.push(HeadlessChordAction::NextTrack);
                            }
                            KEY_PREVIOUSSONG if down && !suppressed => {
                                actions.push(HeadlessChordAction::PrevTrack);
                            }
                            _ => {}
                        }
                    } else if ev.type_ == EV_ABS {
                        match ev.code {
                            ABS_RZ => {
                                let now_on = ev.value > 0;
                                if now_on && !self.r2_axis_active && self.menu_held && !suppressed {
                                    actions.push(HeadlessChordAction::NextTrack);
                                }
                                self.r2_axis_active = now_on;
                            }
                            ABS_Z => {
                                let now_on = ev.value > 0;
                                if now_on && !self.l2_axis_active && self.menu_held && !suppressed {
                                    actions.push(HeadlessChordAction::PrevTrack);
                                }
                                self.l2_axis_active = now_on;
                            }
                            ABS_HAT0Y => {
                                let prev = self.hat_y;
                                self.hat_y = ev.value;
                                if ev.value < 0 && prev >= 0 && self.menu_held && !suppressed {
                                    self.last_vol_repeat_ms = now_ms;
                                    actions.push(HeadlessChordAction::AdjustBgTrimDdb(20));
                                } else if ev.value > 0
                                    && prev <= 0
                                    && self.menu_held
                                    && !suppressed
                                {
                                    self.last_vol_repeat_ms = now_ms;
                                    actions.push(HeadlessChordAction::AdjustBgTrimDdb(-20));
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }

            for idx in dead_indices.into_iter().rev() {
                let (_, fd) = self.fds.remove(idx);
                unsafe {
                    let _ = close(fd);
                }
            }

            if self.menu_held
                && !suppressed
                && now_ms.saturating_sub(self.last_vol_repeat_ms) >= 150
            {
                if self.up_held || self.hat_y < 0 {
                    self.last_vol_repeat_ms = now_ms;
                    actions.push(HeadlessChordAction::AdjustBgTrimDdb(20));
                } else if self.down_held || self.hat_y > 0 {
                    self.last_vol_repeat_ms = now_ms;
                    actions.push(HeadlessChordAction::AdjustBgTrimDdb(-20));
                }
            }

            actions
        }
    }

    impl Drop for HeadlessChordPoller {
        fn drop(&mut self) {
            self.close_all();
        }
    }
}

#[cfg(not(all(target_os = "linux", not(target_os = "android"))))]
mod non_linux_impl {
    use super::*;

    pub unsafe fn early_main_posix_impl(_argc: c_int, _argv: *mut *mut c_char) -> Option<c_int> {
        None
    }

    #[derive(Default)]
    pub struct DaemonController;

    impl DaemonController {
        pub fn take_from_early_boot() -> Self {
            Self
        }
        pub fn is_daemon_active(&self) -> bool {
            false
        }
        pub fn should_start_headless(&self) -> bool {
            false
        }
        pub fn ack_attach_ui(&mut self) {}
        pub fn fail_attach_ui_and_exit(&mut self) {}
        pub fn detach_client(&mut self) {}
        pub fn poll_ipc(&mut self) -> DaemonCmd {
            DaemonCmd::None
        }
        pub fn on_exit(&mut self) {}
    }

    pub fn read_brick_hold_locked() -> bool {
        false
    }

    #[derive(Default)]
    pub struct HeadlessChordPoller;

    impl HeadlessChordPoller {
        pub fn open_devices(&mut self, _now_ms: u64) {}
        pub fn close_all(&mut self) {}
        pub fn poll_actions(&mut self, _now_ms: u64) -> Vec<HeadlessChordAction> {
            Vec::new()
        }
    }
}

#[cfg(all(target_os = "linux", not(target_os = "android")))]
pub use linux_impl::{read_brick_hold_locked, DaemonController, HeadlessChordPoller};
#[cfg(not(all(target_os = "linux", not(target_os = "android"))))]
pub use non_linux_impl::{read_brick_hold_locked, DaemonController, HeadlessChordPoller};

/// Blocks `SIGUSR1` on the calling thread (`pthread_sigmask(SIG_BLOCK, ...)`) BEFORE spawning
/// PowerVR GLES (`libIMGegl.so` / `pvrsrvkm`), SDL2, ALSA, or Rust worker threads so Rockbox's
/// `thread-unix.c` `SIGUSR1` coroutine trampoline can NEVER be delivered to any non-Rockbox thread.
pub fn block_sigusr1_current_thread() {
    #[cfg(target_os = "macos")]
    unsafe {
        const SIG_BLOCK: c_int = 1;
        const SIGUSR1: c_int = 30;
        extern "C" {
            fn pthread_sigmask(how: c_int, set: *const u32, oset: *mut u32) -> c_int;
        }
        let mask: u32 = 1u32 << (SIGUSR1 - 1);
        let _ = pthread_sigmask(SIG_BLOCK, &mask, core::ptr::null_mut());
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    unsafe {
        const SIG_BLOCK: c_int = 0;
        const SIGUSR1: c_int = 10;
        #[repr(C, align(8))]
        struct RawSigSet([u64; 16]);
        extern "C" {
            fn pthread_sigmask(how: c_int, set: *const RawSigSet, oset: *mut RawSigSet) -> c_int;
        }
        let mut mask = RawSigSet([0u64; 16]);
        mask.0[0] = 1u64 << (SIGUSR1 - 1);
        let _ = pthread_sigmask(SIG_BLOCK, &mask, core::ptr::null_mut());
    }
}

/// Returns `true` if `SIGUSR1` is currently blocked in the calling thread's `pthread_sigmask`.
pub fn is_sigusr1_blocked_current_thread() -> bool {
    #[cfg(target_os = "macos")]
    unsafe {
        const SIG_BLOCK: c_int = 1;
        const SIGUSR1: c_int = 30;
        extern "C" {
            fn pthread_sigmask(how: c_int, set: *const u32, oset: *mut u32) -> c_int;
        }
        let mut cur: u32 = 0;
        pthread_sigmask(SIG_BLOCK, core::ptr::null(), &mut cur) == 0
            && (cur & (1u32 << (SIGUSR1 - 1))) != 0
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    unsafe {
        const SIG_BLOCK: c_int = 0;
        const SIGUSR1: c_int = 10;
        #[repr(C, align(8))]
        struct RawSigSet([u64; 16]);
        extern "C" {
            fn pthread_sigmask(how: c_int, set: *const RawSigSet, oset: *mut RawSigSet) -> c_int;
        }
        let mut cur = RawSigSet([0u64; 16]);
        pthread_sigmask(SIG_BLOCK, core::ptr::null(), &mut cur) == 0
            && (cur.0[0] & (1u64 << (SIGUSR1 - 1))) != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Writes and `fsync`s a timestamped boot checkpoint to `$PAK_DIR/uipod_boot.log` (or `/tmp/uipod.log`).
pub fn boot_log(step: &str) {
    #[cfg(all(unix, not(target_os = "android")))]
    {
        posix_ipc::boot_log_impl(step);
    }
    #[cfg(not(all(unix, not(target_os = "android"))))]
    {
        let _ = step;
    }
}

/// Fork-Before-Threads early entry point called as the very first statement of `main(argc, argv)`
/// on Linux. Returns `Some(exit_code)` when `--client` finishes waiting on the daemon, or `None`
/// when this process should proceed into `run_native_app(argc, argv)`.
pub unsafe fn early_main_posix(argc: c_int, argv: *mut *mut c_char) -> Option<c_int> {
    #[cfg(all(target_os = "linux", not(target_os = "android")))]
    unsafe {
        linux_impl::early_main_posix_impl(argc, argv)
    }
    #[cfg(not(all(target_os = "linux", not(target_os = "android"))))]
    unsafe {
        non_linux_impl::early_main_posix_impl(argc, argv)
    }
}

#[cfg(all(test, unix, not(target_os = "android")))]
mod tests {
    use super::posix_ipc::*;
    use std::ffi::c_void;
    use std::path::Path;
    use std::time::Instant;

    fn nul_bytes(s: &str) -> Vec<u8> {
        let mut v = s.as_bytes().to_vec();
        v.push(0);
        v
    }

    #[test]
    fn client_returns_nonzero_promptly_when_socket_refused_or_missing_and_cleans_stale_files() {
        let tag = format!("/tmp/uipod_t_refuse_{}", std::process::id());
        let sock_str = format!("{tag}.sock");
        let pid_str = format!("{tag}.pid");
        let sock_nul = nul_bytes(&sock_str);
        let pid_nul = nul_bytes(&pid_str);

        // Create a bound-then-closed stale socket file + dead PID file
        unsafe {
            let lfd = bind_daemon_socket_at(&sock_nul);
            assert!(lfd >= 0);
            let _ = close(lfd);
            write_pid_file_for(&pid_nul, 999_999);
        }
        assert!(Path::new(&sock_str).exists());

        let t0 = Instant::now();
        let rc = unsafe {
            connect_and_wait_existing_or_spawned(&sock_nul, &pid_nul, 999_999, 600, false)
        };
        let elapsed = t0.elapsed();

        assert_ne!(rc, 0, "--client must return non-zero when daemon is dead");
        assert!(
            elapsed.as_millis() < 1_000,
            "--client returned in {}ms (expected < 1000ms)",
            elapsed.as_millis()
        );
        assert!(
            !Path::new(&sock_str).exists(),
            "stale socket must be unlinked on failure"
        );
        assert!(
            !Path::new(&pid_str).exists(),
            "stale pid file must be unlinked on failure"
        );
    }

    #[test]
    fn client_returns_nonzero_under_3s_when_daemon_exits_early_or_stalls_without_ack() {
        // Subcase A: Forked daemon accepts connection then exits immediately (e.g. GL init crash)
        let tag_a = format!("/tmp/uipod_t_crash_{}", std::process::id());
        let sock_a = format!("{tag_a}.sock");
        let pid_a = format!("{tag_a}.pid");
        let sock_a_nul = nul_bytes(&sock_a);
        let pid_a_nul = nul_bytes(&pid_a);

        let t0 = Instant::now();
        unsafe {
            let lfd = bind_daemon_socket_at(&sock_a_nul);
            assert!(lfd >= 0);
            let child = fork();
            assert!(child >= 0);
            if child == 0 {
                let mut pfd = PollFd {
                    fd: lfd,
                    events: POLLIN,
                    revents: 0,
                };
                if poll(&mut pfd, 1, 500) > 0 {
                    let cfd = accept_nonblocking(lfd);
                    if cfd >= 0 {
                        let _ = close(cfd);
                    }
                }
                let _ = close(lfd);
                _exit(1);
            }
            let _ = close(lfd);
            write_pid_file_for(&pid_a_nul, child);

            let rc = connect_and_wait_existing_or_spawned(&sock_a_nul, &pid_a_nul, child, 2_500, true);
            let mut st = 0;
            let _ = waitpid(child, &mut st, 0);
            assert_ne!(rc, 0, "--client must fail non-zero when daemon exits without ATTACH_UI_ACK");
        }
        assert!(
            t0.elapsed().as_millis() < 2_500,
            "early daemon exit took {}ms",
            t0.elapsed().as_millis()
        );
        assert!(!Path::new(&sock_a).exists());

        // Subcase B: Forked daemon accepts connection and wedges forever without sending ATTACH_UI_ACK
        let tag_b = format!("/tmp/uipod_t_stall_{}", std::process::id());
        let sock_b = format!("{tag_b}.sock");
        let pid_b = format!("{tag_b}.pid");
        let sock_b_nul = nul_bytes(&sock_b);
        let pid_b_nul = nul_bytes(&pid_b);

        let t1 = Instant::now();
        unsafe {
            let lfd = bind_daemon_socket_at(&sock_b_nul);
            assert!(lfd >= 0);
            let child = fork();
            assert!(child >= 0);
            if child == 0 {
                let mut pfd = PollFd {
                    fd: lfd,
                    events: POLLIN,
                    revents: 0,
                };
                let mut _held_cfd = -1;
                if poll(&mut pfd, 1, 500) > 0 {
                    _held_cfd = accept_nonblocking(lfd);
                }
                // Simulate hung GL/driver init for 10 seconds
                sleep_ms_raw(10_000);
                _exit(0);
            }
            let _ = close(lfd);
            write_pid_file_for(&pid_b_nul, child);

            // Use 600ms timeout in unit test (< 3s production 3000ms timeout) to prove bounded bailout
            let rc = connect_and_wait_existing_or_spawned(&sock_b_nul, &pid_b_nul, child, 600, true);
            let mut st = 0;
            let _ = waitpid(child, &mut st, 0);
            assert_ne!(rc, 0, "--client must time out and return non-zero when ATTACH_UI_ACK stalls");
        }
        let stall_ms = t1.elapsed().as_millis();
        assert!(
            (550..2_500).contains(&stall_ms),
            "bounded stall bailout took {stall_ms}ms (expected ~600ms, strictly < 3000ms)"
        );
        assert!(!Path::new(&sock_b).exists());
    }

    #[test]
    fn client_returns_zero_after_valid_attach_ui_ack_and_detach() {
        let tag = format!("/tmp/uipod_t_ok_{}", std::process::id());
        let sock_str = format!("{tag}.sock");
        let pid_str = format!("{tag}.pid");
        let sock_nul = nul_bytes(&sock_str);
        let pid_nul = nul_bytes(&pid_str);

        unsafe {
            let lfd = bind_daemon_socket_at(&sock_nul);
            assert!(lfd >= 0);
            let child = fork();
            assert!(child >= 0);
            if child == 0 {
                let mut pfd = PollFd {
                    fd: lfd,
                    events: POLLIN,
                    revents: 0,
                };
                if poll(&mut pfd, 1, 500) > 0 {
                    let cfd = accept_nonblocking(lfd);
                    if cfd >= 0 {
                        let mut buf = [0u8; 64];
                        let _ = read(cfd, buf.as_mut_ptr() as *mut c_void, buf.len());
                        let _ = write_all_raw(cfd, b"ATTACH_UI_ACK\n");
                        sleep_ms_raw(30);
                        let _ = write_all_raw(cfd, b"DETACHED\n");
                        let _ = close(cfd);
                    }
                }
                let _ = close(lfd);
                _exit(0);
            }
            let _ = close(lfd);
            write_pid_file_for(&pid_nul, child);

            let rc = connect_and_wait_existing_or_spawned(&sock_nul, &pid_nul, child, 2_000, false);
            let mut st = 0;
            let _ = waitpid(child, &mut st, 0);
            unlink_daemon_files_raw(&sock_nul, &pid_nul);
            assert_eq!(rc, 0, "valid ATTACH_UI_ACK -> DETACHED session must exit 0");
        }
    }
}
