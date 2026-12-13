//! The app-wide build queue: one worker thread, FIFO, a job equal to a waiting one is dropped.
//! Exit code 75 means "machine busy": the job waits and runs again (as Swift `BuildRunner`).

use mpluscode_core::BuildKind;
use serde::Serialize;
use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// Exit code of a build that found the machine busy.
pub const BUSY_EXIT: i32 = 75;
/// Busy retries after the first run.
pub const MAX_RETRIES: u32 = 12;
pub const RETRY_DELAY: Duration = Duration::from_secs(5);
/// The build log keeps its last 200 KB.
pub const LOG_LIMIT: usize = 200 * 1024;
pub const BUSY_MESSAGE: &str = "machine busy / low memory, retrying";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BuildState {
    Queued,
    Running,
    Busy,
    Ok,
    Failed,
}

/// One build of one output of one deck.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildJob {
    /// The course session the job belongs to (statuses of older ones are dropped).
    pub epoch: u64,
    pub deck_index: usize,
    pub kind: BuildKind,
    /// The program and its arguments (from `wrap_command`).
    pub program: String,
    pub args: Vec<String>,
    /// Extra environment (PATH of the login shell on Unix).
    pub env: Vec<(String, String)>,
}

impl BuildJob {
    fn same(&self, o: &BuildJob) -> bool {
        self.epoch == o.epoch && self.deck_index == o.deck_index && self.kind == o.kind
    }
}

/// Runs one attempt of a job; output goes to `log`. `Ok(None)`: ended without an exit code.
pub trait BuildRunner: Send + Sync + 'static {
    fn run(&self, job: &BuildJob, log: &dyn Fn(&str)) -> io::Result<Option<i32>>;
    /// Stops the running attempt, if any.
    fn cancel(&self) {}
}

pub type StatusFn = Arc<dyn Fn(&BuildJob, BuildState, &str) + Send + Sync>;

/// Text kept to its last `limit` bytes (cut at a character boundary).
#[derive(Default)]
pub struct LogBuffer {
    text: Mutex<String>,
    limit: usize,
}

impl LogBuffer {
    pub fn new(limit: usize) -> Self {
        LogBuffer { text: Mutex::new(String::new()), limit }
    }

    pub fn push(&self, s: &str) {
        let mut t = self.text.lock().unwrap();
        t.push_str(s);
        if t.len() > self.limit {
            let mut cut = t.len() - self.limit;
            while !t.is_char_boundary(cut) {
                cut += 1;
            }
            t.drain(..cut);
        }
    }

    pub fn text(&self) -> String {
        self.text.lock().unwrap().clone()
    }
}

struct QState {
    pending: VecDeque<BuildJob>,
    running: bool,
    stop: bool,
    /// Bumped by `clear`: the running job's waits and retries end.
    cancel_gen: u64,
}

struct Shared {
    q: Mutex<QState>,
    cv: Condvar,
    runner: Arc<dyn BuildRunner>,
    status: StatusFn,
    retry_delay: Duration,
    log: LogBuffer,
}

pub struct BuildQueue {
    shared: Arc<Shared>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl BuildQueue {
    pub fn new(runner: Arc<dyn BuildRunner>, retry_delay: Duration, status: StatusFn) -> Self {
        let shared = Arc::new(Shared {
            q: Mutex::new(QState { pending: VecDeque::new(), running: false, stop: false, cancel_gen: 0 }),
            cv: Condvar::new(),
            runner,
            status,
            retry_delay,
            log: LogBuffer::new(LOG_LIMIT),
        });
        BuildQueue { shared, worker: Mutex::new(None) }
    }

    /// Queues `job` unless an equal job (same epoch, deck and kind) is waiting; true if queued.
    pub fn enqueue(&self, job: BuildJob) -> bool {
        {
            let mut q = self.shared.q.lock().unwrap();
            if q.stop || q.pending.iter().any(|p| p.same(&job)) {
                return false;
            }
            q.pending.push_back(job.clone());
            self.ensure_worker();
            self.shared.cv.notify_all();
        }
        (self.shared.status)(&job, BuildState::Queued, "");
        true
    }

    fn ensure_worker(&self) {
        let mut w = self.worker.lock().unwrap();
        if w.is_none() {
            let shared = self.shared.clone();
            *w = Some(
                std::thread::Builder::new()
                    .name("mpluscode-builds".into())
                    .spawn(move || shared.work())
                    .expect("cannot start the build thread"),
            );
        }
    }

    /// Drops the waiting jobs and cancels the running one (another course was opened).
    pub fn clear(&self) {
        let running = {
            let mut q = self.shared.q.lock().unwrap();
            q.pending.clear();
            q.cancel_gen += 1;
            self.shared.cv.notify_all();
            q.running
        };
        if running {
            self.shared.runner.cancel();
        }
    }

    /// Waits until nothing runs or waits; false after `timeout`.
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let q = self.shared.q.lock().unwrap();
        let (_q, res) = self
            .shared
            .cv
            .wait_timeout_while(q, timeout, |q| q.running || !q.pending.is_empty())
            .unwrap();
        !res.timed_out()
    }

