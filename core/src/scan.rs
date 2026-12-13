//! Content hashes of a course tree, to find what a turn changed.

use crate::discovery::Deck;
use crate::slides::changed_slides;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// Relative path (with `/`) to SHA-256 of the content.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TreeState(pub BTreeMap<String, [u8; 32]>);

const SKIPPED_DIRS: [&str; 2] = ["node_modules", "target"];
const SKIPPED_FILES: [&str; 2] = [".git", ".DS_Store"];

fn skip_dir(name: &str) -> bool {
    name.starts_with('.') || name.starts_with('_') || SKIPPED_DIRS.contains(&name)
}

fn hash_file(path: &Path) -> io::Result<[u8; 32]> {
    let mut f = fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 { break; }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().into())
}

/// Hashes every regular file under `root`, skipping `.git`, `node_modules`, dot and
/// underscore folders, symlinks (never followed) and the `exclude`d absolute paths
/// (build outputs such as a deck's pdf and html). A file that cannot be read is recorded
/// with the hash of the text `unreadable`; one that vanishes mid-scan is left out.
pub fn scan_tree(root: &Path, exclude: &[PathBuf]) -> io::Result<TreeState> {
    let mut out = BTreeMap::new();
    walk(root, "", exclude, &mut out)?;
    Ok(TreeState(out))
}

fn walk(dir: &Path, rel: &str, exclude: &[PathBuf], out: &mut BTreeMap<String, [u8; 32]>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let Ok(entry) = entry else { continue };
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let rel_path = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
        let Ok(ty) = entry.file_type() else { continue };
        if ty.is_symlink() { continue; }
        if ty.is_dir() {
            if skip_dir(&name) { continue; }
            walk(&path, &rel_path, exclude, out)?;
        } else if ty.is_file() {
            if SKIPPED_FILES.contains(&name.as_str()) || exclude.iter().any(|e| *e == path) { continue; }
            match hash_file(&path) {
                Ok(h) => { out.insert(rel_path, h); }
                Err(_) if path.exists() => {
                    out.insert(rel_path, Sha256::digest(b"unreadable").into());
                }
                Err(_) => {}
            }
        }
    }
    Ok(())
}

/// Paths added, modified or deleted between `a` and `b`, sorted.
pub fn changed_files(a: &TreeState, b: &TreeState) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (k, v) in &b.0 {
        if a.0.get(k) != Some(v) { out.push(k.clone()); }
    }
    for k in a.0.keys() {
        if !b.0.contains_key(k) { out.push(k.clone()); }
    }
    out.sort();
    out
}

/// Number of the first slide that differs between the two texts of a deck.
pub fn first_changed_slide(_deck: &Deck, before_md: &str, after_md: &str) -> Option<usize> {
    changed_slides(before_md, after_md).into_iter().min()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(root: &Path, rel: &str, s: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, s).unwrap();
    }

    #[test]
    fn add_modify_delete() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        put(r, "a.md", "1");
        put(r, "sub/b.md", "2");
        put(r, "sub/c.md", "3");
        let before = scan_tree(r, &[]).unwrap();
        put(r, "a.md", "changed");
        put(r, "new.md", "n");
        fs::remove_file(r.join("sub/c.md")).unwrap();
        let after = scan_tree(r, &[]).unwrap();
        assert_eq!(changed_files(&before, &after), vec!["a.md", "new.md", "sub/c.md"]);
        assert!(changed_files(&after, &after).is_empty());
    }

    #[test]
    fn ignores_outputs_and_special_dirs() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        put(r, "x/deck.md", "m");
        put(r, "x/deck.pdf", "p");
        put(r, ".git/HEAD", "h");
        put(r, "node_modules/m/i.js", "j");
        put(r, ".hidden/f", "f");
        put(r, "_build/f", "f");
        put(r, ".DS_Store", "f");
        let st = scan_tree(r, &[r.join("x/deck.pdf")]).unwrap();
        assert_eq!(st.0.keys().cloned().collect::<Vec<_>>(), vec!["x/deck.md"]);
        put(r, "x/deck.pdf", "p2");
        assert_eq!(scan_tree(r, &[r.join("x/deck.pdf")]).unwrap(), st);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_loop_is_not_followed() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        put(r, "a/f.md", "1");
        std::os::unix::fs::symlink(r, r.join("a/loop")).unwrap();
        std::os::unix::fs::symlink(r.join("a/f.md"), r.join("link.md")).unwrap();
        let st = scan_tree(r, &[]).unwrap();
        assert_eq!(st.0.keys().cloned().collect::<Vec<_>>(), vec!["a/f.md"]);
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_subdirectory_fails_the_scan() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        put(r, "ok.md", "1");
        put(r, "locked/f.md", "2");
        fs::set_permissions(r.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
        let res = scan_tree(r, &[]);
        fs::set_permissions(r.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(res.is_err(), "scan must fail, not drop the subtree: {res:?}");
    }

    #[test]
    fn first_changed() {
        let deck = Deck { name: "d".into(), folder: PathBuf::new(), group: "g".into(), markdown: None, pdf_file: None };
        let a = "# One\n\n---\n\n# Two\n\n---\n\n# Three";
        let b = "# One\n\n---\n\n# Two\n\n---\n\n# Three!";
        assert_eq!(first_changed_slide(&deck, a, b), Some(3));
        assert_eq!(first_changed_slide(&deck, a, a), None);
    }
}
