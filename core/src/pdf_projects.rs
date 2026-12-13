//! PDF projects: `apps/<app>/merge.txt` with an `output=<file>.pdf` line; each such app is one
//! sidebar group (merged PDF first, then the other PDFs directly in `out/`, by name).

use crate::discovery::{Course, CourseKind, Deck};
use std::fs;
use std::path::{Path, PathBuf};

const APPS: &str = "apps";
const MERGE: &str = "merge.txt";
const OUT: &str = "out";

/// True when some `apps/<app>/merge.txt` exists under `root`.
pub fn is_pdf_project(root: &Path) -> bool {
    !app_folders(root).is_empty()
}

/// The nearest folder at or above `folder` that is a PDF project.
pub fn enclosing_project(folder: &Path) -> Option<PathBuf> {
    folder.ancestors().find(|d| is_pdf_project(d)).map(Path::to_path_buf)
}

/// The value of the first `output=<file>` line (comments and blank lines skipped).
pub fn merged_output(text: &str) -> Option<String> {
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        if key.trim() != "output" {
            continue;
        }
        let value = value.trim();
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    None
}

/// The project's entries grouped by app (apps by name). Apps without `output=` are skipped.
pub fn open(root: &Path) -> Course {
    let mut decks = Vec::new();
    for dir in app_folders(root) {
        let Ok(text) = fs::read_to_string(dir.join(MERGE)) else { continue };
        let Some(output) = merged_output(&text) else { continue };
        let app = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let out = dir.join(OUT);
        let entry = |file: &str| Deck {
            name: Path::new(file).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
            folder: dir.clone(),
            group: app.clone(),
            markdown: None,
            pdf_file: Some(out.join(file)),
        };
        decks.push(entry(&output));
        let mut others: Vec<String> = fs::read_dir(&out)
            .map(|rd| {
                rd.flatten()
                    .filter(|e| e.path().is_file())
                    .filter_map(|e| e.file_name().into_string().ok())
                    .filter(|n| n.to_lowercase().ends_with(".pdf") && !n.starts_with('.') && *n != output)
                    .collect()
            })
            .unwrap_or_default();
        others.sort();
        decks.extend(others.iter().map(|f| entry(f)));
    }
    Course { root: root.to_path_buf(), decks, kind: CourseKind::Pdf }
}

fn app_folders(root: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(root.join(APPS)) else { return Vec::new() };
    let mut v: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let n = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            !n.starts_with('_') && !n.starts_with('.') && p.is_dir() && p.join(MERGE).is_file()
        })
        .collect();
    v.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::resolve_kind;

    fn write(p: &Path, text: &str) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    fn project() -> tempfile::TempDir {
        let t = tempfile::tempdir().unwrap();
        write(&t.path().join("apps/kit/merge.txt"), "# order\n01.pdf\noutput=K.pdf\n");
        write(&t.path().join("apps/_template/merge.txt"), "output=T.pdf\n");
        fs::create_dir_all(t.path().join("apps/nomerge")).unwrap();
        t
    }

    #[test]
    fn merged_output_parsing() {
        assert_eq!(merged_output("# c\r\n\n output = App.pdf \r\n01.pdf\noutput=B.pdf").as_deref(), Some("App.pdf"));
        assert_eq!(merged_output("01.pdf\n"), None);
        assert_eq!(merged_output("# output=X.pdf\n"), None);
        assert_eq!(merged_output("output=\n"), None);
    }

    #[test]
    fn open_lists_apps_with_merged_pdf() {
        let t = project();
        let r = t.path();
        assert!(is_pdf_project(r));
        let c = open(r);
        assert_eq!(c.kind, CourseKind::Pdf);
        assert_eq!(c.decks.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(), ["K"]);
        let d = &c.decks[0];
        assert!(d.is_pdf_only());
        assert_eq!(d.group, "kit");
        assert_eq!(d.pdf(), r.join("apps/kit/out/K.pdf"));
        assert_eq!(d.folder, r.join("apps/kit"));
    }

    #[test]
    fn open_lists_every_pdf_merged_first() {
        let t = project();
        let r = t.path();
        for f in ["out/02_cv.pdf", "out/K.pdf", "out/01_cover_letter.pdf", "out/attachments/diploma.pdf", "out/notes.txt", "out/.hidden.pdf"] {
            write(&r.join("apps/kit").join(f), "%PDF\n");
        }
        fs::create_dir_all(r.join("apps/kit/out/sub.pdf")).unwrap();
        write(&r.join("apps/zeta/merge.txt"), "output=Z.pdf\n");
        write(&r.join("apps/zeta/out/01_cover_letter.pdf"), "%PDF\n");
        let c = open(r);
        let groups: Vec<_> = c.decks.iter().map(|d| d.group.as_str()).collect();
        let names: Vec<_> = c.decks.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(groups, ["kit", "kit", "kit", "zeta", "zeta"]);
        assert_eq!(names, ["K", "01_cover_letter", "02_cv", "Z", "01_cover_letter"]);
        assert_eq!(c.decks[4].pdf(), r.join("apps/zeta/out/01_cover_letter.pdf"));
    }

    #[test]
    fn enclosing_project_from_app_folder_with_own_agents_file() {
        let t = project();
        let r = t.path();
        write(&r.join("apps/kit/AGENTS.md"), "# app rules\n");
        let other = tempfile::tempdir().unwrap();
        assert_eq!(enclosing_project(&r.join("apps/kit")).as_deref(), Some(r));
        assert_eq!(enclosing_project(&r.join("apps")).as_deref(), Some(r));
        assert_eq!(enclosing_project(r).as_deref(), Some(r));
        assert_eq!(enclosing_project(other.path()), None);
    }

    #[test]
    fn resolve_kind_table() {
        let t = project();
        let empty = tempfile::tempdir().unwrap();
        use CourseKind::*;
        assert_eq!(resolve_kind(Some(Marp), 0, t.path()), Marp);
        assert_eq!(resolve_kind(Some(Pdf), 3, empty.path()), Pdf);
        assert_eq!(resolve_kind(None, 2, t.path()), Marp);
        assert_eq!(resolve_kind(None, 0, t.path()), Pdf);
        assert_eq!(resolve_kind(None, 0, empty.path()), Marp);
    }
}
