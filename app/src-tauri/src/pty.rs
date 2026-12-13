//! The agent's pseudo terminal (portable-pty: a Unix pty, ConPTY on Windows).
//! Output is read on a thread and coalesced into UTF-8 strings of at most `MAX_CHUNK` bytes,
//! flushed every `FLUSH_EVERY` or when full.

use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize};
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub const MAX_CHUNK: usize = 16 * 1024;
pub const FLUSH_EVERY: Duration = Duration::from_millis(16);
/// Between SIGHUP/SIGTERM and SIGKILL when stopping the agent.
pub const KILL_GRACE: Duration = Duration::from_secs(1);
/// After the child exits, how long to wait for its last output before reporting the exit.
const DRAIN_WAIT: Duration = Duration::from_secs(1);

/// Bytes at the end of `b` that start a UTF-8 sequence not yet complete (0..=3).
pub fn incomplete_tail_len(b: &[u8]) -> usize {
    // Look back over at most 3 continuation bytes for the lead byte.
    for back in 1..=b.len().min(4) {
        let i = b.len() - back;
        let x = b[i];
        if x & 0xC0 == 0x80 {
            continue; // continuation byte
        }
        let need = match x {
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            _ => return 0, // ASCII or invalid lead: nothing to wait for
        };
        return if back < need { back } else { 0 };
    }
    0
}

/// Largest cut <= `max` that does not split a character of `b`.
fn boundary(b: &[u8], max: usize) -> usize {
    if b.len() <= max {
        return b.len();
    }
    let mut cut = max;
    while cut > 0 && max - cut < 3 && b[cut] & 0xC0 == 0x80 {
        cut -= 1;
    }
    if cut == 0 || b[cut] & 0xC0 == 0x80 {
        max // no boundary nearby (invalid bytes): cut anyway, lossy
    } else {
        cut
    }
}

/// Turns a byte stream into strings: never splits a UTF-8 sequence, invalid bytes become U+FFFD.
#[derive(Default)]
pub struct Utf8Chunker {
    pending: Vec<u8>,
}

impl Utf8Chunker {
    pub fn push(&mut self, b: &[u8]) {
        self.pending.extend_from_slice(b);
    }

    pub fn len(&self) -> usize {
        self.pending.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// Everything pending except an incomplete trailing sequence, in pieces of at most `max`
    /// bytes of input, each cut on a character boundary.
    pub fn take(&mut self, max: usize) -> Vec<String> {
        let keep = incomplete_tail_len(&self.pending);
        let ready = self.pending.len() - keep;
        let mut out = Vec::new();
        let mut start = 0;
        while start < ready {
            let n = boundary(&self.pending[start..ready], max.max(1));
            out.push(String::from_utf8_lossy(&self.pending[start..start + n]).into_owned());
            start += n;
        }
        self.pending.drain(..ready);
        out
    }

    /// Like `take`, but also the incomplete tail (as U+FFFD): the stream ended.
    pub fn finish(&mut self, max: usize) -> Vec<String> {
        let mut out = self.take(max);
        if !self.pending.is_empty() {
            out.push(String::from_utf8_lossy(&self.pending).into_owned());
            self.pending.clear();
        }
        out
    }
}

pub struct PtySpec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    /// The complete environment of the child.
    pub env: BTreeMap<String, String>,
    pub cols: u16,
    pub rows: u16,
}

/// A running child in a pty. Dropping it closes the pty.
pub struct Pty {
    master: Mutex<Box<dyn MasterPty + Send>>,
    writer: Mutex<Box<dyn Write + Send>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    pid: Option<u32>,
    /// Set by the waiter thread once the child has been reaped.
    exited: Arc<(Mutex<bool>, Condvar)>,
}

/// Waits until `exited` is set or `t` passed; true if exited.
fn wait_exited(exited: &(Mutex<bool>, Condvar), t: Duration) -> bool {
    let (m, cv) = exited;
    let g = m.lock().unwrap();
    let (g, _) = cv.wait_timeout_while(g, t, |done| !*done).unwrap();
    *g
}

/// SIGKILL for the agent's process group after `KILL_GRACE` (also hits children that
/// outlive or ignore the softer signals).
#[cfg(unix)]
fn kill_group_after_grace(pgid: libc::pid_t, exited: &(Mutex<bool>, Condvar)) {
    wait_exited(exited, KILL_GRACE);
    // SAFETY: plain syscall; pgid > 1 checked by the caller.
    unsafe { libc::killpg(pgid, libc::SIGKILL) };
}

