//! TCP server for `mpluscode-hook`: a token line, then one JSON line request; one JSON line
//! response per connection (protocol in `mpluscode_core::hooks`). Std threads with blocking sockets: the accept loop hands every connection to
//! its own thread (read timeout 15 s), so a slow or silent client never blocks the others.

use mpluscode_core::{parse_hook, HookEvent, HookRequest, HookResponse, MAX_PAYLOAD, MAX_TOKEN_LINE};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

/// Longest request line accepted (payload plus the envelope).
pub const MAX_LINE: usize = MAX_PAYLOAD + 4096;
const READ_TIMEOUT: Duration = Duration::from_secs(15);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// Connections served at the same time; more are closed at once.
const MAX_CONNECTIONS: usize = 64;

/// Gets each parsed hook event; returns the context line for `PromptSubmitted`.
pub type Handler = Arc<dyn Fn(HookEvent) -> Option<String> + Send + Sync>;
type OnRequest = Arc<dyn Fn(&str) + Send + Sync>;
/// The token requests must send; replaced at every agent launch (`set_token`).
type Token = Arc<RwLock<Arc<str>>>;

pub struct HookServer {
    addrs: Vec<SocketAddr>,
    stop: Arc<AtomicBool>,
    token: Token,
}

impl HookServer {
    /// Binds every address of `bind` (all on one port: the first gets a free one; an address
    /// that cannot take that port is skipped, the first must bind). Never use 0.0.0.0.
    /// Returns the server and the first bound address.
    pub fn start(
        token: String,
        bind: Vec<IpAddr>,
        handler: impl Fn(HookEvent) -> Option<String> + Send + Sync + 'static,
    ) -> io::Result<(HookServer, SocketAddr)> {
        Self::start_inner(token, bind, Arc::new(|_: &str| {}), Arc::new(handler))
    }

    fn start_inner(token: String, bind: Vec<IpAddr>, on_request: OnRequest, handler: Handler) -> io::Result<(HookServer, SocketAddr)> {
        let first = *bind.first().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no address to bind"))?;
        if bind.iter().any(IpAddr::is_unspecified) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "refusing to bind an unspecified address"));
        }
        let main = TcpListener::bind(SocketAddr::new(first, 0))?;
        let port = main.local_addr()?.port();
        let mut listeners = vec![main];
        for ip in &bind[1..] {
            match TcpListener::bind(SocketAddr::new(*ip, port)) {
                Ok(l) => listeners.push(l),
                Err(e) => eprintln!("M+Code: hook server: cannot bind {ip}:{port}: {e}"),
            }
        }
        let addrs = listeners.iter().map(|l| l.local_addr()).collect::<io::Result<Vec<_>>>()?;
        let stop = Arc::new(AtomicBool::new(false));
        let token: Token = Arc::new(RwLock::new(token.into()));
        let active = Arc::new(AtomicUsize::new(0));
        for l in listeners {
            let (stop, handler, token, active) = (stop.clone(), handler.clone(), token.clone(), active.clone());
            let on_request = on_request.clone();
            std::thread::Builder::new()
                .name("mpluscode-hook-accept".into())
                .spawn(move || accept_loop(l, stop, on_request, handler, token, active))?;
        }
        let first_addr = addrs[0];
        Ok((HookServer { addrs, stop, token }, first_addr))
    }

    /// Replaces the token: from now on requests with the old one are dropped (a delayed hook
    /// from a replaced agent, or from the previous course's).
    pub fn set_token(&self, token: String) {
        *self.token.write().unwrap() = token.into();
    }

    /// Bound addresses (the first one goes into `MPLUSCODE_HOOK_ADDR`).
    pub fn addrs(&self) -> &[SocketAddr] {
        &self.addrs
    }

    /// As `start`; `on_request` gets the event name of every request with the right token,
    /// also of events `parse_hook` does not know (such as `SessionStart`).
    pub fn start_observed(
        token: String,
        bind: Vec<IpAddr>,
        on_request: impl Fn(&str) + Send + Sync + 'static,
        handler: impl Fn(HookEvent) -> Option<String> + Send + Sync + 'static,
    ) -> io::Result<(HookServer, SocketAddr)> {
        Self::start_inner(token, bind, Arc::new(on_request), Arc::new(handler))
    }

    /// Stops accepting (idempotent). Connections already accepted finish.
    pub fn stop(&self) {
        if self.stop.swap(true, Ordering::SeqCst) {
            return;
        }
        // Wake each blocked accept() so its loop sees the flag and drops the listener.
        for a in &self.addrs {
            let _ = TcpStream::connect_timeout(a, Duration::from_millis(200));
        }
    }
}

