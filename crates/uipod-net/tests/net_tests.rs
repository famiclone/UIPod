#![cfg(not(target_arch = "wasm32"))]

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use rustls::{ServerConfig, ServerConnection, StreamOwned};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use uipod_net::{
    download_to_file, proxy, register_coroutine_yield, request, NetError,
};

// Self-signed ECDSA P-256 certificate + PKCS#8 key for `SAN = DNS:localhost, IP:127.0.0.1`
const TEST_KEY_PKCS8_DER: &[u8] = &[
    48, 129, 135, 2, 1, 0, 48, 19, 6, 7, 42, 134, 72, 206, 61, 2, 1, 6, 8, 42, 134, 72, 206, 61,
    3, 1, 7, 4, 109, 48, 107, 2, 1, 1, 4, 32, 233, 132, 137, 203, 227, 84, 218, 189, 150, 253, 216,
    74, 215, 107, 202, 140, 203, 241, 47, 246, 205, 107, 51, 93, 27, 110, 216, 246, 246, 242, 71,
    231, 161, 68, 3, 66, 0, 4, 12, 12, 88, 77, 243, 235, 25, 215, 141, 158, 185, 165, 91, 105, 248,
    26, 168, 36, 39, 173, 159, 197, 149, 163, 84, 208, 130, 83, 145, 214, 184, 88, 181, 154, 75,
    239, 166, 84, 78, 247, 171, 249, 201, 190, 81, 247, 125, 146, 64, 135, 245, 21, 113, 9, 113,
    72, 6, 96, 32, 93, 140, 251, 109, 74,
];

const TEST_CERT_DER: &[u8] = &[
    48, 130, 1, 62, 48, 129, 229, 160, 3, 2, 1, 2, 2, 9, 0, 161, 179, 243, 109, 121, 71, 166, 78,
    48, 10, 6, 8, 42, 134, 72, 206, 61, 4, 3, 2, 48, 20, 49, 18, 48, 16, 6, 3, 85, 4, 3, 12, 9,
    108, 111, 99, 97, 108, 104, 111, 115, 116, 48, 32, 23, 13, 50, 54, 49, 49, 50, 55, 48, 57, 52,
    48, 52, 57, 90, 24, 15, 50, 48, 54, 55, 49, 50, 50, 50, 48, 57, 52, 48, 52, 57, 90, 48, 20, 49,
    18, 48, 16, 6, 3, 85, 4, 3, 12, 9, 108, 111, 99, 97, 108, 104, 111, 115, 116, 48, 89, 48, 19,
    6, 7, 42, 134, 72, 206, 61, 2, 1, 6, 8, 42, 134, 72, 206, 61, 3, 1, 7, 3, 66, 0, 4, 12, 12, 88,
    77, 243, 235, 25, 215, 141, 158, 185, 165, 91, 105, 248, 26, 168, 36, 39, 173, 159, 197, 149,
    163, 84, 208, 130, 83, 145, 214, 184, 88, 181, 154, 75, 239, 166, 84, 78, 247, 171, 249, 201,
    190, 81, 247, 125, 146, 64, 135, 245, 21, 113, 9, 113, 72, 6, 96, 32, 93, 140, 251, 109, 74,
    163, 30, 48, 28, 48, 26, 6, 3, 85, 29, 17, 4, 19, 48, 17, 130, 9, 108, 111, 99, 97, 108, 104,
    111, 115, 116, 135, 4, 127, 0, 0, 1, 48, 10, 6, 8, 42, 134, 72, 206, 61, 4, 3, 2, 3, 72, 0, 48,
    69, 2, 32, 76, 47, 6, 253, 109, 184, 241, 57, 54, 152, 96, 187, 24, 45, 110, 219, 11, 86, 5,
    195, 21, 198, 101, 245, 253, 199, 28, 44, 106, 164, 25, 96, 2, 33, 0, 237, 4, 11, 27, 205, 35,
    227, 176, 189, 157, 64, 125, 95, 19, 198, 115, 151, 251, 134, 231, 168, 159, 67, 108, 147, 100,
    56, 253, 172, 47, 12, 223,
];