impl Pty {
    /// Starts `spec`. `on_output` gets the coalesced output; `on_exit` gets the exit code
    /// (`None` for a signal) and the run time, after the output has been delivered.
    pub fn spawn(
        spec: PtySpec,
        on_output: impl FnMut(String) + Send + 'static,
        on_exit: impl FnOnce(Option<i32>, Duration) + Send + 'static,
    ) -> io::Result<Pty> {
        let pair = portable_pty::native_pty_system().openpty(size(spec.cols, spec.rows)).map_err(io::Error::other)?;
        let mut cmd = CommandBuilder::new(&spec.program);
        cmd.args(&spec.args);
        if let Some(cwd) = &spec.cwd {
            cmd.cwd(cwd);
        }
        cmd.env_clear();
        for (k, v) in &spec.env {
            cmd.env(k, v);
        }
        let started = Instant::now();
        let mut child = pair.slave.spawn_command(cmd).map_err(io::Error::other)?;
        // The child holds its own copy; ours would keep the reader from seeing EOF.
        drop(pair.slave);
        let killer = child.clone_killer();
        let pid = child.process_id();
        let exited = Arc::new((Mutex::new(false), Condvar::new()));
        let exited_w = exited.clone();
        let reader = pair.master.try_clone_reader().map_err(io::Error::other)?;
        let writer = pair.master.take_writer().map_err(io::Error::other)?;

        let (bytes_tx, bytes_rx) = mpsc::channel::<Vec<u8>>();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        std::thread::Builder::new().name("mpluscode-pty-read".into()).spawn(move || read_loop(reader, bytes_tx))?;
        std::thread::Builder::new()
            .name("mpluscode-pty-emit".into())
            .spawn(move || {
                emit_loop(bytes_rx, on_output);
                let _ = done_tx.send(());
            })?;
        std::thread::Builder::new().name("mpluscode-pty-wait".into()).spawn(move || {
            let status = child.wait();
            let run_time = started.elapsed();
            *exited_w.0.lock().unwrap() = true;
            exited_w.1.notify_all();
            // Let the last output through first (on ConPTY the reader may only end once the
            // pty is closed, hence the bound).
            let _ = done_rx.recv_timeout(DRAIN_WAIT);
            let code = match status {
                Ok(s) if s.signal().is_none() => Some(s.exit_code() as i32),
                _ => None,
            };
            on_exit(code, run_time);
        })?;
        Ok(Pty { master: Mutex::new(pair.master), writer: Mutex::new(writer), killer: Mutex::new(killer), pid, exited })
    }

    pub fn write(&self, data: &[u8]) -> io::Result<()> {
        let mut w = self.writer.lock().unwrap();
        w.write_all(data)?;
        w.flush()
    }

    pub fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        self.master.lock().unwrap().resize(size(cols, rows)).map_err(io::Error::other)
    }

    /// The child's process id (it leads its own process group).
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    /// Stops the child without blocking: on Unix SIGHUP and SIGTERM to its process group
    /// (the pty child leads its own session), SIGKILL to the group after `KILL_GRACE`.
    /// On Windows portable-pty's killer (TerminateProcess).
    pub fn kill(&self) -> io::Result<()> {
        self.terminate(false)
    }

    /// As `kill`, but waits for the escalation and (up to another `KILL_GRACE`) for the
    /// child to be reaped (app quit).
    pub fn kill_blocking(&self) -> io::Result<()> {
        self.terminate(true)?;
        wait_exited(&self.exited, KILL_GRACE);
        Ok(())
    }

    fn terminate(&self, blocking: bool) -> io::Result<()> {
        #[cfg(unix)]
        if let Some(pgid) = self.pid.map(|p| p as libc::pid_t).filter(|p| *p > 1) {
            // SAFETY: plain syscalls on our own child's process group.
            unsafe {
                libc::killpg(pgid, libc::SIGHUP);
                libc::killpg(pgid, libc::SIGTERM);
            }
            let exited = self.exited.clone();
            if blocking {
                kill_group_after_grace(pgid, &exited);
            } else {
                std::thread::Builder::new()
                    .name("mpluscode-pty-kill".into())
                    .spawn(move || kill_group_after_grace(pgid, &exited))?;
            }
            return Ok(());
        }
        let _ = blocking;
        self.killer.lock().unwrap().kill()
    }
}

