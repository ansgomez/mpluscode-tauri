//! The app-wide build queue: one worker thread, FIFO, a job equal to a waiting one is dropped.
//! Exit code 75 means "machine busy": the job waits and runs again (as Swift `BuildRunner`).

use mpluscode_core::{BuildKind, Deck};
use serde::Serialize;
use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Exit code of a build that found the machine busy.
pub const BUSY_EXIT: i32 = 75;
/// Busy retries after the first run.
pub const MAX_RETRIES: u32 = 12;
pub const RETRY_DELAY: Duration = Duration::from_secs(5);
/// The build log keeps its last 200 KB.
pub const LOG_LIMIT: usize = 200 * 1024;
pub const BUSY_MESSAGE: &str = "machine busy / low memory, retrying";
/// What marp-cli prints when it finds no Chrome, Chromium or Edge for PDF output.
const NO_BROWSER: &str = "No suitable browser";

/// The status line of a failed build: names a missing command (exit 127) or browser.
fn failure_message(code: i32, no_browser: bool) -> String {
    let hint = if code == 127 {
        ": command not found — install it (inside WSL on Windows) or set the command in Settings"
    } else if no_browser {
        ": marp-cli found no browser — install Chromium or Chrome (inside WSL on Windows)"
    } else {
        ""
    };
    format!("build failed (exit {code}){hint}")
}

/// A cancelled build's process group gets SIGTERM, then SIGKILL after this long.
pub const KILL_GRACE: Duration = Duration::from_secs(2);
/// Shutdown waits this long for the running build to stop, then leaves it.
pub const SHUTDOWN_WAIT: Duration = Duration::from_secs(3);

/// After a build's process ends, its remaining output is read for at most this long.
pub const OUTPUT_GRACE: Duration = Duration::from_secs(2);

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
    /// An automatic build: skipped when this deck's output is fresh when the job starts (it
    /// may have been built meanwhile). `None`: always runs (manual Rebuild).
    pub skip_if_fresh: Option<Deck>,
    /// Windows: the command that stops the build's process tree inside WSL (its group, from
    /// the pidfile the wrapped build writes). Unix kills the process group directly.
    pub cancel: Option<(String, Vec<String>)>,
}

impl BuildJob {
    fn same(&self, o: &BuildJob) -> bool {
        self.epoch == o.epoch && self.deck_index == o.deck_index && self.kind == o.kind
    }
}

