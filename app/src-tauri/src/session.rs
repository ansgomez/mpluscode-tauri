//! The open course: selection, turns (from hooks, or from file watching), builds, and the
//! events the UI gets. No Tauri types: events go through `EventSink`.

use crate::agent;
use crate::serve::{self, Served};
use crate::builds::{BuildJob, BuildQueue, BuildRunner, BuildState, ProcessRunner, StatusFn, RETRY_DELAY};
use crate::state::{AgentObserver, AppState};
use crate::watch::{relative, Debouncer, Hit, PathsFn, Watcher, WatchMap, POLL_INTERVAL};
use mpluscode_core::{
    build_command, changed_files, context_line, course_root, effective_distro, first_changed_slide, is_wsl_unc, open_course,
    parse_slides, pdf_projects, scan_tree, stale_kinds, style_guide, to_wsl, wrap_command, wsl_build_command, BuildKind, Course,
    CourseKind, CourseSettings, Env, HookEvent, Platform, SettingsStore, TreeState, TurnContext,
};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};

/// PDF reload after the file has been quiet this long.
pub const RELOAD_QUIET: Duration = Duration::from_secs(1);
/// A watch turn (generic profile) ends after this long without changes (as Swift GenericTurns).
pub const TURN_QUIET: Duration = Duration::from_secs(3);
/// Claude started with the hook settings and no hook request (any event, `SessionStart`
/// included) came this long after the start: hooks are unreachable.
pub const HOOK_GRACE: Duration = Duration::from_secs(20);
/// The prompt hook's reply comes at most this long after the request arrived; a baseline
/// scan that is not done by then is dropped (the turn is untracked).
pub const PROMPT_DEADLINE: Duration = Duration::from_secs(8);