    pub fn log(&self) -> String {
        self.shared.log.text()
    }

    /// Ends the worker (the running attempt is cancelled).
    pub fn shutdown(&self) {
        self.clear();
        {
            let mut q = self.shared.q.lock().unwrap();
            q.stop = true;
            self.shared.cv.notify_all();
        }
        if let Some(h) = self.worker.lock().unwrap().take() {
            let _ = h.join();
        }
    }
}

impl Shared {
    fn work(&self) {
        loop {
            let (job, gen) = {
                let mut q = self.q.lock().unwrap();
                loop {
                    if q.stop {
                        return;
                    }
                    if let Some(j) = q.pending.pop_front() {
                        q.running = true;
                        break (j, q.cancel_gen);
                    }
                    q = self.cv.wait(q).unwrap();
                }
            };
            let (state, message) = self.run_job(&job, gen);
            {
                let mut q = self.q.lock().unwrap();
                q.running = false;
                self.cv.notify_all();
            }
            (self.status)(&job, state, &message);
        }
    }

    fn cancelled(&self, gen: u64) -> bool {
        let q = self.q.lock().unwrap();
        q.stop || q.cancel_gen != gen
    }

    /// Runs `job` until it succeeds, fails, gives up on busy, or is cancelled.
    fn run_job(&self, job: &BuildJob, gen: u64) -> (BuildState, String) {
        let mut retries = 0;
        loop {
            (self.status)(job, BuildState::Running, "");
            let res = self.runner.run(job, &|s| self.log.push(s));
            if self.cancelled(gen) {
                return (BuildState::Failed, "cancelled".into());
            }
            match res {
                Err(e) => return (BuildState::Failed, format!("could not start the build: {e}")),
                Ok(Some(0)) => return (BuildState::Ok, String::new()),
                Ok(Some(BUSY_EXIT)) if retries < MAX_RETRIES => {
                    retries += 1;
                    (self.status)(job, BuildState::Busy, BUSY_MESSAGE);
                    if !self.wait_retry(gen) {
                        return (BuildState::Failed, "cancelled".into());
                    }
                }
                Ok(Some(BUSY_EXIT)) => return (BuildState::Failed, format!("gave up after {retries} retries: {BUSY_MESSAGE}")),
                Ok(Some(c)) => return (BuildState::Failed, format!("build failed (exit {c})")),
                Ok(None) => return (BuildState::Failed, "build stopped".into()),
            }
        }
    }

    /// Sleeps the retry delay; false when cancelled meanwhile.
    fn wait_retry(&self, gen: u64) -> bool {
        let q = self.q.lock().unwrap();
        let (q, _) = self
            .cv
            .wait_timeout_while(q, self.retry_delay, |q| !q.stop && q.cancel_gen == gen)
            .unwrap();
        !q.stop && q.cancel_gen == gen
    }
}

