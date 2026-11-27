//! Fork-Before-Threads POSIX Daemon (`--client` / `--daemon` over `/tmp/uipod.sock`)
//! and Headless Linux `/dev/input/event*` Background Media Chord Poller.
//!
//! CRITICAL SAFETY RULE:
//! `early_main_posix(argc, argv)` executes BEFORE installing Rust panic hooks or touching
//! any Rust `std` heap allocator, `Mutex`, `OnceLock`, `println!`, or thread pool so `fork()`
//! is 100% async-signal / multi-thread clean.

use std::ffi::{c_char, c_int};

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
// Linux Brick POSIX Socket Daemon + Headless `evdev` Chords
// ============================================================================

#[cfg(all(target_os = "linux", not(target_os = "android")))]
mod linux_impl {
    use super::*;
    use std::ffi::c_void;
    use std::mem::{size_of, zeroed};

    const SOCK_PATH_BYTES: &[u8] = b"/tmp/uipod.sock\0";
    const PID_PATH_BYTES: &[u8] = b"/tmp/uipod.pid\0";
    const DEV_NULL_BYTES: &[u8] = b"/dev/null\0";
    const HOLD_GPIO_BYTES: &[u8] = b"/sys/class/gpio/gpio243/value\0";

    const AF_UNIX: c_int = 1;
    const SOCK_STREAM: c_int = 1;
    const SOCK_NONBLOCK: c_int = 0o4000;
    const SOCK_CLOEXEC: c_int = 0o2000000;

    const O_RDONLY: c_int = 0;
    const O_RDWR: c_int = 2;
    const O_CREAT: c_int = 0o100;
    const O_TRUNC: c_int = 0o1000;
    const O_NONBLOCK: c_int = 0o4000;
    const O_CLOEXEC: c_int = 0o2000000;

    const POLLIN: i16 = 0x0001;
    const POLLHUP: i16 = 0x0010;
    const POLLERR: i16 = 0x0008;

    const SIGINT: c_int = 2;
    const SIGTERM: c_int = 15;
    const SIGHUP: c_int = 1;

    // Linux input event types & codes (`<linux/input-event-codes.h>`)
    const EV_KEY: u16 = 0x01;
    const EV_ABS: u16 = 0x03;

