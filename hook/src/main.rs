use mpluscode_core::hooks::{HookRequest, HookResponse, MAX_PAYLOAD};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

const DEADLINE: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_RESPONSE: usize = 1024 * 1024;
/// Hard stop for reading stdin, so a runaway pipe cannot exhaust memory.
const MAX_STDIN: usize = 4 * MAX_PAYLOAD;

/// Default gateway (IPv4, dotted) from the text of `/proc/net/route`.
/// The Gateway column is little-endian hex.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn gateway_from_route(text: &str) -> Option<String> {
    for line in text.lines() {
        let mut cols = line.split_whitespace();
        let (_iface, dest, gw) = (cols.next()?, cols.next()?, cols.next()?);
        if dest != "00000000" {
            continue;
        }
        let Ok(n) = u32::from_str_radix(gw, 16) else { continue };
        if n == 0 {
            continue;
        }
        return Some(Ipv4Addr::from(n.to_le_bytes()).to_string());
    }
    None
}

#[cfg(target_os = "linux")]
fn gateway() -> Option<String> {
    gateway_from_route(&std::fs::read_to_string("/proc/net/route").ok()?)
}

#[cfg(not(target_os = "linux"))]
fn gateway() -> Option<String> {
    None
}

fn read_payload() -> Option<serde_json::Value> {
    let mut buf = Vec::new();
    std::io::stdin().lock().take(MAX_STDIN as u64 + 1).read_to_end(&mut buf).ok()?;
    if buf.len() > MAX_STDIN {
        return None;
    }
    if buf.iter().all(u8::is_ascii_whitespace) {
        return Some(serde_json::json!({}));
    }
    let mut v: serde_json::Value = serde_json::from_slice(&buf).ok()?;
    if buf.len() > MAX_PAYLOAD {
        v.as_object_mut()?.remove("tool_response");
        if serde_json::to_vec(&v).ok()?.len() > MAX_PAYLOAD {
            return None;
        }
    }
    Some(v)
}

fn remaining(start: Instant) -> Option<Duration> {
    DEADLINE.checked_sub(start.elapsed()).filter(|d| !d.is_zero())
}

fn connect(addr: &str, start: Instant) -> Option<TcpStream> {
    let port = addr.rsplit_once(':')?.1.to_string();
    let mut candidates: Vec<SocketAddr> = addr.to_socket_addrs().ok()?.collect();
    if let Some(gw) = gateway() {
        if let Ok(it) = format!("{gw}:{port}").to_socket_addrs() {
            candidates.extend(it);
        }
    }
    for a in candidates {
        let t = remaining(start)?.min(CONNECT_TIMEOUT);
        if let Ok(s) = TcpStream::connect_timeout(&a, t) {
            return Some(s);
        }
    }
    None
}

fn exchange(addr: &str, req: &HookRequest, start: Instant) -> Option<HookResponse> {
    let mut s = connect(addr, start)?;
    let mut line = serde_json::to_vec(req).ok()?;
    line.push(b'\n');
    s.set_write_timeout(Some(remaining(start)?)).ok()?;
    s.write_all(&line).ok()?;
    let mut resp = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        s.set_read_timeout(Some(remaining(start)?)).ok()?;
        let n = s.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        resp.extend_from_slice(&chunk[..n]);
        if let Some(i) = resp.iter().position(|&b| b == b'\n') {
            resp.truncate(i);
            break;
        }
        if resp.len() > MAX_RESPONSE {
            return None;
        }
    }
    if resp.len() > MAX_RESPONSE {
        return None;
    }
    serde_json::from_slice(&resp).ok()
}

fn run() -> Option<()> {
    let start = Instant::now();
    let event = std::env::args().nth(1)?;
    let addr = std::env::var("MPLUSCODE_HOOK_ADDR").ok().filter(|s| !s.is_empty())?;
    let token = std::env::var("MPLUSCODE_HOOK_TOKEN").ok().filter(|s| !s.is_empty())?;
    let payload = read_payload()?;
    let req = HookRequest { token, event: event.clone(), payload };
    let resp = exchange(&addr, &req, start)?;
    if event == "UserPromptSubmit" {
        if let Some(c) = resp.context {
            println!("{c}");
        }
    }
    Some(())
}

fn main() {
    // Every failure is silent: Claude shows hook stderr to the user.
    let _ = run();
}

#[cfg(test)]
mod tests {
    use super::*;
    const ROUTE: &str = "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\n\
eth0\t00000000\t01A0A8C0\t0003\t0\t0\t0\t00000000\t0\t0\t0\n\
eth0\t00A0A8C0\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0\n";
    #[test]
    fn gateway_parsed_little_endian() {
        assert_eq!(gateway_from_route(ROUTE).as_deref(), Some("192.168.160.1"));
    }
    #[test]
    fn gateway_absent() {
        assert_eq!(gateway_from_route("Iface\tDestination\tGateway\n"), None);
        assert_eq!(gateway_from_route("eth0\t00000000\t00000000\t0001\n"), None);
    }
}
