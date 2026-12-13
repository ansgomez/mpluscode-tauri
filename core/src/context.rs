//! The per-prompt context line sent to the agent, and style guide discovery.

use crate::discovery::{Course, CourseKind, Deck};
use crate::slides::Slide;
use std::path::{Component, Path};

/// Added to the context line when "Commit only when I ask" is on.
pub const NO_COMMIT: &str = "Do not commit or push unless the user asks for it in this prompt.";
const SLIDE_NUMBERING: &str = "(as numbered in the deck file, front matter excluded)";
const SIDECAR: &str = ".mpluscode.json";

#[derive(Debug, Clone, Default)]
pub struct TurnContext {
    pub deck: Option<Deck>,
    pub slide: Option<Slide>,
    pub commit_only_when_asked: bool,
    /// Output of `style_guide`, computed by the caller.
    pub style_guide: Option<String>,
}

pub fn context_line(c: &TurnContext, course: &Course, path_for_agent: &dyn Fn(&Path) -> String) -> String {
    if course.kind == CourseKind::Pdf {
        let tail = if c.commit_only_when_asked { format!(" {NO_COMMIT}") } else { String::new() };
        return match &c.deck {
            None => format!("M+Code: no PDF is open.{tail}"),
            Some(d) => format!(
                "M+Code: the open PDF is {} (application \"{}\").{tail}",
                path_for_agent(&d.pdf()),
                d.group
            ),
        };
    }
    let mut scope = "Scope: this deck only.".to_string();
    if let Some(style) = &c.style_guide {
        scope.push_str(&format!(" {style}."));
    }
    if c.commit_only_when_asked {
        scope.push(' ');
        scope.push_str(NO_COMMIT);
    }
    let Some(deck) = &c.deck else {
        return format!("M+Code: no deck is open. {scope}");
    };
    let file = match &deck.markdown {
        Some(m) => path_for_agent(m),
        None => path_for_agent(&deck.pdf()),
    };
    let mut lines = vec![format!("M+Code: the open deck is \"{}\", file {file}.", deck.name)];
    if let Some(s) = &c.slide {
        let title = if s.title.is_empty() { String::new() } else { format!(" \"{}\"", s.title) };
        lines.push(format!("Selected slide: {}{title} {SLIDE_NUMBERING}.", s.number));
    }
    lines.push(scope);
    lines.join("\n")
}

/// Style guide and syntax files that apply, described as e.g.
/// "Style guide: toolkit/STYLE.md, syntax: toolkit/SYNTAX.md"; `None` without any.
pub fn style_guide(root: &Path, deck_folder: Option<&Path>) -> Option<String> {
    describe(&locate(root, deck_folder))
}

fn rel_to(path: &Path, root: &Path) -> Option<String> {
    let r = path.strip_prefix(root).ok()?;
    let parts: Vec<String> = r.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    if parts.is_empty() { None } else { Some(parts.join("/")) }
}

fn locate(root: &Path, deck_folder: Option<&Path>) -> Vec<String> {
    let has = |rel: &str| root.join(rel).is_file();
    let mut out: Vec<String> = Vec::new();
    if has("toolkit/STYLE.md") { out.push("toolkit/STYLE.md".into()); }
    if has("toolkit/SYNTAX.md") { out.push("toolkit/SYNTAX.md".into()); }
    if out.is_empty() && has("STYLE.md") { out.push("STYLE.md".into()); }
    let Some(folder) = deck_folder else { return out };
    let mut add = |file: std::path::PathBuf, out: &mut Vec<String>| {
        if let Some(rel) = rel_to(&file, root) {
            if !out.contains(&rel) && file.is_file() { out.push(rel); }
        }
    };
    for name in ["STYLE.md", "SYNTAX.md"] {
        add(folder.join(name), &mut out);
    }
    if let Ok(data) = std::fs::read(folder.join(SIDECAR)) {
        if let Ok(guides) = serde_json::from_slice::<std::collections::HashMap<String, String>>(&data) {
            for key in ["styleGuide", "syntax"] {
                let Some(name) = guides.get(key) else { continue };
                let p = Path::new(name);
                if p.is_absolute() || p.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir | Component::RootDir | Component::Prefix(_))) {
                    continue;
                }
                add(folder.join(name), &mut out);
            }
        }
    }
    out
}