    const KEY_UP: u16 = 103;
    const KEY_DOWN: u16 = 108;
    const KEY_MENU: u16 = 139; // 0x8b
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
    struct SockAddrUn {
        sun_family: u16,
        sun_path: [u8; 108],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct PollFd {
        fd: c_int,
        events: i16,
        revents: i16,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Timespec {
        tv_sec: i64,
        tv_nsec: i64,
    }

    #[repr(C)]
    struct InputEvent {
        tv_sec: i64,
        tv_usec: i64,
        type_: u16,
        code: u16,
        value: i32,
    }

    extern "C" {
        fn socket(domain: c_int, ty: c_int, protocol: c_int) -> c_int;
        fn bind(sockfd: c_int, addr: *const SockAddrUn, addrlen: u32) -> c_int;
        fn listen(sockfd: c_int, backlog: c_int) -> c_int;
        fn accept4(sockfd: c_int, addr: *mut c_void, addrlen: *mut u32, flags: c_int) -> c_int;
        fn connect(sockfd: c_int, addr: *const SockAddrUn, addrlen: u32) -> c_int;
        fn fork() -> c_int;
        fn setsid() -> c_int;
        fn getpid() -> c_int;
        fn open(pathname: *const c_char, flags: c_int, ...) -> c_int;
        fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
        fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
        fn close(fd: c_int) -> c_int;
        fn dup2(oldfd: c_int, newfd: c_int) -> c_int;
        fn unlink(pathname: *const c_char) -> c_int;
        fn poll(fds: *mut PollFd, nfds: c_ulong, timeout: c_int) -> c_int;
        fn nanosleep(req: *const Timespec, rem: *mut Timespec) -> c_int;
        fn signal(signum: c_int, handler: usize) -> usize;
    }

    use std::os::raw::c_ulong;

    static mut EARLY_LISTEN_FD: c_int = -1;
    static mut EARLY_CLIENT_FD: c_int = -1;
    static mut EARLY_START_HEADLESS: bool = false;
    static mut CLIENT_GOT_TERM_SIG: c_int = 0;

    extern "C" fn client_sig_handler(_sig: c_int) {
        unsafe {
            core::ptr::write_volatile(&raw mut CLIENT_GOT_TERM_SIG, 1);
        }
    }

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

    fn make_sock_addr() -> SockAddrUn {
        let mut addr = SockAddrUn {
            sun_family: AF_UNIX as u16,
            sun_path: [0u8; 108],
        };
        let n = SOCK_PATH_BYTES.len().min(addr.sun_path.len());
        addr.sun_path[..n].copy_from_slice(&SOCK_PATH_BYTES[..n]);
        addr
    }

    unsafe fn write_all_raw(fd: c_int, bytes: &[u8]) -> bool {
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

    unsafe fn write_pid_file() {
        let pid = getpid();
        if pid <= 0 {
            return;
        }
        let mut buf = [0u8; 24];
        let mut v = pid as u32;
        let mut digits = [0u8; 16];
        let mut len = 0usize;
        while v > 0 {
            digits[len] = b'0' + (v % 10) as u8;
            v /= 10;
            len += 1;
        }
        for i in 0..len {
            buf[i] = digits[len - 1 - i];
        }
        buf[len] = b'\n';
        let fd = open(
            PID_PATH_BYTES.as_ptr() as *const c_char,
            O_RDWR | O_CREAT | O_TRUNC | O_CLOEXEC,
            0o644 as c_int,
        );
        if fd >= 0 {
            let _ = write_all_raw(fd, &buf[..len + 1]);
            let _ = close(fd);
        }
    }

    unsafe fn bind_daemon_socket() -> c_int {
        let _ = unlink(SOCK_PATH_BYTES.as_ptr() as *const c_char);
        let fd = socket(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0);
        if fd < 0 {
            return -1;
        }
        let addr = make_sock_addr();
        if bind(fd, &addr, size_of::<SockAddrUn>() as u32) != 0 || listen(fd, 4) != 0 {
            let _ = close(fd);
            return -1;
        }
        fd
    }

    unsafe fn connect_client_socket() -> c_int {
        let fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
        if fd < 0 {
            return -1;
        }
        let addr = make_sock_addr();
        if connect(fd, &addr, size_of::<SockAddrUn>() as u32) != 0 {
            let _ = close(fd);
            return -1;
        }
        fd
    }

    unsafe fn sleep_ms_raw(ms: u32) {
        let ts = Timespec {
            tv_sec: (ms / 1000) as i64,
            tv_nsec: ((ms % 1000) as i64) * 1_000_000,
        };
        let _ = nanosleep(&ts, core::ptr::null_mut());
    }

    unsafe fn run_foreground_client_wait(sock_fd: c_int) -> c_int {
        if !write_all_raw(sock_fd, b"ATTACH_UI\n") {
            let _ = close(sock_fd);
            return 1;
        }

        core::ptr::write_volatile(&raw mut CLIENT_GOT_TERM_SIG, 0);
        let handler_ptr = client_sig_handler as *const () as usize;
        let _ = signal(SIGINT, handler_ptr);
        let _ = signal(SIGTERM, handler_ptr);
        let _ = signal(SIGHUP, handler_ptr);

        let mut sent_quit = false;
        let mut line_buf = [0u8; 128];
        let mut line_len = 0usize;

        loop {
            if !sent_quit && core::ptr::read_volatile(&raw const CLIENT_GOT_TERM_SIG) != 0 {
                sent_quit = true;
                let _ = write_all_raw(sock_fd, b"QUIT\n");
            }

            let mut pfd = PollFd {
                fd: sock_fd,
                events: POLLIN,
                revents: 0,
            };
            let prc = poll(&mut pfd, 1, 100);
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
                        if msg == b"DETACHED" || msg == b"EXITED" {
                            let _ = close(sock_fd);
                            return 0;
                        }
                        line_len = 0;
                    } else if b != b'\r' && line_len + 1 < line_buf.len() {
                        line_buf[line_len] = b;
                        line_len += 1;
                    }
                }
            }
            if (pfd.revents & (POLLHUP | POLLERR)) != 0 {
                break;
            }
        }

        let _ = close(sock_fd);
        0
    }