impl Drop for BuildQueue {
    fn drop(&mut self) {
        let mut q = self.shared.q.lock().unwrap();
        q.stop = true;
        self.shared.cv.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    type Seen = Arc<Mutex<Vec<(usize, BuildKind, BuildState, String)>>>;

    /// Returns the queued exit codes in order (then 0), recording each run.
    struct Fake {
        codes: Mutex<VecDeque<i32>>,
        runs: Mutex<Vec<(usize, BuildKind)>>,
        /// Holds each run until released (to queue jobs behind a running one).
        gate: Mutex<bool>,
        gate_cv: Condvar,
    }
    impl Fake {
        fn new(codes: &[i32], gated: bool) -> Arc<Self> {
            Arc::new(Fake {
                codes: Mutex::new(codes.iter().copied().collect()),
                runs: Mutex::new(vec![]),
                gate: Mutex::new(gated),
                gate_cv: Condvar::new(),
            })
        }
        fn open(&self) {
            *self.gate.lock().unwrap() = false;
            self.gate_cv.notify_all();
        }
    }
    impl BuildRunner for Fake {
        fn run(&self, job: &BuildJob, log: &dyn Fn(&str)) -> io::Result<Option<i32>> {
            let mut g = self.gate.lock().unwrap();
            while *g {
                g = self.gate_cv.wait(g).unwrap();
            }
            drop(g);
            self.runs.lock().unwrap().push((job.deck_index, job.kind));
            let code = self.codes.lock().unwrap().pop_front().unwrap_or(0);
            log(&format!("ran {} {:?} -> {code}\n", job.deck_index, job.kind));
            Ok(Some(code))
        }
    }

    fn job(deck: usize, kind: BuildKind) -> BuildJob {
        BuildJob { epoch: 1, deck_index: deck, kind, program: "x".into(), args: vec![], env: vec![] }
    }

    fn queue(runner: Arc<Fake>, delay: Duration) -> (BuildQueue, Seen) {
        let seen: Seen = Arc::default();
        let s = seen.clone();
        let q = BuildQueue::new(runner, delay, Arc::new(move |j, st, m| s.lock().unwrap().push((j.deck_index, j.kind, st, m.to_string()))));
        (q, seen)
    }

    #[test]
    fn retries_on_busy_exit_then_succeeds() {
        let fake = Fake::new(&[75, 75, 0], false);
        let (q, seen) = queue(fake.clone(), Duration::from_millis(10));
        assert!(q.enqueue(job(0, BuildKind::Pdf)));
        assert!(q.wait_idle(Duration::from_secs(5)));
        assert_eq!(fake.runs.lock().unwrap().len(), 3);
        let states: Vec<BuildState> = seen.lock().unwrap().iter().map(|s| s.2).collect();
        use BuildState::*;
        assert_eq!(states, [Queued, Running, Busy, Running, Busy, Running, Ok]);
        let busy = seen.lock().unwrap().iter().find(|s| s.2 == Busy).unwrap().3.clone();
        assert_eq!(busy, BUSY_MESSAGE);
        assert!(q.log().contains("ran 0 Pdf -> 75") && q.log().contains("ran 0 Pdf -> 0"));
    }

    #[test]
    fn gives_up_after_max_retries() {
        let fake = Fake::new(&[75; 20], false);
        let (q, seen) = queue(fake.clone(), Duration::from_millis(1));
        q.enqueue(job(0, BuildKind::Html));
        assert!(q.wait_idle(Duration::from_secs(5)));
        assert_eq!(fake.runs.lock().unwrap().len(), 1 + MAX_RETRIES as usize);
        let last = seen.lock().unwrap().last().cloned().unwrap();
        assert_eq!(last.2, BuildState::Failed);
        assert!(last.3.contains("gave up"), "{}", last.3);
    }

    #[test]
    fn other_failure_is_not_retried() {
        let fake = Fake::new(&[2], false);
        let (q, seen) = queue(fake.clone(), Duration::from_millis(1));
        q.enqueue(job(3, BuildKind::Pdf));
        assert!(q.wait_idle(Duration::from_secs(5)));
        assert_eq!(fake.runs.lock().unwrap().len(), 1);
        let last = seen.lock().unwrap().last().cloned().unwrap();
        assert_eq!((last.2, last.3.as_str()), (BuildState::Failed, "build failed (exit 2)"));
    }

    #[test]
    fn dedups_waiting_jobs_fifo() {
        let fake = Fake::new(&[], true);
        let (q, _seen) = queue(fake.clone(), Duration::from_millis(1));
        assert!(q.enqueue(job(0, BuildKind::Pdf)));
        // Wait until the first job is running (taken off the queue).
        let t = Instant::now();
        while !q.shared.q.lock().unwrap().running && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(2));
        }
        // Equal to the running one: queued again (the running build may predate the edit).
        assert!(q.enqueue(job(0, BuildKind::Pdf)));
        assert!(!q.enqueue(job(0, BuildKind::Pdf)));
        assert!(q.enqueue(job(0, BuildKind::Html)));
        assert!(q.enqueue(job(1, BuildKind::Pdf)));
        assert!(!q.enqueue(job(0, BuildKind::Html)));
        fake.open();
        assert!(q.wait_idle(Duration::from_secs(5)));
        assert_eq!(
            *fake.runs.lock().unwrap(),
            [(0, BuildKind::Pdf), (0, BuildKind::Pdf), (0, BuildKind::Html), (1, BuildKind::Pdf)]
        );
    }

    #[test]
    fn clear_drops_waiting_and_ends_busy_wait() {
        let fake = Fake::new(&[75; 20], false);
        let (q, seen) = queue(fake.clone(), Duration::from_secs(60));
        q.enqueue(job(0, BuildKind::Pdf));
        q.enqueue(job(1, BuildKind::Pdf));
        let t = Instant::now();
        while !seen.lock().unwrap().iter().any(|s| s.2 == BuildState::Busy) && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(2));
        }
        q.clear();
        assert!(q.wait_idle(Duration::from_secs(5)), "busy wait not interrupted");
        assert_eq!(*fake.runs.lock().unwrap(), [(0, BuildKind::Pdf)]);
        assert_eq!(seen.lock().unwrap().last().unwrap().2, BuildState::Failed);
        q.shutdown();
    }

    #[test]
    fn log_keeps_the_tail() {
        let log = LogBuffer::new(10);
        log.push("abcdef");
        log.push("ghijkl");
        assert_eq!(log.text(), "cdefghijkl");
        // Never cuts a character in half.
        log.push("ééééé");
        assert!(log.text().len() <= 10);
        assert!(log.text().ends_with("ééééé"));
    }

    #[cfg(unix)]
    #[test]
    fn process_runner_captures_output_and_code() {
        let r = ProcessRunner::default();
        let mut j = job(0, BuildKind::Pdf);
        j.program = "sh".into();
        j.args = vec!["-c".into(), "echo out; echo err >&2; exit 75".into()];
        let out = Mutex::new(String::new());
        let code = r.run(&j, &|s| out.lock().unwrap().push_str(s)).unwrap();
        assert_eq!(code, Some(75));
        let out = out.into_inner().unwrap();
        assert!(out.contains("out") && out.contains("err"), "{out}");
    }
}

