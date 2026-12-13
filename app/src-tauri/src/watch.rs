//! File watching: which changed paths count, a quiet-period debouncer, and the watcher
//! (OS events, or a 2 s mtime poll for folders in the WSL file system).

use mpluscode_core::{Course, CourseKind};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// Poll interval for `\\wsl.localhost\` / `\\wsl$\` folders.
pub const POLL_INTERVAL: Duration = Duration::from_secs(2);

// MARK: quiet period

/// A quiet period as plain state: due once `quiet` has passed since the last poke.
#[derive(Debug, Clone)]
pub struct Quiet {
    quiet: Duration,
    deadline: Option<Instant>,
}

impl Quiet {
    pub fn new(quiet: Duration) -> Self {
        Quiet { quiet, deadline: None }
    }
    pub fn poke(&mut self, now: Instant) {
        self.deadline = Some(now + self.quiet);
    }
    pub fn cancel(&mut self) {
        self.deadline = None;
    }
    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }
    /// True (once) when the period has ended at `now`.
    pub fn take_due(&mut self, now: Instant) -> bool {
        if self.deadline.is_some_and(|d| d <= now) {
            self.deadline = None;
            return true;
        }
        false
    }
}

struct DState {
    quiet: Quiet,
    stop: bool,
}

/// Calls `fire` on its own thread once `quiet` has passed since the last `poke`.
pub struct Debouncer {
    shared: Arc<(Mutex<DState>, Condvar)>,
}

impl Debouncer {
    pub fn new(quiet: Duration, fire: impl Fn() + Send + 'static) -> Self {
        let shared = Arc::new((Mutex::new(DState { quiet: Quiet::new(quiet), stop: false }), Condvar::new()));
        let s = shared.clone();
        std::thread::Builder::new()
            .name("mpluscode-debounce".into())
            .spawn(move || {
                let (m, cv) = &*s;
                let mut g = m.lock().unwrap();
                loop {
                    if g.stop {
                        return;
                    }
                    if g.quiet.take_due(Instant::now()) {
                        drop(g);
                        fire();
                        g = m.lock().unwrap();
                        continue;
                    }
                    g = match g.quiet.deadline() {
                        None => cv.wait(g).unwrap(),
                        Some(d) => cv.wait_timeout(g, d.saturating_duration_since(Instant::now())).unwrap().0,
                    };
                }
            })
            .expect("cannot start a timer thread");
        Debouncer { shared }
    }
    pub fn poke(&self) {
        let (m, cv) = &*self.shared;
        m.lock().unwrap().quiet.poke(Instant::now());
        cv.notify_all();
    }
    pub fn cancel(&self) {
        let (m, cv) = &*self.shared;
        m.lock().unwrap().quiet.cancel();
        cv.notify_all();
    }
}

impl Drop for Debouncer {
    fn drop(&mut self) {
        let (m, cv) = &*self.shared;
        m.lock().unwrap().stop = true;
        cv.notify_all();
    }
}

// MARK: which paths count

/// What a changed root-relative path is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    /// The viewed file of entry `n` (a PDF-project PDF, or the open deck's pdf/html).
    Output(usize),
    /// A source the agent may have changed.
    Source,
}

/// Classifies changed paths for one course and open deck.
#[derive(Debug, Clone, Default)]
pub struct WatchMap {
    pdf_kind: bool,
    /// Root-relative pdf/html (Marp) or pdf (PDF project) → entry.
    outputs: HashMap<String, usize>,
    /// Root-relative deck folders ("" for the root).
    deck_folders: HashSet<String>,
}