/// Runs one attempt of a job; output goes to `log`. `Ok(None)`: ended without an exit code
/// (or not started: `cancelled` was already true).
pub trait BuildRunner: Send + Sync + 'static {
    fn run(&self, job: &BuildJob, log: &dyn Fn(&str), cancelled: &dyn Fn() -> bool) -> io::Result<Option<i32>>;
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
            // Reported before the worker can see the job, so "queued" never lands after its result.
            // The status sink must not call back into the queue (the app's only takes session state).
            (self.shared.status)(&job, BuildState::Queued, "");
            q.pending.push_back(job);
            self.ensure_worker();
            self.shared.cv.notify_all();
        }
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

    /// Ends the worker (the running attempt is cancelled). Waits at most `SHUTDOWN_WAIT` for
    /// the running build to stop, then leaves it: app quit never hangs on a build.
    pub fn shutdown(&self) {
        self.clear();
        let idle = {
            let mut q = self.shared.q.lock().unwrap();
            q.stop = true;
            self.shared.cv.notify_all();
            let (q, _) = self.shared.cv.wait_timeout_while(q, SHUTDOWN_WAIT, |q| q.running).unwrap();
            !q.running
        };
        if let Some(h) = self.worker.lock().unwrap().take() {
            if idle {
                let _ = h.join();
            } else {
                eprintln!("M+Code: a build did not stop within {SHUTDOWN_WAIT:?}; leaving it");
            }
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
            // Report before going idle: wait_idle callers expect the final status to be out.
            (self.status)(&job, state, &message);
            {
                let mut q = self.q.lock().unwrap();
                q.running = false;
                self.cv.notify_all();
            }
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
            // Automatic builds: built meanwhile (by the other job, the agent, a terminal)?
            if job.skip_if_fresh.as_ref().is_some_and(|d| !mpluscode_core::output_stale(d, job.kind)) {
                return (BuildState::Ok, "up to date".into());
            }
            (self.status)(job, BuildState::Running, "");
            let no_browser = std::cell::Cell::new(false);
            let res = self.runner.run(
                job,
                &|s| {
                    no_browser.set(no_browser.get() || s.contains(NO_BROWSER));
                    self.log.push(s)
                },
                &|| self.cancelled(gen),
            );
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
                Ok(Some(c)) => return (BuildState::Failed, failure_message(c, no_browser.get())),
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
        fn run(&self, job: &BuildJob, log: &dyn Fn(&str), _cancelled: &dyn Fn() -> bool) -> io::Result<Option<i32>> {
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
        BuildJob { epoch: 1, deck_index: deck, kind, program: "x".into(), args: vec![], env: vec![], skip_if_fresh: None, cancel: None }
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
    fn final_status_is_reported_before_idle() {
        // A slow status sink (the app emits an event) must not let wait_idle return first.
        let fake = Fake::new(&[2], false);
        let seen: Seen = Arc::default();
        let s = seen.clone();
        let q = BuildQueue::new(fake, Duration::from_millis(1), Arc::new(move |j, st, m| {
            if st != BuildState::Running {
                std::thread::sleep(Duration::from_millis(200));
            }
            s.lock().unwrap().push((j.deck_index, j.kind, st, m.to_string()))
        }));
        q.enqueue(job(3, BuildKind::Pdf));
        assert!(q.wait_idle(Duration::from_secs(5)));
        let states: Vec<BuildState> = seen.lock().unwrap().iter().map(|s| s.2).collect();
        assert_eq!(states, [BuildState::Queued, BuildState::Running, BuildState::Failed]);
    }

    /// Prints `text` and exits with `code`.
    struct Says(i32, &'static str);
    impl BuildRunner for Says {
        fn run(&self, _job: &BuildJob, log: &dyn Fn(&str), _cancelled: &dyn Fn() -> bool) -> io::Result<Option<i32>> {
            log(self.1);
            Ok(Some(self.0))
        }
    }

    fn failure_of(code: i32, text: &'static str) -> String {
        let seen: Seen = Arc::default();
        let s = seen.clone();
        let q = BuildQueue::new(Arc::new(Says(code, text)), Duration::from_millis(1), Arc::new(move |j, st, m| s.lock().unwrap().push((j.deck_index, j.kind, st, m.to_string()))));
        q.enqueue(job(0, BuildKind::Pdf));
        assert!(q.wait_idle(Duration::from_secs(5)));
        let last = seen.lock().unwrap().last().cloned().unwrap();
        assert_eq!(last.2, BuildState::Failed);
        last.3
    }

    #[test]
    fn missing_command_and_missing_browser_are_named() {
        assert_eq!(
            failure_of(127, "bash: line 1: make: command not found\n"),
            "build failed (exit 127): command not found — install it (inside WSL on Windows) or set the command in Settings"
        );
        let m = failure_of(1, "[  ERROR ] No suitable browser found. Please ensure Google Chrome, Chromium, or Microsoft Edge to be installed.\n");
        assert_eq!(m, "build failed (exit 1): marp-cli found no browser — install Chromium or Chrome (inside WSL on Windows)");
        // Other failures keep the plain message.
        assert_eq!(failure_of(2, "make: *** [pdf] Error 2\n"), "build failed (exit 2)");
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

    /// Automatic builds check staleness again when they start: an output built meanwhile (by
    /// the other job, the agent, a terminal) is not built twice. Manual Rebuild always builds.
    #[test]
    fn automatic_jobs_skip_outputs_that_are_fresh_when_they_start() {
        use std::fs::{File, FileTimes};
        let d = tempfile::tempdir().unwrap();
        let deck = Deck { name: "d".into(), folder: d.path().to_path_buf(), group: "g".into(), markdown: Some(d.path().join("d.md")), pdf_file: None };
        std::fs::write(d.path().join("d.md"), "# A").unwrap();
        let old = std::time::SystemTime::now() - Duration::from_secs(3600);
        File::options().write(true).open(d.path().join("d.md")).unwrap().set_times(FileTimes::new().set_modified(old)).unwrap();
        std::fs::write(deck.pdf(), "%PDF").unwrap(); // fresh; the html is missing
        let fake = Fake::new(&[], false);
        let (q, seen) = queue(fake.clone(), Duration::from_millis(1));
        let auto = |kind| BuildJob { skip_if_fresh: Some(deck.clone()), ..job(0, kind) };
        q.enqueue(auto(BuildKind::Pdf));
        q.enqueue(auto(BuildKind::Html));
        assert!(q.wait_idle(Duration::from_secs(5)));
        assert_eq!(*fake.runs.lock().unwrap(), [(0, BuildKind::Html)]);
        let pdf: Vec<(BuildState, String)> = seen.lock().unwrap().iter().filter(|s| s.1 == BuildKind::Pdf).map(|s| (s.2, s.3.clone())).collect();
        assert_eq!(pdf, [(BuildState::Queued, String::new()), (BuildState::Ok, "up to date".to_string())]);
        // Manual: builds even though the pdf is fresh.
        q.enqueue(job(0, BuildKind::Pdf));
        assert!(q.wait_idle(Duration::from_secs(5)));
        assert_eq!(*fake.runs.lock().unwrap(), [(0, BuildKind::Html), (0, BuildKind::Pdf)]);
    }

    /// Ignores cancel and runs for `0` (a build stuck in uninterruptible I/O, say).
    struct Stuck(Duration);
    impl BuildRunner for Stuck {
        fn run(&self, _job: &BuildJob, _log: &dyn Fn(&str), _cancelled: &dyn Fn() -> bool) -> io::Result<Option<i32>> {
            std::thread::sleep(self.0);
            Ok(Some(0))
        }
    }

    /// App quit or a course switch must not hang on a build that does not stop.
    #[test]
    fn shutdown_gives_up_on_a_build_that_does_not_stop() {
        let q = BuildQueue::new(Arc::new(Stuck(Duration::from_secs(20))), Duration::from_millis(1), Arc::new(|_, _, _| {}));
        q.enqueue(job(0, BuildKind::Pdf));
        let t = Instant::now();
        while !q.shared.q.lock().unwrap().running && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(2));
        }
        let t = Instant::now();
        q.shutdown();
        let took = t.elapsed();
        assert!(took < SHUTDOWN_WAIT + Duration::from_secs(1), "shutdown took {took:?}");
    }

    /// A cancel between the queue taking the job and the process starting: nothing starts.
    #[cfg(unix)]
    #[test]
    fn process_runner_starts_nothing_once_cancelled() {
        let d = tempfile::tempdir().unwrap();
        let marker = d.path().join("ran");
        let r = ProcessRunner::default();
        let mut j = job(0, BuildKind::Pdf);
        j.program = "sh".into();
        j.args = vec!["-c".into(), format!("touch '{}'", marker.display())];
        assert_eq!(r.run(&j, &|_| {}, &|| true).unwrap(), None);
        std::thread::sleep(Duration::from_millis(200));
        assert!(!marker.exists(), "the build ran after it was cancelled");
    }

    /// A build that ignores SIGTERM (a Makefile with a trap, a stuck tool) is killed with
    /// its whole process group after the grace period.
    #[cfg(unix)]
    #[test]
    fn process_runner_cancel_kills_a_build_that_ignores_term() {
        let r = Arc::new(ProcessRunner::default());
        let mut j = job(0, BuildKind::Pdf);
        j.program = "sh".into();
        j.args = vec!["-c".into(), "trap '' TERM; echo PGID=$$; sleep 30 & sleep 30; wait".into()];
        let out = Arc::new(Mutex::new(String::new()));
        let (r2, o2) = (r.clone(), out.clone());
        let h = std::thread::spawn(move || {
            let t = Instant::now();
            let res = r2.run(&j, &|s| o2.lock().unwrap().push_str(s), &|| false);
            (res.unwrap(), t.elapsed())
        });
        let t = Instant::now();
        while !out.lock().unwrap().contains("PGID=") && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(200));
        let pgid: i32 = out.lock().unwrap().split("PGID=").nth(1).unwrap().trim().parse().unwrap();
        let t = Instant::now();
        r.cancel();
        while !h.is_finished() && t.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(h.is_finished(), "the build still runs {:?} after cancel", t.elapsed());
        let (_code, _) = h.join().unwrap();
        assert!(t.elapsed() < KILL_GRACE + Duration::from_secs(2), "cancel took {:?}", t.elapsed());
        // SAFETY: signal 0 only checks whether the group still exists.
        assert_eq!(unsafe { libc::kill(-pgid, 0) }, -1, "processes of the build group survived");
    }

    #[cfg(unix)]
    #[test]
    fn process_runner_captures_output_and_code() {
        let r = ProcessRunner::default();
        let mut j = job(0, BuildKind::Pdf);
        j.program = "sh".into();
        j.args = vec!["-c".into(), "echo out; echo err >&2; exit 75".into()];
        let out = Mutex::new(String::new());
        let code = r.run(&j, &|s| out.lock().unwrap().push_str(s), &|| false).unwrap();
        assert_eq!(code, Some(75));
        let out = out.into_inner().unwrap();
        assert!(out.contains("out") && out.contains("err"), "{out}");
    }

    /// A build that leaves a background process holding its stdout (a Chrome helper, a
    /// server started by a Makefile) ends when the build's own process ends, plus a short
    /// grace for the last output; it must not block the app-wide queue.
    #[cfg(unix)]
    #[test]
    fn process_runner_does_not_wait_for_a_daemonised_grandchild() {
        let r = ProcessRunner::default();
        let mut j = job(0, BuildKind::Pdf);
        j.program = "sh".into();
        j.args = vec!["-c".into(), "sleep 8 & echo built; exit 0".into()];
        let out = Mutex::new(String::new());
        let t = Instant::now();
        let code = r.run(&j, &|s| out.lock().unwrap().push_str(s), &|| false).unwrap();
        let took = t.elapsed();
        assert_eq!(code, Some(0));
        assert!(out.into_inner().unwrap().contains("built"));
        assert!(took < Duration::from_secs(5), "blocked by the grandchild for {took:?}");
    }
}

/// What `cancel` needs to know about the running attempt.
#[derive(Default)]
struct RunSlot {
    pid: Option<u32>,
    /// Windows: stops the build's tree inside WSL (`BuildJob::cancel`).
    #[cfg_attr(not(windows), allow(dead_code))]
    wsl_cancel: Option<(String, Vec<String>)>,
    /// When `cancel` sent SIGTERM (the run escalates to SIGKILL after `KILL_GRACE`).
    term_at: Option<Instant>,
}

/// Runs a job as a child process (its own process group on Unix, so cancel stops it all).
///
/// Cancel is race-free: the process is started and its PID stored under one lock, after a
/// last `cancelled()` check, and `cancel` takes the same lock. Unix: SIGTERM to the group,
/// SIGKILL after `KILL_GRACE`, and the group's survivors are killed once the build's own
/// process has ended. Windows: the build runs inside WSL in its own process group (see
/// `mpluscode_core::wsl_build_command`); cancel runs the job's WSL kill command (TERM, then
/// KILL after 2 s, inside WSL) and ends the Windows-side `wsl.exe` with `taskkill /T /F`.
#[derive(Default)]
pub struct ProcessRunner {
    slot: Mutex<RunSlot>,
}

#[cfg(unix)]
fn kill_group(pgid: u32, sig: i32) {
    if let Ok(p) = i32::try_from(pgid) {
        if p > 1 {
            // SAFETY: plain syscall; the group is the build's own (process_group(0)).
            unsafe {
                libc::kill(-p, sig);
            }
        }
    }
}

impl BuildRunner for ProcessRunner {
    fn run(&self, job: &BuildJob, log: &dyn Fn(&str), cancelled: &dyn Fn() -> bool) -> io::Result<Option<i32>> {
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
        let (mut child, pid) = {
            let mut slot = self.slot.lock().unwrap();
            if cancelled() {
                return Ok(None);
            }
            let child = cmd.spawn()?;
            let pid = child.id();
            *slot = RunSlot { pid: Some(pid), wsl_cancel: job.cancel.clone(), term_at: None };
            (child, pid)
        };
        #[cfg(not(unix))]
        let _ = pid;
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let pipes: Vec<Box<dyn io::Read + Send>> = [
            child.stdout.take().map(|p| Box::new(p) as Box<dyn io::Read + Send>),
            child.stderr.take().map(|p| Box::new(p) as Box<dyn io::Read + Send>),
        ]
        .into_iter()
        .flatten()
        .collect();
        for pipe in pipes {
            let tx = tx.clone();
            // Detached: a background process may hold the pipe for a long time.
            std::thread::spawn(move || {
                let mut r = io::BufReader::new(pipe);
                let mut line = Vec::new();
                while r.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
                    if tx.send(String::from_utf8_lossy(&line).into_owned()).is_err() {
                        break;
                    }
                    line.clear();
                }
            });
        }
        drop(tx);
        // Log while the build runs. Once its own process has ended, take the rest of the
        // output for at most OUTPUT_GRACE: a process it started in the background (a Chrome
        // helper, a server from a Makefile) inherits the pipes and may keep them open. The
        // loop never blocks on the child: a cancel escalates even when the pipes are closed.
        let mut ended: Option<(io::Result<std::process::ExitStatus>, Instant)> = None;
        let mut pipes_open = true;
        #[cfg(unix)]
        let mut killed = false;
        loop {
            if pipes_open {
                match rx.recv_timeout(Duration::from_millis(50)) {
                    Ok(chunk) => log(&chunk),
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => pipes_open = false,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                }
            } else {
                std::thread::sleep(Duration::from_millis(50));
            }
            if ended.is_none() {
                match child.try_wait() {
                    Ok(None) => {}
                    Ok(Some(st)) => ended = Some((Ok(st), Instant::now())),
                    Err(e) => ended = Some((Err(e), Instant::now())),
                }
            }
            let term_at = self.slot.lock().unwrap().term_at;
            if let Some(at) = term_at {
                #[cfg(unix)]
                if ended.is_some() {
                    // Cancelled and its own process is gone: the rest of its group goes too.
                    kill_group(pid, libc::SIGKILL);
                    break;
                } else if !killed && at.elapsed() >= KILL_GRACE {
                    kill_group(pid, libc::SIGKILL);
                    killed = true;
                }
                #[cfg(not(unix))]
                let _ = at;
            }
            if let Some((_, at)) = &ended {
                if !pipes_open || at.elapsed() >= OUTPUT_GRACE {
                    break;
                }
            }
        }
        *self.slot.lock().unwrap() = RunSlot::default();
        while let Ok(chunk) = rx.try_recv() {
            log(&chunk);
        }
        let status = match ended {
            Some((st, _)) => st,
            None => child.wait(),
        };
        Ok(status?.code())
    }

    fn cancel(&self) {
        let mut slot = self.slot.lock().unwrap();
        let Some(pid) = slot.pid else { return };
        if slot.term_at.is_some() {
            return;
        }
        slot.term_at = Some(Instant::now());
        #[cfg(unix)]
        kill_group(pid, libc::SIGTERM);
        #[cfg(windows)]
        {
            let wsl = slot.wsl_cancel.clone();
            std::thread::spawn(move || {
                use std::os::windows::process::CommandExt;
                // First the Linux-side tree (wsl.exe ending does not end it), bounded.
                if let Some((program, args)) = wsl {
                    let child = std::process::Command::new(program)
                        .args(args)
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .creation_flags(0x0800_0000)
                        .spawn();
                    if let Ok(mut c) = child {
                        let t = Instant::now();
                        while matches!(c.try_wait(), Ok(None)) && t.elapsed() < KILL_GRACE + Duration::from_secs(3) {
                            std::thread::sleep(Duration::from_millis(50));
                        }
                        let _ = c.kill();
                    }
                }
                let _ = std::process::Command::new("taskkill")
                    .args(["/PID", &pid.to_string(), "/T", "/F"])
                    .creation_flags(0x0800_0000)
                    .status();
            });
        }
        #[cfg(not(any(unix, windows)))]
        let _ = pid;
    }
}
