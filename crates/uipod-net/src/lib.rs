//! Pure-Rust HTTP/HTTPS client pool, streaming file downloader, coroutine-safe execution,
//! and loopback stream proxy for UIPod.
//!
//! Native networking (`ureq` + `rustls` with `ring` + `webpki-roots`) is gated behind
//! `#[cfg(not(target_arch = "wasm32"))]` so WebAssembly builds stay 100% clean and lightweight.

use std::fmt;

#[cfg(not(target_arch = "wasm32"))]
pub mod dns;
#[cfg(not(target_arch = "wasm32"))]
pub mod proxy;
#[cfg(not(target_arch = "wasm32"))]
pub mod tls;

/// Default maximum in-memory response body size (`32 MiB`) for non-streaming requests.
pub const MAX_IN_MEMORY_BODY_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct NetResponse {
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetError {
    Offline(String),
    Timeout(String),
    Cancelled,
    Tls(String),
    Dns(String),
    Connect(String),
    HttpStatus(u16, String),
    Io(String),
    InvalidRequest(String),
}

impl NetError {
    pub fn is_offline(&self) -> bool {
        matches!(self, Self::Offline(_))
    }

    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
    }
}

impl fmt::Display for NetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Offline(m)
            | Self::Timeout(m)
            | Self::Tls(m)
            | Self::Dns(m)
            | Self::Connect(m)
            | Self::Io(m)
            | Self::InvalidRequest(m) => f.write_str(m),
            Self::Cancelled => f.write_str("Cancelled"),
            Self::HttpStatus(_, m) => f.write_str(m),
        }
    }
}

impl std::error::Error for NetError {}

/// Parse `"Header-Name: Value\r\nAnother: Value\r\n"` into `(name, value)` pairs.
pub fn parse_raw_headers(extra_headers: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for raw_line in extra_headers.lines() {
        let line = raw_line.trim_end_matches('\r').trim();
        if line.is_empty() {
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            let val = v.trim();
            if !key.is_empty() {
                out.push((key.to_string(), val.to_string()));
            }
        }
    }
    out
}

/// Format `(is_https, host, port, path_and_query)` into a canonical HTTP/HTTPS URL.
pub fn build_url(is_https: bool, host: &str, port: u16, path_and_query: &str) -> String {
    let scheme = if is_https { "https" } else { "http" };
    let default_port = if is_https { 443 } else { 80 };
    let formatted_host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    let pq_sep = if path_and_query.starts_with('/') {
        ""
    } else {
        "/"
    };
    if port == 0 || port == default_port {
        format!("{scheme}://{formatted_host}{pq_sep}{path_and_query}")
    } else {
        format!("{scheme}://{formatted_host}:{port}{pq_sep}{path_and_query}")
    }
}

