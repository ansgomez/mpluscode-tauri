//! App state for the agent: the open course root (Task 8 owns opening), the settings file,
//! the hook server and the running agent. No Tauri types: events go through `AgentSink`.

use crate::agent;
use crate::hook_server::{bind_addrs, Handler, HookServer};
use crate::pty::{Pty, PtySpec};
use mpluscode_core::{effective_distro, AgentKind, HookEvent, Platform, SettingsStore};
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::Duration;

/// Told when an agent starts and when it ends for good (the course session's turn tracking).
pub trait AgentObserver: Send + Sync + 'static {
    /// `generic`: a profile without hooks; `hooks`: Claude got the hook settings file.
    fn agent_started(&self, generic: bool, hooks: bool);
    fn agent_stopped(&self);
    /// A hook request with the right token arrived (any event, also ones not parsed).
    fn hook_request(&self) {}
}

/// Where agent output and exits go (Tauri events in the app, a recorder in tests).
pub trait AgentSink: Send + Sync + 'static {
    fn output(&self, chunk: String);
    fn exit(&self, code: Option<i32>);
}

/// Notice written into the terminal when a resumed session is replaced by a new one.
pub const RESUME_FAILED_NOTICE: &str =
    "\r\nM+Code: the previous Claude session could not be resumed; started a new one.\r\n";

/// The session id a hook event carries.
pub fn event_session_id(e: &HookEvent) -> Option<&str> {
    match e {
        HookEvent::PromptSubmitted { session_id }
        | HookEvent::ToolUsed { session_id, .. }
        | HookEvent::Stopped { session_id }
        | HookEvent::Idle { session_id } => session_id.as_deref(),
    }
}

/// Stores `id` (None clears it) as the session of `root` in the settings file; true if the
/// file changed.
pub fn store_session_id(settings_path: &Path, root: &Path, id: Option<&str>) -> io::Result<bool> {
    let id = id.map(str::trim).filter(|s| !s.is_empty());
    let mut store = SettingsStore::load(settings_path);
    let mut course = store.course(root);
    if course.session_id.as_deref() == id {
        return Ok(false);
    }
    course.session_id = id.map(String::from);
    store.set_course(root, course);
    store.save(settings_path)?;
    Ok(true)
}

struct HookRuntime {
    server: HookServer,
    addr: SocketAddr,
    token: String,
    /// The addresses it was asked to listen on.
    wanted: Vec<IpAddr>,
}

type BindSource = Arc<dyn Fn() -> Vec<IpAddr> + Send + Sync>;

struct AgentRun {
    pty: Pty,
    generation: u64,
    /// Stopped on purpose: no fresh retry.
    stopped: bool,
}

pub struct AppState {
    /// The open course's root: the agent's working directory.
    pub root: Mutex<Option<PathBuf>>,
    /// Where the open course's settings are stored (its natural root); `None`: `root`.
    pub key: Mutex<Option<PathBuf>>,
    pub settings_path: PathBuf,
    /// Serialises load-modify-save of the settings file.
    pub settings_lock: Mutex<()>,
    /// Holds the `claude --settings` file: private (0700), random name, removed at shutdown.
    pub temp_dir: PathBuf,
    /// Unix shell for the agent (`None`: `$SHELL`, else `/bin/sh`).
    pub shell: Option<String>,
    /// Overlay the interactive login shell's PATH (Unix).
    pub use_login_path: bool,
    /// Task 8's turn handler; gets every hook event after the session id is stored.
    pub hook_handler: RwLock<Option<Handler>>,
    /// Task 8's session: agent starts and final exits.
    pub agent_observer: RwLock<Option<Arc<dyn AgentObserver>>>,
    hook: Mutex<Option<HookRuntime>>,
    /// The addresses the hook server should listen on (`bind_addrs`; replaced in tests).
    bind_source: Mutex<BindSource>,
    agent: Mutex<Option<AgentRun>>,
    generation: Mutex<u64>,
    me: Weak<AppState>,
    /// Removes `temp_dir` when dropped.
    temp_guard: Mutex<Option<tempfile::TempDir>>,
    /// Tests: a pause between the spawn and the start notice (widens the early-exit race).
    #[cfg(test)]
    notify_delay: Mutex<Duration>,
}

