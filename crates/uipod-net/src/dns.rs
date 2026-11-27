//! Handheld-friendly DNS resolver & Linux network pre-flight check for `ureq`.
//!
//! Handles IPv4/IPv6 literals, `/etc/hosts`, standard OS resolution (`ToSocketAddrs`),
//! and a pure-Rust RFC 1035 UDP DNS fallback reading OpenWrt / Allwinner Tina Linux
//! `/tmp/resolv.conf.auto`, Tailscale MagicDNS (`100.100.100.100`), and public DNS
//! so TrimUI Brick never depends on glibc `libnss_dns.so.2`.

use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::path::Path;
use std::time::{Duration, Instant};

#[cfg(all(target_os = "linux", not(target_os = "android")))]
use std::sync::Mutex;

use ureq::config::Config;
use ureq::http::Uri;
use ureq::unversioned::resolver::{ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::NextTimeout;

#[derive(Debug, Default, Clone, Copy)]
pub struct UipodResolver;

#[cfg(all(target_os = "linux", not(target_os = "android")))]
static UDHCPC_LAST_TRY: Mutex<Option<Instant>> = Mutex::new(None);

/// Returns `Err("No Wi-Fi connection")` on Linux handhelds when no non-loopback IPv4 route is up
/// (after attempting a one-shot `udhcpc` lease renewal if `wlan0` carrier is up).
pub fn ensure_network_available_for_host(host: &str) -> Result<(), String> {
    let clean = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    if clean.eq_ignore_ascii_case("localhost") {
        return Ok(());
    }
    if let Ok(ip) = clean.parse::<IpAddr>() {
        if ip.is_loopback() {
            return Ok(());
        }
    }

    #[cfg(all(target_os = "linux", not(target_os = "android")))]
    {
        if linux_has_non_loopback_route() {
            return Ok(());
        }
        try_linux_udhcpc_recovery();
        if linux_has_non_loopback_route() {
            return Ok(());
        }
        return Err("No Wi-Fi connection".to_string());
    }

    #[cfg(not(all(target_os = "linux", not(target_os = "android"))))]
    {
        Ok(())
    }
}

#[cfg(all(target_os = "linux", not(target_os = "android")))]
fn linux_has_non_loopback_route() -> bool {
    let Ok(text) = fs::read_to_string("/proc/net/route") else {
        return true;
    };
    for line in text.lines().skip(1) {
        let mut cols = line.split_whitespace();
        let Some(iface) = cols.next() else { continue };
        let _dest = cols.next();
        let _gw = cols.next();
        let Some(flags_hex) = cols.next() else { continue };
        if iface != "lo" {
            if let Ok(flags) = u32::from_str_radix(flags_hex, 16) {
                if (flags & 0x1) != 0 {
                    return true;
                }
            }
        }
    }
    false
}

#[cfg(all(target_os = "linux", not(target_os = "android")))]
fn wlan0_carrier_up() -> bool {
    let Ok(st) = fs::read_to_string("/sys/class/net/wlan0/operstate") else {
        return false;
    };
    let trimmed = st.trim();
    trimmed.starts_with("up") || trimmed.starts_with("dormant")
}

#[cfg(all(target_os = "linux", not(target_os = "android")))]
fn try_linux_udhcpc_recovery() {
    if !wlan0_carrier_up() {
        return;
    }
    {
        let Ok(mut guard) = UDHCPC_LAST_TRY.lock() else {
            return;
        };
        if let Some(prev) = *guard {
            if prev.elapsed() < Duration::from_secs(15) {
                return;
            }
        }
        *guard = Some(Instant::now());
    }

    let bin = ["/sbin/udhcpc", "/bin/udhcpc"]
        .into_iter()
        .find(|p| Path::new(p).exists());
    let Some(bin) = bin else { return };

    if let Ok(mut child) = std::process::Command::new(bin)
        .args(["-i", "wlan0", "-n", "-q", "-t", "2", "-T", "1"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        let deadline = Instant::now() + Duration::from_millis(2500);
        loop {
            match child.try_wait() {
                Ok(Some(_)) | Err(_) => break,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(40));
                }
            }
        }
    }
}

fn default_port_for_scheme(uri: &Uri) -> u16 {
    match uri.scheme_str() {
        Some(s) if s.eq_ignore_ascii_case("https") => 443,
        _ => 80,
    }
}