fn describe(paths: &[String]) -> Option<String> {
    if paths.is_empty() { return None; }
    let styles: Vec<&str> = paths.iter().filter(|p| !p.ends_with("SYNTAX.md")).map(String::as_str).collect();
    let syntax: Vec<&str> = paths.iter().filter(|p| p.ends_with("SYNTAX.md")).map(String::as_str).collect();
    let mut parts: Vec<String> = Vec::new();
    if !styles.is_empty() { parts.push(format!("Style guide: {}", styles.join(", "))); }
    if !syntax.is_empty() {
        parts.push(format!("{}{}", if parts.is_empty() { "Syntax: " } else { "syntax: " }, syntax.join(", ")));
    }
    Some(parts.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn deck(root: &Path) -> Deck {
        Deck {
            name: "intro".into(),
            folder: root.join("v/a"),
            group: "v".into(),
            markdown: Some(root.join("v/a/intro.md")),
            pdf_file: None,
        }
    }
    fn course(root: &Path, kind: CourseKind, decks: Vec<Deck>) -> Course {
        Course { root: root.to_path_buf(), decks, kind }
    }
    fn rel(root: &'static Path) -> impl Fn(&Path) -> String {
        move |p: &Path| p.strip_prefix(root).unwrap().to_string_lossy().into_owned()
    }

    #[test]
    fn deck_and_slide() {
        let root = Path::new("/r");
        let c = course(root, CourseKind::Marp, vec![deck(root)]);
        let t = TurnContext {
            deck: Some(deck(root)),
            slide: Some(Slide { number: 2, title: "Hello".into(), text: String::new() }),
            ..Default::default()
        };
        assert_eq!(
            context_line(&t, &c, &rel(Path::new("/r"))),
            "M+Code: the open deck is \"intro\", file v/a/intro.md.\nSelected slide: 2 \"Hello\" (as numbered in the deck file, front matter excluded).\nScope: this deck only."
        );
    }

    #[test]
    fn slide_without_title_and_commit_and_style() {
        let root = Path::new("/r");
        let c = course(root, CourseKind::Marp, vec![deck(root)]);
        let t = TurnContext {
            deck: Some(deck(root)),
            slide: Some(Slide { number: 1, title: String::new(), text: String::new() }),
            commit_only_when_asked: true,
            style_guide: Some("Style guide: toolkit/STYLE.md".into()),
        };
        let line = context_line(&t, &c, &rel(Path::new("/r")));
        assert!(line.contains("Selected slide: 1 (as numbered"));
        assert!(line.ends_with("Scope: this deck only. Style guide: toolkit/STYLE.md. Do not commit or push unless the user asks for it in this prompt."));
    }

    #[test]
    fn no_deck() {
        let root = Path::new("/r");
        let c = course(root, CourseKind::Marp, vec![]);
        let f = |p: &Path| p.to_string_lossy().into_owned();
        assert_eq!(context_line(&TurnContext::default(), &c, &f), "M+Code: no deck is open. Scope: this deck only.");
        let t = TurnContext { commit_only_when_asked: true, ..Default::default() };
        assert_eq!(
            context_line(&t, &c, &f),
            "M+Code: no deck is open. Scope: this deck only. Do not commit or push unless the user asks for it in this prompt."
        );
    }

    #[test]
    fn pdf_project() {
        let root = Path::new("/r");
        let d = Deck {
            name: "K".into(),
            folder: root.join("apps/kit/out"),
            group: "kit".into(),
            markdown: None,
            pdf_file: Some(root.join("apps/kit/out/K.pdf")),
        };
        let c = course(root, CourseKind::Pdf, vec![d.clone()]);
        let f = rel(Path::new("/r"));
        let t = TurnContext { deck: Some(d), ..Default::default() };
        assert_eq!(context_line(&t, &c, &f), "M+Code: the open PDF is apps/kit/out/K.pdf (application \"kit\").");
        let t2 = TurnContext { commit_only_when_asked: true, deck: t.deck.clone(), ..Default::default() };
        assert_eq!(
            context_line(&t2, &c, &f),
            format!("M+Code: the open PDF is apps/kit/out/K.pdf (application \"kit\"). {NO_COMMIT}")
        );
        assert_eq!(context_line(&TurnContext::default(), &c, &f), "M+Code: no PDF is open.");
    }

    #[test]
    fn style_guide_discovery() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        assert_eq!(style_guide(root, None), None);
        std::fs::write(root.join("STYLE.md"), "").unwrap();
        assert_eq!(style_guide(root, None).as_deref(), Some("Style guide: STYLE.md"));
        std::fs::create_dir_all(root.join("toolkit")).unwrap();
        std::fs::write(root.join("toolkit/STYLE.md"), "").unwrap();
        std::fs::write(root.join("toolkit/SYNTAX.md"), "").unwrap();
        assert_eq!(
            style_guide(root, None).as_deref(),
            Some("Style guide: toolkit/STYLE.md, syntax: toolkit/SYNTAX.md")
        );
        let folder: PathBuf = root.join("v/a");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("SYNTAX.md"), "").unwrap();
        std::fs::write(folder.join(".mpluscode.json"), r#"{"styleGuide":"../x.md","syntax":"/abs"}"#).unwrap();
        assert_eq!(
            style_guide(root, Some(&folder)).as_deref(),
            Some("Style guide: toolkit/STYLE.md, syntax: toolkit/SYNTAX.md, v/a/SYNTAX.md")
        );
    }
}
