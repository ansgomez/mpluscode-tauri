use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn run(event: &str, addr: Option<&str>, token: Option<&str>, stdin: &[u8]) -> (String, i32, Duration) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_mpluscode-hook"));
    cmd.arg(event).env_remove("MPLUSCODE_HOOK_ADDR").env_remove("MPLUSCODE_HOOK_TOKEN");
    if let Some(a) = addr {
        cmd.env("MPLUSCODE_HOOK_ADDR", a);
    }
    if let Some(t) = token {
        cmd.env("MPLUSCODE_HOOK_TOKEN", t);
    }
    let start = Instant::now();
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(stdin).ok();
    let mut out = String::new();
    child.stdout.take().unwrap().read_to_string(&mut out).unwrap();
    let mut err = String::new();
    child.stderr.take().unwrap().read_to_string(&mut err).unwrap();
    assert!(err.is_empty(), "stderr must be empty: {err}");
    let code = child.wait().unwrap().code().unwrap();
    (out, code, start.elapsed())
}

/// A fake app: gets the token line and the request line, sends `reply`. The receiver gets
/// the request line, after checking that the token line came first.
fn server(reply: &'static str) -> (String, mpsc::Receiver<String>) {
    server_tok(reply, None)
}

/// As `server`; with `want`, the token line must be exactly that.
fn server_tok(reply: &'static str, want: Option<&'static str>) -> (String, mpsc::Receiver<String>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap().to_string();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        let mut r = BufReader::new(s.try_clone().unwrap());
        let mut token = String::new();
        r.read_line(&mut token).unwrap();
        assert!(token.len() <= mpluscode_core::hooks::MAX_TOKEN_LINE + 1, "{token:?}");
        assert!(!token.trim_end().starts_with('{'), "token line first: {token:?}");
        if let Some(w) = want {
            assert_eq!(token, format!("{w}\n"));
        }
        let mut line = String::new();
        r.read_line(&mut line).unwrap();
        tx.send(line).unwrap();
        writeln!(s, "{reply}").unwrap();
    });
    (addr, rx)
}

#[test]
fn prints_context_for_user_prompt_submit() {
    let (addr, rx) = server_tok(r#"{"context":"X"}"#, Some("tok"));
    let (out, code, _) = run("UserPromptSubmit", Some(&addr), Some("tok"), br#"{"session_id":"s1"}"#);
    assert_eq!(code, 0);
    assert_eq!(out.trim_end(), "X");
    let v: serde_json::Value = serde_json::from_str(&rx.recv().unwrap()).unwrap();
    assert!(v.get("token").is_none(), "the token travels in its own line only");
    assert_eq!(v["event"], "UserPromptSubmit");
    assert_eq!(v["payload"]["session_id"], "s1");
}

#[test]
fn stop_prints_nothing_even_with_context() {
    let (addr, rx) = server(r#"{"context":"X"}"#);
    let (out, code, _) = run("Stop", Some(&addr), Some("tok"), b"{}");
    assert_eq!(code, 0);
    assert_eq!(out, "");
    assert!(rx.recv().unwrap().contains("\"Stop\""));
}

#[test]
fn closed_port_exits_zero_quietly_and_fast() {
    // Port 1 (tcpmux) is closed on test machines. A port freed after binding it could be
    // taken by another test's silent server running in parallel.
    let (out, code, el) = run("UserPromptSubmit", Some("127.0.0.1:1"), Some("t"), b"{}");
    assert_eq!((out.as_str(), code), ("", 0));
    assert!(el < Duration::from_secs(10));
}

#[test]
fn missing_env_exits_immediately() {
    let (out, code, el) = run("UserPromptSubmit", None, None, b"{}");
    assert_eq!((out.as_str(), code), ("", 0));
    assert!(el < Duration::from_secs(2));
    let (out, code, _) = run("UserPromptSubmit", Some("127.0.0.1:1"), None, b"{}");
    assert_eq!((out.as_str(), code), ("", 0));
}

#[test]
fn silent_server_is_cut_off_at_deadline() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
        let (_s, _) = l.accept().unwrap();
        std::thread::sleep(Duration::from_secs(20));
    });
    let (out, code, el) = run("UserPromptSubmit", Some(&addr), Some("t"), b"{}");
    assert_eq!((out.as_str(), code), ("", 0));
    assert!(el >= Duration::from_secs(9) && el < Duration::from_secs(12), "{el:?}");
}

#[test]
fn oversized_payload_drops_tool_response() {
    let (addr, rx) = server(r#"{"context":null}"#);
    let big = "a".repeat(mpluscode_core::hooks::MAX_PAYLOAD + 10);
    let input = serde_json::json!({"session_id":"s","tool_response": big}).to_string();
    let (_, code, _) = run("PostToolUse", Some(&addr), Some("t"), input.as_bytes());
    assert_eq!(code, 0);
    let v: serde_json::Value = serde_json::from_str(&rx.recv().unwrap()).unwrap();
    assert_eq!(v["payload"]["session_id"], "s");
    assert!(v["payload"].get("tool_response").is_none());
}

#[test]
fn oversized_non_json_sends_nothing() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    l.set_nonblocking(true).unwrap();
    let addr = l.local_addr().unwrap().to_string();
    let big = vec![b'x'; mpluscode_core::hooks::MAX_PAYLOAD + 10];
    let (out, code, _) = run("PostToolUse", Some(&addr), Some("t"), &big);
    assert_eq!((out.as_str(), code), ("", 0));
    assert!(l.accept().is_err());
}

/// Claude may close the hook's stdout early: the helper must not panic (exit 101 and a
/// panic message on stderr, which Claude shows).
#[test]
fn closed_stdout_does_not_panic() {
    let (addr, rx) = server(r#"{"context":"X"}"#);
    let mut child = Command::new(env!("CARGO_BIN_EXE_mpluscode-hook"))
        .arg("UserPromptSubmit")
        .env("MPLUSCODE_HOOK_ADDR", &addr)
        .env("MPLUSCODE_HOOK_TOKEN", "tok")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The read end goes away before the helper prints the context.
    drop(child.stdout.take());
    child.stdin.take().unwrap().write_all(b"{}").unwrap();
    rx.recv().unwrap();
    let mut err = String::new();
    child.stderr.take().unwrap().read_to_string(&mut err).unwrap();
    let code = child.wait().unwrap().code();
    assert_eq!((code, err.as_str()), (Some(0), ""));
}