    pub unsafe fn early_main_posix_impl(argc: c_int, argv: *mut *mut c_char) -> Option<c_int> {
        let mut mode_client = false;
        let mut mode_daemon = false;

        if argc > 1 && !argv.is_null() {
            let mut i = 1;
            while i < argc {
                let arg = *argv.add(i as usize);
                if c_streq(arg, b"--client\0") {
                    mode_client = true;
                } else if c_streq(arg, b"--daemon\0") {
                    mode_daemon = true;
                }
                i += 1;
            }
        }

        if mode_daemon && !mode_client {
            let lfd = bind_daemon_socket();
            if lfd >= 0 {
                write_pid_file();
                EARLY_LISTEN_FD = lfd;
                EARLY_START_HEADLESS = true;
            }
            return None;
        }

        if !mode_client {
            return None;
        }

        // 1. Try attaching to an already-running background daemon
        let existing_fd = connect_client_socket();
        if existing_fd >= 0 {
            return Some(run_foreground_client_wait(existing_fd));
        }

        // 2. Cold launch: bind listening socket BEFORE fork so the parent client can connect
        //    immediately with zero race conditions!
        let listen_fd = bind_daemon_socket();
        if listen_fd < 0 {
            // Fallback: run directly in-process without daemon socket
            return None;
        }

        let pid = fork();
        if pid < 0 {
            let _ = close(listen_fd);
            return None;
        }

        if pid > 0 {
            // Parent (`--client` foreground waiter kept alive for NextUI `launch.sh`)
            let _ = close(listen_fd);
            for _ in 0..40 {
                let cfd = connect_client_socket();
                if cfd >= 0 {
                    return Some(run_foreground_client_wait(cfd));
                }
                sleep_ms_raw(15);
            }
            return Some(1);
        }

        // Child (`uipod` persistent daemon process): detach session & stdio before threads start!
        let _ = setsid();
        write_pid_file();
        let devnull = open(DEV_NULL_BYTES.as_ptr() as *const c_char, O_RDWR, 0);
        if devnull >= 0 {
            let _ = dup2(devnull, 0);
            let _ = dup2(devnull, 1);
            if devnull > 2 {
                let _ = close(devnull);
            }
        }

        EARLY_LISTEN_FD = listen_fd;
        EARLY_START_HEADLESS = false;

        // Accept the parent `--client`'s initial `ATTACH_UI\n` connection (up to 500ms)
        let mut pfd = PollFd {
            fd: listen_fd,
            events: POLLIN,
            revents: 0,
        };
        if poll(&mut pfd, 1, 500) > 0 && (pfd.revents & POLLIN) != 0 {
            let cfd = accept4(
                listen_fd,
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                SOCK_NONBLOCK | SOCK_CLOEXEC,
            );
            if cfd >= 0 {
                // Drain initial `"ATTACH_UI\n"` line if already arrived
                let mut drain = [0u8; 64];
                let _ = read(cfd, drain.as_mut_ptr() as *mut c_void, drain.len());
                EARLY_CLIENT_FD = cfd;
            }
        }

        None
    }

    pub struct DaemonController {
        listen_fd: c_int,
        client_fd: c_int,
        start_headless: bool,
    }

    impl DaemonController {
        pub fn take_from_early_boot() -> Self {
            unsafe {
                let lfd = EARLY_LISTEN_FD;
                let cfd = EARLY_CLIENT_FD;
                let sh = EARLY_START_HEADLESS;
                EARLY_LISTEN_FD = -1;
                EARLY_CLIENT_FD = -1;
                EARLY_START_HEADLESS = false;
                Self {
                    listen_fd: lfd,
                    client_fd: cfd,
                    start_headless: sh,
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
                    let cfd = accept4(
                        self.listen_fd,
                        core::ptr::null_mut(),
                        core::ptr::null_mut(),
                        SOCK_NONBLOCK | SOCK_CLOEXEC,
                    );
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
                    let _ = unlink(SOCK_PATH_BYTES.as_ptr() as *const c_char);
                    let _ = unlink(PID_PATH_BYTES.as_ptr() as *const c_char);
                }
            }
        }
    }

    pub fn read_brick_hold_locked() -> bool {
        unsafe {
            let fd = open(
                HOLD_GPIO_BYTES.as_ptr() as *const c_char,
                O_RDONLY | O_NONBLOCK | O_CLOEXEC,
            );
            if fd < 0 {
                return false;
            }
            let mut b = [0u8; 4];
            let nr = read(fd, b.as_mut_ptr() as *mut c_void, b.len());
            let _ = close(fd);
            nr > 0 && b[0] == b'1'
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
        last_rescan_ms: u64,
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
                last_rescan_ms: 0,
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
                if self.fds.iter().any(|&(i, _)| i == idx) {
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
                    self.fds.push((idx, fd));
                }
            }
        }

        pub fn close_all(&mut self) {
            for (_, fd) in self.fds.drain(..) {
                unsafe {
                    let _ = close(fd);
                }
            }
            self.menu_held = false;
            self.up_held = false;
            self.down_held = false;
            self.l2_axis_active = false;
            self.r2_axis_active = false;
            self.hat_y = 0;
        }

        pub fn poll_actions(&mut self, now_ms: u64) -> Vec<HeadlessChordAction> {
            if self.fds.is_empty() || now_ms.saturating_sub(self.last_rescan_ms) >= 3_000 {
                self.open_devices(now_ms);
            }

            let suppressed = read_brick_hold_locked() || is_panel_suspended_sysfs();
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
pub use linux_impl::{DaemonController, HeadlessChordPoller, read_brick_hold_locked};
#[cfg(not(all(target_os = "linux", not(target_os = "android"))))]
pub use non_linux_impl::{DaemonController, HeadlessChordPoller, read_brick_hold_locked};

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
