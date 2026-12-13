//! Agent launch: command line, environment, hook helper path and settings file.
//! Plain functions, testable without a window.

use mpluscode_core::{claude_settings_json, sh_quote, to_wsl, wrap_command, AgentKind, CourseSettings, Platform, DEFAULT_CLAUDE_COMMAND, NO_COMMIT};
use std::collections::BTreeMap;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// A resumed start that ends sooner than this is retried once without resuming.
pub const RESUME_GRACE: Duration = Duration::from_secs(3);
const PATH_MARKER: &str = "__MPLUSCODE_PATH__";
#[cfg(windows)]
const HELPER_NAME: &str = "mpluscode-hook.exe";
#[cfg(not(windows))]
const HELPER_NAME: &str = "mpluscode-hook";

pub fn host_platform() -> Platform {
    if cfg!(windows) {
        Platform::Windows
    } else {
        Platform::Unix
    }
}

/// A host path as the agent's shell sees it (WSL path on Windows).
fn shell_path(platform: Platform, p: &Path) -> String {
    match platform {
        Platform::Windows => to_wsl(p).unwrap_or_else(|| p.to_string_lossy().into_owned()),
        Platform::Unix => p.to_string_lossy().into_owned(),
    }
}

/// The shell text that starts the agent (on the host platform).
pub fn agent_command(settings: &CourseSettings, settings_file: Option<&Path>, resume: Option<&str>) -> String {
    agent_command_on(host_platform(), settings, settings_file, resume)
}

/// Claude: the command (default `claude --permission-mode auto`) + `--settings <file>`, the
/// no-commit system prompt when "commit only when asked" is on, and `--resume <id>`.
/// Generic: the command only. On Windows the settings file is given as its WSL path.
pub fn agent_command_on(
    platform: Platform,
    settings: &CourseSettings,
    settings_file: Option<&Path>,
    resume: Option<&str>,
) -> String {
    let command = settings.agent_command.as_deref().map(str::trim).unwrap_or("");
    if settings.agent == AgentKind::Generic {
        return command.to_string();
    }
    let mut script = if command.is_empty() { DEFAULT_CLAUDE_COMMAND.to_string() } else { command.to_string() };
    if let Some(f) = settings_file {
        script.push_str(" --settings ");
        script.push_str(&sh_quote(&shell_path(platform, f)));
    }
    if settings.commit_only_when_asked {
        script.push_str(" --append-system-prompt ");
        script.push_str(&sh_quote(NO_COMMIT));
    }
    if let Some(id) = resume.map(str::trim).filter(|id| !id.is_empty()) {
        script.push_str(" --resume ");
        script.push_str(&sh_quote(id));
    }
    script
}

/// Program and arguments for the pty: `$SHELL -lc <cmd>` on Unix (cwd is set on the pty),
/// `wsl.exe [-d distro] --cd <linux root> -e bash -lc <cmd>` on Windows.
pub fn launch_program(platform: Platform, command: &str, root: &Path, distro: Option<&str>, shell: Option<&str>) -> (String, Vec<String>) {
    match platform {
        Platform::Unix => {
            let sh = shell.filter(|s| !s.trim().is_empty()).unwrap_or("/bin/sh");
            (sh.to_string(), vec!["-lc".to_string(), command.to_string()])
        }
        Platform::Windows => wrap_command(command, root, Platform::Windows, distro),
    }
}

