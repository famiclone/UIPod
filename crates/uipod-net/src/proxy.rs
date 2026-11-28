//! Local loopback HTTP/1.1 stream proxy (`http://127.0.0.1:<port>/...`) for external media players
//! (CedarX `tplayerslave` on TrimUI Brick & Android `MediaPlayer`).
//!
//! Terminates HTTPS/TLS (including `allow_self_signed`), injects upstream auth headers
//! (`X-Emby-Token`, etc.), forwards `HEAD` and `Range:` headers (`206 Partial Content` seeking),
//! and streams raw (unchunked) media bytes over loopback TCP.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::{agent_for, build_url, parse_raw_headers, NetError};

struct ProxyConfig {
    is_https: bool,
    host: String,
    port: u16,
    path_and_query: String,
    extra_headers: String,
    allow_self_signed: bool,
}

struct ProxyShared {
    running: bool,
    gen: u32,
    active_clients: usize,
    cfg: ProxyConfig,
}

struct ProxyController {
    shared: Arc<(Mutex<ProxyShared>, Condvar)>,
    listen_port: u16,
    accept_thread: Option<JoinHandle<()>>,
}

static PROXY_SLOT: OnceLock<Mutex<Option<ProxyController>>> = OnceLock::new();

fn proxy_slot() -> &'static Mutex<Option<ProxyController>> {
    PROXY_SLOT.get_or_init(|| Mutex::new(None))
}

fn find_header_ci<'a>(raw_hdrs: &'a str, name: &str) -> Option<&'a str> {
    for line in raw_hdrs.lines().skip(1) {
        let trimmed = line.trim_end_matches('\r');
        if let Some((k, v)) = trimmed.split_once(':') {
            if k.trim().eq_ignore_ascii_case(name) {
                return Some(v.trim());
            }
        }
    }
    None
}

fn handle_proxy_client(
    mut client: TcpStream,
    shared: Arc<(Mutex<ProxyShared>, Condvar)>,
    my_gen: u32,
    cfg: ProxyConfig,
) {
    let _ = client.set_nodelay(true);
    let _ = client.set_read_timeout(Some(Duration::from_millis(4_000)));
    let _ = client.set_write_timeout(Some(Duration::from_millis(10_000)));

    let is_aborted = || -> bool {
        let (mtx, _) = &*shared;
        let g = mtx.lock().unwrap_or_else(|e| e.into_inner());
        !g.running || g.gen != my_gen
    };

    let mut req_buf = [0u8; 4096];
    let mut got = 0usize;
    let deadline = Instant::now() + Duration::from_millis(4_000);
    while got < req_buf.len() {
        if is_aborted() || Instant::now() >= deadline {
            break;
        }
        match client.read(&mut req_buf[got..]) {
            Ok(0) => break,
            Ok(n) => {
                got += n;
                if req_buf[..got].windows(4).any(|w| w == b"\r\n\r\n")
                    || req_buf[..got].windows(2).any(|w| w == b"\n\n")
                {
                    break;
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                break;
            }
            Err(_) => break,
        }
    }

    if got > 4 && !is_aborted() {
        let req_str = String::from_utf8_lossy(&req_buf[..got]);
        let is_head = req_str
            .get(..5)
            .map(|p| p.eq_ignore_ascii_case("HEAD "))
            .unwrap_or(false);
        let range_hdr = find_header_ci(&req_str, "Range").map(|s| s.to_string());

        let url = build_url(cfg.is_https, &cfg.host, cfg.port, &cfg.path_and_query);
        let agent = agent_for(cfg.allow_self_signed);
        let parsed_hdrs = parse_raw_headers(&cfg.extra_headers);

        let apply_cfg_and_hdrs = |mut rb: ureq::RequestBuilder<ureq::typestate::WithoutBody>| {
            for (k, v) in &parsed_hdrs {
                rb = rb.header(k.as_str(), v.as_str());
            }
            if let Some(ref rng) = range_hdr {
                rb = rb.header("Range", rng.as_str());
            }
            rb.config()
                .http_status_as_error(false)
                .timeout_connect(Some(Duration::from_millis(6_000)))
                .timeout_recv_response(Some(Duration::from_millis(25_000)))
                .timeout_per_read(Some(Duration::from_millis(25_000)))
                .timeout_per_write(Some(Duration::from_millis(15_000)))
                .timeout_global(None)
                .timeout_recv_body(None)
                .build()
        };

        let upstream_res = if is_head {
            apply_cfg_and_hdrs(agent.head(&url)).call()
        } else {
            apply_cfg_and_hdrs(agent.get(&url)).call()
        };

        if let Ok(resp) = upstream_res {
            let status = resp.status().as_u16();
            let hdrs = resp.headers();

            let ctype = hdrs
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/octet-stream");
            let crange = hdrs
                .get("content-range")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string());
            let has_aranges = hdrs.contains_key("accept-ranges");
            let is_chunked = hdrs
                .get("transfer-encoding")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_ascii_lowercase().contains("chunked"))
                .unwrap_or(false);
            let content_len: Option<u64> = if is_chunked {
                None
            } else {
                hdrs.get("content-length")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.trim().parse::<u64>().ok())
            };

            let reason = if status == 206 {
                "Partial Content"
            } else if (200..300).contains(&status) {
                "OK"
            } else {
                "Error"
            };

            let mut resp_head = format!(
                "HTTP/1.1 {} {}\r\nContent-Type: {}\r\n",
                status, reason, ctype
            );
            if let Some(cl) = content_len {
                resp_head.push_str(&format!("Content-Length: {}\r\n", cl));
            }
            if let Some(ref cr) = crange {
                resp_head.push_str(&format!("Content-Range: {}\r\n", cr));
            }
            if has_aranges || status == 206 || content_len.unwrap_or(0) > 0 {
                resp_head.push_str("Accept-Ranges: bytes\r\n");
            }
            resp_head.push_str("Connection: close\r\n\r\n");

            if client.write_all(resp_head.as_bytes()).is_ok()
                && !is_head
                && (200..300).contains(&status)
            {
                let mut reader = resp.into_body().into_reader();
                let mut buf = [0u8; 65536];
                while !is_aborted() {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if client.write_all(&buf[..n]).is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
            }
        } else {
            let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\nConnection: close\r\n\r\n");
        }
    }

    let _ = client.shutdown(std::net::Shutdown::Both);

    let (mtx, cv) = &*shared;
    let mut g = mtx.lock().unwrap_or_else(|e| e.into_inner());
    g.active_clients = g.active_clients.saturating_sub(1);
    if g.active_clients == 0 {
        cv.notify_all();
    }
}