/// Runs a job as a child process (its own process group on Unix, so cancel stops it all).
#[derive(Default)]
pub struct ProcessRunner {
    pid: Mutex<Option<u32>>,
}

impl BuildRunner for ProcessRunner {
    fn run(&self, job: &BuildJob, log: &dyn Fn(&str)) -> io::Result<Option<i32>> {
        use std::io::BufRead;
        use std::process::{Command, Stdio};
        let mut cmd = Command::new(&job.program);
        cmd.args(&job.args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        for (k, v) in &job.env {
            cmd.env(k, v);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = cmd.spawn()?;
        *self.pid.lock().unwrap() = Some(child.id());
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let mut readers = vec![];
        let pipes: Vec<Box<dyn io::Read + Send>> = [
            child.stdout.take().map(|p| Box::new(p) as Box<dyn io::Read + Send>),
            child.stderr.take().map(|p| Box::new(p) as Box<dyn io::Read + Send>),
        ]
        .into_iter()
        .flatten()
        .collect();
        for pipe in pipes {
            let tx = tx.clone();
            readers.push(std::thread::spawn(move || {
                let mut r = io::BufReader::new(pipe);
                let mut line = Vec::new();
                while r.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
                    if tx.send(String::from_utf8_lossy(&line).into_owned()).is_err() {
                        break;
                    }
                    line.clear();
                }
            }));
        }
        drop(tx);
        for chunk in rx {
            log(&chunk);
        }
        let status = child.wait();
        *self.pid.lock().unwrap() = None;
        for r in readers {
            let _ = r.join();
        }
        Ok(status?.code())
    }

    fn cancel(&self) {
        let Some(pid) = *self.pid.lock().unwrap() else { return };
        #[cfg(unix)]
        // SAFETY: plain syscall; the group is the build's own (process_group(0)).
        unsafe {
            libc::kill(-(pid as i32), libc::SIGTERM);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let _ = std::process::Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/T", "/F"])
                .creation_flags(0x0800_0000)
                .status();
        }
    }
}