impl AppState {
    /// `temp_base`: where the private settings-file directory is created.
    pub fn new(settings_path: PathBuf, temp_base: &Path) -> io::Result<Arc<AppState>> {
        Self::with_shell(settings_path, temp_base, None, true)
    }

    /// `shell`: the Unix shell for the agent; `use_login_path`: overlay the login PATH.
    pub fn with_shell(settings_path: PathBuf, temp_base: &Path, shell: Option<String>, use_login_path: bool) -> io::Result<Arc<AppState>> {
        let guard = agent::private_dir(temp_base)?;
        let temp_dir = guard.path().to_path_buf();
        Ok(Arc::new_cyclic(|me| AppState {
            root: Mutex::new(None),
            key: Mutex::new(None),
            settings_path,
            settings_lock: Mutex::new(()),
            temp_dir,
            shell,
            use_login_path,
            hook_handler: RwLock::new(None),
            agent_observer: RwLock::new(None),
            hook: Mutex::new(None),
            bind_source: Mutex::new(Arc::new(bind_addrs)),
            agent: Mutex::new(None),
            generation: Mutex::new(0),
            me: me.clone(),
            temp_guard: Mutex::new(Some(guard)),
            #[cfg(test)]
            notify_delay: Mutex::new(Duration::ZERO),
        }))
    }

    /// The settings key of the open course.
    pub fn settings_key(&self) -> Option<PathBuf> {
        let key = self.key.lock().unwrap().clone();
        key.or_else(|| self.root.lock().unwrap().clone())
    }

    fn observer(&self) -> Option<Arc<dyn AgentObserver>> {
        self.agent_observer.read().unwrap().clone()
    }

    /// Hook point: a hook payload named the agent's session; stored for the open root.
    pub fn on_session_id(&self, id: &str) {
        let Some(root) = self.settings_key() else { return };
        let _g = self.settings_lock.lock().unwrap();
        if let Err(e) = store_session_id(&self.settings_path, &root, Some(id)) {
            eprintln!("M+Code: cannot store the agent session: {e}");
        }
    }

    /// A hook request with the right token arrived (any event): the hooks work.
    pub fn hook_request(&self, _event: &str) {
        if let Some(o) = self.observer() {
            o.hook_request();
        }
    }

    /// Every hook request lands here (on the connection's thread).
    pub fn handle_hook(&self, e: HookEvent) -> Option<String> {
        if let Some(id) = event_session_id(&e) {
            self.on_session_id(id);
        }
        let h = self.hook_handler.read().unwrap().clone();
        h.and_then(|h| h(e))
    }

    /// The running hook server's address and token (started on first use). The addresses
    /// are checked again on every call (each agent start): on Windows the WSL adapter appears
    /// when the WSL VM starts and changes its address after `wsl --shutdown` or a reboot. When
    /// they changed the server is replaced (new port and token; the agent gets both anew).
    fn ensure_hook_server(&self) -> io::Result<(SocketAddr, String)> {
        let wanted = (self.bind_source.lock().unwrap())();
        let mut g = self.hook.lock().unwrap();
        if let Some(h) = g.as_ref() {
            if h.wanted == wanted {
                return Ok((h.addr, h.token.clone()));
            }
        }
        if let Some(old) = g.take() {
            old.server.stop();
        }
        let token = agent::new_token();
        let me = self.me.clone();
        let me2 = self.me.clone();
        let (server, addr) = HookServer::start_observed(
            token.clone(),
            wanted.clone(),
            move |event| {
                if let Some(st) = me2.upgrade() {
                    st.hook_request(event);
                }
            },
            move |e| me.upgrade().and_then(|st| st.handle_hook(e)),
        )?;
        *g = Some(HookRuntime { server, addr, token: token.clone(), wanted });
        Ok((addr, token))
    }