pub fn proxy_start(
    is_https: bool,
    host: &str,
    port: u16,
    path_and_query: &str,
    extra_headers: &str,
    allow_self_signed: bool,
) -> Result<u16, NetError> {
    if host.trim().is_empty() || path_and_query.is_empty() {
        return Err(NetError::InvalidRequest(
            "Proxy requires host and path".to_string(),
        ));
    }
    if let Err(msg) = crate::dns::ensure_network_available_for_host(host) {
        return Err(NetError::Offline(msg));
    }

    proxy_stop();

    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| NetError::Io(format!("Proxy bind failed: {e}")))?;
    listener
        .set_nonblocking(true)
        .map_err(|e| NetError::Io(format!("Proxy nonblock failed: {e}")))?;
    let listen_port = listener
        .local_addr()
        .map_err(|e| NetError::Io(format!("Proxy local_addr failed: {e}")))?
        .port();

    let shared = Arc::new((
        Mutex::new(ProxyShared {
            running: true,
            gen: 1,
            active_clients: 0,
            cfg: ProxyConfig {
                is_https,
                host: host.to_string(),
                port,
                path_and_query: path_and_query.to_string(),
                extra_headers: extra_headers.to_string(),
                allow_self_signed,
            },
        }),
        Condvar::new(),
    ));

    let shared_accept = Arc::clone(&shared);
    let accept_thread = thread::Builder::new()
        .name("uipod-proxy".to_string())
        .spawn(move || loop {
            {
                let (mtx, _) = &*shared_accept;
                if !mtx.lock().unwrap_or_else(|e| e.into_inner()).running {
                    break;
                }
            }
            match listener.accept() {
                Ok((stream, _)) => {
                    let (my_gen, cfg_snap) = {
                        let (mtx, _) = &*shared_accept;
                        let mut g = mtx.lock().unwrap_or_else(|e| e.into_inner());
                        if !g.running {
                            break;
                        }
                        g.active_clients += 1;
                        (
                            g.gen,
                            ProxyConfig {
                                is_https: g.cfg.is_https,
                                host: g.cfg.host.clone(),
                                port: g.cfg.port,
                                path_and_query: g.cfg.path_and_query.clone(),
                                extra_headers: g.cfg.extra_headers.clone(),
                                allow_self_signed: g.cfg.allow_self_signed,
                            },
                        )
                    };
                    let shared_client = Arc::clone(&shared_accept);
                    if thread::Builder::new()
                        .name("uipod-proxy-c".to_string())
                        .spawn(move || {
                            handle_proxy_client(stream, shared_client, my_gen, cfg_snap);
                        })
                        .is_err()
                    {
                        let (mtx, cv) = &*shared_accept;
                        let mut g = mtx.lock().unwrap_or_else(|e| e.into_inner());
                        g.active_clients = g.active_clients.saturating_sub(1);
                        if g.active_clients == 0 {
                            cv.notify_all();
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(25));
                }
                Err(_) => {
                    thread::sleep(Duration::from_millis(25));
                }
            }
        })
        .map_err(|e| NetError::Io(format!("Proxy thread failed: {e}")))?;

    *proxy_slot().lock().unwrap_or_else(|e| e.into_inner()) = Some(ProxyController {
        shared,
        listen_port,
        accept_thread: Some(accept_thread),
    });

    Ok(listen_port)
}

pub fn proxy_set_path(path_and_query: &str) {
    if path_and_query.is_empty() {
        return;
    }
    if let Some(ctrl) = proxy_slot().lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let (mtx, _) = &*ctrl.shared;
        let mut g = mtx.lock().unwrap_or_else(|e| e.into_inner());
        g.cfg.path_and_query = path_and_query.to_string();
        g.gen = g.gen.wrapping_add(1);
    }
}

pub fn proxy_stop() {
    let maybe_ctrl = proxy_slot().lock().unwrap_or_else(|e| e.into_inner()).take();
    let Some(mut ctrl) = maybe_ctrl else {
        return;
    };

    {
        let (mtx, _) = &*ctrl.shared;
        let mut g = mtx.lock().unwrap_or_else(|e| e.into_inner());
        g.running = false;
        g.gen = g.gen.wrapping_add(1);
    }

    // Wake accept loop immediately if sleeping/polling
    let _ = TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], ctrl.listen_port)),
        Duration::from_millis(50),
    );

    if let Some(handle) = ctrl.accept_thread.take() {
        let _ = handle.join();
    }

    let (mtx, cv) = &*ctrl.shared;
    let mut g = mtx.lock().unwrap_or_else(|e| e.into_inner());
    let wait_deadline = Instant::now() + Duration::from_secs(2);
    while g.active_clients > 0 && Instant::now() < wait_deadline {
        let (ng, _) = cv
            .wait_timeout(g, Duration::from_millis(100))
            .unwrap_or_else(|e| e.into_inner());
        g = ng;
    }
}