fn read_http_request(stream: &mut impl Read) -> (String, Vec<u8>) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 2048];
    let hdr_end = loop {
        let n = stream.read(&mut tmp).unwrap_or(0);
        if n == 0 {
            return (String::from_utf8_lossy(&buf).into_owned(), Vec::new());
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..hdr_end]).into_owned();
    let mut content_len = 0usize;
    for line in head.lines() {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                content_len = v.trim().parse::<usize>().unwrap_or(0);
            }
        }
    }
    let mut body = buf[hdr_end..].to_vec();
    while body.len() < content_len {
        let n = stream.read(&mut tmp).unwrap_or(0);
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    (head, body)
}

#[test]
fn loopback_http_get_post_headers_redirects_and_timeout() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();

    let srv = thread::spawn(move || {
        // Expect 4 sequential connections:
        // 1) GET /old -> 302 redirect to /new
        // 2) GET /new -> 200 OK checking custom header
        // 3) POST /submit -> 201 Created echoing body + custom header
        // 4) GET /slow -> sleeps 450 ms (client has 120 ms timeout)
        for _ in 0..4 {
            let (mut sock, _) = listener.accept().unwrap();
            let _ = sock.set_read_timeout(Some(Duration::from_secs(2)));
            let (head, body) = read_http_request(&mut sock);
            let first_line = head.lines().next().unwrap_or("");

            if first_line.starts_with("GET /old ") {
                let resp = format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/new\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = sock.write_all(resp.as_bytes());
            } else if first_line.starts_with("GET /new ") {
                let has_tok = head
                    .lines()
                    .any(|l| l.eq_ignore_ascii_case("x-emby-token: tok-abc"));
                let payload = if has_tok { "redirect_ok_tok" } else { "missing_tok" };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    payload.len(),
                    payload
                );
                let _ = sock.write_all(resp.as_bytes());
            } else if first_line.starts_with("POST /submit ") {
                let auth_ok = head
                    .lines()
                    .any(|l| l.eq_ignore_ascii_case("authorization: Token lb-999"));
                let reply = format!(
                    "auth={auth_ok};body={}",
                    String::from_utf8_lossy(&body)
                );
                let resp = format!(
                    "HTTP/1.1 201 Created\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    reply.len(),
                    reply
                );
                let _ = sock.write_all(resp.as_bytes());
            } else if first_line.starts_with("GET /slow ") {
                thread::sleep(Duration::from_millis(450));
                let _ = sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi");
            }
        }
    });

    // 1 & 2: GET with 302 redirect + custom header preservation on same host
    let r_get = request(
        "GET",
        false,
        "127.0.0.1",
        port,
        "/old",
        "X-Emby-Token: tok-abc\r\n",
        None,
        false,
        2_000,
        None,
    )
    .unwrap();
    assert_eq!(r_get.status, 200);
    assert_eq!(r_get.body, b"redirect_ok_tok");

    // 3: POST with body + custom Authorization header
    let r_post = request(
        "POST",
        false,
        "127.0.0.1",
        port,
        "/submit",
        "Authorization: Token lb-999\r\nContent-Type: application/json\r\n",
        Some(br#"{"scrobble":1}"#),
        false,
        2_000,
        None,
    )
    .unwrap();
    assert_eq!(r_post.status, 201);
    assert_eq!(r_post.body, br#"auth=true;body={"scrobble":1}"#);

    // 4: Explicit timeout enforcement
    let t0 = Instant::now();
    let r_timeout = request(
        "GET",
        false,
        "127.0.0.1",
        port,
        "/slow",
        "",
        None,
        false,
        120,
        None,
    );
    assert!(
        matches!(r_timeout, Err(NetError::Timeout(_))),
        "expected Timeout, got {r_timeout:?}"
    );
    assert!(t0.elapsed() < Duration::from_millis(400));

    srv.join().unwrap();
}

#[test]
fn chunked_download_progress_cancellation_and_zero_partial_files() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();

    let srv = thread::spawn(move || {
        // Request 1: Complete chunked stream (4 chunks of 25 KB = 100 KB)
        {
            let (mut sock, _) = listener.accept().unwrap();
            let _ = read_http_request(&mut sock);
            sock.write_all(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
            )
            .unwrap();
            let block = vec![0x5Au8; 25_000];
            for _ in 0..4 {
                let hdr = format!("{:X}\r\n", block.len());
                sock.write_all(hdr.as_bytes()).unwrap();
                sock.write_all(&block).unwrap();
                sock.write_all(b"\r\n").unwrap();
            }
            sock.write_all(b"0\r\n\r\n").unwrap();
        }

        // Request 2: Cancelled mid-stream (sends 10 chunks slowly; client cancels after >= 40 KB)
        {
            let (mut sock, _) = listener.accept().unwrap();
            let _ = read_http_request(&mut sock);
            let _ = sock.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 500000\r\nConnection: close\r\n\r\n",
            );
            let block = vec![0xCCu8; 25_000];
            for _ in 0..20 {
                if sock.write_all(&block).is_err() {
                    break;
                }
                let _ = sock.flush();
                thread::sleep(Duration::from_millis(15));
            }
        }

        // Request 3: Truncated stream (advertises Content-Length: 100000, closes after 12000 bytes)
        {
            let (mut sock, _) = listener.accept().unwrap();
            let _ = read_http_request(&mut sock);
            let _ = sock.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 100000\r\nConnection: close\r\n\r\n",
            );
            let _ = sock.write_all(&vec![0x11u8; 12_000]);
        }
    });

    let dir = std::env::temp_dir().join(format!("uipod_net_dl_test_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    // 1. Complete chunked download + progress verification
    let ok_path = dir.join("complete.flac");
    let prog_events: Mutex<Vec<(u64, Option<u64>)>> = Mutex::new(Vec::new());
    let on_prog = |dl: u64, tot: Option<u64>| {
        prog_events.lock().unwrap().push((dl, tot));
    };
    let written = download_to_file(
        false,
        "127.0.0.1",
        port,
        "/song.flac",
        "",
        false,
        &ok_path,
        3_000,
        None,
        Some(&on_prog),
        None,
    )
    .unwrap();
    assert_eq!(written, 100_000);
    assert_eq!(fs::metadata(&ok_path).unwrap().len(), 100_000);
    {
        let evs = prog_events.lock().unwrap();
        assert!(evs.len() >= 2);
        assert_eq!(evs.last().unwrap().0, 100_000);
        // Chunked transfer has `None` content-length
        assert_eq!(evs.last().unwrap().1, None);
    }
    fs::remove_file(&ok_path).unwrap();

    // 2. Mid-stream cancellation -> Err(Cancelled) and ZERO leftover files in `dir`
    let cancel_path = dir.join("cancelled.flac");
    let cancel_now = AtomicBool::new(false);
    let on_prog_cancel = |dl: u64, tot: Option<u64>| {
        if dl >= 40_000 {
            assert_eq!(tot, Some(500_000));
            cancel_now.store(true, Ordering::Release);
        }
    };
    let should_cancel = || cancel_now.load(Ordering::Acquire);
    let cancel_res = download_to_file(
        false,
        "127.0.0.1",
        port,
        "/big.flac",
        "",
        false,
        &cancel_path,
        3_000,
        None,
        Some(&on_prog_cancel),
        Some(&should_cancel),
    );
    assert_eq!(cancel_res, Err(NetError::Cancelled));
    assert!(!cancel_path.exists());
    assert_eq!(
        fs::read_dir(&dir).unwrap().count(),
        0,
        "directory must have zero partial/temp files after cancel"
    );

    // 3. Truncated stream -> Err(Io) and ZERO leftover files in `dir`
    let trunc_path = dir.join("truncated.flac");
    let trunc_res = download_to_file(
        false,
        "127.0.0.1",
        port,
        "/trunc.flac",
        "",
        false,
        &trunc_path,
        3_000,
        None,
        None,
        None,
    );
    assert!(trunc_res.is_err());
    assert!(!trunc_path.exists());
    assert_eq!(
        fs::read_dir(&dir).unwrap().count(),
        0,
        "directory must have zero partial/temp files after I/O error"
    );

    let _ = fs::remove_dir_all(&dir);
    srv.join().unwrap();
}

#[test]
fn self_signed_tls_strict_rejects_and_allow_self_signed_succeeds_plus_proxy_and_yield() {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cert = CertificateDer::from(TEST_CERT_DER.to_vec());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(TEST_KEY_PKCS8_DER.to_vec()));
    let srv_cfg = Arc::new(
        ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .unwrap(),
    );

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let srv_cfg_t = Arc::clone(&srv_cfg);

    let srv = thread::spawn(move || {
        // Handle 4 TLS connections:
        // 1) Strict client (`allow_self_signed = false`) -> rejects self-signed cert during handshake
        // 2) Self-signed client (`allow_self_signed = true`) on `localhost`
        // 3) Self-signed client (`allow_self_signed = true`) on IP literal `127.0.0.1`
        // 4) Local loopback video proxy Range request (`bytes=4-9` -> `206 Partial Content`)
        for _ in 0..4 {
            let Ok((sock, _)) = listener.accept() else {
                break;
            };
            let _ = sock.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = sock.set_write_timeout(Some(Duration::from_secs(2)));
            let Ok(conn) = ServerConnection::new(Arc::clone(&srv_cfg_t)) else {
                continue;
            };
            let mut tls = StreamOwned::new(conn, sock);
            let (head, _) = read_http_request(&mut tls);
            if head.is_empty() {
                // Expected on connection #1 when strict client aborts handshake
                continue;
            }
            if head.contains("Range: bytes=4-9") || head.contains("range: bytes=4-9") {
                let slice = b"456789";
                let resp = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nContent-Range: bytes 4-9/16\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    slice.len()
                );
                let _ = tls.write_all(resp.as_bytes());
                let _ = tls.write_all(slice);
                let _ = tls.flush();
            } else {
                if head.to_ascii_lowercase().contains("host: 127.0.0.1") {
                    thread::sleep(Duration::from_millis(25));
                }
                let payload = b"self_signed_tls_ok";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                let _ = tls.write_all(resp.as_bytes());
                let _ = tls.write_all(payload);
                let _ = tls.flush();
            }
        }
    });

    // 1) `allow_self_signed = false` MUST reject the self-signed certificate
    let strict_res = request(
        "GET",
        true,
        "localhost",
        port,
        "/ping",
        "",
        None,
        false,
        3_000,
        None,
    );
    assert!(
        matches!(strict_res, Err(NetError::Tls(_))),
        "expected Tls error for untrusted cert, got {strict_res:?}"
    );

    // 2) `allow_self_signed = true` succeeds on `localhost`
    let lan_dns_res = request(
        "GET",
        true,
        "localhost",
        port,
        "/ping",
        "",
        None,
        true,
        3_000,
        None,
    )
    .unwrap();
    assert_eq!(lan_dns_res.status, 200);
    assert_eq!(lan_dns_res.body, b"self_signed_tls_ok");

    // 3) Register coroutine yield on a dedicated test thread and verify IP-literal `127.0.0.1`
    //    both succeeds with `allow_self_signed = true` AND invokes the coroutine `yield_fn`!
    static YIELD_CALLS: AtomicUsize = AtomicUsize::new(0);
    unsafe extern "C" fn test_yield_cb() {
        YIELD_CALLS.fetch_add(1, Ordering::Relaxed);
    }

    let ip_res = thread::spawn(move || {
        register_coroutine_yield(Some(test_yield_cb));
        request(
            "GET",
            true,
            "127.0.0.1",
            port,
            "/ping",
            "",
            None,
            true,
            3_000,
            None,
        )
    })
    .join()
    .unwrap()
    .unwrap();
    assert_eq!(ip_res.status, 200);
    assert_eq!(ip_res.body, b"self_signed_tls_ok");
    assert!(
        YIELD_CALLS.load(Ordering::Relaxed) >= 1,
        "coroutine host thread must invoke yield_fn while worker executes I/O"
    );

    // 4) Local loopback stream proxy terminates self-signed HTTPS and forwards `Range: bytes=4-9`
    let proxy_port = proxy::proxy_start(
        true,
        "127.0.0.1",
        port,
        "/Videos/item1/stream.mp4?Static=true",
        "X-Emby-Token: secret\r\n",
        true,
    )
    .unwrap();

    let mut client = TcpStream::connect(("127.0.0.1", proxy_port)).unwrap();
    client
        .write_all(
            b"GET /stream.mp4 HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: bytes=4-9\r\nConnection: close\r\n\r\n",
        )
        .unwrap();
    let mut raw_proxy_resp = Vec::new();
    client.read_to_end(&mut raw_proxy_resp).unwrap();
    let proxy_str = String::from_utf8_lossy(&raw_proxy_resp);
    assert!(proxy_str.starts_with("HTTP/1.1 206 Partial Content\r\n"));
    assert!(proxy_str.contains("Content-Range: bytes 4-9/16\r\n"));
    assert!(proxy_str.ends_with("\r\n\r\n456789"));

    proxy::proxy_stop();
    srv.join().unwrap();
}