/// `p` relative to `root` with `/`, or `None` when outside.
pub fn relative(p: &Path, root: &Path) -> Option<String> {
    let r = p.strip_prefix(root).ok()?;
    Some(r.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/"))
}

impl WatchMap {
    pub fn new(course: &Course, open: Option<usize>) -> Self {
        let pdf_kind = course.kind == CourseKind::Pdf;
        let mut outputs = HashMap::new();
        let mut deck_folders = HashSet::new();
        for (i, d) in course.decks.iter().enumerate() {
            if pdf_kind {
                if let Some(r) = relative(&d.pdf(), &course.root) {
                    outputs.entry(r).or_insert(i);
                }
                continue;
            }
            if let Some(r) = relative(&d.folder, &course.root) {
                deck_folders.insert(r);
            }
            if Some(i) == open {
                for p in [d.pdf(), d.html()] {
                    if let Some(r) = relative(&p, &course.root) {
                        outputs.insert(r, i);
                    }
                }
            }
        }
        WatchMap { pdf_kind, outputs, deck_folders }
    }

    /// `None`: the path does not count (dot/underscore folders, `node_modules`, `.DS_Store`,
    /// outputs of decks that are not open).
    pub fn classify(&self, rel: &str) -> Option<Hit> {
        let parts: Vec<&str> = rel.split('/').filter(|p| !p.is_empty()).collect();
        let (name, folders) = parts.split_last()?;
        if folders.iter().any(|f| f.starts_with('.') || f.starts_with('_') || *f == "node_modules") {
            return None;
        }
        if *name == ".DS_Store" || *name == ".git" {
            return None;
        }
        let key = parts.join("/");
        if let Some(&i) = self.outputs.get(&key) {
            return Some(Hit::Output(i));
        }
        if !self.pdf_kind {
            let lower = name.to_lowercase();
            if (lower.ends_with(".pdf") || lower.ends_with(".html")) && self.deck_folders.contains(&folders.join("/")) {
                return None;
            }
        }
        Some(Hit::Source)
    }
}

// MARK: watcher

pub type PathsFn = Arc<dyn Fn(Vec<String>) + Send + Sync>;

/// Watches a course root; delivers changed root-relative paths. Stops when dropped.
pub struct Watcher {
    _inner: WatchImpl,
}

enum WatchImpl {
    Events(#[allow(dead_code)] notify::RecommendedWatcher),
    Poll(#[allow(dead_code)] Poller),
}

impl Watcher {
    /// OS events on `root` (recursive).
    pub fn events(root: &Path, on_paths: PathsFn) -> Result<Watcher, String> {
        use notify::{RecursiveMode, Watcher as _};
        // Events may name the real path (macOS: /private/var/... for /var/...).
        let mut roots = vec![root.to_path_buf()];
        if let Ok(c) = root.canonicalize() {
            if c != root {
                roots.push(c);
            }
        }
        let handler = move |res: notify::Result<notify::Event>| {
            let Ok(ev) = res else { return };
            if matches!(ev.kind, notify::EventKind::Access(_)) {
                return;
            }
            let mut out: Vec<String> = ev
                .paths
                .iter()
                .filter_map(|p| roots.iter().find_map(|r| relative(p, r)))
                .filter(|r| !r.is_empty())
                .collect();
            out.dedup();
            if !out.is_empty() {
                on_paths(out);
            }
        };
        let mut w = notify::recommended_watcher(handler).map_err(|e| e.to_string())?;
        w.watch(root, RecursiveMode::Recursive).map_err(|e| e.to_string())?;
        Ok(Watcher { _inner: WatchImpl::Events(w) })
    }

    /// Polls `targets` (see `poll_snapshot`) every `interval`.
    pub fn poll(root: &Path, targets: Vec<PathBuf>, interval: Duration, on_paths: PathsFn) -> Watcher {
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let s = stop.clone();
        let root = root.to_path_buf();
        std::thread::Builder::new()
            .name("mpluscode-poll".into())
            .spawn(move || {
                let mut last = poll_snapshot(&targets);
                let (m, cv) = &*s;
                loop {
                    {
                        let g = m.lock().unwrap();
                        let (g, _) = cv.wait_timeout_while(g, interval, |stop| !*stop).unwrap();
                        if *g {
                            return;
                        }
                    }
                    let now = poll_snapshot(&targets);
                    let changed: Vec<String> = now
                        .iter()
                        .filter(|(p, t)| last.get(*p) != Some(t))
                        .map(|(p, _)| p)
                        .chain(last.keys().filter(|p| !now.contains_key(*p)))
                        .filter_map(|p| relative(p, &root))
                        .collect();
                    last = now;
                    if !changed.is_empty() {
                        on_paths(changed);
                    }
                }
            })
            .expect("cannot start the poll thread");
        Watcher { _inner: WatchImpl::Poll(Poller { stop }) }
    }

    pub fn is_polling(&self) -> bool {
        matches!(self._inner, WatchImpl::Poll(_))
    }
}

struct Poller {
    stop: Arc<(Mutex<bool>, Condvar)>,
}

impl Drop for Poller {
    fn drop(&mut self) {
        let (m, cv) = &*self.stop;
        *m.lock().unwrap() = true;
        cv.notify_all();
    }
}

/// mtimes of `targets`: each file, each folder's direct files, and every file under a
/// `figures` folder (recursively: figures in subfolders count). Symlinks are not followed;
/// folders the watch ignores (dot and underscore folders, `node_modules`) are skipped, as are
/// `.DS_Store` files.
pub fn poll_snapshot(targets: &[PathBuf]) -> BTreeMap<PathBuf, Option<SystemTime>> {
    let mut out = BTreeMap::new();
    for t in targets {
        if t.is_dir() {
            walk_files(t, t.file_name().is_some_and(|n| n == "figures"), &mut out);
        } else if t.is_file() {
            out.insert(t.clone(), mtime(t));
        }
    }
    out
}

fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

fn walk_files(dir: &Path, recursive: bool, out: &mut BTreeMap<PathBuf, Option<SystemTime>>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        // `file_type` does not follow symlinks: a link (to a file, a folder or a loop) is skipped.
        let Ok(ft) = e.file_type() else { continue };
        let name = e.file_name();
        let name = name.to_string_lossy();
        let p = e.path();
        if ft.is_dir() {
            if recursive && !(name.starts_with('.') || name.starts_with('_') || name == "node_modules") {
                walk_files(&p, true, out);
            }
        } else if ft.is_file() && name != ".DS_Store" {
            let m = mtime(&p);
            out.insert(p, m);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mpluscode_core::Deck;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn quiet_is_due_once_after_the_last_poke() {
        let t0 = Instant::now();
        let s = Duration::from_secs(1);
        let mut q = Quiet::new(s);
        assert!(!q.take_due(t0 + s * 10));
        q.poke(t0);
        q.poke(t0 + Duration::from_millis(600));
        assert!(!q.take_due(t0 + Duration::from_millis(1500)));
        assert!(q.take_due(t0 + Duration::from_millis(1600)));
        assert!(!q.take_due(t0 + Duration::from_millis(5000)));
        q.poke(t0);
        q.cancel();
        assert!(!q.take_due(t0 + s * 10));
    }

    #[test]
    fn debouncer_fires_once_after_quiet() {
        let n = Arc::new(AtomicUsize::new(0));
        let n2 = n.clone();
        let quiet = Duration::from_millis(150);
        let d = Debouncer::new(quiet, move || {
            n2.fetch_add(1, Ordering::SeqCst);
        });
        for _ in 0..5 {
            d.poke();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(n.load(Ordering::SeqCst), 0, "fired before the quiet period");
        std::thread::sleep(Duration::from_millis(600));
        assert_eq!(n.load(Ordering::SeqCst), 1);
        d.poke();
        d.cancel();
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(n.load(Ordering::SeqCst), 1);
    }

    fn marp(root: &Path) -> Course {
        let deck = |g: &str, n: &str| Deck {
            name: n.into(),
            folder: root.join(g).join(n),
            group: g.into(),
            markdown: Some(root.join(g).join(n).join(format!("{n}.md"))),
            pdf_file: None,
        };
        Course { root: root.into(), decks: vec![deck("l", "a"), deck("l", "b")], kind: CourseKind::Marp }
    }

    #[test]
    fn classify_marp() {
        let c = marp(Path::new("/r"));
        let m = WatchMap::new(&c, Some(1));
        assert_eq!(m.classify("l/b/b.pdf"), Some(Hit::Output(1)));
        assert_eq!(m.classify("l/b/b.html"), Some(Hit::Output(1)));
        assert_eq!(m.classify("l/a/a.pdf"), None, "output of a deck that is not open");
        assert_eq!(m.classify("l/a/other.html"), None, "html directly in a deck folder");
        assert_eq!(m.classify("l/a/a.md"), Some(Hit::Source));
        assert_eq!(m.classify("l/a/figures/x.pdf"), Some(Hit::Source));
        assert_eq!(m.classify(".git/index"), None);
        assert_eq!(m.classify("l/_build/x.md"), None);
        assert_eq!(m.classify("node_modules/m/i.js"), None);
        assert_eq!(m.classify("l/.DS_Store"), None);
        assert_eq!(m.classify(""), None);
    }

    #[test]
    fn classify_pdf_project() {
        let root = Path::new("/r");
        let entry = |n: &str| Deck {
            name: n.into(),
            folder: root.join("apps/kit"),
            group: "kit".into(),
            markdown: None,
            pdf_file: Some(root.join("apps/kit/out").join(format!("{n}.pdf"))),
        };
        let c = Course { root: root.into(), decks: vec![entry("K"), entry("cv")], kind: CourseKind::Pdf };
        let m = WatchMap::new(&c, Some(0));
        assert_eq!(m.classify("apps/kit/out/cv.pdf"), Some(Hit::Output(1)));
        assert_eq!(m.classify("apps/kit/out/K.pdf"), Some(Hit::Output(0)));
        assert_eq!(m.classify("apps/kit/main.tex"), Some(Hit::Source));
    }

    #[test]
    fn poll_watcher_reports_changed_files() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().to_path_buf();
        std::fs::create_dir_all(root.join("out")).unwrap();
        std::fs::write(root.join("out/a.pdf"), "1").unwrap();
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let s = seen.clone();
        let w = Watcher::poll(&root, vec![root.join("out")], Duration::from_millis(50), Arc::new(move |p| s.lock().unwrap().extend(p)));
        assert!(w.is_polling());
        std::thread::sleep(Duration::from_millis(150));
        std::fs::write(root.join("out/b.pdf"), "2").unwrap();
        let t = Instant::now();
        while seen.lock().unwrap().is_empty() && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(*seen.lock().unwrap(), ["out/b.pdf"]);
    }

    /// WSL folders are polled: a figure in a subfolder (`figures/plots/chart.svg`) must count,
    /// added or removed; excluded folders and symlinks are not walked.
    #[test]
    fn poll_snapshot_walks_figure_subfolders() {
        let d = tempfile::tempdir().unwrap();
        let figs = d.path().join("figures");
        std::fs::create_dir_all(figs.join("plots/deep")).unwrap();
        std::fs::create_dir_all(figs.join(".cache")).unwrap();
        std::fs::create_dir_all(figs.join("_tmp")).unwrap();
        std::fs::create_dir_all(figs.join("node_modules")).unwrap();
        std::fs::write(figs.join("top.png"), "1").unwrap();
        std::fs::write(figs.join("plots/chart.svg"), "1").unwrap();
        std::fs::write(figs.join("plots/deep/x.pdf"), "1").unwrap();
        std::fs::write(figs.join(".cache/c"), "1").unwrap();
        std::fs::write(figs.join("_tmp/t"), "1").unwrap();
        std::fs::write(figs.join("node_modules/m"), "1").unwrap();
        #[cfg(unix)]
        {
            let outside = d.path().join("outside");
            std::fs::create_dir_all(&outside).unwrap();
            std::fs::write(outside.join("o.png"), "1").unwrap();
            std::os::unix::fs::symlink(&outside, figs.join("link")).unwrap();
            std::os::unix::fs::symlink(&figs, figs.join("plots/loop")).unwrap();
        }
        let snap = poll_snapshot(std::slice::from_ref(&figs));
        let keys: Vec<String> = snap.keys().map(|p| p.strip_prefix(&figs).unwrap().to_string_lossy().replace('\\', "/")).collect();
        assert_eq!(keys, ["plots/chart.svg", "plots/deep/x.pdf", "top.png"]);
        // A nested change, addition and removal show up as a difference.
        std::fs::write(figs.join("plots/new.svg"), "2").unwrap();
        std::fs::remove_file(figs.join("plots/deep/x.pdf")).unwrap();
        let after = poll_snapshot(std::slice::from_ref(&figs));
        assert!(after.contains_key(&figs.join("plots/new.svg")));
        assert!(!after.contains_key(&figs.join("plots/deep/x.pdf")));
    }

    #[test]
    fn poll_watcher_reports_nested_figure_changes() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().to_path_buf();
        std::fs::create_dir_all(root.join("l/a/figures/plots")).unwrap();
        std::fs::write(root.join("l/a/figures/plots/chart.svg"), "1").unwrap();
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let s = seen.clone();
        let _w = Watcher::poll(&root, vec![root.join("l/a/figures")], Duration::from_millis(50), Arc::new(move |p| s.lock().unwrap().extend(p)));
        std::thread::sleep(Duration::from_millis(150));
        std::fs::write(root.join("l/a/figures/plots/chart2.svg"), "2").unwrap();
        let t = Instant::now();
        while seen.lock().unwrap().is_empty() && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(*seen.lock().unwrap(), ["l/a/figures/plots/chart2.svg"]);
    }

    #[test]
    fn event_watcher_reports_relative_paths() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().to_path_buf();
        std::fs::create_dir_all(root.join("g")).unwrap();
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let s = seen.clone();
        let w = Watcher::events(&root, Arc::new(move |p| s.lock().unwrap().extend(p))).unwrap();
        assert!(!w.is_polling());
        std::thread::sleep(Duration::from_millis(200));
        std::fs::write(root.join("g/x.md"), "1").unwrap();
        let t = Instant::now();
        while !seen.lock().unwrap().iter().any(|p| p == "g/x.md") && t.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(seen.lock().unwrap().iter().any(|p| p == "g/x.md"), "{:?}", seen.lock().unwrap());
    }
}
