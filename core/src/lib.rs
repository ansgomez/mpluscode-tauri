//! Pure logic for M+Code (no UI, no process spawning).

pub mod build;
pub mod discovery;
pub mod navigation;
pub mod pdf_projects;
pub mod settings;
pub mod shell;
pub mod slides;
pub mod staleness;
pub mod wsl;

pub use discovery::{course_root, find_decks, open_course, Course, CourseKind, Deck, OpenError};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub use navigation::{html_fragment, most_visible_page, page_index_for_slide, slide_for_page_index, slide_from_fragment};
pub use slides::{changed_slides, parse_slides, Slide};
pub use staleness::{stale_kinds, BuildKind};
pub use build::{build_command, wrap_command, Env, Platform};
pub use settings::{AgentKind, CourseSettings, SettingsStore, DEFAULT_CLAUDE_COMMAND};
pub use shell::sh_quote;
pub use wsl::{from_wsl, is_wsl_unc, to_wsl};
