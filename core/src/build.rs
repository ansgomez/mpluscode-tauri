//! Build command selection and wrapping for the host platform (Unix shell or WSL).

use crate::settings::CourseSettings;
use crate::shell::sh_quote;
use crate::wsl::{effective_distro, to_wsl};
use crate::staleness::BuildKind;
use crate::Deck;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Unix,
    Windows,
}

/// What the course root offers for building.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Env {
    pub has_heavy: bool,
    pub has_make: bool,
    pub has_makefile: bool,
}

/// `p` relative to `root` with forward slashes (or `p` itself when outside root).
fn rel(p: &Path, root: &Path) -> String {
    let r = p.strip_prefix(root).unwrap_or(p);
    let parts: Vec<_> = r.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    if r.is_absolute() {
        r.to_string_lossy().into_owned()
    } else if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    }
}

pub fn build_command(kind: BuildKind, deck: &Deck, root: &Path, env: &Env, settings: &CourseSettings) -> String {
    let (setting, word, flag) = match kind {
        BuildKind::Html => (&settings.build_html, "html", "--html"),
        BuildKind::Pdf => (&settings.build_pdf, "pdf", "--pdf"),
    };
    let dir = sh_quote(&rel(&deck.folder, root));
    if let Some(t) = setting.as_deref().filter(|t| !t.trim().is_empty()) {
        return t.replace("{deckdir}", &dir);
    }
    if env.has_heavy && env.has_makefile {
        return format!("toolkit/tools/heavy.sh make -C {dir} {word}");
    }
    if env.has_make && env.has_makefile {
        return format!("make -C {dir} {word}");
    }
    let md = deck.markdown.clone().unwrap_or_else(|| deck.folder.join(format!("{}.md", deck.name)));
    let out = if kind == BuildKind::Html { deck.html() } else { deck.pdf() };
    format!(
        "npx --yes @marp-team/marp-cli {} {flag} --allow-local-files -o {}",
        sh_quote(&rel(&md, root)),
        sh_quote(&rel(&out, root))
    )
}

pub fn wrap_command(cmd: &str, cwd: &Path, platform: Platform, distro: Option<&str>) -> (String, Vec<String>) {
    match platform {
        Platform::Unix => ("sh".into(), vec!["-lc".into(), format!("cd {} && {cmd}", sh_quote(&cwd.to_string_lossy()))]),
        Platform::Windows => {
            let mut a = Vec::new();
            // No distro set: a `\\wsl.localhost\<distro>\…` folder runs in its own distro.
            if let Some(d) = effective_distro(distro, cwd) {
                a.extend(["-d".to_string(), d]);
            }
            let dir = to_wsl(cwd).unwrap_or_else(|| cwd.to_string_lossy().into_owned());
            // `-e` runs bash directly; `--` would hand the rest to the distro's default shell,
            // which expands `$`, `$()`, backticks and `\` before bash sees the quoting.
            a.extend(["--cd".into(), dir, "-e".into(), "bash".into(), "-lc".into(), cmd.to_string()]);
            ("wsl.exe".into(), a)
        }
    }
}

/// A program and its arguments.
pub type Argv = (String, Vec<String>);

/// Bash run by `wsl.exe -e bash -c`, `$0` the pidfile, `$1` the build command: the build runs
/// as a job (`set -m`: its own process group) whose group id goes to the pidfile; the exit
/// code passes through and the pidfile is removed at the end.
pub const WSL_GROUP_SCRIPT: &str = r#"set -m; bash -lc "$1" & p=$!; echo "$p" > "$0"; wait "$p"; r=$?; rm -f "$0"; exit "$r""#;