    /// Starts the agent for the open root (replacing a running one). Claude resumes the
    /// stored session unless `fresh`; a resumed start that fails at once is retried fresh.
    pub fn start_agent(&self, sink: Arc<dyn AgentSink>, cols: u16, rows: u16, fresh: bool) -> Result<(), String> {
        let root = self.root.lock().unwrap().clone().ok_or("No folder is open.")?;
        let key = self.settings_key().unwrap_or_else(|| root.clone());
        let settings = {
            let _g = self.settings_lock.lock().unwrap();
            SettingsStore::load(&self.settings_path).course(&key)
        };
        let platform = agent::host_platform();
        let claude = settings.agent == AgentKind::Claude;
        let mut hook = None;
        let mut settings_file = None;
        if claude {
            if platform == Platform::Windows {
                // The WSL adapter exists only while the WSL VM runs: start it before binding.
                agent::wake_wsl(effective_distro(settings.wsl_distro.as_deref(), &root).as_deref());
            }
            let (addr, token) = self.ensure_hook_server().map_err(|e| format!("Hook server: {e}"))?;
            hook = Some((addr, token));
            match agent::hook_command(platform) {
                Some(cmd) => {
                    let f = agent::write_settings_file(&self.temp_dir, &cmd).map_err(|e| format!("Hook settings: {e}"))?;
                    settings_file = Some(f);
                }
                // Task 8 notices the missing hooks (no events) and falls back to watching.
                None => eprintln!("M+Code: hook helper not found; starting Claude without hooks"),
            }
        }
        let resume = if claude && !fresh { settings.session_id.clone() } else { None };
        let resumed = resume.as_deref().is_some_and(|r| !r.trim().is_empty());
        let command = agent::agent_command_on(platform, &settings, settings_file.as_deref(), resume.as_deref());
        if command.trim().is_empty() {
            return Err("The agent has no command. Set one in Settings.".into());
        }
        let shell = self.shell.clone().or_else(|| std::env::var("SHELL").ok());
        let (program, args) = agent::launch_program(platform, &command, &root, settings.wsl_distro.as_deref(), shell.as_deref());
        let user_path = if self.use_login_path { agent::user_path() } else { None };
        let env = agent::agent_env(
            platform,
            std::env::vars(),
            hook.as_ref().map(|(a, t)| (*a, t.as_str())),
            user_path.as_deref(),
        );
        // A UNC working directory is not valid for a Windows process: wsl.exe --cd has it.
        let cwd = (platform == Platform::Unix).then(|| root.clone());

        // Replace a running agent: its exit is not reported (generation check) nor retried.
        let old = self.agent.lock().unwrap().take();
        if let Some(old) = old {
            let _ = old.pty.kill();
        }
        let generation = {
            let mut g = self.generation.lock().unwrap();
            *g += 1;
            *g
        };
        let me = self.me.clone();
        let out_me = self.me.clone();
        let out_sink = sink.clone();
        let spec = PtySpec { program, args, cwd, env, cols, rows };
        // Held until the run is stored and announced: a child that exits at once is handled
        // after that.
        let mut slot = self.agent.lock().unwrap();
        let pty = Pty::spawn(
            spec,
            move |chunk| {
                if out_me.upgrade().is_some_and(|st| st.is_current(generation)) {
                    out_sink.output(chunk);
                }
            },
            move |code, run_time| {
                if let Some(st) = me.upgrade() {
                    st.agent_exited(generation, resumed, code, run_time, sink, cols, rows);
                }
            },
        )
        .map_err(|e| format!("Cannot start the agent: {e}"))?;
        *slot = Some(AgentRun { pty, generation, stopped: false });
        #[cfg(test)]
        std::thread::sleep(*self.notify_delay.lock().unwrap());
        // Still under the slot: an agent that exits at once (`claude` missing: exit 127) is
        // reported stopped only after this, never started after its exit.
        if let Some(o) = self.observer() {
            o.agent_started(!claude, settings_file.is_some());
        }
        drop(slot);
        Ok(())
    }

    fn is_current(&self, generation: u64) -> bool {
        *self.generation.lock().unwrap() == generation
    }

