use mpluscode_core::hooks::{encode_request, HookRequest, HookResponse, MAX_PAYLOAD};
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

/// Where to connect: `addr`, then (inside WSL only: `WSL_DISTRO_NAME` or `WSL_INTEROP` set)
/// the default gateway on the same port, which is the Windows host under WSL2 NAT. On native
/// Linux the gateway is the LAN router: the token must never go there.
fn candidates(addr: &str, gateway: impl FnOnce() -> Option<String>, env: impl Fn(&str) -> Option<String>) -> Vec<SocketAddr> {
    let mut v: Vec<SocketAddr> = addr.to_socket_addrs().map(|it| it.collect()).unwrap_or_default();
    let in_wsl = ["WSL_DISTRO_NAME", "WSL_INTEROP"].iter().any(|k| env(k).is_some_and(|s| !s.is_empty()));
    if !in_wsl {
        return v;
    }
    let Some((_, port)) = addr.rsplit_once(':') else { return v };
    if let Some(gw) = gateway() {
        if let Ok(it) = format!("{gw}:{port}").to_socket_addrs() {
            v.extend(it);
        }
    }
    v
}

fn connect(addr: &str, start: Instant) -> Option<TcpStream> {
    for a in candidates(addr, gateway, |k| std::env::var(k).ok()) {
        let t = remaining(start)?.min(CONNECT_TIMEOUT);
        if let Ok(s) = TcpStream::connect_timeout(&a, t) {
            return Some(s);
        }
    }
    None
}

fn exchange(addr: &str, token: &str, req: &HookRequest, start: Instant) -> Option<HookResponse> {
    let line = encode_request(token, req).ok()?;
    let mut s = connect(addr, start)?;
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
    let req = HookRequest { event: event.clone(), payload };
    let resp = exchange(&addr, &token, &req, start)?;
    if event == "UserPromptSubmit" {
        if let Some(c) = resp.context {
            // Not println!: it panics when Claude has closed the pipe (EPIPE).
            let _ = writeln!(std::io::stdout(), "{c}");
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
    fn gateway_tried_only_inside_wsl() {
        let gw = || Some("192.168.1.1".to_string());
        let none = |_: &str| None;
        let loopback: Vec<SocketAddr> = vec!["127.0.0.1:4567".parse().unwrap()];
        // Native Linux: never send the token to the LAN router.
        assert_eq!(candidates("127.0.0.1:4567", gw, none), loopback);
        for var in ["WSL_DISTRO_NAME", "WSL_INTEROP"] {
            let env = |k: &str| (k == var).then(|| "x".to_string());
            let c = candidates("127.0.0.1:4567", gw, env);
            assert_eq!(c, [loopback[0], "192.168.1.1:4567".parse().unwrap()], "{var}");
        }
        // Set but empty counts as unset.
        assert_eq!(candidates("127.0.0.1:4567", gw, |_| Some(String::new())), loopback);
    }

    #[test]
    fn gateway_absent() {
        assert_eq!(gateway_from_route("Iface\tDestination\tGateway\n"), None);
        assert_eq!(gateway_from_route("eth0\t00000000\t00000000\t0001\n"), None);
    }
}