impl Drop for HookServer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The IPv4 address of the WSL virtual adapter (`vEthernet (WSL...)`), if any.
pub fn wsl_adapter_ip(ifaces: &[(String, IpAddr)]) -> Option<IpAddr> {
    ifaces.iter().find(|(name, ip)| name.starts_with("vEthernet (WSL") && ip.is_ipv4()).map(|(_, ip)| *ip)
}

/// Addresses to bind on this host: loopback, plus the WSL adapter on Windows.
pub fn bind_addrs() -> Vec<IpAddr> {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut v = vec![IpAddr::V4(Ipv4Addr::LOCALHOST)];
    #[cfg(windows)]
    {
        let ifaces: Vec<(String, IpAddr)> = if_addrs::get_if_addrs()
            .map(|l| l.into_iter().map(|i| (i.name.clone(), i.ip())).collect())
            .unwrap_or_default();
        if let Some(ip) = wsl_adapter_ip(&ifaces).filter(|ip| !ip.is_unspecified() && !ip.is_loopback()) {
            v.push(ip);
        }
    }
    v
}

fn accept_loop(l: TcpListener, stop: Arc<AtomicBool>, on_request: OnRequest, handler: Handler, token: Token, active: Arc<AtomicUsize>) {
    for conn in l.incoming() {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let Ok(stream) = conn else { continue };
        if active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
            active.fetch_sub(1, Ordering::SeqCst);
            continue; // dropped: closed
        }
        let (handler, token, active2, on_request) = (handler.clone(), token.clone(), active.clone(), on_request.clone());
        let spawned = std::thread::Builder::new().name("mpluscode-hook-conn".into()).spawn(move || {
            serve(stream, &on_request, &handler, &token);
            active2.fetch_sub(1, Ordering::SeqCst);
        });
        if spawned.is_err() {
            active.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Reads the token line (at most `MAX_TOKEN_LINE` bytes), then, only with the right token,
/// the request line. A bad token, bad JSON or an oversize line closes the connection without
/// a reply.
fn serve(stream: TcpStream, on_request: &OnRequest, handler: &Handler, token: &Token) {
    let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
    let mut r = BufReader::new(&stream);
    let Some(sent) = read_line(&mut r, MAX_TOKEN_LINE) else { return };
    // The token current when the request arrives.
    let current = token.read().unwrap().clone();
    if !token_eq(&sent, current.as_bytes()) {
        return;
    }
    let Some(line) = read_line(&mut r, MAX_LINE) else { return };
    let Ok(req) = serde_json::from_slice::<HookRequest>(&line) else { return };
    on_request(&req.event);
    let context = parse_hook(&req.event, &req.payload).and_then(|e| handler(e));
    let Ok(mut out) = serde_json::to_vec(&HookResponse { context }) else { return };
    out.push(b'\n');
    let mut w = &stream;
    let _ = w.write_all(&out);
    let _ = w.flush();
}

/// The next line (without `\n`, or up to EOF); `None` when longer than `max` (no more than
/// `max + 1` bytes are read), on a read error or a timeout.
fn read_line(r: &mut impl BufRead, max: usize) -> Option<Vec<u8>> {
    let mut line = Vec::new();
    r.by_ref().take(max as u64 + 1).read_until(b'\n', &mut line).ok()?;
    if line.last() == Some(&b'\n') {
        line.pop();
    }
    (line.len() <= max).then_some(line)
}

/// Constant-time comparison; an empty expected token never matches.
fn token_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() || b.is_empty() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;
    use std::time::Instant;

    fn server(token: &str) -> (HookServer, SocketAddr, Arc<Mutex<Vec<HookEvent>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s2 = seen.clone();
        let (srv, addr) = HookServer::start(token.into(), vec![IpAddr::V4(Ipv4Addr::LOCALHOST)], move |e| {
            s2.lock().unwrap().push(e.clone());
            match e {
                HookEvent::PromptSubmitted { .. } => Some("CTX line".into()),
                _ => None,
            }
        })
        .unwrap();
        (srv, addr, seen)
    }

    fn send_raw(addr: SocketAddr, bytes: &[u8]) -> Vec<u8> {
        let mut s = TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let _ = s.write_all(bytes);
        let mut out = Vec::new();
        let _ = s.read_to_end(&mut out);
        out
    }

    fn request(token: &str, event: &str, payload: serde_json::Value) -> Vec<u8> {
        mpluscode_core::encode_request(token, &HookRequest { event: event.into(), payload }).unwrap()
    }

    fn valid_answered(addr: SocketAddr) {
        let out = send_raw(addr, &request("tok", "UserPromptSubmit", json!({"session_id": "s"})));
        let line = String::from_utf8(out).unwrap();
        assert!(line.ends_with('\n'), "{line:?}");
        let r: HookResponse = serde_json::from_str(line.trim_end()).unwrap();
        assert_eq!(r.context.as_deref(), Some("CTX line"));
    }

    #[test]
    fn prompt_routed_and_context_returned() {
        let (_srv, addr, seen) = server("tok");
        assert_eq!(addr.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert_ne!(addr.port(), 0);
        valid_answered(addr);
        assert_eq!(seen.lock().unwrap()[0], HookEvent::PromptSubmitted { session_id: Some("s".into()) });
        // Other events get a null context.
        let out = send_raw(addr, &request("tok", "Stop", json!({})));
        assert_eq!(String::from_utf8(out).unwrap(), "{\"context\":null}\n");
        // An unknown event is answered too, but not handed on.
        let out = send_raw(addr, &request("tok", "SessionStart", json!({})));
        assert_eq!(String::from_utf8(out).unwrap(), "{\"context\":null}\n");
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[test]
    fn wrong_or_missing_token_closed_then_still_serving() {
        let (_srv, addr, seen) = server("tok");
        assert!(send_raw(addr, &request("nope", "UserPromptSubmit", json!({}))).is_empty());
        assert!(send_raw(addr, &request("", "UserPromptSubmit", json!({}))).is_empty());
        assert!(send_raw(addr, b"{\"event\":\"Stop\",\"payload\":{}}\n").is_empty());
        // The old one-line form with the token inside the JSON is refused too.
        assert!(send_raw(addr, b"{\"token\":\"tok\",\"event\":\"Stop\",\"payload\":{}}\n").is_empty());
        // A token line longer than the cap.
        assert!(send_raw(addr, &request(&"t".repeat(MAX_TOKEN_LINE + 1), "Stop", json!({}))).is_empty());
        assert!(seen.lock().unwrap().is_empty());
        valid_answered(addr);
    }

    #[test]
    fn garbage_line_closed_then_still_serving() {
        let (_srv, addr, seen) = server("tok");
        assert!(send_raw(addr, b"this is not json\n").is_empty());
        assert!(send_raw(addr, &[0xff, 0xfe, 0x00, b'\n']).is_empty());
        assert!(seen.lock().unwrap().is_empty());
        valid_answered(addr);
    }

    #[test]
    fn oversize_line_closed_then_still_serving() {
        let (_srv, addr, seen) = server("tok");
        // A valid request whose line exceeds the cap.
        let big = "x".repeat(MAX_LINE);
        let out = send_raw(addr, &request("tok", "Stop", json!({ "pad": big })));
        assert!(out.is_empty());
        // Endless bytes without a newline.
        let out = send_raw(addr, &vec![b'a'; MAX_LINE + 10]);
        assert!(out.is_empty());
        assert!(seen.lock().unwrap().is_empty());
        valid_answered(addr);
    }

    /// Before the token is verified the server reads a few bytes only: a client without the
    /// token cannot make it buffer megabytes (64 such clients pinned ~512 MiB).
    #[test]
    fn unauthenticated_client_is_cut_off_after_a_small_read() {
        let (_srv, addr, seen) = server("tok");
        for junk in [vec![b'a'; 64 * 1024], [b"nope\n".as_slice(), &vec![b'a'; 64 * 1024]].concat()] {
            let mut s = TcpStream::connect(addr).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let _ = s.write_all(&junk);
            // The connection stays open on our side: only the server can end it.
            let t = Instant::now();
            let mut buf = [0u8; 16];
            let r = s.read(&mut buf);
            let closed = matches!(r, Ok(0)) || r.as_ref().is_err_and(|e| e.kind() == io::ErrorKind::ConnectionReset);
            assert!(closed && t.elapsed() < Duration::from_secs(2), "not cut off: {r:?} after {:?}", t.elapsed());
        }
        assert!(seen.lock().unwrap().is_empty());
        valid_answered(addr);
    }

    #[test]
    fn silent_client_does_not_block_others() {
        let (_srv, addr, _) = server("tok");
        let _idle = TcpStream::connect(addr).unwrap();
        let _idle2 = TcpStream::connect(addr).unwrap();
        let t = Instant::now();
        valid_answered(addr);
        assert!(t.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn every_accepted_request_is_reported() {
        let names = Arc::new(Mutex::new(Vec::<String>::new()));
        let n2 = names.clone();
        let (_srv, addr) = HookServer::start_observed(
            "tok".into(),
            vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
            move |e| n2.lock().unwrap().push(e.to_string()),
            |_| None,
        )
        .unwrap();
        let out = send_raw(addr, &request("tok", "SessionStart", json!({"session_id": "s"})));
        assert_eq!(String::from_utf8(out).unwrap(), "{\"context\":null}\n");
        send_raw(addr, &request("bad", "Stop", json!({})));
        send_raw(addr, &request("tok", "Stop", json!({})));
        assert_eq!(*names.lock().unwrap(), ["SessionStart", "Stop"]);
    }

    #[test]
    fn handler_does_not_block_accept() {
        let gate = Arc::new(AtomicBool::new(false));
        let g2 = gate.clone();
        let (_srv, addr) = HookServer::start("tok".into(), vec![IpAddr::V4(Ipv4Addr::LOCALHOST)], move |e| {
            if matches!(e, HookEvent::Stopped { .. }) {
                while !g2.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            Some("ok".into())
        })
        .unwrap();
        let slow = std::thread::spawn(move || send_raw(addr, &request("tok", "Stop", json!({}))));
        std::thread::sleep(Duration::from_millis(100));
        let t = Instant::now();
        let out = send_raw(addr, &request("tok", "UserPromptSubmit", json!({})));
        assert!(t.elapsed() < Duration::from_secs(2));
        assert_eq!(String::from_utf8(out).unwrap(), "{\"context\":\"ok\"}\n");
        gate.store(true, Ordering::SeqCst);
        assert_eq!(String::from_utf8(slow.join().unwrap()).unwrap(), "{\"context\":\"ok\"}\n");
    }

    #[test]
    fn stop_closes_listener() {
        let (srv, addr, _) = server("tok");
        srv.stop();
        std::thread::sleep(Duration::from_millis(100));
        let r = TcpStream::connect_timeout(&addr, Duration::from_millis(500));
        if let Ok(mut s) = r {
            // Accepted by the OS backlog at most; never answered.
            s.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
            let _ = s.write_all(&request("tok", "UserPromptSubmit", json!({})));
            let mut out = Vec::new();
            let _ = s.read_to_end(&mut out);
            assert!(out.is_empty());
        }
    }

    #[test]
    fn never_binds_unspecified() {
        let r = HookServer::start("t".into(), vec![IpAddr::V4(Ipv4Addr::UNSPECIFIED)], |_| None);
        assert!(r.is_err());
    }

    #[test]
    fn wsl_adapter_found_by_name() {
        let v4 = |a, b, c, d| IpAddr::V4(Ipv4Addr::new(a, b, c, d));
        let ifaces = vec![
            ("Ethernet".to_string(), v4(192, 168, 1, 5)),
            ("vEthernet (WSL (Hyper-V firewall))".to_string(), "fe80::1".parse().unwrap()),
            ("vEthernet (WSL (Hyper-V firewall))".to_string(), v4(172, 20, 0, 1)),
        ];
        assert_eq!(wsl_adapter_ip(&ifaces), Some(v4(172, 20, 0, 1)));
        assert_eq!(wsl_adapter_ip(&[("vEthernet (WSL)".into(), v4(172, 1, 2, 3))]), Some(v4(172, 1, 2, 3)));
        assert_eq!(wsl_adapter_ip(&[("vEthernet (Default Switch)".into(), v4(172, 9, 9, 9))]), None);
        assert_eq!(wsl_adapter_ip(&[]), None);
    }

    #[test]
    fn bind_addrs_start_with_loopback() {
        let a = bind_addrs();
        assert_eq!(a[0], IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert!(a.iter().all(|ip| !ip.is_unspecified()));
        if !cfg!(windows) {
            assert_eq!(a.len(), 1);
        }
    }
}
