//! Windows <-> WSL path translation. String based: works on backslash paths on any host.

use std::path::{Path, PathBuf};

/// `C:\x` -> `/mnt/c/x`; `\\wsl.localhost\D\p` and `\\wsl$\D\p` -> `/p`. Otherwise `None`.
pub fn to_wsl(path: &Path) -> Option<String> {
    let s = normalize(&path.to_string_lossy());
    let s = s.as_str();
    if let Some(rest) = unc_rest(s) {
        // rest = "<distro>\\path..."
        let after = rest.find(['\\', '/']).map(|i| &rest[i..]).unwrap_or("");
        let p = after.replace('\\', "/");
        return Some(if p.is_empty() { "/".to_string() } else { p });
    }
    let b = s.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        let rest = &s[2..];
        if rest.is_empty() || rest.starts_with('\\') || rest.starts_with('/') {
            let rest = rest.replace('\\', "/");
            let rest = rest.trim_end_matches('/');
            return Some(format!("/mnt/{}{}", (b[0] as char).to_ascii_lowercase(), rest));
        }
    }
    None
}

/// `//host/x` -> `\\host\x`; `\\?\C:\x` -> `C:\x`; `\\?\UNC\h\s` -> `\\h\s`.
fn normalize(s: &str) -> String {
    let s = if s.starts_with("//") { s.replace('/', "\\") } else { s.to_string() };
    if let Some(r) = s.strip_prefix("\\\\?\\UNC\\") {
        format!("\\\\{r}")
    } else if let Some(r) = s.strip_prefix("\\\\?\\") {
        r.to_string()
    } else {
        s
    }
}

/// The part after `\\\\wsl.localhost\\` or `\\\\wsl$\\` (case-insensitive prefix), if any.
fn unc_rest(s: &str) -> Option<&str> {
    for prefix in ["\\\\wsl.localhost\\", "\\\\wsl$\\"] {
        if s.len() >= prefix.len() && s.is_char_boundary(prefix.len()) && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
            return Some(&s[prefix.len()..]);
        }
    }
    None
}

/// `/mnt/c/x` -> `C:\x`; other absolute paths -> `\\wsl.localhost\<distro>\...`.
pub fn from_wsl(linux: &str, distro: &str) -> PathBuf {
    if let Some(rest) = linux.strip_prefix("/mnt/") {
        let mut it = rest.splitn(2, '/');
        let drive = it.next().unwrap_or("");
        if drive.len() == 1 && drive.as_bytes()[0].is_ascii_alphabetic() {
            let tail = it.next().unwrap_or("").replace('/', "\\");
            return PathBuf::from(format!("{}:\\{}", drive.to_ascii_uppercase(), tail));
        }
    }
    let tail = linux.trim_start_matches('/').replace('/', "\\");
    PathBuf::from(format!("\\\\wsl.localhost\\{distro}\\{tail}"))
}

/// The distro a `\\wsl.localhost\<distro>\...` or `\\wsl$\<distro>\...` path is in.
pub fn distro_of(path: &Path) -> Option<String> {
    let s = normalize(&path.to_string_lossy());
    let rest = unc_rest(&s)?;
    let d = rest.split(['\\', '/']).next().unwrap_or("");
    (!d.is_empty()).then(|| d.to_string())
}

/// The distro commands for `root` run in: the setting if set, else the distro of a WSL UNC
/// root (a folder in a non-default distro), else `None` (the default distro).
pub fn effective_distro(setting: Option<&str>, root: &Path) -> Option<String> {
    match setting.map(str::trim).filter(|d| !d.is_empty()) {
        Some(d) => Some(d.to_string()),
        None => distro_of(root),
    }
}