/// Windows: starts the WSL VM (`wsl.exe -e true`, at most 20 s), so that its network adapter
/// exists when the hook server binds. Elsewhere: nothing.
pub fn wake_wsl(distro: Option<&str>) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        let mut c = Command::new("wsl.exe");
        if let Some(d) = distro.filter(|d| !d.is_empty()) {
            c.args(["-d", d]);
        }
        c.args(["-e", "true"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let Ok(mut child) = c.spawn() else { return };
        let start = std::time::Instant::now();
        while matches!(child.try_wait(), Ok(None)) {
            if start.elapsed() > Duration::from_secs(20) {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    #[cfg(not(windows))]
    let _ = distro;
}

/// The agent's environment: `base` with the hook address and token (and on Windows `WSLENV`
/// so they reach WSL), the user's PATH on Unix, and the terminal type.
pub fn agent_env(
    platform: Platform,
    base: impl IntoIterator<Item = (String, String)>,
    hook: Option<(SocketAddr, &str)>,
    user_path: Option<&str>,
) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = base.into_iter().collect();
    env.remove("MPLUSCODE_HOOK_ADDR");
    env.remove("MPLUSCODE_HOOK_TOKEN");
    if let Some((addr, token)) = hook {
        env.insert("MPLUSCODE_HOOK_ADDR".into(), addr.to_string());
        env.insert("MPLUSCODE_HOOK_TOKEN".into(), token.to_string());
    }
    match platform {
        Platform::Unix => {
            if let Some(p) = user_path.filter(|p| !p.is_empty()) {
                env.insert("PATH".into(), p.to_string());
            }
            env.insert("TERM".into(), "xterm-256color".into());
            env.insert("COLORTERM".into(), "truecolor".into());
        }
        Platform::Windows => {
            if hook.is_some() {
                let add = "MPLUSCODE_HOOK_ADDR/u:MPLUSCODE_HOOK_TOKEN/u";
                let v = match env.get("WSLENV").filter(|v| !v.is_empty()) {
                    Some(old) => format!("{old}:{add}"),
                    None => add.to_string(),
                };
                env.insert("WSLENV".into(), v);
            }
        }
    }
    env
}

/// As Swift `AgentLaunch.shouldRetryFresh`: a resumed start that failed (non-zero exit or a
/// signal, `None`) within `RESUME_GRACE`. A clean exit is the user's own.
pub fn should_retry_fresh(resumed: bool, run_time: Duration, exit_code: Option<i32>) -> bool {
    resumed && run_time < RESUME_GRACE && exit_code != Some(0)
}

/// The PATH between the two markers of `printf '%s%s%s' M "$PATH" M`.
pub fn parse_path_output(out: &str) -> Option<String> {
    let start = out.find(PATH_MARKER)? + PATH_MARKER.len();
    let len = out[start..].find(PATH_MARKER)?;
    let p = &out[start..start + len];
    (!p.is_empty()).then(|| p.to_string())
}

/// The PATH of the user's interactive login shell (`$SHELL -ilc`), resolved once (5 s max).
#[cfg(unix)]
pub fn user_path() -> Option<String> {
    static CACHE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    CACHE
        .get_or_init(|| {
            let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/sh".into());
            resolve_path(&shell, Duration::from_secs(5))
        })
        .clone()
}

/// Runs `<shell> -ilc 'printf …$PATH…'`; `None` on failure or timeout (the shell is killed).
#[cfg(unix)]
fn resolve_path(shell: &str, timeout: Duration) -> Option<String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let script = format!("printf '%s%s%s' '{PATH_MARKER}' \"$PATH\" '{PATH_MARKER}'");
    let mut child = Command::new(shell)
        .args(["-ilc", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // Read on a thread so a chatty rc file cannot fill the pipe and block the shell.
    let mut out = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let text = reader.join().ok()?;
                return if status.success() { parse_path_output(&text) } else { None };
            }
            Ok(None) if start.elapsed() < timeout => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[cfg(not(unix))]
pub fn user_path() -> Option<String> {
    None
}

/// Where the native helper may be: next to the app's executable, then (debug builds only)
/// `<workspace>/target/debug`.
pub fn helper_candidates(exe: &Path) -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(dir) = exe.parent() {
        v.push(dir.join(HELPER_NAME));
    }
    #[cfg(debug_assertions)]
    v.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/debug").join(HELPER_NAME));
    v
}

pub fn find_helper() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    helper_candidates(&exe).into_iter().find(|p| p.is_file())
}

/// The Linux helper run inside WSL on Windows, as a WSL path. Tauri puts the bundled resource
/// `resources/linux/mpluscode-hook` in the resource dir, which on Windows is the executable's
/// directory. `exists` checks the Windows path; a helper that is not bundled gives `None`.
pub fn wsl_helper_path(exe: &Path, exists: impl Fn(&str) -> bool) -> Option<String> {
    // String based, so the Windows layout is testable on any host.
    let s = exe.to_string_lossy();
    let cut = s.rfind(['\\', '/'])?;
    let win = format!("{}\\resources\\linux\\mpluscode-hook", &s[..cut]);
    if !exists(&win) {
        return None;
    }
    to_wsl(Path::new(&win))
}

/// The hook command for `claude_settings_json` (quoted for the shell), if a helper exists.
pub fn hook_command(platform: Platform) -> Option<String> {
    match platform {
        Platform::Windows => wsl_helper_path(&std::env::current_exe().ok()?, |p| Path::new(p).is_file()).map(|p| sh_quote(&p)),
        Platform::Unix => find_helper().map(|p| sh_quote(&p.to_string_lossy())),
    }
}

/// A random 32-hex-digit token.
pub fn new_token() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("no OS randomness");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A new private directory (mode 0700 on Unix, random name) in `base` for the settings file;
/// removed when the returned guard drops.
pub fn private_dir(base: &Path) -> io::Result<tempfile::TempDir> {
    std::fs::create_dir_all(base)?;
    let mut b = tempfile::Builder::new();
    b.prefix("mpluscode-");
    // Created with this mode (not chmod-ed afterwards): never readable by others.
    #[cfg(unix)]
    b.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
    b.tempdir_in(base)
}

/// Writes the `claude --settings` file into `dir` (created) and returns its path.
/// The file is created anew with mode 0600; an existing symlink (or other non-file) at its
/// path is refused.
pub fn write_settings_file(dir: &Path, hook_command: &str) -> io::Result<PathBuf> {
    use std::io::Write;
    std::fs::create_dir_all(dir)?;
    let path = dir.join("claude-settings.json");
    match std::fs::symlink_metadata(&path) {
        Ok(m) if m.file_type().is_file() => std::fs::remove_file(&path)?,
        Ok(_) => return Err(io::Error::new(io::ErrorKind::AlreadyExists, "settings path is not a regular file")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let json = serde_json::to_string_pretty(&claude_settings_json(hook_command)).map_err(io::Error::other)?;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true); // create_new never follows a symlink
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let mut f = opts.open(&path)?;
    f.write_all(json.as_bytes())?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claude() -> CourseSettings {
        CourseSettings { commit_only_when_asked: false, ..Default::default() }
    }

    #[test]
    fn claude_fresh_and_resume() {
        let f = Path::new("/tmp/m p/claude-settings.json");
        assert_eq!(
            agent_command_on(Platform::Unix, &claude(), Some(f), None),
            "claude --permission-mode auto --settings '/tmp/m p/claude-settings.json'"
        );
        assert_eq!(
            agent_command_on(Platform::Unix, &claude(), Some(f), Some("abc-1")),
            "claude --permission-mode auto --settings '/tmp/m p/claude-settings.json' --resume 'abc-1'"
        );
        // Blank resume id: fresh.
        assert_eq!(
            agent_command_on(Platform::Unix, &claude(), None, Some("  ")),
            "claude --permission-mode auto"
        );
    }

    #[test]
    fn claude_custom_command_and_quoted_id() {
        let s = CourseSettings { agent_command: Some("  claude --model x  ".into()), ..claude() };
        assert_eq!(agent_command_on(Platform::Unix, &s, None, Some("it's")), r"claude --model x --resume 'it'\''s'");
        let blank = CourseSettings { agent_command: Some("   ".into()), ..claude() };
        assert_eq!(agent_command_on(Platform::Unix, &blank, None, None), DEFAULT_CLAUDE_COMMAND);
    }

    #[test]
    fn claude_no_commit_prompt() {
        let s = CourseSettings { commit_only_when_asked: true, ..Default::default() };
        let c = agent_command_on(Platform::Unix, &s, Some(Path::new("/s.json")), Some("id"));
        assert_eq!(
            c,
            format!("claude --permission-mode auto --settings '/s.json' --append-system-prompt '{NO_COMMIT}' --resume 'id'")
        );
    }

    #[test]
    fn generic_has_no_settings_or_resume() {
        let s = CourseSettings { agent: AgentKind::Generic, agent_command: Some("vibe".into()), commit_only_when_asked: true, ..Default::default() };
        assert_eq!(agent_command_on(Platform::Unix, &s, Some(Path::new("/s.json")), Some("id")), "vibe");
        let none = CourseSettings { agent: AgentKind::Generic, ..Default::default() };
        assert_eq!(agent_command_on(Platform::Unix, &none, None, None), "");
    }

    #[test]
    fn windows_settings_path_is_wsl() {
        let c = agent_command_on(Platform::Windows, &claude(), Some(Path::new(r"C:\Users\Jörg Müller\AppData\Local\Temp\m\s.json")), None);
        assert_eq!(c, "claude --permission-mode auto --settings '/mnt/c/Users/Jörg Müller/AppData/Local/Temp/m/s.json'");
    }

    #[test]
    fn launch_unix_and_windows() {
        let (p, a) = launch_program(Platform::Unix, "claude x", Path::new("/c"), None, Some("/bin/zsh"));
        assert_eq!((p.as_str(), a), ("/bin/zsh", vec!["-lc".to_string(), "claude x".to_string()]));
        let (p, _) = launch_program(Platform::Unix, "c", Path::new("/c"), None, None);
        assert_eq!(p, "/bin/sh");
        let (p, _) = launch_program(Platform::Unix, "c", Path::new("/c"), None, Some(""));
        assert_eq!(p, "/bin/sh");
        let (p, a) = launch_program(Platform::Windows, "claude x", Path::new(r"C:\Kurs 1"), Some("Ubuntu"), None);
        assert_eq!(p, "wsl.exe");
        assert_eq!(a, vec!["-d", "Ubuntu", "--cd", "/mnt/c/Kurs 1", "-e", "bash", "-lc", "claude x"]);
    }

    #[test]
    fn launch_windows_in_the_distro_of_a_wsl_folder() {
        let (_, a) = launch_program(Platform::Windows, "claude", Path::new(r"\\wsl$\Debian\home\u\k"), None, None);
        assert_eq!(a, vec!["-d", "Debian", "--cd", "/home/u/k", "-e", "bash", "-lc", "claude"]);
    }

    #[test]
    fn env_unix() {
        let base = vec![("PATH".to_string(), "/usr/bin".to_string()), ("HOME".into(), "/h".into()), ("MPLUSCODE_HOOK_TOKEN".into(), "old".into())];
        let addr: SocketAddr = "127.0.0.1:4567".parse().unwrap();
        let e = agent_env(Platform::Unix, base.clone(), Some((addr, "tok")), Some("/opt/bin:/usr/bin"));
        assert_eq!(e["MPLUSCODE_HOOK_ADDR"], "127.0.0.1:4567");
        assert_eq!(e["MPLUSCODE_HOOK_TOKEN"], "tok");
        assert_eq!(e["PATH"], "/opt/bin:/usr/bin");
        assert_eq!(e["HOME"], "/h");
        assert_eq!(e["TERM"], "xterm-256color");
        assert_eq!(e["COLORTERM"], "truecolor");
        assert!(!e.contains_key("WSLENV"));
        // Without hooks (generic profile) a stale address/token from the app's env is removed.
        let e = agent_env(Platform::Unix, base, None, None);
        assert!(!e.contains_key("MPLUSCODE_HOOK_ADDR") && !e.contains_key("MPLUSCODE_HOOK_TOKEN"));
        assert_eq!(e["PATH"], "/usr/bin");
    }

    #[test]
    fn env_windows_wslenv() {
        let addr: SocketAddr = "127.0.0.1:9".parse().unwrap();
        let e = agent_env(Platform::Windows, vec![], Some((addr, "t")), Some("/ignored"));
        assert_eq!(e["WSLENV"], "MPLUSCODE_HOOK_ADDR/u:MPLUSCODE_HOOK_TOKEN/u");
        assert!(!e.contains_key("PATH"));
        let e = agent_env(Platform::Windows, vec![("WSLENV".into(), "FOO/p".into())], Some((addr, "t")), None);
        assert_eq!(e["WSLENV"], "FOO/p:MPLUSCODE_HOOK_ADDR/u:MPLUSCODE_HOOK_TOKEN/u");
        let e = agent_env(Platform::Windows, vec![("WSLENV".into(), "FOO/p".into())], None, None);
        assert_eq!(e["WSLENV"], "FOO/p");
    }

    #[test]
    fn retry_fresh_rule() {
        let s = Duration::from_secs;
        assert!(should_retry_fresh(true, Duration::from_millis(500), Some(1)));
        assert!(should_retry_fresh(true, s(2), None));
        assert!(!should_retry_fresh(true, s(2), Some(0)));
        assert!(!should_retry_fresh(true, s(3), Some(1)));
        assert!(!should_retry_fresh(false, s(1), Some(1)));
    }

    #[test]
    fn path_output() {
        let m = PATH_MARKER;
        assert_eq!(parse_path_output(&format!("motd\n{m}/a:/b{m}")).as_deref(), Some("/a:/b"));
        assert_eq!(parse_path_output(&format!("{m}{m}")), None);
        assert_eq!(parse_path_output(&format!("{m}/a")), None);
        assert_eq!(parse_path_output("nothing"), None);
    }

    #[test]
    fn helper_paths() {
        let exe = Path::new("/apps/M+Code/bin/mpluscode-app");
        let c = helper_candidates(exe);
        assert_eq!(c[0], Path::new("/apps/M+Code/bin").join(HELPER_NAME));
        if cfg!(debug_assertions) {
            assert_eq!(c.len(), 2);
            assert!(c[1].ends_with(Path::new("target/debug").join(HELPER_NAME)));
        }
        assert_eq!(
            wsl_helper_path(Path::new(r"C:\Program Files\M+Code\mpluscode.exe"), |_| true).as_deref(),
            Some("/mnt/c/Program Files/M+Code/resources/linux/mpluscode-hook")
        );
        assert_eq!(wsl_helper_path(Path::new("/usr/bin/x"), |_| true), None);
    }

    #[test]
    fn wsl_helper_requires_bundled_file() {
        let exe = Path::new(r"C:\Program Files\M+Code\mpluscode.exe");
        let want = r"C:\Program Files\M+Code\resources\linux\mpluscode-hook";
        assert_eq!(
            wsl_helper_path(exe, |p| p == want).as_deref(),
            Some("/mnt/c/Program Files/M+Code/resources/linux/mpluscode-hook")
        );
        // Not bundled: no helper, so the app uses the hooks-unreachable path.
        assert_eq!(wsl_helper_path(exe, |_| false), None);
    }

    #[test]
    fn token_is_random_hex() {
        let (a, b) = (new_token(), new_token());
        assert_eq!(a.len(), 32);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn settings_file_written() {
        let d = tempfile::tempdir().unwrap();
        let p = write_settings_file(&d.path().join("sub"), "'/x/mpluscode-hook'").unwrap();
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(v["hooks"]["Stop"][0]["hooks"][0]["command"], "'/x/mpluscode-hook' Stop");
    }

    #[cfg(unix)]
    #[test]
    fn settings_dir_and_file_private() {
        use std::os::unix::fs::PermissionsExt;
        let base = tempfile::tempdir().unwrap();
        let dir = private_dir(base.path()).unwrap();
        let name = dir.path().file_name().unwrap().to_string_lossy().into_owned();
        assert_ne!(name, format!("mpluscode-{}", std::process::id()));
        assert!(name.starts_with("mpluscode-") && name.len() > "mpluscode-".len() + 4, "{name}");
        assert_eq!(std::fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777, 0o700);
        let f = write_settings_file(dir.path(), "'h'").unwrap();
        assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
        // Written again (next start): still 0600, content replaced.
        let f = write_settings_file(dir.path(), "'h2'").unwrap();
        assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(std::fs::read_to_string(&f).unwrap().contains("'h2' Stop"));
        // A planted symlink is refused and its target left alone.
        let other = base.path().join("victim.json");
        std::fs::write(&other, "keep").unwrap();
        let d2 = private_dir(base.path()).unwrap();
        std::os::unix::fs::symlink(&other, d2.path().join("claude-settings.json")).unwrap();
        assert!(write_settings_file(d2.path(), "'h'").is_err());
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "keep");
        // Removed with its guard.
        let p = dir.path().to_path_buf();
        drop(dir);
        assert!(!p.exists());
    }

    #[cfg(unix)]
    #[test]
    fn user_path_resolves() {
        // The test environment's shell prints some PATH (or nothing on a broken rc): never panics.
        if let Some(p) = user_path() {
            assert!(!p.is_empty() && !p.contains(PATH_MARKER));
        }
    }
}