    #[allow(clippy::too_many_arguments)]
    fn agent_exited(&self, generation: u64, resumed: bool, code: Option<i32>, run_time: Duration, sink: Arc<dyn AgentSink>, cols: u16, rows: u16) {
        if !self.is_current(generation) {
            return; // replaced by a newer start
        }
        let run = {
            let mut g = self.agent.lock().unwrap();
            match g.as_ref() {
                Some(r) if r.generation == generation => g.take(),
                _ => None,
            }
        };
        let stopped = run.as_ref().is_none_or(|r| r.stopped);
        drop(run); // closes the pty
        if !stopped && agent::should_retry_fresh(resumed, run_time, code) {
            if let Some(root) = self.settings_key() {
                let _g = self.settings_lock.lock().unwrap();
                let _ = store_session_id(&self.settings_path, &root, None);
            }
            sink.output(RESUME_FAILED_NOTICE.to_string());
            match self.start_agent(sink.clone(), cols, rows, true) {
                Ok(()) => return,
                Err(e) => sink.output(format!("\r\nM+Code: {e}\r\n")),
            }
        }
        if let Some(o) = self.observer() {
            o.agent_stopped();
        }
        sink.exit(code);
    }

    pub fn write_agent(&self, data: &[u8]) -> Result<(), String> {
        let g = self.agent.lock().unwrap();
        let run = g.as_ref().ok_or("The agent is not running.")?;
        run.pty.write(data).map_err(|e| e.to_string())
    }

    pub fn resize_agent(&self, cols: u16, rows: u16) -> Result<(), String> {
        let g = self.agent.lock().unwrap();
        let run = g.as_ref().ok_or("The agent is not running.")?;
        run.pty.resize(cols, rows).map_err(|e| e.to_string())
    }

    /// Ends the agent (its exit is still reported, never retried).
    pub fn stop_agent(&self) {
        let mut g = self.agent.lock().unwrap();
        if let Some(run) = g.as_mut() {
            run.stopped = true;
            let _ = run.pty.kill();
        }
    }

    /// App quit: agent, hook server and the settings file go.
    pub fn shutdown(&self) {
        *self.generation.lock().unwrap() += 1;
        if let Some(run) = self.agent.lock().unwrap().take() {
            let _ = run.pty.kill_blocking();
        }
        if let Some(h) = self.hook.lock().unwrap().take() {
            h.server.stop();
        }
        drop(self.temp_guard.lock().unwrap().take());
    }