// MARK: views and events

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeckView {
    pub name: String,
    pub group: String,
    pub pdf: String,
    pub html: Option<String>,
    pub is_pdf_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CourseView {
    pub root: String,
    pub kind: CourseKind,
    pub decks: Vec<DeckView>,
    /// The entry to select first (the application folder that was opened, else 0).
    pub initial_deck: usize,
    /// The folder the viewer's `mpc` URLs are relative to (`serve::serve_root`).
    pub serve_root: String,
}

impl CourseView {
    pub fn of(course: &Course, initial_deck: usize) -> Self {
        let s = |p: &Path| p.to_string_lossy().into_owned();
        CourseView {
            root: s(&course.root),
            kind: course.kind,
            decks: course
                .decks
                .iter()
                .map(|d| DeckView {
                    name: d.name.clone(),
                    group: d.group.clone(),
                    pdf: s(&d.pdf()),
                    html: (!d.is_pdf_only()).then(|| s(&d.html())),
                    is_pdf_only: d.is_pdf_only(),
                })
                .collect(),
            initial_deck,
            serve_root: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SlideView {
    pub number: usize,
    pub title: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TurnEnded {
    pub changed_decks: Vec<usize>,
    /// (deck, slide)
    pub jump: Option<(usize, usize)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BuildStatus {
    pub deck_index: usize,
    pub kind: String,
    pub state: BuildState,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppEvent {
    TurnEnded(TurnEnded),
    FileChanged { deck_index: usize },
    CourseChanged(CourseView),
    BuildStatus(BuildStatus),
    HooksUnreachable,
    /// Hooks arrived after `HooksUnreachable` was reported: the notice was a false alarm.
    HooksReachable,
    /// The HTML deck moved to `slide` by itself (its slide beacon).
    DeckSlide { deck_index: usize, slide: usize },
}

impl AppEvent {
    pub fn name(&self) -> &'static str {
        match self {
            AppEvent::TurnEnded(_) => "turn-ended",
            AppEvent::FileChanged { .. } => "file-changed",
            AppEvent::CourseChanged(_) => "course-changed",
            AppEvent::BuildStatus(_) => "build-status",
            AppEvent::HooksUnreachable => "hooks-unreachable",
            AppEvent::HooksReachable => "hooks-reachable",
            AppEvent::DeckSlide { .. } => "deck-slide",
        }
    }

    pub fn payload(&self) -> Value {
        match self {
            AppEvent::TurnEnded(t) => serde_json::to_value(t),
            AppEvent::FileChanged { deck_index } => Ok(serde_json::json!({ "deck_index": deck_index })),
            AppEvent::CourseChanged(c) => serde_json::to_value(c),
            AppEvent::BuildStatus(b) => serde_json::to_value(b),
            AppEvent::HooksUnreachable | AppEvent::HooksReachable => Ok(Value::Null),
            AppEvent::DeckSlide { deck_index, slide } => Ok(serde_json::json!({ "deck_index": deck_index, "slide": slide })),
        }
        .unwrap_or(Value::Null)
    }
}

/// Where events go (Tauri events in the app, a recorder in tests).
pub trait EventSink: Send + Sync + 'static {
    fn emit(&self, event: AppEvent);
}

// MARK: configuration

/// Hashes the course tree (counted in tests).
pub trait Scanner: Send + Sync + 'static {
    fn scan(&self, root: &Path, exclude: &[PathBuf]) -> io::Result<TreeState>;
}

pub struct TreeScanner;

impl Scanner for TreeScanner {
    fn scan(&self, root: &Path, exclude: &[PathBuf]) -> io::Result<TreeState> {
        scan_tree(root, exclude)
    }
}

/// Whether `make` exists where builds run (login shell PATH, or inside WSL).
pub type MakeProbe = Arc<dyn Fn(Platform, Option<&str>) -> bool + Send + Sync>;

pub struct SessionConfig {
    pub platform: Platform,
    pub scanner: Arc<dyn Scanner>,
    pub runner: Arc<dyn BuildRunner>,
    pub make_probe: MakeProbe,
    pub retry_delay: Duration,
    pub reload_quiet: Duration,
    pub turn_quiet: Duration,
    pub hook_grace: Duration,
    pub prompt_deadline: Duration,
    /// Start file watchers (off in tests that feed paths by hand).
    pub watch: bool,
    /// Builds get the login shell's PATH (Unix).
    pub login_path: bool,
}

impl SessionConfig {
    pub fn real() -> Self {
        SessionConfig {
            platform: agent::host_platform(),
            scanner: Arc::new(TreeScanner),
            runner: Arc::new(ProcessRunner::default()),
            make_probe: Arc::new(probe_make),
            retry_delay: RETRY_DELAY,
            reload_quiet: RELOAD_QUIET,
            turn_quiet: TURN_QUIET,
            hook_grace: HOOK_GRACE,
            prompt_deadline: PROMPT_DEADLINE,
            watch: true,
            login_path: true,
        }
    }
}

/// `make` on the login shell's PATH (Unix), or `command -v make` inside WSL (Windows).
pub fn probe_make(platform: Platform, distro: Option<&str>) -> bool {
    match platform {
        Platform::Unix => {
            let path = agent::user_path().or_else(|| std::env::var("PATH").ok()).unwrap_or_default();
            std::env::split_paths(&path).any(|d| is_executable(&d.join("make")))
        }
        Platform::Windows => {
            let mut c = std::process::Command::new("wsl.exe");
            if let Some(d) = distro.filter(|d| !d.is_empty()) {
                c.args(["-d", d]);
            }
            c.args(["-e", "sh", "-lc", "command -v make"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
            }
            c.status().is_ok_and(|s| s.success())
        }
    }
}

fn is_executable(p: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        p.is_file()
    }
}

/// How the agent sees `p`: a WSL path on Windows, else relative to the root (absolute outside).
pub fn path_for_agent(platform: Platform, root: &Path, p: &Path) -> String {
    match platform {
        Platform::Windows => to_wsl(p).unwrap_or_else(|| p.to_string_lossy().into_owned()),
        Platform::Unix => relative(p, root).filter(|r| !r.is_empty()).unwrap_or_else(|| p.to_string_lossy().into_owned()),
    }
}

/// The deck whose folder holds `path` (the deepest one).
fn deck_for(course: &Course, path: &Path) -> Option<usize> {
    course
        .decks
        .iter()
        .enumerate()
        .filter(|(_, d)| !d.is_pdf_only() && path.starts_with(&d.folder))
        .max_by_key(|(_, d)| d.folder.components().count())
        .map(|(i, _)| i)
}

/// Decks a turn changed (by folder) and where to jump: the first changed slide of the open
/// deck if it changed, else of the first changed deck (slide 1 when none is known).
/// `texts`: the decks' Markdown at the turn's start.
pub fn turn_changes(
    course: &Course,
    before: &TreeState,
    after: &TreeState,
    texts: &HashMap<usize, String>,
    open: Option<usize>,
) -> (Vec<usize>, Option<(usize, usize)>) {
    let decks: BTreeSet<usize> = changed_files(before, after)
        .iter()
        .filter_map(|f| deck_for(course, &course.root.join(f)))
        .collect();
    let slide_of = |i: usize| {
        let d = &course.decks[i];
        let now = d.markdown.as_ref().and_then(|m| std::fs::read_to_string(m).ok()).unwrap_or_default();
        first_changed_slide(d, texts.get(&i).map(String::as_str).unwrap_or(""), &now)
    };
    let jump = match open.filter(|o| decks.contains(o)) {
        Some(o) => slide_of(o).map(|s| (o, s)),
        None => decks.first().map(|&f| (f, slide_of(f).unwrap_or(1))),
    };
    (decks.into_iter().collect(), jump)
}

fn outputs(course: &Course) -> Vec<PathBuf> {
    course.decks.iter().filter(|d| !d.is_pdf_only()).flat_map(|d| [d.pdf(), d.html()]).collect()
}

fn read_texts(course: &Course) -> HashMap<usize, String> {
    course
        .decks
        .iter()
        .enumerate()
        .filter_map(|(i, d)| Some((i, std::fs::read_to_string(d.markdown.as_ref()?).ok()?)))
        .collect()
}

/// What the poller watches in a `\\wsl.localhost\` folder.
fn poll_targets(course: &Course) -> Vec<PathBuf> {
    let mut t = BTreeSet::new();
    for d in &course.decks {
        if d.is_pdf_only() {
            if let Some(out) = d.pdf().parent() {
                t.insert(out.to_path_buf());
            }
        } else {
            t.insert(d.folder.join("figures"));
        }
        t.insert(d.folder.clone());
    }
    t.into_iter().collect()
}

fn kind_word(k: BuildKind) -> &'static str {
    match k {
        BuildKind::Pdf => "pdf",
        BuildKind::Html => "html",
    }
}

// MARK: session

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum AgentMode {
    #[default]
    Off,
    Hooks,
    Generic,
}

#[derive(Default)]
struct State {
    course: Option<Course>,
    folder: Option<PathBuf>,
    key: Option<PathBuf>,
    settings: CourseSettings,
    deck: Option<usize>,
    slide: Option<usize>,
    epoch: u64,
    /// `make` where builds run: probed in the background at course open.
    has_make: Arc<OnceLock<bool>>,
    agent: AgentMode,
    hooks_seen: bool,
    /// Claude's hooks are unreachable: turns come from file watching.
    fallback: bool,
    map: WatchMap,
}

impl State {
    /// Turns come from file watching.
    fn watching(&self) -> bool {
        self.agent == AgentMode::Generic || (self.agent == AgentMode::Hooks && self.fallback)
    }
}

struct OpenTurn {
    epoch: u64,
    baseline: Option<TreeState>,
    texts: HashMap<usize, String>,
}

#[derive(Default)]
struct TurnSlot {
    open: Option<OpenTurn>,
}

pub struct Session {
    app: Arc<AppState>,
    sink: Arc<dyn EventSink>,
    cfg: SessionConfig,
    builds: BuildQueue,
    state: Mutex<State>,
    /// Serialises turn starts and ends (hook calls run concurrently). Lock before `state`.
    turn: Mutex<TurnSlot>,
    /// Watched changes since the open watch turn began.
    pending: AtomicBool,
    /// `HooksUnreachable` was emitted and not yet retracted by `HooksReachable`.
    unreachable_reported: AtomicBool,
    reload_set: Mutex<BTreeSet<(u64, usize)>>,
    reload: Debouncer,
    quiet: Debouncer,
    grace: Debouncer,
    watcher: Mutex<Option<Watcher>>,
    /// What the `mpc` scheme serves (the open course only).
    served: Served,
    me: Weak<Session>,
}

struct Observer(Weak<Session>);

impl AgentObserver for Observer {
    fn agent_started(&self, generic: bool, hooks: bool) {
        if let Some(s) = self.0.upgrade() {
            s.agent_started(generic, hooks);
        }
    }
    fn agent_stopped(&self) {
        if let Some(s) = self.0.upgrade() {
            s.agent_stopped();
        }
    }
    fn hook_request(&self) {
        if let Some(s) = self.0.upgrade() {
            s.hooks_seen();
        }
    }
}

impl Session {
    pub fn new(app: Arc<AppState>, sink: Arc<dyn EventSink>, cfg: SessionConfig) -> Arc<Session> {
        Arc::new_cyclic(|me: &Weak<Session>| {
            let w = me.clone();
            let status: StatusFn = Arc::new(move |job, st, msg| {
                if let Some(s) = w.upgrade() {
                    s.build_status(job, st, msg);
                }
            });
            let builds = BuildQueue::new(cfg.runner.clone(), cfg.retry_delay, status);
            let timer = |f: fn(&Session), d: Duration| {
                let w = me.clone();
                Debouncer::new(d, move || {
                    if let Some(s) = w.upgrade() {
                        f(&s);
                    }
                })
            };
            Session {
                reload: timer(Session::reload_due, cfg.reload_quiet),
                quiet: timer(Session::quiet_due, cfg.turn_quiet),
                grace: timer(Session::grace_due, cfg.hook_grace),
                app,
                sink,
                cfg,
                builds,
                state: Mutex::new(State::default()),
                turn: Mutex::new(TurnSlot::default()),
                pending: AtomicBool::new(false),
                unreachable_reported: AtomicBool::new(false),
                reload_set: Mutex::new(BTreeSet::new()),
                watcher: Mutex::new(None),
                served: Served::default(),
                me: me.clone(),
            }
        })
    }

    /// Routes the app's hook calls and agent starts/exits here.
    pub fn install(self: &Arc<Self>) {
        let w = Arc::downgrade(self);
        *self.app.hook_handler.write().unwrap() = Some(Arc::new(move |e| w.upgrade().and_then(|s| s.handle_hook(e))));
        *self.app.agent_observer.write().unwrap() = Some(Arc::new(Observer(Arc::downgrade(self))));
    }

    /// The files the viewer may load.
    pub fn served(&self) -> &Served {
        &self.served
    }

    fn st(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn emit(&self, e: AppEvent) {
        self.sink.emit(e);
    }

    // MARK: opening and settings

    pub fn open_folder(&self, folder: &Path) -> Result<CourseView, String> {
        let key = course_root(folder);
        let settings = {
            let _g = self.app.settings_lock.lock().unwrap();
            SettingsStore::load(&self.app.settings_path).course(&key)
        };
        let course = Self::open_with(folder, &settings)?;
        let view = self.install_course(folder.to_path_buf(), key, settings, course);
        let _g = self.app.settings_lock.lock().unwrap();
        let mut store = SettingsStore::load(&self.app.settings_path);
        store.add_recent(folder);
        if let Err(e) = store.save(&self.app.settings_path) {
            eprintln!("M+Code: cannot save the recent folders: {e}");
        }
        Ok(view)
    }

    fn open_with(folder: &Path, s: &CourseSettings) -> Result<Course, String> {
        let root = s.root_override.as_deref().filter(|p| !p.as_os_str().to_string_lossy().trim().is_empty());
        open_course(folder, s.kind, root).map_err(|e| e.to_string())
    }

    fn install_course(&self, folder: PathBuf, key: PathBuf, settings: CourseSettings, course: Course) -> CourseView {
        let initial = if course.kind == CourseKind::Pdf {
            course.decks.iter().position(|d| d.folder == folder).unwrap_or(0)
        } else {
            0
        };
        let mut view = CourseView::of(&course, initial);
        // Only this course's files are served from now on (the old root is dropped).
        let serve = serve::serve_root(&course.root, &folder, serve::home_dir().as_deref());
        self.served.set(Some(&serve));
        view.serve_root = serve.to_string_lossy().into_owned();
        let switching = {
            let st = self.st();
            st.key.as_deref() != Some(&key) || st.course.as_ref().map(|c| &c.root) != Some(&course.root)
        };
        if switching {
            // The old course's agent runs in the old root; its exit is no turn of this one.
            {
                let mut st = self.st();
                st.agent = AgentMode::Off;
                st.fallback = false;
            }
            self.app.stop_agent();
        }
        self.builds.clear();
        self.quiet.cancel();
        self.pending.store(false, Ordering::SeqCst);
        let watching = {
            let mut t = self.turn.lock().unwrap();
            t.open = None;
            let mut st = self.st();
            st.epoch += 1;
            st.map = WatchMap::new(&course, None);
            *self.app.root.lock().unwrap() = Some(course.root.clone());
            *self.app.key.lock().unwrap() = Some(key.clone());
            st.course = Some(course);
            st.folder = Some(folder);
            st.key = Some(key);
            st.settings = settings;
            st.deck = None;
            st.slide = None;
            st.has_make = Arc::new(OnceLock::new());
            let distro = st.course.as_ref().and_then(|c| effective_distro(st.settings.wsl_distro.as_deref(), &c.root));
            (st.watching(), st.has_make.clone(), distro)
        };
        let (watching, make, distro) = watching;
        // Probe `make` now (on Windows it starts WSL): never on a hook's reply path.
        let probe = self.cfg.make_probe.clone();
        let platform = self.cfg.platform;
        std::thread::spawn(move || {
            make.get_or_init(|| probe(platform, distro.as_deref()));
        });
        self.restart_watcher();
        if watching {
            self.begin_watch_async();
        }
        view
    }

    pub fn recent_folders(&self) -> Vec<String> {
        let _g = self.app.settings_lock.lock().unwrap();
        SettingsStore::load(&self.app.settings_path).recent.iter().map(|p| p.to_string_lossy().into_owned()).collect()
    }

    pub fn get_settings(&self) -> CourseSettings {
        self.st().settings.clone()
    }

    /// Saves the open course's settings; a new kind or root reopens the folder
    /// (`course-changed`). The stored agent session id is kept.
    pub fn set_settings(&self, mut new: CourseSettings) -> Result<Option<CourseView>, String> {
        let (key, folder, old) = {
            let st = self.st();
            (st.key.clone(), st.folder.clone(), st.settings.clone())
        };
        let (Some(key), Some(folder)) = (key, folder) else { return Err("No folder is open.".into()) };
        let reopen = old.kind != new.kind || old.root_override != new.root_override;
        // A kind or root that does not open is refused (nothing saved).
        let course = if reopen { Some(Self::open_with(&folder, &new)?) } else { None };
        {
            let _g = self.app.settings_lock.lock().unwrap();
            let mut store = SettingsStore::load(&self.app.settings_path);
            new.session_id = store.course(&key).session_id;
            store.set_course(&key, new.clone());
            store.save(&self.app.settings_path).map_err(|e| format!("Could not save the settings: {e}"))?;
        }
        let Some(course) = course else {
            self.st().settings = new;
            return Ok(None);
        };
        let view = self.install_course(folder, key, new, course);
        self.emit(AppEvent::CourseChanged(view.clone()));
        Ok(Some(view))
    }

    // MARK: selection

    /// The deck (index into the course's list) and slide the user looks at. A newly selected
    /// deck gets its stale outputs built.
    pub fn select(&self, deck: Option<usize>, slide: Option<usize>) -> Result<(), String> {
        let build = {
            let mut st = self.st();
            let course = st.course.as_ref().ok_or("No folder is open.")?;
            if deck.is_some_and(|d| d >= course.decks.len()) {
                return Err("No such deck.".into());
            }
            let changed = st.deck != deck;
            if changed {
                st.map = WatchMap::new(course, deck);
            }
            st.deck = deck;
            st.slide = slide;
            changed.then_some(deck).flatten()
        };
        if let Some(d) = build {
            self.ensure_built(d);
        }
        Ok(())
    }

    /// The HTML deck page `page` (its URL path) reports `slide` (its beacon): if that is the
    /// open deck's page, its selection follows (clamped to its slides) and the window hears of it
    /// (`deck-slide`). Anything else is ignored.
    pub fn deck_slide(&self, page: &str, slide: usize) {
        let Some((index, deck)) = ({
            let st = self.st();
            st.deck.and_then(|d| Some((d, st.course.as_ref()?.decks.get(d)?.clone())))
        }) else {
            return;
        };
        // Only the open deck's own page counts: a late beacon from another deck is dropped.
        let Ok(file) = self.served().resolve(page) else { return };
        if deck.html().canonicalize().ok() != Some(file) {
            return;
        }
        // At most its last slide.
        let count = self.deck_slides(index).map(|s| s.len()).unwrap_or(0);
        if count == 0 {
            return;
        }
        let slide = slide.min(count);
        {
            let mut st = self.st();
            if st.deck != Some(index) {
                return;
            }
            st.slide = Some(slide);
        }
        self.sink.emit(AppEvent::DeckSlide { deck_index: index, slide });
    }

    pub fn deck_slides(&self, deck: usize) -> Result<Vec<SlideView>, String> {
        let d = self.st().course.as_ref().and_then(|c| c.decks.get(deck).cloned()).ok_or("No such deck.")?;
        let Some(md) = d.markdown else { return Ok(vec![]) };
        let text = std::fs::read_to_string(&md).map_err(|e| format!("Could not read {}: {e}", md.display()))?;
        Ok(parse_slides(&text).into_iter().map(|s| SlideView { number: s.number, title: s.title, text: s.text }).collect())
    }

    /// The context line for the current selection (also what a prompt gets).
    pub fn context(&self) -> String {
        let (course, deck, slide, settings) = {
            let st = self.st();
            let course = st.course.clone().unwrap_or(Course { root: PathBuf::new(), decks: vec![], kind: CourseKind::Marp });
            let deck = st.deck.and_then(|i| course.decks.get(i).cloned());
            (course, deck, st.slide, st.settings.clone())
        };
        let slide = slide.and_then(|n| {
            let text = std::fs::read_to_string(deck.as_ref()?.markdown.as_ref()?).ok()?;
            parse_slides(&text).into_iter().find(|s| s.number == n)
        });
        let style = (course.kind == CourseKind::Marp && !course.root.as_os_str().is_empty())
            .then(|| style_guide(&course.root, deck.as_ref().map(|d| d.folder.as_path())))
            .flatten();
        let ctx = TurnContext { deck, slide, commit_only_when_asked: settings.commit_only_when_asked, style_guide: style };
        let (platform, root) = (self.cfg.platform, course.root.clone());
        context_line(&ctx, &course, &|p| path_for_agent(platform, &root, p))
    }

    // MARK: builds

    fn job(&self, deck_index: usize, kind: BuildKind) -> Option<BuildJob> {
        let (course, settings, epoch, cached) = {
            let st = self.st();
            (st.course.clone()?, st.settings.clone(), st.epoch, st.has_make.clone())
        };
        let deck = course.decks.get(deck_index).filter(|d| !d.is_pdf_only())?;
        // Waits for the probe started at course open if it still runs.
        let distro = effective_distro(settings.wsl_distro.as_deref(), &course.root);
        let has_make = *cached.get_or_init(|| (self.cfg.make_probe)(self.cfg.platform, distro.as_deref()));
        let env = Env {
            has_heavy: course.root.join("toolkit/tools/heavy.sh").is_file(),
            has_makefile: deck.folder.join("Makefile").is_file(),
            has_make,
        };
        let cmd = build_command(kind, deck, &course.root, &env, &settings);
        let ((program, args), cancel) = match self.cfg.platform {
            Platform::Unix => (wrap_command(&cmd, &course.root, Platform::Unix, None), None),
            // Its own process group inside WSL, its id in a per-job pidfile: cancel stops the
            // Linux-side tree, which ending wsl.exe does not.
            Platform::Windows => {
                let pidfile = format!("/tmp/mpluscode-build-{}.pid", agent::new_token());
                let (run, stop) = wsl_build_command(&cmd, &course.root, settings.wsl_distro.as_deref(), &pidfile);
                (run, Some(stop))
            }
        };
        let mut env = vec![];
        if self.cfg.platform == Platform::Unix && self.cfg.login_path {
            if let Some(p) = agent::user_path() {
                env.push(("PATH".to_string(), p));
            }
        }
        Some(BuildJob { epoch, deck_index, kind, program, args, env, skip_if_fresh: None, cancel })
    }

    /// Queues the stale outputs of deck `i`.
    fn ensure_built(&self, i: usize) {
        let deck = self.st().course.as_ref().and_then(|c| c.decks.get(i).cloned());
        let Some(deck) = deck else { return };
        for kind in stale_kinds(&deck) {
            if let Some(mut j) = self.job(i, kind) {
                // Checked again when the job starts: it may be built by then.
                j.skip_if_fresh = Some(deck.clone());
                self.builds.enqueue(j);
            }
        }
    }

    /// Builds both outputs of deck `i` now.
    pub fn rebuild(&self, i: usize) -> Result<(), String> {
        let ok = self.st().course.as_ref().and_then(|c| c.decks.get(i)).is_some_and(|d| !d.is_pdf_only());
        if !ok {
            return Err("This entry has nothing to build.".into());
        }
        for kind in [BuildKind::Pdf, BuildKind::Html] {
            if let Some(j) = self.job(i, kind) {
                self.builds.enqueue(j);
            }
        }
        Ok(())
    }

    pub fn build_log(&self) -> String {
        self.builds.log()
    }

    /// Waits for the queued builds (tests).
    pub fn wait_builds(&self, timeout: Duration) -> bool {
        self.builds.wait_idle(timeout)
    }

    fn build_status(&self, job: &BuildJob, state: BuildState, message: &str) {
        let open = {
            let st = self.st();
            if st.epoch != job.epoch {
                return;
            }
            st.deck
        };
        self.emit(AppEvent::BuildStatus(BuildStatus {
            deck_index: job.deck_index,
            kind: kind_word(job.kind).into(),
            state,
            message: message.into(),
        }));
        if state == BuildState::Ok && open == Some(job.deck_index) {
            self.emit(AppEvent::FileChanged { deck_index: job.deck_index });
        }
    }

    // MARK: turns from hooks

    /// A hook call (on its connection's thread); the context line for a submitted prompt.
    pub fn handle_hook(&self, e: HookEvent) -> Option<String> {
        let arrived = Instant::now();
        self.hooks_seen();
        match e {
            HookEvent::PromptSubmitted { .. } => Some(self.prompt_submitted(arrived)),
            HookEvent::Stopped { .. } => {
                self.end_turn(true);
                None
            }
            HookEvent::Idle { .. } => {
                self.end_turn(false);
                None
            }
            HookEvent::ToolUsed { .. } => None,
        }
    }

    /// A hook request with the right token arrived (any event): hooks work.
    fn hooks_seen(&self) {
        let was_fallback = {
            let mut st = self.st();
            st.hooks_seen = true;
            std::mem::replace(&mut st.fallback, false)
        };
        self.grace.cancel();
        if self.unreachable_reported.swap(false, Ordering::SeqCst) {
            // The notice was a false alarm (a trust or login prompt delayed the first hook);
            // a later real failure is reported again.
            self.emit(AppEvent::HooksReachable);
        }
        if was_fallback {
            // Hooks work after all: the open watch turn ends at the next prompt or stop.
            self.quiet.cancel();
            self.pending.store(false, Ordering::SeqCst);
        }
    }

    /// Returns the context line (from the selection only) by `prompt_deadline` after
    /// `arrived`. In the background: the open turn ends, then the new turn's baseline scan
    /// runs; a baseline not done before the reply is dropped (it could hold the agent's edits).
    fn prompt_submitted(&self, arrived: Instant) -> String {
        let line = self.context();
        let replied = Arc::new(Mutex::new(false));
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let w = self.me.clone();
        let r2 = replied.clone();
        std::thread::spawn(move || {
            let Some(s) = w.upgrade() else { return };
            let mut t = s.turn.lock().unwrap();
            if t.open.is_some() {
                s.finish(&mut t, false);
            }
            let mut turn = s.open_turn();
            // Under `replied`: either the reply waits for this baseline, or it is dropped.
            let late = *r2.lock().unwrap();
            if late {
                if let Some(o) = turn.as_mut() {
                    o.baseline = None;
                    o.texts.clear();
                }
            }
            t.open = turn;
            drop(t);
            let _ = tx.send(());
        });
        let left = self.cfg.prompt_deadline.saturating_sub(arrived.elapsed());
        if rx.recv_timeout(left).is_err() {
            *replied.lock().unwrap() = true;
        }
        line
    }

    /// Ends the open turn; with `always`, also without one (no baseline: reload and rebuild
    /// stale outputs only).
    fn end_turn(&self, always: bool) {
        let mut t = self.turn.lock().unwrap();
        if t.open.is_none() && !always {
            return;
        }
        self.finish(&mut t, false);
    }

    /// A turn opened now: the course's hashes and deck texts (Marp).
    fn open_turn(&self) -> Option<OpenTurn> {
        let (course, epoch) = {
            let st = self.st();
            (st.course.clone()?, st.epoch)
        };
        if course.kind == CourseKind::Pdf {
            return Some(OpenTurn { epoch, baseline: None, texts: HashMap::new() });
        }
        let baseline = self.cfg.scanner.scan(&course.root, &outputs(&course)).ok();
        let texts = if baseline.is_some() { read_texts(&course) } else { HashMap::new() };
        Some(OpenTurn { epoch, baseline, texts })
    }

    /// Ends the open turn (or a turn without baseline): finds what changed, rebuilds the open
    /// deck's stale outputs, emits `turn-ended`. PDF projects: no scans, rediscovery. With
    /// `next`, a watch turn opens with the end state as its baseline.
    fn finish(&self, t: &mut TurnSlot, next: bool) {
        let turn = t.open.take();
        let (course, epoch, open) = {
            let st = self.st();
            let Some(course) = st.course.clone() else { return };
            (course, st.epoch, st.deck)
        };
        let turn = turn.filter(|o| o.epoch == epoch);
        if course.kind == CourseKind::Pdf {
            if next {
                t.open = Some(OpenTurn { epoch, baseline: None, texts: HashMap::new() });
            }
            let open = self.rediscover();
            self.emit(AppEvent::TurnEnded(TurnEnded { changed_decks: open.into_iter().collect(), jump: None }));
            return;
        }
        let base = turn.and_then(|o| Some((o.baseline?, o.texts)));
        let end = if base.is_some() || next { self.cfg.scanner.scan(&course.root, &outputs(&course)).ok() } else { None };
        let (changed_decks, jump) = match (&base, &end) {
            (Some((b, texts)), Some(e)) => turn_changes(&course, b, e, texts, open),
            _ => (vec![], None),
        };
        if next {
            let texts = if end.is_some() { read_texts(&course) } else { HashMap::new() };
            t.open = Some(OpenTurn { epoch, baseline: end, texts });
        }
        if let Some(d) = open {
            self.ensure_built(d);
        }
        self.emit(AppEvent::TurnEnded(TurnEnded { changed_decks, jump }));
    }

    /// PDF project: new or removed entries become the course (`course-changed`, selection
    /// kept by PDF path). Returns the open entry.
    fn rediscover(&self) -> Option<usize> {
        let (course, open) = {
            let st = self.st();
            (st.course.clone()?, st.deck)
        };
        let fresh = pdf_projects::open(&course.root);
        if fresh.decks == course.decks || fresh.decks.is_empty() {
            return open;
        }
        let open_pdf = open.and_then(|i| course.decks.get(i)).map(|d| d.pdf());
        let new_open = open.map(|_| open_pdf.and_then(|p| fresh.decks.iter().position(|d| d.pdf() == p)).unwrap_or(0));
        let mut view = CourseView::of(&fresh, new_open.unwrap_or(0));
        view.serve_root = self.served.root().unwrap_or_else(|| fresh.root.clone()).to_string_lossy().into_owned();
        {
            let mut st = self.st();
            st.map = WatchMap::new(&fresh, new_open);
            st.deck = new_open;
            st.course = Some(fresh);
        }
        self.restart_watcher();
        self.emit(AppEvent::CourseChanged(view));
        new_open
    }

    // MARK: turns from file watching

    fn agent_started(&self, generic: bool, hooks: bool) {
        self.grace.cancel();
        self.quiet.cancel();
        self.pending.store(false, Ordering::SeqCst);
        // A restart: the previous run's turn is nobody's.
        self.turn.lock().unwrap().open = None;
        let (watching, unreachable) = {
            let mut st = self.st();
            st.agent = if generic { AgentMode::Generic } else { AgentMode::Hooks };
            st.hooks_seen = false;
            st.fallback = !generic && !hooks;
            (st.watching(), st.fallback)
        };
        if unreachable {
            self.report_unreachable();
        } else if !generic {
            // Claude got the hook settings: some hook request must come within the window.
            self.grace.poke();
        }
        if watching {
            self.begin_watch_async();
        }
    }

    fn agent_stopped(&self) {
        self.quiet.cancel();
        self.grace.cancel();
        let was_watching = {
            let mut st = self.st();
            let w = st.watching();
            st.agent = AgentMode::Off;
            st.fallback = false;
            w
        };
        if !was_watching {
            return;
        }
        let mut t = self.turn.lock().unwrap();
        if self.pending.swap(false, Ordering::SeqCst) {
            self.finish(&mut t, false);
        } else {
            t.open = None;
        }
    }

    fn report_unreachable(&self) {
        if !self.unreachable_reported.swap(true, Ordering::SeqCst) {
            self.emit(AppEvent::HooksUnreachable);
        }
    }

    fn begin_watch_async(&self) {
        let w = self.me.clone();
        std::thread::spawn(move || {
            if let Some(s) = w.upgrade() {
                s.begin_watch();
            }
        });
    }

    /// Opens a watch turn (baseline now) unless a turn is open.
    fn begin_watch(&self) {
        let mut t = self.turn.lock().unwrap();
        if !self.st().watching() || t.open.is_some() {
            return;
        }
        t.open = self.open_turn();
    }

    /// Changed root-relative paths from the watcher.
    pub fn files_changed(&self, paths: Vec<String>) {
        let (epoch, pdf, watching, hits) = {
            let st = self.st();
            let hits: Vec<Hit> = paths.iter().filter_map(|p| st.map.classify(p)).collect();
            let pdf = st.course.as_ref().is_some_and(|c| c.kind == CourseKind::Pdf);
            (st.epoch, pdf, st.watching(), hits)
        };
        let mut activity = false;
        let mut reload = false;
        for h in &hits {
            match h {
                Hit::Output(i) => {
                    self.reload_set.lock().unwrap().insert((epoch, *i));
                    reload = true;
                    activity |= pdf;
                }
                Hit::Source => activity = true,
            }
        }
        if reload {
            self.reload.poke();
        }
        if activity && watching {
            self.pending.store(true, Ordering::SeqCst);
            self.quiet.poke();
        }
    }

    fn reload_due(&self) {
        let epoch = self.st().epoch;
        let due: BTreeSet<usize> = std::mem::take(&mut *self.reload_set.lock().unwrap())
            .into_iter()
            .filter(|(e, _)| *e == epoch)
            .map(|(_, i)| i)
            .collect();
        for deck_index in due {
            self.emit(AppEvent::FileChanged { deck_index });
        }
    }

    fn quiet_due(&self) {
        if !self.pending.swap(false, Ordering::SeqCst) {
            return;
        }
        let mut t = self.turn.lock().unwrap();
        if !self.st().watching() {
            return;
        }
        self.finish(&mut t, true);
    }

    fn grace_due(&self) {
        {
            let mut st = self.st();
            if st.agent != AgentMode::Hooks || st.hooks_seen || st.fallback {
                return;
            }
            st.fallback = true;
        }
        self.report_unreachable();
        self.begin_watch_async();
    }

    fn restart_watcher(&self) {
        if !self.cfg.watch {
            return;
        }
        let course = self.st().course.clone();
        let mut slot = self.watcher.lock().unwrap();
        *slot = None;
        let Some(course) = course else { return };
        let w = self.me.clone();
        let f: PathsFn = Arc::new(move |p| {
            if let Some(s) = w.upgrade() {
                s.files_changed(p);
            }
        });
        if is_wsl_unc(&course.root) {
            *slot = Some(Watcher::poll(&course.root, poll_targets(&course), POLL_INTERVAL, f));
        } else {
            match Watcher::events(&course.root, f) {
                Ok(w) => *slot = Some(w),
                Err(e) => eprintln!("M+Code: cannot watch {}: {e}", course.root.display()),
            }
        }
    }

    /// App quit: builds cancelled, watching ends.
    pub fn shutdown(&self) {
        *self.watcher.lock().unwrap() = None;
        self.quiet.cancel();
        self.reload.cancel();
        self.grace.cancel();
        self.builds.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mpluscode_core::NO_COMMIT;
    use std::fs::{self, File, FileTimes};
    use std::sync::atomic::AtomicUsize;
    use std::time::{Instant, SystemTime};

    #[derive(Default)]
    struct Rec(Mutex<Vec<AppEvent>>);
    impl EventSink for Rec {
        fn emit(&self, e: AppEvent) {
            self.0.lock().unwrap().push(e);
        }
    }
    impl Rec {
        fn all(&self) -> Vec<AppEvent> {
            self.0.lock().unwrap().clone()
        }
        fn turns(&self) -> Vec<TurnEnded> {
            self.all().into_iter().filter_map(|e| if let AppEvent::TurnEnded(t) = e { Some(t) } else { None }).collect()
        }
        fn wait_for(&self, what: &str, f: impl Fn(&[AppEvent]) -> bool) {
            let t = Instant::now();
            while !f(&self.all()) {
                assert!(t.elapsed() < Duration::from_secs(10), "timed out waiting for {what}: {:?}", self.all());
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    /// Counts scans; with `slow` set, each scan takes `SLOW_SCAN`.
    #[derive(Default)]
    struct Counting(AtomicUsize, AtomicBool);
    const SLOW_SCAN: Duration = Duration::from_millis(1500);
    impl Scanner for Counting {
        fn scan(&self, root: &Path, exclude: &[PathBuf]) -> io::Result<TreeState> {
            self.0.fetch_add(1, Ordering::SeqCst);
            if self.1.load(Ordering::SeqCst) {
                std::thread::sleep(SLOW_SCAN);
            }
            scan_tree(root, exclude)
        }
    }

    /// Deck, kind, arguments and the whole job of each run.
    type Run = (usize, BuildKind, Vec<String>, BuildJob);
    #[derive(Default)]
    struct Runs(Mutex<Vec<Run>>);
    impl BuildRunner for Runs {
        fn run(&self, job: &BuildJob, _log: &dyn Fn(&str), _cancelled: &dyn Fn() -> bool) -> io::Result<Option<i32>> {
            self.0.lock().unwrap().push((job.deck_index, job.kind, job.args.clone(), job.clone()));
            Ok(Some(0))
        }
    }
    impl Runs {
        fn kinds(&self) -> Vec<(usize, BuildKind)> {
            self.0.lock().unwrap().iter().map(|r| (r.0, r.1)).collect()
        }
    }

    struct Fx {
        d: tempfile::TempDir,
        s: Arc<Session>,
        rec: Arc<Rec>,
        scans: Arc<Counting>,
        runs: Arc<Runs>,
    }

    impl Fx {
        fn root(&self) -> PathBuf {
            self.d.path().join("course")
        }
        fn scans(&self) -> usize {
            self.scans.0.load(Ordering::SeqCst)
        }
    }

    fn put(p: &Path, s: &str) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, s).unwrap();
    }

    fn age(p: &Path, secs: i64) {
        let t = if secs >= 0 {
            SystemTime::now() - Duration::from_secs(secs as u64)
        } else {
            SystemTime::now() + Duration::from_secs((-secs) as u64)
        };
        File::options().write(true).open(p).unwrap().set_times(FileTimes::new().set_modified(t)).unwrap();
    }

    const DECK: &str = "---\nmarp: true\n---\n\n# One\n\n---\n\n# Two\n\n---\n\n# Three\n";

    /// course/{AGENTS.md, l/a (deck, built), l/b (deck, built)}.
    fn marp_fixture() -> Fx {
        marp_fixture_with(|_| {})
    }

    fn marp_fixture_with(f: impl FnOnce(&mut SessionConfig)) -> Fx {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("course");
        put(&root.join("AGENTS.md"), "rules");
        for n in ["a", "b"] {
            let dir = root.join("l").join(n);
            put(&dir.join("Makefile"), &format!("DECK := {n}\n"));
            put(&dir.join(format!("{n}.md")), DECK);
            put(&dir.join(format!("{n}.pdf")), "%PDF");
            put(&dir.join(format!("{n}.html")), "<html>");
            age(&dir.join(format!("{n}.md")), 100);
            age(&dir.join(format!("{n}.pdf")), 50);
            age(&dir.join(format!("{n}.html")), 50);
        }
        fixture_with(d, f)
    }

    fn fixture(d: tempfile::TempDir) -> Fx {
        fixture_with(d, |_| {})
    }

    fn fixture_with(d: tempfile::TempDir, f: impl FnOnce(&mut SessionConfig)) -> Fx {
        let rec = Arc::new(Rec::default());
        let scans = Arc::new(Counting::default());
        let runs = Arc::new(Runs::default());
        let app = AppState::new(d.path().join("settings.json"), d.path()).unwrap();
        let mut cfg = SessionConfig {
            platform: Platform::Unix,
            scanner: scans.clone(),
            runner: runs.clone(),
            make_probe: Arc::new(|_, _| true),
            retry_delay: Duration::from_millis(1),
            reload_quiet: Duration::from_millis(50),
            turn_quiet: Duration::from_millis(100),
            hook_grace: Duration::from_millis(100),
            prompt_deadline: Duration::from_secs(5),
            watch: false,
            login_path: false,
        };
        f(&mut cfg);
        let s = Session::new(app, rec.clone(), cfg);
        s.install();
        Fx { d, s, rec, scans, runs }
    }

    fn hook(fx: &Fx, e: HookEvent) -> Option<String> {
        // Through AppState, as the hook server calls it.
        fx.s.app.handle_hook(e)
    }

    #[test]
    fn serves_only_the_open_course() {
        let fx = marp_fixture();
        let root = fx.root();
        let view = fx.s.open_folder(&root).unwrap();
        assert_eq!(view.serve_root, root.to_string_lossy());
        assert!(fx.s.served().resolve("/l/a/a.pdf").is_ok());
        // Another course: the first one is no longer served.
        let other = fx.d.path().join("other");
        put(&other.join("AGENTS.md"), "rules");
        put(&other.join("x/x.md"), DECK);
        let view = fx.s.open_folder(&other).unwrap();
        assert_eq!(view.serve_root, other.to_string_lossy());
        assert_eq!(fx.s.served().resolve("/l/a/a.pdf"), Err(tauri::http::StatusCode::NOT_FOUND));
        assert!(fx.s.served().resolve("/x/x.md").is_ok());
    }

    #[test]
    fn marp_turn_jumps_to_changed_slide_and_builds_only_stale_kinds() {
        let fx = marp_fixture();
        let root = fx.root();
        let view = fx.s.open_folder(&root).unwrap();
        assert_eq!(view.kind, CourseKind::Marp);
        assert_eq!(view.decks.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        fx.s.select(Some(0), Some(1)).unwrap();
        assert!(fx.s.wait_builds(Duration::from_secs(5)));
        assert!(fx.runs.kinds().is_empty(), "outputs were fresh: {:?}", fx.runs.kinds());

        let line = hook(&fx, HookEvent::PromptSubmitted { session_id: Some("s1".into()) }).unwrap();
        assert!(line.starts_with("M+Code: the open deck is \"a\", file l/a/a.md."), "{line}");
        assert!(line.contains("Selected slide: 1 \"One\""), "{line}");
        assert!(line.ends_with(NO_COMMIT), "{line}");
        assert_eq!(fx.scans(), 1);

        // The agent edits slide 2; the html happens to be newer (only the pdf is stale).
        let md = root.join("l/a/a.md");
        fs::write(&md, DECK.replace("# Two", "# Two, edited")).unwrap();
        age(&root.join("l/a/a.html"), -100);
        assert_eq!(hook(&fx, HookEvent::Stopped { session_id: None }), None);
        assert!(fx.s.wait_builds(Duration::from_secs(5)));

        assert_eq!(fx.scans(), 2);
        assert_eq!(fx.runs.kinds(), [(0, BuildKind::Pdf)]);
        let args = &fx.runs.0.lock().unwrap()[0].2;
        assert!(args.iter().any(|a| a.contains("make -C 'l/a' pdf")), "{args:?}");
        assert_eq!(fx.rec.turns(), [TurnEnded { changed_decks: vec![0], jump: Some((0, 2)) }]);
        fx.rec.wait_for("reload after the build", |e| e.contains(&AppEvent::FileChanged { deck_index: 0 }));
        let states: Vec<BuildState> = fx
            .rec
            .all()
            .into_iter()
            .filter_map(|e| if let AppEvent::BuildStatus(b) = e { Some(b.state) } else { None })
            .collect();
        assert_eq!(states, [BuildState::Queued, BuildState::Running, BuildState::Ok]);
    }

    #[test]
    fn jump_goes_to_another_deck_when_the_open_one_is_unchanged() {
        let fx = marp_fixture();
        let root = fx.root();
        fx.s.open_folder(&root).unwrap();
        fx.s.select(Some(0), None).unwrap();
        hook(&fx, HookEvent::PromptSubmitted { session_id: None });
        fs::write(root.join("l/b/b.md"), DECK.replace("# Three", "# 3")).unwrap();
        put(&root.join("l/b/figures/x.svg"), "<svg/>");
        put(&root.join("notes.txt"), "outside every deck");
        hook(&fx, HookEvent::Stopped { session_id: None });
        assert_eq!(fx.rec.turns(), [TurnEnded { changed_decks: vec![1], jump: Some((1, 3)) }]);
        // Only the open deck is rebuilt (deck b is built when the UI selects it).
        assert!(fx.s.wait_builds(Duration::from_secs(5)));
        assert!(fx.runs.kinds().is_empty());
    }

    /// Automatic builds carry their deck so the queue re-checks staleness when they start;
    /// manual Rebuild jobs do not (they always build).
    #[test]
    fn automatic_builds_recheck_staleness_manual_rebuild_always_builds() {
        let fx = marp_fixture();
        let root = fx.root();
        fx.s.open_folder(&root).unwrap();
        fs::write(root.join("l/b/b.md"), "# changed\n").unwrap();
        fx.s.select(Some(1), None).unwrap();
        assert!(fx.s.wait_builds(Duration::from_secs(5)));
        let auto: Vec<(BuildKind, bool)> = fx.runs.0.lock().unwrap().iter().map(|r| (r.1, r.3.skip_if_fresh.is_some())).collect();
        assert_eq!(auto, [(BuildKind::Pdf, true), (BuildKind::Html, true)]);
        fx.runs.0.lock().unwrap().clear();
        fx.s.rebuild(1).unwrap();
        assert!(fx.s.wait_builds(Duration::from_secs(5)));
        let manual: Vec<(BuildKind, bool)> = fx.runs.0.lock().unwrap().iter().map(|r| (r.1, r.3.skip_if_fresh.is_some())).collect();
        assert_eq!(manual, [(BuildKind::Pdf, false), (BuildKind::Html, false)]);
    }

    /// Windows: builds run in their own process group inside WSL, and a cancel can stop it.
    #[test]
    fn windows_builds_run_in_a_wsl_process_group() {
        let fx = marp_fixture_with(|c| c.platform = Platform::Windows);
        let root = fx.root();
        fx.s.open_folder(&root).unwrap();
        fx.s.rebuild(0).unwrap();
        assert!(fx.s.wait_builds(Duration::from_secs(5)));
        let runs = fx.runs.0.lock().unwrap();
        assert_eq!(runs.len(), 2);
        let (a, b) = (&runs[0].3, &runs[1].3);
        assert_eq!(a.program, "wsl.exe");
        assert!(a.args.iter().any(|x| x == mpluscode_core::WSL_GROUP_SCRIPT), "{:?}", a.args);
        let pidfile = &a.args[a.args.len() - 2];
        assert!(pidfile.starts_with("/tmp/mpluscode-build-") && pidfile.ends_with(".pid"), "{pidfile}");
        let (cp, ca) = a.cancel.clone().expect("no WSL cancel command");
        assert_eq!(cp, "wsl.exe");
        assert_eq!(ca.last(), Some(pidfile));
        assert!(ca.iter().any(|x| x == mpluscode_core::WSL_KILL_SCRIPT));
        // Each job has its own pidfile.
        assert_ne!(&b.args[b.args.len() - 2], pidfile);
    }

    #[test]
    fn stopped_without_open_turn_rebuilds_stale_only() {
        let fx = marp_fixture();
        let root = fx.root();
        fx.s.open_folder(&root).unwrap();
        fx.s.select(Some(1), None).unwrap();
        fs::write(root.join("l/b/b.md"), "# changed\n").unwrap();
        age(&root.join("l/b/b.pdf"), -100);
        hook(&fx, HookEvent::Stopped { session_id: None });
        // Idle without an open turn does nothing.
        hook(&fx, HookEvent::Idle { session_id: None });
        assert!(fx.s.wait_builds(Duration::from_secs(5)));
        assert_eq!(fx.scans(), 0);
        assert_eq!(fx.runs.kinds(), [(1, BuildKind::Html)]);
        assert_eq!(fx.rec.turns(), [TurnEnded { changed_decks: vec![], jump: None }]);
    }

    #[test]
    fn prompt_ends_an_open_turn_first() {
        let fx = marp_fixture();
        let root = fx.root();
        fx.s.open_folder(&root).unwrap();
        fx.s.select(Some(0), None).unwrap();
        hook(&fx, HookEvent::PromptSubmitted { session_id: None });
        fs::write(root.join("l/a/a.md"), DECK.replace("# One", "# 1")).unwrap();
        hook(&fx, HookEvent::PromptSubmitted { session_id: None });
        assert_eq!(fx.rec.turns(), [TurnEnded { changed_decks: vec![0], jump: Some((0, 1)) }]);
        hook(&fx, HookEvent::Idle { session_id: None });
        assert_eq!(fx.rec.turns().len(), 2);
    }

    fn pdf_fixture() -> Fx {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("course");
        put(&root.join("apps/kit/merge.txt"), "output=K.pdf\n");
        put(&root.join("apps/kit/out/K.pdf"), "%PDF");
        put(&root.join("apps/kit/out/a.pdf"), "%PDF");
        fixture(d)
    }

    #[test]
    fn pdf_kind_turn_does_not_scan_and_rediscovers() {
        let fx = pdf_fixture();
        let root = fx.root();
        let view = fx.s.open_folder(&root).unwrap();
        assert_eq!(view.kind, CourseKind::Pdf);
        assert!(view.decks[0].is_pdf_only && view.decks[0].html.is_none());
        fx.s.select(Some(1), None).unwrap();
        let line = hook(&fx, HookEvent::PromptSubmitted { session_id: None }).unwrap();
        assert_eq!(line, format!("M+Code: the open PDF is apps/kit/out/a.pdf (application \"kit\"). {NO_COMMIT}"));
        put(&root.join("apps/kit/out/0.pdf"), "%PDF");
        hook(&fx, HookEvent::Stopped { session_id: None });
        assert_eq!(fx.scans(), 0);
        let ev = fx.rec.all();
        let AppEvent::CourseChanged(c) = &ev[0] else { panic!("{ev:?}") };
        assert_eq!(c.decks.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(), ["K", "0", "a"]);
        // The open entry keeps its PDF: now index 2.
        assert_eq!(c.initial_deck, 2);
        assert_eq!(ev[1], AppEvent::TurnEnded(TurnEnded { changed_decks: vec![2], jump: None }));
        assert!(fx.s.context().contains("apps/kit/out/a.pdf"));
        assert!(fx.runs.kinds().is_empty());
    }

    #[test]
    fn pdf_file_change_reloads_once_after_quiet() {
        let fx = pdf_fixture();
        fx.s.open_folder(&fx.root()).unwrap();
        fx.s.select(Some(0), None).unwrap();
        for _ in 0..3 {
            fx.s.files_changed(vec!["apps/kit/out/K.pdf".into(), "apps/kit/.git/x".into()]);
            std::thread::sleep(Duration::from_millis(10));
        }
        fx.rec.wait_for("file-changed", |e| !e.is_empty());
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(fx.rec.all(), [AppEvent::FileChanged { deck_index: 0 }]);
    }

    #[test]
    fn generic_agent_turns_end_after_quiet() {
        let fx = marp_fixture();
        let root = fx.root();
        fx.s.open_folder(&root).unwrap();
        fx.s.select(Some(0), None).unwrap();
        fx.s.agent_started(true, false);
        let t = Instant::now();
        while fx.scans() < 1 && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        // Our own outputs do not make a turn.
        fx.s.files_changed(vec!["l/a/a.pdf".into()]);
        std::thread::sleep(Duration::from_millis(250));
        assert!(fx.rec.turns().is_empty());
        fs::write(root.join("l/a/a.md"), DECK.replace("# Three", "# 3")).unwrap();
        fx.s.files_changed(vec!["l/a/a.md".into()]);
        fx.rec.wait_for("turn end", |e| e.iter().any(|e| matches!(e, AppEvent::TurnEnded(_))));
        assert_eq!(fx.rec.turns(), [TurnEnded { changed_decks: vec![0], jump: Some((0, 3)) }]);
        // The next watch turn starts from the end state: a second edit is its own turn.
        fs::write(root.join("l/a/a.md"), DECK.replace("# One", "# 1").replace("# Three", "# 3")).unwrap();
        fx.s.files_changed(vec!["l/a/a.md".into()]);
        fx.rec.wait_for("second turn end", |e| e.iter().filter(|e| matches!(e, AppEvent::TurnEnded(_))).count() == 2);
        assert_eq!(fx.rec.turns()[1], TurnEnded { changed_decks: vec![0], jump: Some((0, 1)) });
        // Stopping with nothing pending ends no turn.
        fx.s.agent_stopped();
        fx.s.files_changed(vec!["l/a/a.md".into()]);
        std::thread::sleep(Duration::from_millis(250));
        assert_eq!(fx.rec.turns().len(), 2);
    }

    fn unreachable_count(fx: &Fx) -> usize {
        fx.rec.all().iter().filter(|e| **e == AppEvent::HooksUnreachable).count()
    }

    #[test]
    fn hooks_unreachable_once_without_settings_file() {
        let fx = marp_fixture();
        fx.s.open_folder(&fx.root()).unwrap();
        fx.s.select(Some(0), None).unwrap();
        // Claude without the hook settings file (or helper): at once, and only once.
        fx.s.agent_started(false, false);
        fx.s.agent_started(false, false);
        assert_eq!(unreachable_count(&fx), 1);
    }

    #[test]
    fn file_change_before_any_prompt_does_not_raise_hooks_unreachable() {
        let fx = marp_fixture_with(|c| c.hook_grace = Duration::from_millis(150));
        fx.s.open_folder(&fx.root()).unwrap();
        fx.s.agent_started(false, true);
        // Claude's SessionStart hook arrives (not a parsed event), then the user edits a file.
        fx.s.app.hook_request("SessionStart");
        fx.s.files_changed(vec!["l/a/a.md".into()]);
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(unreachable_count(&fx), 0);
        assert!(fx.rec.turns().is_empty());
    }

    #[test]
    fn no_hook_request_within_window_after_start_raises_hooks_unreachable() {
        let fx = marp_fixture_with(|c| c.hook_grace = Duration::from_millis(150));
        fx.s.open_folder(&fx.root()).unwrap();
        fx.s.select(Some(0), None).unwrap();
        fx.s.agent_started(false, true);
        // No file change needed: silence after the start is the evidence.
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(unreachable_count(&fx), 0, "fired before the window ended");
        fx.rec.wait_for("hooks-unreachable", |e| e.contains(&AppEvent::HooksUnreachable));
        // Watch turns take over.
        let root = fx.root();
        let t = Instant::now();
        while fx.scans() < 1 && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        // The count goes up when the baseline scan starts: let it finish (and be stored) before
        // the edit, or the baseline holds the edit (a flaky empty turn).
        std::thread::sleep(Duration::from_millis(200));
        fs::write(root.join("l/a/a.md"), DECK.replace("# Two", "# 2")).unwrap();
        fx.s.files_changed(vec!["l/a/a.md".into()]);
        fx.rec.wait_for("fallback turn end", |e| e.iter().any(|e| matches!(e, AppEvent::TurnEnded(_))));
        assert_eq!(fx.rec.turns(), [TurnEnded { changed_decks: vec![0], jump: Some((0, 2)) }]);
    }

    #[test]
    fn session_start_request_within_window_prevents_hooks_unreachable() {
        let fx = marp_fixture_with(|c| c.hook_grace = Duration::from_millis(150));
        fx.s.open_folder(&fx.root()).unwrap();
        fx.s.agent_started(false, true);
        fx.s.app.hook_request("SessionStart");
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(unreachable_count(&fx), 0);
    }

    /// A trust or login prompt kept `SessionStart` away past the window: the notice was a
    /// false alarm. When hooks arrive the UI is told (`hooks-reachable`), and a later real
    /// failure is reported again.
    #[test]
    fn hooks_arriving_after_the_notice_retract_it_and_rearm_the_report() {
        let fx = marp_fixture_with(|c| c.hook_grace = Duration::from_millis(100));
        fx.s.open_folder(&fx.root()).unwrap();
        fx.s.agent_started(false, true);
        fx.rec.wait_for("hooks-unreachable", |e| e.contains(&AppEvent::HooksUnreachable));
        fx.s.app.hook_request("SessionStart");
        let reachable = |e: &[AppEvent]| e.iter().filter(|e| e.name() == "hooks-reachable").count();
        fx.rec.wait_for("hooks-reachable", |e| reachable(e) == 1);
        // More hook requests do not repeat it.
        fx.s.app.hook_request("Stop");
        assert_eq!(reachable(&fx.rec.all()), 1);
        // The next run's hooks really fail: reported again.
        fx.s.agent_started(false, true);
        fx.rec.wait_for("second hooks-unreachable", |e| e.iter().filter(|e| **e == AppEvent::HooksUnreachable).count() == 2);
    }

    #[test]
    fn prompt_reply_meets_its_deadline_despite_slow_scans() {
        let deadline = Duration::from_millis(200);
        let fx = marp_fixture_with(|c| c.prompt_deadline = deadline);
        let root = fx.root();
        fx.s.open_folder(&root).unwrap();
        fx.s.select(Some(0), Some(2)).unwrap();
        // A previous turn is open; from now on every scan takes 1.5 s.
        hook(&fx, HookEvent::PromptSubmitted { session_id: None }).unwrap();
        fx.scans.1.store(true, Ordering::SeqCst);
        let t = Instant::now();
        let line = hook(&fx, HookEvent::PromptSubmitted { session_id: None }).unwrap();
        let took = t.elapsed();
        assert!(took < deadline + Duration::from_millis(300), "reply took {took:?}");
        assert!(line.contains("Selected slide: 2 \"Two\""), "{line}");
        // The late baseline is not used: the turn is untracked (no changed decks, no jump).
        fx.scans.1.store(false, Ordering::SeqCst);
        fs::write(root.join("l/a/a.md"), DECK.replace("# Three", "# 3")).unwrap();
        hook(&fx, HookEvent::Stopped { session_id: None });
        let turns = fx.rec.turns();
        assert_eq!(turns.len(), 2, "{turns:?}");
        assert_eq!(turns[1], TurnEnded { changed_decks: vec![], jump: None });
    }

    #[test]
    fn settings_recent_and_reopen() {
        let fx = marp_fixture();
        let root = fx.root();
        assert!(fx.s.open_folder(&fx.d.path().join("missing")).is_err());
        assert!(fx.s.set_settings(CourseSettings::default()).is_err());
        fx.s.open_folder(&root.join("l/a")).unwrap();
        assert_eq!(fx.s.recent_folders(), [root.join("l/a").to_string_lossy().into_owned()]);
        assert_eq!(*fx.s.app.root.lock().unwrap(), Some(root.clone()));
        // The agent's session id (stored by the hook path) survives a settings save.
        fx.s.app.on_session_id("sess");
        let s = CourseSettings { build_pdf: Some("echo {deckdir}".into()), ..fx.s.get_settings() };
        assert_eq!(fx.s.set_settings(s).unwrap(), None);
        assert_eq!(fx.s.get_settings().build_pdf.as_deref(), Some("echo {deckdir}"));
        let stored = SettingsStore::load(&fx.d.path().join("settings.json")).course(&root);
        assert_eq!(stored.session_id.as_deref(), Some("sess"));
        assert_eq!(stored.build_pdf.as_deref(), Some("echo {deckdir}"));
        // A kind change reopens: forced PDF in a folder without applications fails.
        let bad = CourseSettings { kind: Some(CourseKind::Pdf), ..fx.s.get_settings() };
        assert!(fx.s.set_settings(bad).is_err());
        let back = CourseSettings { kind: Some(CourseKind::Marp), ..fx.s.get_settings() };
        let v = fx.s.set_settings(back).unwrap().unwrap();
        assert_eq!(v.decks.len(), 1);
        assert!(matches!(fx.rec.all().last(), Some(AppEvent::CourseChanged(_))));
    }

    #[test]
    fn slides_rebuild_and_selection_errors() {
        let fx = marp_fixture();
        fx.s.open_folder(&fx.root()).unwrap();
        let slides = fx.s.deck_slides(1).unwrap();
        assert_eq!(slides.iter().map(|s| (s.number, s.title.as_str())).collect::<Vec<_>>(), [(1, "One"), (2, "Two"), (3, "Three")]);
        assert!(fx.s.deck_slides(9).is_err());
        assert!(fx.s.select(Some(9), None).is_err());
        fx.s.rebuild(1).unwrap();
        assert!(fx.s.wait_builds(Duration::from_secs(5)));
        assert_eq!(fx.runs.kinds(), [(1, BuildKind::Pdf), (1, BuildKind::Html)]);
        // No selection: the context line says so.
        assert!(fx.s.context().starts_with("M+Code: no deck is open."));
    }

    fn deck_slides_emitted(fx: &Fx) -> Vec<Value> {
        fx.rec.all().into_iter().filter(|e| matches!(e, AppEvent::DeckSlide { .. })).map(|e| e.payload()).collect()
    }

    /// The deck's slide beacon moves the selection of the open deck and tells the window.
    #[test]
    fn deck_slide_beacon_selects_and_emits() {
        let fx = marp_fixture();
        // No course: nothing.
        fx.s.deck_slide("/l/b/b.html", 2);
        assert!(deck_slides_emitted(&fx).is_empty());
        fx.s.open_folder(&fx.root()).unwrap();
        fx.s.select(Some(1), Some(1)).unwrap();
        assert!(fx.s.context().contains("One"), "{}", fx.s.context());
        fx.s.deck_slide("/l/b/b.html", 3);
        assert!(fx.s.context().contains("Three"), "{}", fx.s.context());
        assert_eq!(deck_slides_emitted(&fx), [serde_json::json!({ "deck_index": 1, "slide": 3 })]);
        assert_eq!(AppEvent::DeckSlide { deck_index: 1, slide: 3 }.name(), "deck-slide");
        // Through the `mpc` handler's beacon path: garbage leaves the selection alone.
        let r = crate::serve::slide_beacon(Some("n=%23x&p=%2Fl%2Fb%2Fb.html"), |p, n| fx.s.deck_slide(p, n));
        assert_eq!(r.status(), tauri::http::StatusCode::BAD_REQUEST);
        assert!(fx.s.context().contains("Three"));
        let r = crate::serve::slide_beacon(Some("n=%232&p=%2Fl%2Fb%2Fb.html"), |p, n| fx.s.deck_slide(p, n));
        assert_eq!(r.status(), tauri::http::StatusCode::NO_CONTENT);
        assert!(fx.s.context().contains("Two"), "{}", fx.s.context());
    }

    /// A late beacon from another deck's page (the user switched decks meanwhile) is ignored,
    /// and a slide past the deck's end is clamped to its last slide.
    #[test]
    fn deck_slide_beacon_checks_the_page_and_clamps() {
        let fx = marp_fixture();
        fx.s.open_folder(&fx.root()).unwrap();
        fx.s.select(Some(1), Some(2)).unwrap();
        // Deck a's page reports while deck b is open: ignored.
        fx.s.deck_slide("/l/a/a.html", 3);
        assert!(fx.s.context().contains("Two"), "{}", fx.s.context());
        // Not a page of the course, or outside it: ignored.
        fx.s.deck_slide("/l/b/missing.html", 3);
        fx.s.deck_slide("/../b.html", 3);
        assert!(deck_slides_emitted(&fx).is_empty(), "{:?}", deck_slides_emitted(&fx));
        // Past the end (the deck has 3 slides): its last slide.
        fx.s.deck_slide("/l/b/b.html", 999);
        assert!(fx.s.context().contains("Three"), "{}", fx.s.context());
        assert_eq!(deck_slides_emitted(&fx), [serde_json::json!({ "deck_index": 1, "slide": 3 })]);
    }

    #[test]
    fn paths_for_the_agent() {
        let root = Path::new("/c/course");
        assert_eq!(path_for_agent(Platform::Unix, root, Path::new("/c/course/l/a.md")), "l/a.md");
        assert_eq!(path_for_agent(Platform::Unix, root, Path::new("/elsewhere/a.md")), "/elsewhere/a.md");
        assert_eq!(
            path_for_agent(Platform::Windows, Path::new(r"C:\K"), Path::new(r"C:\K\Kurs 1\a.md")),
            "/mnt/c/K/Kurs 1/a.md"
        );
    }

    #[test]
    fn event_names_and_payloads() {
        let e = AppEvent::TurnEnded(TurnEnded { changed_decks: vec![1], jump: Some((1, 4)) });
        assert_eq!(e.name(), "turn-ended");
        assert_eq!(e.payload(), serde_json::json!({ "changed_decks": [1], "jump": [1, 4] }));
        let b = AppEvent::BuildStatus(BuildStatus { deck_index: 0, kind: "pdf".into(), state: BuildState::Busy, message: "m".into() });
        assert_eq!(b.payload(), serde_json::json!({ "deck_index": 0, "kind": "pdf", "state": "busy", "message": "m" }));
        assert_eq!(AppEvent::FileChanged { deck_index: 2 }.payload(), serde_json::json!({ "deck_index": 2 }));
        assert_eq!(AppEvent::HooksUnreachable.name(), "hooks-unreachable");
        assert_eq!(AppEvent::HooksReachable.name(), "hooks-reachable");
        assert_eq!(AppEvent::HooksReachable.payload(), Value::Null);
    }
}
