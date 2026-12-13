//! Persistent settings: recent folders and per-course settings.

use crate::CourseKind;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

pub const DEFAULT_CLAUDE_COMMAND: &str = "claude --permission-mode auto";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentKind {
    #[default]
    Claude,
    Generic,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CourseSettings {
    pub kind: Option<CourseKind>,
    pub agent: AgentKind,
    pub agent_command: Option<String>,
    pub build_html: Option<String>,
    pub build_pdf: Option<String>,
    pub commit_only_when_asked: bool,
    pub root_override: Option<PathBuf>,
    pub wsl_distro: Option<String>,
    /// The agent's resume id for this course.
    pub session_id: Option<String>,
}

impl Default for CourseSettings {
    fn default() -> Self {
        Self {
            kind: None,
            agent: AgentKind::Claude,
            agent_command: None,
            build_html: None,
            build_pdf: None,
            commit_only_when_asked: true,
            root_override: None,
            wsl_distro: None,
            session_id: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SettingsStore {
    pub recent: Vec<PathBuf>,
    pub courses: BTreeMap<String, CourseSettings>,
}

impl SettingsStore {
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    /// Atomic: write a temp file in the same directory, then rename over the target. A target
    /// that does not parse (it was read as empty) is first copied to `<name>.bak`.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
        std::fs::create_dir_all(dir)?;
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if let Ok(old) = std::fs::read(path) {
            if serde_json::from_slice::<SettingsStore>(&old).is_err() {
                std::fs::write(dir.join(format!("{name}.bak")), &old)?;
            }
        }
        let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
        let json = serde_json::to_string_pretty(self).map_err(io::Error::other)?;
        let res = std::fs::write(&tmp, json).and_then(|_| std::fs::rename(&tmp, path));
        if res.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        res
    }

    fn key(root: &Path) -> String {
        root.to_string_lossy().into_owned()
    }

    pub fn course(&self, root: &Path) -> CourseSettings {
        self.courses.get(&Self::key(root)).cloned().unwrap_or_default()
    }

    pub fn set_course(&mut self, root: &Path, s: CourseSettings) {
        self.courses.insert(Self::key(root), s);
    }

    pub fn add_recent(&mut self, p: &Path) {
        self.recent.retain(|r| r != p);
        self.recent.insert(0, p.to_path_buf());
        self.recent.truncate(10);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults() {
        let s = CourseSettings::default();
        assert!(s.commit_only_when_asked);
        assert_eq!(s.agent, AgentKind::Claude);
        assert!(s.kind.is_none() && s.session_id.is_none());
    }

    #[test]
    fn roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sub").join("settings.json");
        let mut st = SettingsStore::default();
        st.add_recent(Path::new("/a/b"));
        st.set_course(
            Path::new("/a/b"),
            CourseSettings {
                kind: Some(CourseKind::Pdf),
                agent: AgentKind::Generic,
                agent_command: Some("foo".into()),
                build_html: Some("h".into()),
                build_pdf: None,
                commit_only_when_asked: false,
                root_override: Some(PathBuf::from("/r")),
                wsl_distro: Some("Ubuntu".into()),
                session_id: Some("abc".into()),
            },
        );
        st.save(&file).unwrap();
        let back = SettingsStore::load(&file);
        assert_eq!(back, st);
        assert_eq!(back.course(Path::new("/a/b")).session_id.as_deref(), Some("abc"));
        // no temp files left behind
        let n = std::fs::read_dir(file.parent().unwrap()).unwrap().count();
        assert_eq!(n, 1);
    }

    #[test]
    fn missing_fields_decode() {
        let st: SettingsStore = serde_json::from_str(r#"{"courses":{"/x":{"agent_command":"c"}}}"#).unwrap();
        let c = st.course(Path::new("/x"));
        assert_eq!(c.agent_command.as_deref(), Some("c"));
        assert!(c.commit_only_when_asked);
        assert!(st.recent.is_empty());
        let empty: SettingsStore = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, SettingsStore::default());
    }

    #[test]
    fn missing_and_corrupt_give_default() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(SettingsStore::load(&dir.path().join("nope.json")), SettingsStore::default());
        let bad = dir.path().join("bad.json");
        std::fs::write(&bad, "{ not json").unwrap();
        assert_eq!(SettingsStore::load(&bad), SettingsStore::default());
    }

    #[test]
    fn corrupt_file_is_backed_up_before_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let bak = dir.path().join("settings.json.bak");
        std::fs::write(&file, "{ not json").unwrap();
        let mut st = SettingsStore::load(&file);
        st.add_recent(Path::new("/a"));
        st.save(&file).unwrap();
        assert_eq!(std::fs::read_to_string(&bak).unwrap(), "{ not json");
        assert_eq!(SettingsStore::load(&file), st);
        // A valid file is overwritten without a new backup.
        std::fs::remove_file(&bak).unwrap();
        st.add_recent(Path::new("/b"));
        st.save(&file).unwrap();
        assert!(!bak.exists());
    }

    #[test]
    fn unknown_course_is_default() {
        assert_eq!(SettingsStore::default().course(Path::new("/zz")), CourseSettings::default());
    }

    #[test]
    fn recent_front_dedup_max10() {
        let mut st = SettingsStore::default();
        for i in 0..12 {
            st.add_recent(Path::new(&format!("/p/{i}")));
        }
        assert_eq!(st.recent.len(), 10);
        assert_eq!(st.recent[0], PathBuf::from("/p/11"));
        st.add_recent(Path::new("/p/5"));
        assert_eq!(st.recent.len(), 10);
        assert_eq!(st.recent[0], PathBuf::from("/p/5"));
        assert_eq!(st.recent.iter().filter(|p| **p == PathBuf::from("/p/5")).count(), 1);
    }
}