fn lookup_etc_hosts(host: &str) -> Vec<IpAddr> {
    if host.eq_ignore_ascii_case("localhost") {
        return vec![IpAddr::V4(Ipv4Addr::LOCALHOST)];
    }
    let Ok(text) = fs::read_to_string("/etc/hosts") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(ip_str) = parts.next() else { continue };
        let Ok(ip) = ip_str.parse::<IpAddr>() else { continue };
        for alias in parts {
            if alias.eq_ignore_ascii_case(host) && !out.contains(&ip) {
                out.push(ip);
            }
        }
    }
    out
}

fn collect_dns_servers() -> Vec<Ipv4Addr> {
    let mut servers = Vec::new();
    let mut push_unique = |ip: Ipv4Addr| {
        let oct = ip.octets();
        if oct[0] != 0 && oct[0] != 127 && !servers.contains(&ip) && servers.len() < 8 {
            servers.push(ip);
        }
    };

    for path in [
        "/tmp/resolv.conf.auto",
        "/tmp/resolv.conf.d/resolv.conf.auto",
        "/tmp/resolv.conf",
        "/etc/resolv.conf",
    ] {
        if let Ok(text) = fs::read_to_string(path) {
            for line in text.lines() {
                let trimmed = line.split('#').next().unwrap_or("").trim();
                if let Some(rest) = trimmed.strip_prefix("nameserver") {
                    if rest.starts_with(char::is_whitespace) {
                        if let Some(tok) = rest.split_whitespace().next() {
                            if let Ok(ip) = tok.parse::<Ipv4Addr>() {
                                push_unique(ip);
                            }
                        }
                    }
                }
            }
        }
    }

    if Path::new("/sys/class/net/tailscale0").exists() {
        push_unique(Ipv4Addr::new(100, 100, 100, 100));
    }

    push_unique(Ipv4Addr::new(1, 1, 1, 1));
    push_unique(Ipv4Addr::new(8, 8, 8, 8));
    servers
}

fn build_dns_a_query(host: &str, txid: u16) -> Option<Vec<u8>> {
    if host.is_empty() || host.len() > 250 {
        return None;
    }
    let mut buf = Vec::with_capacity(64 + host.len());
    buf.extend_from_slice(&txid.to_be_bytes());
    buf.extend_from_slice(&[0x01, 0x00]); // RD=1
    buf.extend_from_slice(&[0x00, 0x01]); // QDCOUNT=1
    buf.extend_from_slice(&[0x00, 0x00, 0x00, 0x00, 0x00, 0x00]);

    for label in host.trim_end_matches('.').split('.') {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        buf.push(label.len() as u8);
        buf.extend_from_slice(label.as_bytes());
    }
    buf.push(0x00);
    buf.extend_from_slice(&[0x00, 0x01]); // QTYPE A
    buf.extend_from_slice(&[0x00, 0x01]); // QCLASS IN
    Some(buf)
}

fn skip_dns_name(msg: &[u8], mut pos: usize) -> Option<usize> {
    for _ in 0..24 {
        let b = *msg.get(pos)?;
        if b == 0 {
            return Some(pos + 1);
        }
        if (b & 0xc0) == 0xc0 {
            return if pos + 2 <= msg.len() {
                Some(pos + 2)
            } else {
                None
            };
        }
        if b > 63 {
            return None;
        }
        pos += 1 + (b as usize);
    }
    None
}

fn parse_dns_a_response(msg: &[u8], txid: u16) -> Vec<Ipv4Addr> {
    if msg.len() < 12 {
        return Vec::new();
    }
    let rxid = u16::from_be_bytes([msg[0], msg[1]]);
    if rxid != txid || (msg[2] & 0x80) == 0 || (msg[3] & 0x0f) != 0 {
        return Vec::new();
    }
    let qdcount = u16::from_be_bytes([msg[4], msg[5]]);
    let ancount = u16::from_be_bytes([msg[6], msg[7]]);
    let mut pos = 12usize;

    for _ in 0..qdcount {
        let Some(next) = skip_dns_name(msg, pos) else {
            return Vec::new();
        };
        if next + 4 > msg.len() {
            return Vec::new();
        }
        pos = next + 4;
    }

    let mut ips = Vec::new();
    for _ in 0..ancount {
        if pos >= msg.len() {
            break;
        }
        let Some(next) = skip_dns_name(msg, pos) else {
            break;
        };
        if next + 10 > msg.len() {
            break;
        }
        let rtype = u16::from_be_bytes([msg[next], msg[next + 1]]);
        let rclass = u16::from_be_bytes([msg[next + 2], msg[next + 3]]);
        let rdlen = u16::from_be_bytes([msg[next + 8], msg[next + 9]]) as usize;
        pos = next + 10;
        if pos + rdlen > msg.len() {
            break;
        }
        if rtype == 1 && rclass == 1 && rdlen == 4 {
            let ip = Ipv4Addr::new(msg[pos], msg[pos + 1], msg[pos + 2], msg[pos + 3]);
            let first = ip.octets()[0];
            if first != 0 && first < 224 && !ips.contains(&ip) {
                ips.push(ip);
            }
        }
        pos += rdlen;
    }
    ips
}