    /// The hook server's address, once started.
    pub fn hook_addr(&self) -> Option<SocketAddr> {
        self.hook.lock().unwrap().as_ref().map(|h| h.addr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mpluscode_core::CourseSettings;

    #[derive(Default)]
    struct Rec {
        out: Mutex<Vec<String>>,
        exits: Mutex<Vec<Option<i32>>>,
    }
    impl AgentSink for Rec {
        fn output(&self, chunk: String) {
            self.out.lock().unwrap().push(chunk);
        }
        fn exit(&self, code: Option<i32>) {
            self.exits.lock().unwrap().push(code);
        }
    }

    #[test]
    fn session_id_stored_per_root() {
        let d = tempfile::tempdir().unwrap();
        let sp = d.path().join("settings.json");
        assert!(store_session_id(&sp, Path::new("/a"), Some("s1")).unwrap());
        assert!(!store_session_id(&sp, Path::new("/a"), Some("s1")).unwrap());
        assert!(store_session_id(&sp, Path::new("/b"), Some("s2")).unwrap());
        let st = SettingsStore::load(&sp);
        assert_eq!(st.course(Path::new("/a")).session_id.as_deref(), Some("s1"));
        assert_eq!(st.course(Path::new("/b")).session_id.as_deref(), Some("s2"));
        assert!(store_session_id(&sp, Path::new("/a"), None).unwrap());
        assert_eq!(SettingsStore::load(&sp).course(Path::new("/a")).session_id, None);
    }

    /// Windows: the WSL adapter appears when the WSL VM starts and changes its address after
    /// `wsl --shutdown`; each agent start must listen where the agent can reach the app.
    #[test]
    fn hook_server_rebinds_when_the_addresses_change() {
        use std::net::{Ipv4Addr, Ipv6Addr};
        let d = tempfile::tempdir().unwrap();
        let st = AppState::new(d.path().join("s.json"), d.path()).unwrap();
        let addrs = Arc::new(Mutex::new(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]));
        let a2 = addrs.clone();
        *st.bind_source.lock().unwrap() = Arc::new(move || a2.lock().unwrap().clone());
        let first = st.ensure_hook_server().unwrap();
        // Unchanged: the same server (address and token).
        assert_eq!(st.ensure_hook_server().unwrap(), first);
        // The WSL adapter came up: a new server.
        addrs.lock().unwrap().push(IpAddr::V6(Ipv6Addr::LOCALHOST));
        let second = st.ensure_hook_server().unwrap();
        assert_ne!(second.1, first.1, "not rebound");
        assert_eq!(st.ensure_hook_server().unwrap(), second);
        // The old server no longer answers.
        std::thread::sleep(Duration::from_millis(100));
        if let Ok(mut s) = std::net::TcpStream::connect_timeout(&first.0, Duration::from_millis(500)) {
            use std::io::{Read, Write};
            s.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
            let req = mpluscode_core::HookRequest { event: "Stop".into(), payload: serde_json::json!({}) };
            let _ = s.write_all(&mpluscode_core::encode_request(&first.1, &req).unwrap());
            let mut out = Vec::new();
            let _ = s.read_to_end(&mut out);
            assert!(out.is_empty());
        }
        st.shutdown();
    }

    #[test]
    fn hook_event_stores_session_and_forwards() {
        let d = tempfile::tempdir().unwrap();
        let st = AppState::new(d.path().join("s.json"), d.path()).unwrap();
        // The settings-file directory is private and not a guessable name.
        assert_ne!(st.temp_dir, d.path().join(format!("mpluscode-{}", std::process::id())));
        assert!(st.temp_dir.starts_with(d.path()) && st.temp_dir.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&st.temp_dir).unwrap().permissions().mode() & 0o777, 0o700);
        }
        let tmp = st.temp_dir.clone();
        // No root open: nothing stored, still forwarded.
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s2 = seen.clone();
        *st.hook_handler.write().unwrap() = Some(Arc::new(move |e| {
            s2.lock().unwrap().push(e);
            Some("ctx".into())
        }));
        assert_eq!(st.handle_hook(HookEvent::Stopped { session_id: Some("x".into()) }).as_deref(), Some("ctx"));
        assert!(!d.path().join("s.json").exists());
        *st.root.lock().unwrap() = Some(PathBuf::from("/course"));
        st.handle_hook(HookEvent::Idle { session_id: Some("y".into()) });
        st.handle_hook(HookEvent::Stopped { session_id: None });
        let c = SettingsStore::load(&d.path().join("s.json")).course(Path::new("/course"));
        assert_eq!(c.session_id.as_deref(), Some("y"));
        assert_eq!(seen.lock().unwrap().len(), 3);
        st.shutdown();
        assert!(!tmp.exists());
    }

    #[cfg(unix)]
    mod live {
        use super::*;
        use std::time::Instant;

        fn state(cmd: &str, session: Option<&str>) -> (tempfile::TempDir, Arc<AppState>) {
            let d = tempfile::tempdir().unwrap();
            let root = d.path().join("course");
            std::fs::create_dir_all(&root).unwrap();
            let sp = d.path().join("settings.json");
            let mut store = SettingsStore::default();
            store.set_course(
                &root,
                CourseSettings { agent_command: Some(cmd.into()), session_id: session.map(String::from), commit_only_when_asked: false, ..Default::default() },
            );
            store.save(&sp).unwrap();
            let st = AppState::with_shell(sp, d.path(), Some("/bin/sh".into()), false).unwrap();
            *st.root.lock().unwrap() = Some(root);
            (d, st)
        }

        fn wait_exits(rec: &Rec, n: usize) {
            let t = Instant::now();
            while rec.exits.lock().unwrap().len() < n && t.elapsed() < Duration::from_secs(10) {
                std::thread::sleep(Duration::from_millis(20));
            }
        }

        #[test]
        fn failed_resume_retries_fresh_once() {
            // The "agent" prints its arguments and fails at once.
            let (d, st) = state("sh -c 'echo ARGS:\"$*\"; exit 1' x", Some("old-id"));
            let rec = Arc::new(Rec::default());
            st.start_agent(rec.clone(), 80, 24, false).unwrap();
            wait_exits(&rec, 1);
            std::thread::sleep(Duration::from_millis(300));
            let out = rec.out.lock().unwrap().concat();
            assert_eq!(*rec.exits.lock().unwrap(), vec![Some(1)]);
            assert!(out.contains("--resume old-id"), "{out}");
            assert!(out.contains(RESUME_FAILED_NOTICE.trim()), "{out}");
            assert_eq!(out.matches("ARGS:").count(), 2, "{out}");
            let root = st.root.lock().unwrap().clone().unwrap();
            assert_eq!(SettingsStore::load(&d.path().join("settings.json")).course(&root).session_id, None);
            // The hook server runs and the agent got its address and token.
            assert!(st.hook_addr().is_some());
        }

        #[test]
        fn fresh_start_does_not_retry() {
            let (_d, st) = state("sh -c 'echo ARGS:\"$*\"; exit 1' x", Some("old-id"));
            let rec = Arc::new(Rec::default());
            st.start_agent(rec.clone(), 80, 24, true).unwrap();
            wait_exits(&rec, 1);
            std::thread::sleep(Duration::from_millis(300));
            let out = rec.out.lock().unwrap().concat();
            assert!(!out.contains("--resume") && !out.contains("M+Code:"), "{out}");
            assert_eq!(*rec.exits.lock().unwrap(), vec![Some(1)]);
        }

        #[test]
        fn env_and_input_and_stop() {
            let (_d, st) = state("sh -c 'echo ADDR=$MPLUSCODE_HOOK_ADDR; read x; echo got:$x; sleep 30' x", None);
            let rec = Arc::new(Rec::default());
            st.start_agent(rec.clone(), 80, 24, false).unwrap();
            std::thread::sleep(Duration::from_millis(300));
            st.resize_agent(100, 30).unwrap();
            st.write_agent(b"hey\r").unwrap();
            std::thread::sleep(Duration::from_millis(300));
            st.stop_agent();
            wait_exits(&rec, 1);
            let out = rec.out.lock().unwrap().concat();
            let addr = st.hook_addr().unwrap().to_string();
            assert!(out.contains(&format!("ADDR={addr}")), "{out}");
            assert!(out.contains("got:hey"), "{out}");
            assert_eq!(rec.exits.lock().unwrap().len(), 1);
            assert!(st.write_agent(b"x").is_err());
        }

        #[derive(Default)]
        struct Calls(Mutex<Vec<&'static str>>);
        impl AgentObserver for Calls {
            fn agent_started(&self, _generic: bool, _hooks: bool) {
                self.0.lock().unwrap().push("started");
            }
            fn agent_stopped(&self) {
                self.0.lock().unwrap().push("stopped");
            }
        }

        /// `claude` missing in WSL exits at once (127): its exit must be reported after its
        /// start, so the session does not think it runs (and arm the hooks grace timer).
        #[test]
        fn agent_that_exits_at_once_is_reported_started_then_stopped() {
            let (_d, st) = state("sh -c 'exit 127' x", None);
            let calls = Arc::new(Calls::default());
            *st.agent_observer.write().unwrap() = Some(calls.clone());
            *st.notify_delay.lock().unwrap() = Duration::from_millis(500);
            let rec = Arc::new(Rec::default());
            st.start_agent(rec.clone(), 80, 24, true).unwrap();
            wait_exits(&rec, 1);
            std::thread::sleep(Duration::from_millis(200));
            assert_eq!(*rec.exits.lock().unwrap(), vec![Some(127)]);
            assert_eq!(*calls.0.lock().unwrap(), ["started", "stopped"]);
        }

        #[test]
        fn no_root_or_command_is_an_error() {
            let (_d, st) = state("", None);
            let generic = {
                let root = st.root.lock().unwrap().clone().unwrap();
                let mut s = SettingsStore::load(&st.settings_path);
                s.set_course(&root, CourseSettings { agent: AgentKind::Generic, ..Default::default() });
                s.save(&st.settings_path).unwrap();
                root
            };
            let rec = Arc::new(Rec::default());
            assert!(st.start_agent(rec.clone(), 80, 24, false).is_err());
            let _ = generic;
            *st.root.lock().unwrap() = None;
            assert!(st.start_agent(rec, 80, 24, false).is_err());
        }
    }
}
