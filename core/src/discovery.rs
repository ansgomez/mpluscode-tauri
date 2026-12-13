//! Discovery of Marp decks, the course root, and opening a course folder.

use crate::pdf_projects;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

const SKIPPED: [&str; 3] = [".git", "node_modules", "toolkit"];
const MAX_DEPTH: usize = 4;

/// What a course folder holds: Marp decks, or PDFs that the agent builds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CourseKind {
    Marp,
    Pdf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deck {
    pub name: String,
    pub folder: PathBuf,
    pub group: String,
    /// `None` for a PDF project entry.
    pub markdown: Option<PathBuf>,
    /// The PDF of a PDF project entry; `None` for a Marp deck.
    pub pdf_file: Option<PathBuf>,
}

impl Deck {
    pub fn pdf(&self) -> PathBuf {
        self.pdf_file.clone().unwrap_or_else(|| self.folder.join(format!("{}.pdf", self.name)))
    }
    pub fn html(&self) -> PathBuf {
        self.folder.join(format!("{}.html", self.name))
    }
    /// A PDF project entry: no markdown, no slides, no builds.
    pub fn is_pdf_only(&self) -> bool {
        self.pdf_file.is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Course {
    pub root: PathBuf,
    pub decks: Vec<Deck>,
    pub kind: CourseKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenError {
    NoDecks(PathBuf),
    NoApplications(PathBuf),
    Io(String),
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OpenError::NoDecks(p) => write!(
                f,
                "No Marp decks found in {} (a deck is a folder with a Makefile `DECK := name` and name.md, or a single .md with `marp: true`).",
                p.display()
            ),
            OpenError::NoApplications(p) => write!(
                f,
                "No applications found in {} (an application is a folder apps/<name>/ whose merge.txt has an `output=<file>.pdf` line).",
                p.display()
            ),
            OpenError::Io(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for OpenError {}

/// The nearest ancestor (or the folder itself) with `AGENTS.md` or `course.conf`; else the
/// nearest with `.git`; else the folder itself.
pub fn course_root(folder: &Path) -> PathBuf {
    let mut git_root: Option<&Path> = None;
    for dir in folder.ancestors() {
        if dir.join("AGENTS.md").exists() || dir.join("course.conf").exists() {
            return dir.to_path_buf();
        }
        if git_root.is_none() && dir.join(".git").exists() {
            git_root = Some(dir);
        }
    }
    git_root.unwrap_or(folder).to_path_buf()
}

/// Decks below `folder` (depth 4), sorted by (group, name). Not including `folder` itself.
pub fn find_decks(folder: &Path) -> Vec<Deck> {
    let mut found = Vec::new();
    scan(folder, 0, &mut found);
    found.sort_by(|a, b| (&a.group, &a.name).cmp(&(&b.group, &b.name)));
    found
}

fn scan(dir: &Path, depth: usize, found: &mut Vec<Deck>) {
    if depth >= MAX_DEPTH {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut items: Vec<(String, PathBuf)> = rd
        .flatten()
        .filter_map(|e| Some((e.file_name().into_string().ok()?, e.path())))
        .collect();
    items.sort();
    for (name, path) in items {
        if SKIPPED.contains(&name.as_str()) || name.starts_with('.') || name.starts_with('_') {
            continue;
        }
        if !path.is_dir() || path.join("template.json").exists() {
            continue;
        }
        if let Some(d) = deck_in(&path) {
            found.push(d);
        }
        scan(&path, depth + 1, found);
    }
}

/// `markdown`: the deck's file as named on disk (`.md` or `.MD`: Linux and WSL are
/// case-sensitive).
fn make_deck(dir: &Path, name: String, markdown: PathBuf) -> Deck {
    let group = dir
        .parent()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    Deck { markdown: Some(markdown), name, folder: dir.to_path_buf(), group, pdf_file: None }
}

/// `<name>.md` in `dir` as named on disk: the exact name first, else one whose extension
/// differs in case only (`name.MD`).
fn md_file(dir: &Path, name: &str) -> Option<PathBuf> {
    let exact = dir.join(format!("{name}.md"));
    let mut found = fs::read_dir(dir).ok()?.flatten().filter_map(|e| {
        let n = e.file_name().into_string().ok()?;
        let (stem, ext) = n.rsplit_once('.')?;
        (stem == name && ext.eq_ignore_ascii_case("md") && e.path().is_file()).then(|| e.path())
    });
    let first = found.next()?;
    if first == exact {
        return Some(first);
    }
    Some(found.find(|p| *p == exact).unwrap_or(first))
}

/// A deck in `dir`: by Makefile `DECK := name` (+ name.md), else a single `*.md` with `marp: true`.
fn deck_in(dir: &Path) -> Option<Deck> {
    if let Ok(text) = fs::read_to_string(dir.join("Makefile")) {
        for line in text.lines() {
            if let Some(name) = deck_name(line) {
                return md_file(dir, &name).map(|md| make_deck(dir, name, md));
            }
        }
    }
    marp_deck_in(dir)
}

fn marp_deck_in(dir: &Path) -> Option<Deck> {
    let mut mds = fs::read_dir(dir).ok()?.flatten().filter(|e| {
        let n = e.file_name().to_string_lossy().to_lowercase();
        n.ends_with(".md") && e.path().is_file()
    });
    let only = mds.next()?;
    if mds.next().is_some() {
        return None;
    }
    let path = only.path();
    if !has_marp_front_matter(&fs::read_to_string(&path).ok()?) {
        return None;
    }
    let stem = path.file_stem()?.to_string_lossy().into_owned();
    Some(make_deck(dir, stem, path))
}

fn has_marp_front_matter(text: &str) -> bool {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return false;
    }
    for line in lines {
        let line = line.trim();
        if line == "---" || line == "..." {
            return false;
        }
        if let Some(v) = line.strip_prefix("marp:") {
            return matches!(v.trim().trim_matches(|c| c == '"' || c == '\''), "true");
        }
    }
    false
}

/// `\s*DECK\s*[:?]?=\s*(\S+)\s*` matching the whole line.
fn deck_name(line: &str) -> Option<String> {
    let rest = line.trim_start().strip_prefix("DECK")?.trim_start();
    let rest = rest.strip_prefix([':', '?']).unwrap_or(rest);
    let value = rest.strip_prefix('=')?.trim();
    (!value.is_empty() && !value.contains(char::is_whitespace)).then(|| value.to_string())
}

/// The course setting wins; automatic means PDF project only when there are no Marp decks.
pub fn resolve_kind(setting: Option<CourseKind>, marp_decks: usize, root: &Path) -> CourseKind {
    if let Some(s) = setting {
        return s;
    }
    if marp_decks == 0 && pdf_projects::is_pdf_project(root) {
        CourseKind::Pdf
    } else {
        CourseKind::Marp
    }
}

/// Opens a course folder or a single deck folder.
pub fn open_course(
    folder: &Path,
    kind_setting: Option<CourseKind>,
    root_override: Option<&Path>,
) -> Result<Course, OpenError> {
    if !folder.is_dir() {
        return Err(OpenError::Io(format!("Could not open {}: not a folder", folder.display())));
    }
    let root = root_override.map(Path::to_path_buf).unwrap_or_else(|| course_root(folder));
    let decks = match deck_in(folder) {
        Some(own) => vec![own],
        None => find_decks(folder),
    };
    let mut kind = resolve_kind(kind_setting, decks.len(), &root);
    let mut course = Course { root, decks, kind: CourseKind::Marp };
    if kind == CourseKind::Pdf {
        course = pdf_projects::open(&course.root);
    } else if course.decks.is_empty() && kind_setting != Some(CourseKind::Marp) {
        if let Some(project) = pdf_projects::enclosing_project(folder) {
            kind = CourseKind::Pdf;
            course = pdf_projects::open(&project);
        }
    }
    if course.decks.is_empty() {
        return Err(if kind == CourseKind::Pdf {
            OpenError::NoApplications(course.root)
        } else {
            OpenError::NoDecks(folder.to_path_buf())
        });
    }
    Ok(course)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(p: &Path, text: &str) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    fn make_deck_dir(base: &Path, rel: &str, line: Option<&str>, md: bool, makefile: bool) {
        let name = rel.rsplit('/').next().unwrap();
        let dir = base.join(rel);
        fs::create_dir_all(&dir).unwrap();
        if makefile {
            write(&dir.join("Makefile"), &format!("{}\n", line.map(String::from).unwrap_or(format!("DECK := {name}"))));
        }
        if md {
            write(&dir.join(format!("{name}.md")), "# hi\n");
        }
    }
    fn mk(base: &Path, rel: &str) {
        make_deck_dir(base, rel, None, true, true);
    }
    fn names(c: &Course) -> Vec<&str> {
        c.decks.iter().map(|d| d.name.as_str()).collect()
    }
    fn open(p: &Path) -> Course {
        open_course(p, None, None).unwrap()
    }

    #[test]
    fn finds_decks_by_makefile_deck_line() {
        let t = tempfile::tempdir().unwrap();
        let c = t.path().join("course");
        mk(&c, "lectures/a-vl02");
        mk(&c, "lectures/a-vl01");
        mk(&c, "labs/a-prak01");
        make_deck_dir(&c, "lectures/nomd", None, false, true);
        make_deck_dir(&c, "lectures/nomake", None, true, false);
        let course = open(&c);
        let groups: Vec<_> = course.decks.iter().map(|d| d.group.as_str()).collect();
        assert_eq!(groups, ["labs", "lectures", "lectures"]);
        assert_eq!(names(&course), ["a-prak01", "a-vl01", "a-vl02"]);
        let d = &course.decks[1];
        assert_eq!(d.markdown.as_ref().unwrap().file_name().unwrap(), "a-vl01.md");
        assert_eq!(d.pdf().file_name().unwrap(), "a-vl01.pdf");
        assert_eq!(d.html().file_name().unwrap(), "a-vl01.html");
        assert!(!d.is_pdf_only());
    }

    #[test]
    fn deck_line_variants() {
        let t = tempfile::tempdir().unwrap();
        make_deck_dir(t.path(), "g/a", Some("DECK:=a"), true, true);
        make_deck_dir(t.path(), "g/b", Some("DECK ?= b"), true, true);
        make_deck_dir(t.path(), "g/c", Some("DECK = c"), true, true);
        assert_eq!(names(&open(t.path())), ["a", "b", "c"]);
    }

    #[test]
    fn marp_true_single_md_deck_found() {
        let t = tempfile::tempdir().unwrap();
        write(&t.path().join("g/intro/slides.md"), "---\nmarp: true\ntheme: x\n---\n# hi\n");
        write(&t.path().join("g/plain/notes.md"), "# no front matter\n");
        write(&t.path().join("g/off/a.md"), "---\nmarp: false\n---\n");
        write(&t.path().join("g/late/a.md"), "# x\n---\nmarp: true\n---\n");
        let c = open(t.path());
        assert_eq!(names(&c), ["slides"]);
        let d = &c.decks[0];
        assert_eq!(d.group, "g");
        assert_eq!(d.markdown.as_ref().unwrap(), &t.path().join("g/intro/slides.md"));
        assert_eq!(d.pdf(), t.path().join("g/intro/slides.pdf"));
    }

    /// Linux and WSL are case-sensitive: the deck points at the file as it is named on disk.
    #[test]
    fn uppercase_md_extension_uses_the_real_file_name() {
        let t = tempfile::tempdir().unwrap();
        write(&t.path().join("g/intro/Slides.MD"), "---\nmarp: true\n---\n# hi\n");
        let dir = t.path().join("g/made");
        write(&dir.join("Makefile"), "DECK := w2\n");
        write(&dir.join("w2.MD"), "# hi\n");
        let c = open(t.path());
        assert_eq!(names(&c), ["Slides", "w2"]);
        let file = |i: usize| c.decks[i].markdown.as_ref().unwrap().file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(file(0), "Slides.MD");
        assert_eq!(file(1), "w2.MD");
    }

    #[test]
    fn two_md_files_without_makefile_is_no_deck() {
        let t = tempfile::tempdir().unwrap();
        write(&t.path().join("g/x/a.md"), "---\nmarp: true\n---\n");
        write(&t.path().join("g/x/b.md"), "---\nmarp: true\n---\n");
        assert_eq!(open_course(t.path(), None, None), Err(OpenError::NoDecks(t.path().to_path_buf())));
    }

    #[test]
    fn skips_heavy_and_hidden_folders() {
        let t = tempfile::tempdir().unwrap();
        for d in [".git/x", "node_modules/x", "toolkit/x", "_build/x", ".cache/y"] {
            mk(t.path(), d);
        }
        mk(t.path(), "g/ok");
        assert_eq!(names(&open(t.path())), ["ok"]);
    }

    #[test]
    fn opening_a_deck_folder_lists_only_that_deck() {
        let t = tempfile::tempdir().unwrap();
        let c = t.path().join("course");
        write(&c.join("AGENTS.md"), "rules");
        mk(&c, "g/a");
        mk(&c, "g/b");
        let course = open(&c.join("g/a"));
        assert_eq!(names(&course), ["a"]);
        assert_eq!(course.root, c);
    }

    #[test]
    fn course_root_prefers_agents_then_conf_then_git() {
        let t = tempfile::tempdir().unwrap();
        let outer = t.path().join("outer");
        fs::create_dir_all(outer.join(".git")).unwrap();
        let course = outer.join("course");
        let deck = course.join("g/a");
        fs::create_dir_all(&deck).unwrap();
        write(&course.join("AGENTS.md"), "x");
        assert_eq!(course_root(&deck), course);
        fs::remove_file(course.join("AGENTS.md")).unwrap();
        write(&course.join("course.conf"), "x");
        assert_eq!(course_root(&deck), course);
        fs::remove_file(course.join("course.conf")).unwrap();
        assert_eq!(course_root(&deck), outer);
        let lone = t.path().join("lone/x");
        fs::create_dir_all(&lone).unwrap();
        assert_eq!(course_root(&lone), lone);
    }

    #[test]
    fn course_root_terminates_without_markers() {
        let _ = course_root(Path::new("/"));
        let nowhere = Path::new("/nonexistent-mpc-zzz/x/y");
        assert_eq!(course_root(nowhere), nowhere);
    }

    #[test]
    fn root_override_wins() {
        let t = tempfile::tempdir().unwrap();
        let c = t.path().join("course");
        write(&c.join("AGENTS.md"), "x");
        mk(&c, "g/a");
        let other = t.path().join("other");
        fs::create_dir_all(&other).unwrap();
        let course = open_course(&c, None, Some(&other)).unwrap();
        assert_eq!(course.root, other);
        assert_eq!(course.decks.len(), 1);
    }

    #[test]
    fn depth_limit_is_four_levels() {
        let t = tempfile::tempdir().unwrap();
        mk(t.path(), "a/b/c/in");
        mk(t.path(), "a/b/c/d/out");
        assert_eq!(names(&open(t.path())), ["in"]);
    }

    #[test]
    fn course_kind_serde_lowercase() {
        assert_eq!(serde_json::to_string(&CourseKind::Pdf).unwrap(), "\"pdf\"");
        assert_eq!(serde_json::from_str::<CourseKind>("\"marp\"").unwrap(), CourseKind::Marp);
    }

    #[test]
    fn open_course_pdf_resolution() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        write(&r.join("apps/kit/merge.txt"), "output=K.pdf\n");
        write(&r.join("apps/kit/AGENTS.md"), "rules");
        // root with no Marp decks: automatic -> PDF
        let c = open(r);
        assert_eq!(c.kind, CourseKind::Pdf);
        assert_eq!(names(&c), ["K"]);
        // app folder with own AGENTS.md: enclosing project
        let c = open(&r.join("apps/kit"));
        assert_eq!(c.kind, CourseKind::Pdf);
        assert_eq!(c.root, r);
        // setting Marp: no fallback
        assert_eq!(
            open_course(r, Some(CourseKind::Marp), None),
            Err(OpenError::NoDecks(r.to_path_buf()))
        );
        // Marp decks present: automatic stays Marp; forced Pdf lists the apps
        mk(r, "g/a");
        assert_eq!(open(r).kind, CourseKind::Marp);
        assert_eq!(open_course(r, Some(CourseKind::Pdf), None).unwrap().kind, CourseKind::Pdf);
        // forced Pdf in a folder that is no project
        let e = tempfile::tempdir().unwrap();
        assert_eq!(
            open_course(e.path(), Some(CourseKind::Pdf), None),
            Err(OpenError::NoApplications(e.path().to_path_buf()))
        );
    }

    #[test]
    fn open_course_missing_folder_is_io_error() {
        assert!(matches!(open_course(Path::new("/nonexistent-mpc-zzz"), None, None), Err(OpenError::Io(_))));
    }
}
