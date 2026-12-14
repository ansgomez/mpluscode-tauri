//! Which build outputs of a deck are missing or out of date.


use crate::Deck;
use std::fs;
use std::path::Path;
use std::time::SystemTime;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildKind {
    Html,
    Pdf,
}

fn modified(p: &Path) -> Option<SystemTime> {
    fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// Any file or directory under `dir` (recursively) modified after `t`. Symlinks are
/// skipped entirely (not followed, not counted), so loops cannot recurse forever.
fn any_newer(dir: &Path, t: SystemTime) -> bool {
    let Ok(entries) = fs::read_dir(dir) else { return false };
    for e in entries.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        let p = e.path();
        if modified(&p).is_some_and(|m| m > t) {
            return true;
        }
        if ft.is_dir() && any_newer(&p, t) {
            return true;
        }
    }
    false
}

/// True when `output` is missing, or older than the deck `.md` or anything in `figures/`.
fn is_stale(deck: &Deck, output: &Path) -> bool {
    let Some(out) = modified(output) else { return true };
    if let Some(md) = deck.markdown.as_deref().and_then(modified) {
        if md > out {
            return true;
        }
    }
    any_newer(&deck.folder.join("figures"), out)
}

/// The `kind` output of `deck` is missing or stale (false for PDF-only entries).
pub fn output_stale(deck: &Deck, kind: BuildKind) -> bool {
    match kind {
        _ if deck.is_pdf_only() => false,
        BuildKind::Pdf => is_stale(deck, &deck.pdf()),
        BuildKind::Html => is_stale(deck, &deck.html()),
    }
}

/// The outputs of `deck` that are missing or stale, pdf first. Empty for PDF-only entries.
pub fn stale_kinds(deck: &Deck) -> Vec<BuildKind> {
    if deck.is_pdf_only() {
        return vec![];
    }
    let mut kinds = vec![];
    if is_stale(deck, &deck.pdf()) {
        kinds.push(BuildKind::Pdf);
    }
    if is_stale(deck, &deck.html()) {
        kinds.push(BuildKind::Html);
    }
    kinds
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, File, FileTimes};
    use std::time::{Duration, SystemTime};

    fn deck(dir: &std::path::Path) -> Deck {
        Deck {
            name: "d".into(),
            folder: dir.to_path_buf(),
            group: "g".into(),
            markdown: Some(dir.join("d.md")),
            pdf_file: None,
        }
    }

    fn set_age(p: &std::path::Path, secs_ago: u64) {
        let t = SystemTime::now() - Duration::from_secs(secs_ago);
        let mut o = File::options();
        if p.is_dir() {
            o.read(true);
            // Windows opens a directory only with backup semantics; setting times needs write access.
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                o.write(true).custom_flags(0x0200_0000); // FILE_FLAG_BACKUP_SEMANTICS
            }
        } else {
            o.write(true);
        }
        let f = o.open(p).unwrap();
        f.set_times(FileTimes::new().set_modified(t)).unwrap();
    }

    #[test]
    fn stale_kinds_pdf_first() {
        let tmp = tempfile::tempdir().unwrap();
        let d = deck(tmp.path());
        fs::write(d.markdown.as_ref().unwrap(), "# a").unwrap();
        set_age(d.markdown.as_ref().unwrap(), 100);
        assert_eq!(stale_kinds(&d), [BuildKind::Pdf, BuildKind::Html]);
        fs::write(d.html(), "x").unwrap();
        assert_eq!(stale_kinds(&d), [BuildKind::Pdf]);
        fs::write(d.pdf(), "x").unwrap();
        assert!(stale_kinds(&d).is_empty());
    }

    #[test]
    fn stale_when_markdown_newer() {
        let tmp = tempfile::tempdir().unwrap();
        let d = deck(tmp.path());
        fs::write(d.html(), "x").unwrap();
        fs::write(d.pdf(), "x").unwrap();
        set_age(&d.html(), 100);
        set_age(&d.pdf(), 50);
        fs::write(d.markdown.as_ref().unwrap(), "# a").unwrap();
        assert_eq!(stale_kinds(&d), [BuildKind::Pdf, BuildKind::Html]);
    }

    #[test]
    fn stale_when_figure_newer() {
        let tmp = tempfile::tempdir().unwrap();
        let d = deck(tmp.path());
        fs::write(d.markdown.as_ref().unwrap(), "# a").unwrap();
        set_age(d.markdown.as_ref().unwrap(), 300);
        fs::write(d.html(), "x").unwrap();
        fs::write(d.pdf(), "x").unwrap();
        set_age(&d.html(), 100);
        set_age(&d.pdf(), 100);
        let fig = tmp.path().join("figures/sub");
        fs::create_dir_all(&fig).unwrap();
        fs::write(fig.join("a.png"), "x").unwrap();
        set_age(&fig.join("a.png"), 200);
        set_age(&fig, 200);
        set_age(&tmp.path().join("figures"), 200);
        assert!(stale_kinds(&d).is_empty());
        set_age(&fig.join("a.png"), 10);
        assert_eq!(stale_kinds(&d), [BuildKind::Pdf, BuildKind::Html]);
    }

    #[test]
    fn not_stale_when_outputs_newer() {
        let tmp = tempfile::tempdir().unwrap();
        let d = deck(tmp.path());
        fs::write(d.markdown.as_ref().unwrap(), "# a").unwrap();
        set_age(d.markdown.as_ref().unwrap(), 100);
        fs::write(d.html(), "x").unwrap();
        fs::write(d.pdf(), "x").unwrap();
        assert!(stale_kinds(&d).is_empty());
    }

    #[test]
    fn pdf_only_is_never_stale() {
        let tmp = tempfile::tempdir().unwrap();
        let d = Deck {
            name: "p".into(),
            folder: tmp.path().to_path_buf(),
            group: "g".into(),
            markdown: None,
            pdf_file: Some(tmp.path().join("p.pdf")),
        };
        assert!(stale_kinds(&d).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn symlink_loop_in_figures_does_not_hang() {
        let tmp = tempfile::tempdir().unwrap();
        let d = deck(tmp.path());
        fs::write(d.markdown.as_ref().unwrap(), "# a").unwrap();
        set_age(d.markdown.as_ref().unwrap(), 300);
        fs::write(d.html(), "x").unwrap();
        fs::write(d.pdf(), "x").unwrap();
        let figs = tmp.path().join("figures");
        fs::create_dir_all(&figs).unwrap();
        fs::write(figs.join("a.png"), "x").unwrap();
        set_age(&figs.join("a.png"), 200);
        set_age(&figs, 200);
        std::os::unix::fs::symlink("..", figs.join("self")).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(stale_kinds(&d));
        });
        let kinds = rx.recv_timeout(Duration::from_secs(5)).expect("walk hung on symlink loop");
        assert!(kinds.is_empty());
    }
}