fn udp_dns_resolve_v4(host: &str, max_wait: Duration) -> Vec<IpAddr> {
    let servers = collect_dns_servers();
    if servers.is_empty() {
        return Vec::new();
    }
    let txid = {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos() as u16)
            .unwrap_or(0x5a3c);
        if nanos == 0 { 0x5a3c } else { nanos }
    };
    let Some(query) = build_dns_a_query(host, txid) else {
        return Vec::new();
    };
    let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else {
        return Vec::new();
    };
    let _ = sock.set_read_timeout(Some(Duration::from_millis(200)));

    for srv in &servers {
        let _ = sock.send_to(&query, SocketAddr::new(IpAddr::V4(*srv), 53));
    }

    let deadline = Instant::now() + max_wait.min(Duration::from_millis(1800));
    let mut rbuf = [0u8; 1500];
    while Instant::now() < deadline {
        match sock.recv(&mut rbuf) {
            Ok(n) => {
                let v4s = parse_dns_a_response(&rbuf[..n], txid);
                if !v4s.is_empty() {
                    return v4s.into_iter().map(IpAddr::V4).collect();
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                if Instant::now() >= deadline {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    Vec::new()
}

pub fn resolve_host_addrs(host: &str, port: u16, budget: Duration) -> Result<Vec<SocketAddr>, ureq::Error> {
    let clean = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);

    if let Ok(ip) = clean.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }

    let hosts_ips = lookup_etc_hosts(clean);
    if !hosts_ips.is_empty() {
        return Ok(hosts_ips
            .into_iter()
            .map(|ip| SocketAddr::new(ip, port))
            .collect());
    }

    // On OpenWrt / Allwinner Tina Linux (TrimUI Brick), `/tmp/resolv.conf.auto` holds real DHCP DNS
    // while glibc `libnss_dns.so.2` may be absent or `/etc/resolv.conf` may point to dead 127.0.0.1.
    let prefer_udp_first = cfg!(all(target_os = "linux", not(target_os = "android")))
        && Path::new("/tmp/resolv.conf.auto").exists();

    if prefer_udp_first {
        let udp_ips = udp_dns_resolve_v4(clean, budget);
        if !udp_ips.is_empty() {
            return Ok(udp_ips
                .into_iter()
                .map(|ip| SocketAddr::new(ip, port))
                .collect());
        }
    }

    if let Ok(iter) = (clean, port).to_socket_addrs() {
        let mut v: Vec<SocketAddr> = iter.collect();
        // Prefer IPv4 first on embedded Linux networks where IPv6 routes are frequently link-local only
        v.sort_by_key(|sa| if sa.is_ipv4() { 0u8 } else { 1u8 });
        if !v.is_empty() {
            return Ok(v);
        }
    }

    if !prefer_udp_first {
        let udp_ips = udp_dns_resolve_v4(clean, budget);
        if !udp_ips.is_empty() {
            return Ok(udp_ips
                .into_iter()
                .map(|ip| SocketAddr::new(ip, port))
                .collect());
        }
    }

    Err(ureq::Error::HostNotFound)
}

impl Resolver for UipodResolver {
    fn resolve(
        &self,
        uri: &Uri,
        _config: &Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let host = uri.host().ok_or(ureq::Error::HostNotFound)?;
        let port = uri
            .port_u16()
            .unwrap_or_else(|| default_port_for_scheme(uri));

        if ensure_network_available_for_host(host).is_err() {
            return Err(ureq::Error::Io(std::io::Error::new(
                std::io::ErrorKind::NetworkUnreachable,
                "No Wi-Fi connection",
            )));
        }

        let budget = match timeout.after {
            ureq::unversioned::transport::time::Duration::Exact(d) => d,
            ureq::unversioned::transport::time::Duration::NotHappening => {
                Duration::from_millis(1800)
            }
        };
        let addrs = resolve_host_addrs(host, port, budget)?;
        let mut out = self.empty();
        for sa in addrs.into_iter().take(16) {
            out.push(sa);
        }
        if out.is_empty() {
            return Err(ureq::Error::HostNotFound);
        }
        Ok(out)
    }
}