/// Whether `path` is a `\\wsl.localhost\...` or `\\wsl$\...` UNC path.
pub fn is_wsl_unc(path: &Path) -> bool {
    unc_rest(&normalize(&path.to_string_lossy())).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> Option<String> {
        to_wsl(Path::new(s))
    }

    #[test]
    fn drive_letters() {
        assert_eq!(w(r"C:\x").as_deref(), Some("/mnt/c/x"));
        assert_eq!(w(r"c:\x\y").as_deref(), Some("/mnt/c/x/y"));
        assert_eq!(w(r"D:\").as_deref(), Some("/mnt/d"));
        assert_eq!(w("E:/a/b").as_deref(), Some("/mnt/e/a/b"));
    }

    #[test]
    fn spaces_and_non_ascii() {
        assert_eq!(
            w(r"C:\Users\Jörg Müller\Kurs 1").as_deref(),
            Some("/mnt/c/Users/Jörg Müller/Kurs 1")
        );
    }

    #[test]
    fn unc_both_forms() {
        assert_eq!(w(r"\\wsl.localhost\Ubuntu\home\u\kurs").as_deref(), Some("/home/u/kurs"));
        assert_eq!(w(r"\\wsl$\Ubuntu\home\u").as_deref(), Some("/home/u"));
        assert_eq!(w(r"\\WSL.LOCALHOST\Ubuntu\home").as_deref(), Some("/home"));
        assert_eq!(w(r"\\wsl$\Ubuntu").as_deref(), Some("/"));
    }

    #[test]
    fn verbatim_and_forward_slash_unc() {
        assert_eq!(w(r"\\?\C:\x\y").as_deref(), Some("/mnt/c/x/y"));
        assert_eq!(w(r"\\?\C:\Users\Jörg Müller").as_deref(), Some("/mnt/c/Users/Jörg Müller"));
        assert_eq!(w(r"\\?\UNC\wsl.localhost\Ubuntu\home\u").as_deref(), Some("/home/u"));
        assert_eq!(w(r"\\?\UNC\wsl$\Ubuntu\home").as_deref(), Some("/home"));
        assert_eq!(w("//wsl.localhost/Ubuntu/home/u").as_deref(), Some("/home/u"));
        assert_eq!(w("//wsl$/Ubuntu/home").as_deref(), Some("/home"));
        assert_eq!(w(r"\\?\UNC\server\share"), None);
        assert!(is_wsl_unc(Path::new(r"\\?\UNC\wsl.localhost\Ubuntu\home")));
        assert!(is_wsl_unc(Path::new("//wsl$/Ubuntu")));
    }

    #[test]
    fn not_translatable() {
        assert_eq!(w(r"\\server\share\x"), None);
        assert_eq!(w("relative\\path"), None);
        assert_eq!(w("/already/linux"), None);
    }

    #[test]
    fn from_wsl_cases() {
        assert_eq!(from_wsl("/mnt/c/x", "Ubuntu"), PathBuf::from(r"C:\x"));
        assert_eq!(from_wsl("/mnt/d", "Ubuntu"), PathBuf::from(r"D:\"));
        assert_eq!(from_wsl("/home/u/k", "Ubuntu"), PathBuf::from(r"\\wsl.localhost\Ubuntu\home\u\k"));
        assert_eq!(from_wsl("/", "Ubuntu"), PathBuf::from(r"\\wsl.localhost\Ubuntu\"));
    }

    #[test]
    fn roundtrip() {
        for p in [r"C:\Users\Jörg Müller\Kurs 1", r"\\wsl.localhost\Ubuntu\home\u\k"] {
            let l = to_wsl(Path::new(p)).unwrap();
            let back = from_wsl(&l, "Ubuntu");
            assert_eq!(back, PathBuf::from(p).clone());
        }
    }

    #[test]
    fn distro_from_unc_root_when_setting_empty() {
        let p = Path::new(r"\\wsl.localhost\Debian\home\u\kurs");
        assert_eq!(effective_distro(None, p).as_deref(), Some("Debian"));
        assert_eq!(effective_distro(Some(""), p).as_deref(), Some("Debian"));
        assert_eq!(effective_distro(Some("  "), p).as_deref(), Some("Debian"));
        assert_eq!(effective_distro(None, Path::new(r"\\wsl$\Ubuntu-22.04")).as_deref(), Some("Ubuntu-22.04"));
        assert_eq!(effective_distro(None, Path::new("//wsl.localhost/Arch/home")).as_deref(), Some("Arch"));
        // The setting wins; drive paths and other folders keep the default distro.
        assert_eq!(effective_distro(Some("Ubuntu"), p).as_deref(), Some("Ubuntu"));
        assert_eq!(effective_distro(None, Path::new(r"C:\Kurs")), None);
        assert_eq!(effective_distro(Some("Ubuntu"), Path::new(r"C:\Kurs")).as_deref(), Some("Ubuntu"));
        assert_eq!(effective_distro(None, Path::new(r"\\server\share")), None);
    }

    #[test]
    fn unc_detection() {
        assert!(is_wsl_unc(Path::new(r"\\wsl.localhost\Ubuntu\home")));
        assert!(is_wsl_unc(Path::new(r"\\wsl$\Ubuntu")));
        assert!(!is_wsl_unc(Path::new(r"C:\x")));
        assert!(!is_wsl_unc(Path::new(r"\\server\share")));
    }
}