/// Bash run by `wsl.exe -e bash -c`, `$0` the pidfile: TERM to the build's group, KILL after
/// 2 s, pidfile removed. Waits up to 2 s for a pidfile not yet written.
pub const WSL_KILL_SCRIPT: &str = r#"i=0; while [ ! -s "$0" ] && [ "$i" -lt 10 ]; do sleep 0.2; i=$((i+1)); done; p=$(cat "$0" 2>/dev/null); [ -n "$p" ] || exit 0; kill -TERM -- "-$p" 2>/dev/null; i=0; while [ "$i" -lt 10 ] && kill -0 -- "-$p" 2>/dev/null; do sleep 0.2; i=$((i+1)); done; kill -KILL -- "-$p" 2>/dev/null; rm -f "$0"; exit 0"#;

/// Windows: the build (`wrap_command`) in its own process group inside WSL, writing its group
/// id to `pidfile` (a Linux path), and the command that stops that group on cancel. Ending
/// `wsl.exe` on the Windows side does not end the Linux processes.
pub fn wsl_build_command(cmd: &str, cwd: &Path, distro: Option<&str>, pidfile: &str) -> (Argv, Argv) {
    let (program, mut args) = wrap_command(cmd, cwd, Platform::Windows, distro);
    // `... -e bash -lc <cmd>` becomes `... -e bash -c <group script> <pidfile> <cmd>`.
    let n = args.len();
    debug_assert_eq!(&args[n - 3..n - 1], ["bash", "-lc"]);
    args.truncate(n - 2);
    args.extend(["-c".to_string(), WSL_GROUP_SCRIPT.to_string(), pidfile.to_string(), cmd.to_string()]);
    let mut cancel = Vec::new();
    if let Some(d) = effective_distro(distro, cwd) {
        cancel.extend(["-d".to_string(), d]);
    }
    cancel.extend(["-e", "bash", "-c", WSL_KILL_SCRIPT, pidfile].map(String::from));
    ((program, args), ("wsl.exe".into(), cancel))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wsl::to_wsl;

    fn deck(root: &Path) -> Deck {
        Deck {
            name: "w1".into(),
            folder: root.join("lectures").join("it's"),
            group: "g".into(),
            markdown: Some(root.join("lectures").join("it's").join("w1.md")),
            pdf_file: None,
        }
    }
    const ALL: Env = Env { has_heavy: true, has_make: true, has_makefile: true };

    #[test]
    fn setting_wins() {
        let root = Path::new("/c");
        let s = CourseSettings { build_html: Some("my html".into()), ..Default::default() };
        assert_eq!(build_command(BuildKind::Html, &deck(root), root, &ALL, &s), "my html");
    }

    #[test]
    fn setting_placeholder_replaced() {
        let root = Path::new("/c");
        let s = CourseSettings { build_pdf: Some("x {deckdir} y".into()), ..Default::default() };
        assert_eq!(
            build_command(BuildKind::Pdf, &deck(root), root, &ALL, &s),
            r"x 'lectures/it'\''s' y"
        );
    }

    #[test]
    fn heavy_then_make_then_npx() {
        let root = Path::new("/c");
        let d = deck(root);
        let s = CourseSettings::default();
        assert_eq!(
            build_command(BuildKind::Html, &d, root, &ALL, &s),
            r"toolkit/tools/heavy.sh make -C 'lectures/it'\''s' html"
        );
        let no_heavy = Env { has_heavy: false, ..ALL };
        assert_eq!(
            build_command(BuildKind::Pdf, &d, root, &no_heavy, &s),
            r"make -C 'lectures/it'\''s' pdf"
        );
        let none = Env { has_heavy: false, has_make: false, has_makefile: false };
        assert_eq!(
            build_command(BuildKind::Html, &d, root, &none, &s),
            r"npx --yes @marp-team/marp-cli 'lectures/it'\''s/w1.md' --html --allow-local-files -o 'lectures/it'\''s/w1.html'"
        );
        assert_eq!(
            build_command(BuildKind::Pdf, &d, root, &none, &s),
            r"npx --yes @marp-team/marp-cli 'lectures/it'\''s/w1.md' --pdf --allow-local-files -o 'lectures/it'\''s/w1.pdf'"
        );
        // make exists but no Makefile -> npx
        let no_mf = Env { has_heavy: false, has_make: true, has_makefile: false };
        assert!(build_command(BuildKind::Html, &d, root, &no_mf, &s).starts_with("npx "));
    }

    #[test]
    fn deck_folder_equal_to_root_is_dot() {
        let root = Path::new("/c");
        let d = Deck { name: "w1".into(), folder: root.to_path_buf(), group: "g".into(), markdown: Some(root.join("w1.md")), pdf_file: None };
        let e = Env { has_heavy: false, has_make: true, has_makefile: true };
        assert_eq!(build_command(BuildKind::Html, &d, root, &e, &CourseSettings::default()), "make -C '.' html");
    }

    #[test]
    fn heavy_without_makefile_falls_to_npx() {
        let root = Path::new("/c");
        let e = Env { has_heavy: true, has_make: true, has_makefile: false };
        let c = build_command(BuildKind::Html, &deck(root), root, &e, &CourseSettings::default());
        assert!(c.starts_with("npx --yes @marp-team/marp-cli "), "{c}");
    }

    #[test]
    fn blank_setting_falls_back() {
        let root = Path::new("/c");
        let s = CourseSettings { build_html: Some("   ".into()), build_pdf: Some(String::new()), ..Default::default() };
        let e = Env { has_heavy: false, has_make: true, has_makefile: true };
        assert_eq!(build_command(BuildKind::Html, &deck(root), root, &e, &s), r"make -C 'lectures/it'\''s' html");
        assert_eq!(build_command(BuildKind::Pdf, &deck(root), root, &e, &s), r"make -C 'lectures/it'\''s' pdf");
    }

    #[test]
    fn wrap_unix() {
        let (p, a) = wrap_command("make html", Path::new("/a b/c'd"), Platform::Unix, None);
        assert_eq!(p, "sh");
        assert_eq!(a, vec!["-lc".to_string(), r"cd '/a b/c'\''d' && make html".to_string()]);
    }

    #[test]
    fn wrap_windows_keeps_path_one_arg() {
        let cwd = Path::new(r"C:\Users\Jörg Müller\Kurs 1");
        assert_eq!(to_wsl(cwd).as_deref(), Some("/mnt/c/Users/Jörg Müller/Kurs 1"));
        let (p, a) = wrap_command("make html", cwd, Platform::Windows, None);
        assert_eq!(p, "wsl.exe");
        assert_eq!(a, ["--cd", "/mnt/c/Users/Jörg Müller/Kurs 1", "-e", "bash", "-lc", "make html"]);
        let (_, a) = wrap_command("x", cwd, Platform::Windows, Some("Ubuntu"));
        assert_eq!(&a[..4], ["-d", "Ubuntu", "--cd", "/mnt/c/Users/Jörg Müller/Kurs 1"]);
        assert_eq!(&a[4..], ["-e", "bash", "-lc", "x"]);
    }

    /// `wsl.exe -- <cmd>` hands the rest to the distro's default shell, which expands `$`,
    /// `$()`, backticks and `\` a second time; `-e` runs `bash -lc` directly.
    #[test]
    fn wrap_windows_execs_bash_without_default_shell() {
        let root = Path::new(r"C:\Kurse\Woche $1 $(x)");
        let d = Deck {
            name: "w1".into(),
            folder: root.join("Demo `x`"),
            group: "g".into(),
            markdown: Some(root.join("Demo `x`").join("w1.md")),
            pdf_file: None,
        };
        let e = Env { has_heavy: false, has_make: true, has_makefile: true };
        let cmd = build_command(BuildKind::Html, &d, root, &e, &CourseSettings::default());
        assert_eq!(cmd, "make -C 'Demo `x`' html");
        let (p, a) = wrap_command(&cmd, root, Platform::Windows, None);
        assert_eq!(p, "wsl.exe");
        assert!(!a.iter().any(|x| x == "--"), "no default-shell form: {a:?}");
        assert_eq!(a, ["--cd", "/mnt/c/Kurse/Woche $1 $(x)", "-e", "bash", "-lc", "make -C 'Demo `x`' html"]);
    }

    #[test]
    fn wrap_windows_takes_distro_from_wsl_unc_root() {
        let root = Path::new(r"\\wsl.localhost\Debian\home\u\kurs");
        let (_, a) = wrap_command("x", root, Platform::Windows, None);
        assert_eq!(a, ["-d", "Debian", "--cd", "/home/u/kurs", "-e", "bash", "-lc", "x"]);
        let (_, a) = wrap_command("x", root, Platform::Windows, Some(""));
        assert_eq!(&a[..2], ["-d", "Debian"]);
        // The setting wins.
        let (_, a) = wrap_command("x", root, Platform::Windows, Some("Ubuntu"));
        assert_eq!(&a[..2], ["-d", "Ubuntu"]);
    }

    #[test]
    fn wrap_windows_untranslatable_falls_back() {
        let (_, a) = wrap_command("x", Path::new(r"\\server\share"), Platform::Windows, None);
        assert_eq!(a[1], r"\\server\share");
    }

    #[test]
    fn wsl_build_runs_in_its_own_group_and_can_be_stopped() {
        let root = Path::new(r"\\wsl.localhost\Debian\home\u\kurs");
        let ((p, a), (cp, ca)) = wsl_build_command("make html", root, None, "/tmp/mpluscode-build-ab12.pid");
        assert_eq!(p, "wsl.exe");
        assert_eq!(a, ["-d", "Debian", "--cd", "/home/u/kurs", "-e", "bash", "-c", WSL_GROUP_SCRIPT, "/tmp/mpluscode-build-ab12.pid", "make html"]);
        assert_eq!(cp, "wsl.exe");
        assert_eq!(ca, ["-d", "Debian", "-e", "bash", "-c", WSL_KILL_SCRIPT, "/tmp/mpluscode-build-ab12.pid"]);
        let (_, (_, ca)) = wsl_build_command("x", Path::new(r"C:\k"), None, "/tmp/p");
        assert_eq!(ca[0], "-e", "no distro: the default one");
    }

    /// The two scripts work in bash (here on Unix as inside WSL): the exit code passes through,
    /// and the kill script ends a build that ignores TERM, with its children.
    #[cfg(unix)]
    #[test]
    fn wsl_group_and_kill_scripts_work_in_bash() {
        use std::process::Command;
        use std::time::{Duration, Instant};
        let d = std::env::temp_dir().join(format!("mpc-wsl-test-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let pidfile = d.join("b.pid").to_string_lossy().into_owned();
        let code = Command::new("bash").args(["-c", WSL_GROUP_SCRIPT, &pidfile, "exit 75"]).status().unwrap().code();
        assert_eq!(code, Some(75));
        assert!(!Path::new(&pidfile).exists(), "pidfile left behind");

        let mut child = Command::new("bash").args(["-c", WSL_GROUP_SCRIPT, &pidfile, "trap '' TERM; sleep 30 & sleep 30; wait"]).spawn().unwrap();
        let t = Instant::now();
        while !std::fs::read_to_string(&pidfile).is_ok_and(|s| !s.trim().is_empty()) && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        let pgid: i32 = std::fs::read_to_string(&pidfile).unwrap().trim().parse().unwrap();
        std::thread::sleep(Duration::from_millis(200));
        let t = Instant::now();
        assert!(Command::new("bash").args(["-c", WSL_KILL_SCRIPT, &pidfile]).status().unwrap().success());
        let mut gone = false;
        while t.elapsed() < Duration::from_secs(6) {
            if child.try_wait().unwrap().is_some() {
                gone = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if !gone {
            let _ = child.kill();
        }
        let _ = child.wait();
        assert!(gone, "the build still runs");
        let alive = Command::new("kill").args(["-0", "--", &format!("-{pgid}")]).status().unwrap().success();
        assert!(!alive, "the build's group survived");
        assert!(!Path::new(&pidfile).exists());
        let _ = std::fs::remove_dir_all(&d);
    }
}