// ============================================================================
// Native Networking Implementation (`not(target_arch = "wasm32")`)
// ============================================================================

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use super::*;
    use std::fs::{self, File};
    use std::io::{BufWriter, Read, Write};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{mpsc, Arc, Mutex, OnceLock};
    use std::thread::{self, ThreadId};
    use std::time::Duration;

    use ureq::config::RedirectAuthHeaders;
    use ureq::unversioned::transport::{Connector, TcpConnector};
    use ureq::Agent;

    use crate::dns::UipodResolver;
    use crate::tls::UipodTlsConnector;

    struct CoroutineHostHook {
        thread_id: ThreadId,
        yield_fn: Option<unsafe extern "C" fn()>,
    }

    static COROUTINE_HOST: OnceLock<Mutex<Option<CoroutineHostHook>>> = OnceLock::new();
    static STRICT_AGENT: OnceLock<Agent> = OnceLock::new();
    static SELF_SIGNED_AGENT: OnceLock<Agent> = OnceLock::new();
    static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

    fn coroutine_slot() -> &'static Mutex<Option<CoroutineHostHook>> {
        COROUTINE_HOST.get_or_init(|| Mutex::new(None))
    }

    /// Register the single OS `pthread` hosting Rockbox's cooperative `SIGUSR1` coroutines
    /// (`main`, `audio`, `codec_thread`) and its `yield()` function pointer.
    ///
    /// Any synchronous HTTP call originating on this `ThreadId` will automatically offload
    /// blocking socket/TLS I/O onto a worker `std::thread` while polling every `~5 ms` and
    /// invoking `yield_fn()` on the coroutine thread so audio playback never starves.
    pub fn register_coroutine_yield(yield_fn: Option<unsafe extern "C" fn()>) {
        let mut guard = coroutine_slot().lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(CoroutineHostHook {
            thread_id: thread::current().id(),
            yield_fn,
        });
    }

    pub fn is_coroutine_host_thread() -> bool {
        let cur = thread::current().id();
        coroutine_slot()
            .lock()
            .unwrap()
            .as_ref()
            .map(|h| h.thread_id == cur)
            .unwrap_or(false)
    }

    fn coroutine_yield_fn_if_current() -> Option<Option<unsafe extern "C" fn()>> {
        let cur = thread::current().id();
        let guard = coroutine_slot().lock().unwrap_or_else(|e| e.into_inner());
        guard
            .as_ref()
            .filter(|h| h.thread_id == cur)
            .map(|h| h.yield_fn)
    }

    fn build_agent(allow_self_signed: bool) -> Agent {
        let config = Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(5)
            .redirect_auth_headers(RedirectAuthHeaders::SameHost)
            .no_delay(true)
            .user_agent("UIPod/1.0")
            .accept_encoding("identity")
            .max_idle_connections(16)
            .max_idle_connections_per_host(6)
            .max_idle_age(Duration::from_secs(60))
            .timeout_connect(Some(Duration::from_millis(4_000)))
            .timeout_resolve(Some(Duration::from_millis(2_500)))
            .timeout_send_request(Some(Duration::from_millis(8_000)))
            .timeout_send_body(Some(Duration::from_millis(15_000)))
            .timeout_recv_response(Some(Duration::from_millis(12_000)))
            .timeout_per_read(Some(Duration::from_millis(12_000)))
            .timeout_per_write(Some(Duration::from_millis(12_000)))
            .timeout_global(None)
            .timeout_recv_body(None)
            .build();

        let connector = ()
            .chain(TcpConnector::default())
            .chain(UipodTlsConnector::new(allow_self_signed));

        Agent::with_parts(config, connector, UipodResolver)
    }

    pub fn agent_for(allow_self_signed: bool) -> &'static Agent {
        if allow_self_signed {
            SELF_SIGNED_AGENT.get_or_init(|| build_agent(true))
        } else {
            STRICT_AGENT.get_or_init(|| build_agent(false))
        }
    }

    fn map_ureq_error(err: ureq::Error, host: &str) -> NetError {
        match err {
            ureq::Error::HostNotFound => NetError::Dns(format!("DNS lookup failed: {host}")),
            ureq::Error::Timeout(_) => NetError::Timeout("Network timeout".to_string()),
            ureq::Error::Tls(msg) => NetError::Tls(msg.to_string()),
            ureq::Error::ConnectionFailed => {
                NetError::Connect(format!("Cannot connect to {host}"))
            }
            ureq::Error::TooManyRedirects => {
                NetError::InvalidRequest("Too many redirects".to_string())
            }
            ureq::Error::BadUri(msg) => NetError::InvalidRequest(format!("Bad URL: {msg}")),
            ureq::Error::Io(io_err) => {
                if io_err.kind() == std::io::ErrorKind::NetworkUnreachable
                    || io_err.to_string().contains("No Wi-Fi")
                {
                    NetError::Offline("No Wi-Fi connection".to_string())
                } else if matches!(
                    io_err.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                ) {
                    NetError::Timeout("Network timeout".to_string())
                } else {
                    NetError::Connect(format!("Connection error ({host}): {io_err}"))
                }
            }
            other => NetError::Connect(other.to_string()),
        }
    }

    fn extract_host_for_err(url: &str) -> String {
        let after_scheme = url
            .split_once("://")
            .map(|(_, r)| r)
            .unwrap_or(url);
        let authority = after_scheme.split('/').next().unwrap_or(after_scheme);
        if let Some(bracketed) = authority.strip_prefix('[') {
            if let Some((v6, _)) = bracketed.split_once(']') {
                return v6.to_string();
            }
        }
        authority.split(':').next().unwrap_or(authority).to_string()
    }

    /// Execute a `'static` blocking closure directly on real `std::thread`s, OR offload onto a
    /// worker `std::thread` when called from Rockbox's cooperative coroutine `pthread`, polling
    /// every `6 ms` and invoking `yield_fn` + `should_cancel` on the coroutine thread.
    pub fn run_coroutine_safe_with_progress<T, F>(
        on_progress: Option<&(dyn Fn(u64, Option<u64>) + Sync)>,
        should_cancel: Option<&(dyn Fn() -> bool + Sync)>,
        worker_fn: F,
    ) -> Result<T, NetError>
    where
        T: Send + 'static,
        F: FnOnce(&AtomicBool, &(dyn Fn(u64, Option<u64>) + Sync)) -> Result<T, NetError>
            + Send
            + 'static,
    {
        let Some(maybe_yield_fn) = coroutine_yield_fn_if_current() else {
            // Fast path: already on a real OS worker thread (prefetch, scrobbler, downloads, tests).
            let cancel_flag = AtomicBool::new(false);
            let direct_progress = |dl: u64, total: Option<u64>| {
                if let Some(p) = on_progress {
                    p(dl, total);
                }
                if let Some(c) = should_cancel {
                    if c() {
                        cancel_flag.store(true, Ordering::Release);
                    }
                }
            };
            if let Some(c) = should_cancel {
                if c() {
                    return Err(NetError::Cancelled);
                }
            }
            let check_wrapper_cancel = CancelProbe {
                flag: &cancel_flag,
                cb: should_cancel,
            };
            return worker_fn(check_wrapper_cancel.flag_after_probe(), &direct_progress);
        };

        // Coroutine path: never block the Rockbox coroutine host pthread in socket I/O!
        if let Some(c) = should_cancel {
            if c() {
                return Err(NetError::Cancelled);
            }
        }

        let cancelled = Arc::new(AtomicBool::new(false));
        let prog_downloaded = Arc::new(AtomicU64::new(0));
        // 0 = unknown Content-Length; N > 0 = Some(N - 1)
        let prog_total_plus_one = Arc::new(AtomicU64::new(0));
        let prog_dirty = Arc::new(AtomicBool::new(false));

        let cancelled_w = Arc::clone(&cancelled);
        let dl_w = Arc::clone(&prog_downloaded);
        let tot_w = Arc::clone(&prog_total_plus_one);
        let dirty_w = Arc::clone(&prog_dirty);

        let (tx, rx) = mpsc::sync_channel::<Result<T, NetError>>(1);
        thread::Builder::new()
            .name("uipod-http".to_string())
            .spawn(move || {
                let report = |dl: u64, total: Option<u64>| {
                    dl_w.store(dl, Ordering::Relaxed);
                    tot_w.store(total.map(|t| t.saturating_add(1)).unwrap_or(0), Ordering::Relaxed);
                    dirty_w.store(true, Ordering::Release);
                };
                let res = worker_fn(&cancelled_w, &report);
                let _ = tx.send(res);
            })
            .map_err(|e| NetError::Io(format!("HTTP thread spawn failed: {e}")))?;

        let mut cancel_grace_polls: u8 = 0;
        loop {
            match rx.recv_timeout(Duration::from_millis(6)) {
                Ok(res) => {
                    if prog_dirty.swap(false, Ordering::AcqRel) {
                        if let Some(p) = on_progress {
                            let dl = prog_downloaded.load(Ordering::Relaxed);
                            let t = prog_total_plus_one.load(Ordering::Relaxed);
                            p(dl, if t == 0 { None } else { Some(t - 1) });
                        }
                    }
                    if cancelled.load(Ordering::Acquire) {
                        return Err(NetError::Cancelled);
                    }
                    return res;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if prog_dirty.swap(false, Ordering::AcqRel) {
                        if let Some(p) = on_progress {
                            let dl = prog_downloaded.load(Ordering::Relaxed);
                            let t = prog_total_plus_one.load(Ordering::Relaxed);
                            p(dl, if t == 0 { None } else { Some(t - 1) });
                        }
                    }
                    if let Some(c) = should_cancel {
                        if c() {
                            cancelled.store(true, Ordering::Release);
                        }
                    }
                    if let Some(yfn) = maybe_yield_fn {
                        unsafe { yfn() };
                    }
                    if cancelled.load(Ordering::Acquire) {
                        cancel_grace_polls = cancel_grace_polls.saturating_add(1);
                        // Give the worker up to ~30 ms to abort cleanly on a chunk boundary;
                        // if blocked in DNS/TCP SYN, return `Cancelled` immediately to UI while
                        // the detached worker finishes timing out and deletes its temp file.
                        if cancel_grace_polls >= 5 {
                            return Err(NetError::Cancelled);
                        }
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(NetError::Io("HTTP worker disconnected".to_string()));
                }
            }
        }
    }

    struct CancelProbe<'a> {
        flag: &'a AtomicBool,
        cb: Option<&'a (dyn Fn() -> bool + Sync)>,
    }

    impl<'a> CancelProbe<'a> {
        fn flag_after_probe(&self) -> &'a AtomicBool {
            if let Some(c) = self.cb {
                if c() {
                    self.flag.store(true, Ordering::Release);
                }
            }
            self.flag
        }
    }

    fn execute_request_inner(
        method: &str,
        url: &str,
        headers: &[(String, String)],
        body: Option<&[u8]>,
        allow_self_signed: bool,
        timeout_ms: i32,
        max_body_bytes: u64,
        cancelled: &AtomicBool,
    ) -> Result<NetResponse, NetError> {
        if cancelled.load(Ordering::Acquire) {
            return Err(NetError::Cancelled);
        }
        let host = extract_host_for_err(url);
        let agent = agent_for(allow_self_signed);

        let t_ms = if timeout_ms > 0 {
            timeout_ms as u64
        } else {
            10_000
        };
        let connect_dur = Duration::from_millis(t_ms.min(5_000));
        let io_dur = Duration::from_millis(t_ms);

        let m_up = method.trim().to_ascii_uppercase();
        let has_body_method = matches!(m_up.as_str(), "POST" | "PUT" | "PATCH");

        let resp = if has_body_method || body.is_some() {
            let mut rb = match m_up.as_str() {
                "PUT" => agent.put(url),
                "PATCH" => agent.patch(url),
                _ => agent.post(url),
            };
            for (k, v) in headers {
                rb = rb.header(k.as_str(), v.as_str());
            }
            let rb = rb
                .config()
                .http_status_as_error(false)
                .timeout_connect(Some(connect_dur))
                .timeout_resolve(Some(connect_dur))
                .timeout_send_request(Some(io_dur))
                .timeout_send_body(Some(io_dur))
                .timeout_recv_response(Some(io_dur))
                .timeout_per_read(Some(io_dur))
                .timeout_per_write(Some(io_dur))
                .timeout_global(Some(io_dur.saturating_mul(2).max(Duration::from_millis(t_ms))))
                .build();
            rb.send(body.unwrap_or(&[]))
                .map_err(|e| map_ureq_error(e, &host))?
        } else {
            let mut rb = match m_up.as_str() {
                "DELETE" => agent.delete(url),
                "HEAD" => agent.head(url),
                _ => agent.get(url),
            };
            for (k, v) in headers {
                rb = rb.header(k.as_str(), v.as_str());
            }
            let rb = rb
                .config()
                .http_status_as_error(false)
                .timeout_connect(Some(connect_dur))
                .timeout_resolve(Some(connect_dur))
                .timeout_send_request(Some(io_dur))
                .timeout_recv_response(Some(io_dur))
                .timeout_per_read(Some(io_dur))
                .timeout_per_write(Some(io_dur))
                .timeout_global(Some(io_dur.saturating_mul(2).max(Duration::from_millis(t_ms))))
                .build();
            rb.call().map_err(|e| map_ureq_error(e, &host))?
        };

        let status = resp.status().as_u16();
        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();

        if m_up == "HEAD" || status == 204 {
            return Ok(NetResponse {
                status,
                content_type,
                body: Vec::new(),
            });
        }

        let mut reader = resp.into_body().into_reader();
        let mut out = Vec::new();
        let mut chunk = [0u8; 32768];
        loop {
            if cancelled.load(Ordering::Acquire) {
                return Err(NetError::Cancelled);
            }
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    if (out.len() as u64) + (n as u64) > max_body_bytes {
                        return Err(NetError::Io("Response too large".to_string()));
                    }
                    out.extend_from_slice(&chunk[..n]);
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                    ) =>
                {
                    return Err(NetError::Timeout("Network timeout".to_string()));
                }
                Err(e) => {
                    return Err(NetError::Io(format!("Read error: {e}")));
                }
            }
        }

        Ok(NetResponse {
            status,
            content_type,
            body: out,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn request(
        method: &str,
        is_https: bool,
        host: &str,
        port: u16,
        path_and_query: &str,
        extra_headers: &str,
        body: Option<&[u8]>,
        allow_self_signed: bool,
        timeout_ms: i32,
        should_cancel: Option<&(dyn Fn() -> bool + Sync)>,
    ) -> Result<NetResponse, NetError> {
        let url = build_url(is_https, host, port, path_and_query);
        let headers = parse_raw_headers(extra_headers);
        request_with_parsed_headers(
            method,
            url,
            headers,
            body.map(|b| b.to_vec()),
            allow_self_signed,
            timeout_ms,
            MAX_IN_MEMORY_BODY_BYTES,
            should_cancel,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn request_url(
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&[u8]>,
        allow_self_signed: bool,
        timeout_ms: i32,
        max_body_bytes: u64,
        should_cancel: Option<&(dyn Fn() -> bool + Sync)>,
    ) -> Result<NetResponse, NetError> {
        let owned_headers: Vec<(String, String)> = headers
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        request_with_parsed_headers(
            method,
            url.to_string(),
            owned_headers,
            body.map(|b| b.to_vec()),
            allow_self_signed,
            timeout_ms,
            max_body_bytes,
            should_cancel,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn request_with_parsed_headers(
        method: &str,
        url: String,
        headers: Vec<(String, String)>,
        body: Option<Vec<u8>>,
        allow_self_signed: bool,
        timeout_ms: i32,
        max_body_bytes: u64,
        should_cancel: Option<&(dyn Fn() -> bool + Sync)>,
    ) -> Result<NetResponse, NetError> {
        let method_owned = method.to_string();
        run_coroutine_safe_with_progress(None, should_cancel, move |cancelled, progress_probe| {
            progress_probe(0, None);
            execute_request_inner(
                &method_owned,
                &url,
                &headers,
                body.as_deref(),
                allow_self_signed,
                timeout_ms,
                max_body_bytes,
                cancelled,
            )
        })
    }

    pub fn get_bytes(
        is_https: bool,
        host: &str,
        port: u16,
        path_and_query: &str,
        allow_self_signed: bool,
        timeout_ms: i32,
        should_cancel: Option<&(dyn Fn() -> bool + Sync)>,
    ) -> Result<Vec<u8>, NetError> {
        let resp = request(
            "GET",
            is_https,
            host,
            port,
            path_and_query,
            "",
            None,
            allow_self_signed,
            timeout_ms,
            should_cancel,
        )?;
        if (200..300).contains(&resp.status) {
            Ok(resp.body)
        } else {
            Err(NetError::HttpStatus(
                resp.status,
                format!("HTTP {}", resp.status),
            ))
        }
    }

    fn temp_part_path(dest_path: &Path) -> PathBuf {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed) & 0xffff;
        let file_name = dest_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("dl");
        let tmp_name = format!(".{file_name}.uip{seq:x}");
        match dest_path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p.join(tmp_name),
            _ => PathBuf::from(tmp_name),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_download_inner(
        url: &str,
        headers: &[(String, String)],
        allow_self_signed: bool,
        dest_path: &Path,
        timeout_ms: i32,
        max_bytes: Option<u64>,
        cancelled: &AtomicBool,
        report_progress: &(dyn Fn(u64, Option<u64>) + Sync),
    ) -> Result<u64, NetError> {
        if cancelled.load(Ordering::Acquire) {
            return Err(NetError::Cancelled);
        }

        if let Some(parent) = dest_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|e| NetError::Io(format!("Cannot create directory: {e}")))?;
            }
        }

        let host = extract_host_for_err(url);
        let agent = agent_for(allow_self_signed);

        let stall_ms = if timeout_ms > 0 {
            timeout_ms as u64
        } else {
            20_000
        };
        let connect_dur = Duration::from_millis(stall_ms.min(5_000));
        let stall_dur = Duration::from_millis(stall_ms);

        let mut rb = agent.get(url);
        for (k, v) in headers {
            rb = rb.header(k.as_str(), v.as_str());
        }
        // CRITICAL: `timeout_global(None)` and `timeout_recv_body(None)` ensure large FLAC albums
        // and Jellyfin videos never abort on a total wall-clock timeout — only connect + per-read
        // socket stall timeouts apply!
        let rb = rb
            .config()
            .http_status_as_error(false)
            .timeout_connect(Some(connect_dur))
            .timeout_resolve(Some(connect_dur))
            .timeout_send_request(Some(stall_dur))
            .timeout_recv_response(Some(stall_dur))
            .timeout_per_read(Some(stall_dur))
            .timeout_per_write(Some(stall_dur))
            .timeout_global(None)
            .timeout_recv_body(None)
            .build();

        let resp = rb.call().map_err(|e| map_ureq_error(e, &host))?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(NetError::HttpStatus(status, format!("HTTP {status}")));
        }

        let is_chunked = resp
            .headers()
            .get("transfer-encoding")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_ascii_lowercase().contains("chunked"))
            .unwrap_or(false);
        let content_length: Option<u64> = if is_chunked {
            None
        } else {
            resp.headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.trim().parse::<u64>().ok())
        };

        if let (Some(cl), Some(limit)) = (content_length, max_bytes) {
            if cl > limit {
                return Err(NetError::Io("Response too large".to_string()));
            }
        }

        let tmp_path = temp_part_path(dest_path);
        let file = File::create(&tmp_path)
            .map_err(|e| NetError::Io(format!("Cannot create cache file: {e}")))?;
        let mut writer = BufWriter::with_capacity(256 * 1024, file);
        let mut reader = resp.into_body().into_reader();

        let mut buf = [0u8; 65536];
        let mut downloaded: u64 = 0;

        report_progress(0, content_length);
        if cancelled.load(Ordering::Acquire) {
            drop(writer);
            let _ = fs::remove_file(&tmp_path);
            return Err(NetError::Cancelled);
        }

        let stream_res: Result<(), NetError> = (|| {
            loop {
                if cancelled.load(Ordering::Acquire) {
                    return Err(NetError::Cancelled);
                }
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        downloaded += n as u64;
                        if let Some(limit) = max_bytes {
                            if downloaded > limit {
                                return Err(NetError::Io("Response too large".to_string()));
                            }
                        }
                        writer
                            .write_all(&buf[..n])
                            .map_err(|e| NetError::Io(format!("Disk write error: {e}")))?;
                        report_progress(downloaded, content_length);
                        if cancelled.load(Ordering::Acquire) {
                            return Err(NetError::Cancelled);
                        }
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                        ) =>
                    {
                        return Err(NetError::Timeout("Network timeout".to_string()));
                    }
                    Err(e) => {
                        return Err(NetError::Io(format!("Network read error: {e}")));
                    }
                }
            }

            if let Some(expected) = content_length {
                if downloaded < expected {
                    return Err(NetError::Io("Incomplete stream".to_string()));
                }
            }

            writer
                .flush()
                .map_err(|e| NetError::Io(format!("Disk flush error: {e}")))?;
            Ok(())
        })();

        drop(writer);

        if let Err(err) = stream_res {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }

        fs::rename(&tmp_path, dest_path).map_err(|e| {
            let _ = fs::remove_file(&tmp_path);
            NetError::Io(format!("Disk rename error: {e}"))
        })?;

        Ok(downloaded)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn download_to_file(
        is_https: bool,
        host: &str,
        port: u16,
        path_and_query: &str,
        extra_headers: &str,
        allow_self_signed: bool,
        dest_path: &Path,
        timeout_ms: i32,
        max_bytes: Option<u64>,
        on_progress: Option<&(dyn Fn(u64, Option<u64>) + Sync)>,
        should_cancel: Option<&(dyn Fn() -> bool + Sync)>,
    ) -> Result<u64, NetError> {
        let url = build_url(is_https, host, port, path_and_query);
        let headers = parse_raw_headers(extra_headers);
        let dest_owned = dest_path.to_path_buf();
        run_coroutine_safe_with_progress(
            on_progress,
            should_cancel,
            move |cancelled, report_progress| {
                execute_download_inner(
                    &url,
                    &headers,
                    allow_self_signed,
                    &dest_owned,
                    timeout_ms,
                    max_bytes,
                    cancelled,
                    report_progress,
                )
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn download_url_to_file(
        url: &str,
        headers: &[(&str, &str)],
        allow_self_signed: bool,
        dest_path: &Path,
        timeout_ms: i32,
        max_bytes: Option<u64>,
        on_progress: Option<&(dyn Fn(u64, Option<u64>) + Sync)>,
        should_cancel: Option<&(dyn Fn() -> bool + Sync)>,
    ) -> Result<u64, NetError> {
        let url_owned = url.to_string();
        let headers_owned: Vec<(String, String)> = headers
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        let dest_owned = dest_path.to_path_buf();
        run_coroutine_safe_with_progress(
            on_progress,
            should_cancel,
            move |cancelled, report_progress| {
                execute_download_inner(
                    &url_owned,
                    &headers_owned,
                    allow_self_signed,
                    &dest_owned,
                    timeout_ms,
                    max_bytes,
                    cancelled,
                    report_progress,
                )
            },
        )
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use native::*;

#[cfg(target_arch = "wasm32")]
pub fn register_coroutine_yield(_yield_fn: Option<unsafe extern "C" fn()>) {}

#[cfg(target_arch = "wasm32")]
pub fn is_coroutine_host_thread() -> bool {
    false
}