fn size(cols: u16, rows: u16) -> PtySize {
    PtySize { cols: cols.max(1), rows: rows.max(1), pixel_width: 0, pixel_height: 0 }
}

fn read_loop(mut reader: Box<dyn Read + Send>, tx: mpsc::Sender<Vec<u8>>) {
    let mut buf = vec![0u8; MAX_CHUNK];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break, // EIO on Linux once the child is gone
        }
    }
}

/// Coalesces reads: a chunk goes out `FLUSH_EVERY` after its first byte arrived, or as soon
/// as `MAX_CHUNK` bytes are pending.
fn emit_loop(rx: mpsc::Receiver<Vec<u8>>, mut on_output: impl FnMut(String)) {
    let mut c = Utf8Chunker::default();
    'outer: while let Ok(first) = rx.recv() {
        c.push(&first);
        let deadline = Instant::now() + FLUSH_EVERY;
        while c.len() < MAX_CHUNK {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            match rx.recv_timeout(left) {
                Ok(b) => c.push(&b),
                Err(mpsc::RecvTimeoutError::Timeout) => break,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    for s in c.finish(MAX_CHUNK) {
                        on_output(s);
                    }
                    break 'outer;
                }
            }
        }
        for s in c.take(MAX_CHUNK) {
            on_output(s);
        }
    }
    for s in c.finish(MAX_CHUNK) {
        on_output(s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_lengths() {
        assert_eq!(incomplete_tail_len(b"abc"), 0);
        assert_eq!(incomplete_tail_len(b""), 0);
        let ae = "ä".as_bytes(); // 2 bytes
        let euro = "€".as_bytes(); // 3 bytes
        let smile = "😀".as_bytes(); // 4 bytes
        assert_eq!(incomplete_tail_len(&ae[..1]), 1);
        assert_eq!(incomplete_tail_len(ae), 0);
        assert_eq!(incomplete_tail_len(&euro[..2]), 2);
        assert_eq!(incomplete_tail_len(&[b'x', smile[0], smile[1], smile[2]]), 3);
        assert_eq!(incomplete_tail_len(smile), 0);
        // A stray continuation byte is invalid, not incomplete.
        assert_eq!(incomplete_tail_len(&[b'a', 0x80]), 0);
    }

    #[test]
    fn sequence_split_across_reads() {
        let mut c = Utf8Chunker::default();
        let s = "Jörg €😀".as_bytes();
        let mut out = String::new();
        for b in s {
            c.push(&[*b]);
            out.extend(c.take(MAX_CHUNK));
        }
        assert_eq!(out, "Jörg €😀");
        assert_eq!(c.len(), 0);
    }

    #[test]
    fn pieces_at_most_max_on_boundaries() {
        let text = "ä".repeat(10_000); // 20_000 bytes
        let mut c = Utf8Chunker::default();
        c.push(text.as_bytes());
        let parts = c.take(MAX_CHUNK);
        assert_eq!(parts.len(), 2);
        assert!(parts.iter().all(|p| p.len() <= MAX_CHUNK && !p.contains('\u{FFFD}')));
        assert_eq!(parts.concat(), text);
        // An odd max forces a cut inside a character: it backs off.
        let mut c = Utf8Chunker::default();
        c.push("ää".as_bytes());
        assert_eq!(c.take(3), vec!["ä".to_string(), "ä".to_string()]);
    }

    #[test]
    fn invalid_bytes_lossy_and_finish() {
        let mut c = Utf8Chunker::default();
        c.push(&[b'a', 0xff, b'b', 0xe2, 0x82]);
        assert_eq!(c.take(MAX_CHUNK), vec!["a\u{FFFD}b".to_string()]);
        assert_eq!(c.len(), 2);
        assert_eq!(c.finish(MAX_CHUNK), vec!["\u{FFFD}".to_string()]);
        assert!(c.take(MAX_CHUNK).is_empty());
    }

    #[cfg(unix)]
    mod live {
        use super::*;
        use std::sync::{Arc, Mutex};

        fn spec(script: &str) -> PtySpec {
            PtySpec {
                program: "/bin/sh".into(),
                args: vec!["-c".into(), script.into()],
                cwd: Some(std::env::temp_dir()),
                env: std::env::vars().collect(),
                cols: 80,
                rows: 24,
            }
        }

        fn run(script: &str, input: Option<&[u8]>) -> (Vec<String>, Option<i32>) {
            let out = Arc::new(Mutex::new(Vec::new()));
            let o2 = out.clone();
            let (tx, rx) = mpsc::channel();
            let pty = Pty::spawn(spec(script), move |s| o2.lock().unwrap().push(s), move |code, _| {
                tx.send(code).unwrap();
            })
            .unwrap();
            if let Some(i) = input {
                std::thread::sleep(Duration::from_millis(200));
                pty.write(i).unwrap();
            }
            let code = rx.recv_timeout(Duration::from_secs(10)).unwrap();
            let v = out.lock().unwrap().clone();
            (v, code)
        }

        #[test]
        fn output_and_exit_code() {
            let (out, code) = run("printf 'h\\303\\244llo'; exit 3", None);
            assert_eq!(out.concat(), "hällo");
            assert_eq!(code, Some(3));
        }

        #[test]
        fn big_output_coalesced_in_bounded_chunks() {
            let (out, code) = run("head -c 100000 /dev/zero | tr '\\0' a", None);
            assert_eq!(code, Some(0));
            assert!(out.iter().all(|c| c.len() <= MAX_CHUNK), "{:?}", out.iter().map(String::len).collect::<Vec<_>>());
            assert_eq!(out.concat(), "a".repeat(100_000));
            assert!(out.len() < 100, "not coalesced: {} chunks", out.len());
        }

        #[test]
        fn input_reaches_child() {
            let (out, code) = run("read x; echo got:$x", Some(b"hi\r"));
            assert!(out.concat().contains("got:hi"), "{out:?}");
            assert_eq!(code, Some(0));
        }

        fn alive(pid: &str) -> bool {
            let out = std::process::Command::new("ps").args(["-o", "stat=", "-p", pid]).output().unwrap();
            let st = String::from_utf8_lossy(&out.stdout).trim().to_string();
            !st.is_empty() && !st.starts_with('Z')
        }

        #[test]
        fn kill_ends_group_that_ignores_hup_and_term() {
            let out = Arc::new(Mutex::new(String::new()));
            let o2 = out.clone();
            let (tx, rx) = mpsc::channel();
            let script = "trap '' HUP TERM; sleep 60 & echo GC:$!; wait; sleep 60";
            let pty = Pty::spawn(spec(script), move |s| o2.lock().unwrap().push_str(&s), move |code, _| {
                let _ = tx.send(code);
            })
            .unwrap();
            let t = std::time::Instant::now();
            let gc = loop {
                let s = out.lock().unwrap().clone();
                if let Some(i) = s.find("GC:") {
                    let rest: String = s[i + 3..].chars().take_while(char::is_ascii_digit).collect();
                    if !rest.is_empty() && s[i + 3 + rest.len()..].starts_with(['\r', '\n']) {
                        break rest;
                    }
                }
                assert!(t.elapsed() < Duration::from_secs(5), "no grandchild pid: {s:?}");
                std::thread::sleep(Duration::from_millis(20));
            };
            let pid = pty.pid().unwrap().to_string();
            assert!(alive(&pid) && alive(&gc));
            pty.kill().unwrap();
            let code = rx.recv_timeout(Duration::from_secs(3)).expect("child survived kill");
            assert_ne!(code, Some(0));
            let t = std::time::Instant::now();
            while alive(&gc) && t.elapsed() < Duration::from_secs(3) {
                std::thread::sleep(Duration::from_millis(50));
            }
            assert!(!alive(&gc), "grandchild {gc} survived");
            assert!(!alive(&pid));
        }

        #[test]
        fn kill_and_resize() {
            let (tx, rx) = mpsc::channel();
            let pty = Pty::spawn(spec("sleep 30"), |_| {}, move |code, t| tx.send((code, t)).unwrap()).unwrap();
            pty.resize(120, 40).unwrap();
            pty.kill().unwrap();
            let (code, t) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_ne!(code, Some(0));
            assert!(t < Duration::from_secs(5));
        }
    }
}
