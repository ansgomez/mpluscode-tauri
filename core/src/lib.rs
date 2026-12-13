//! Pure logic for M+Code (no UI, no process spawning).

pub mod build;
pub mod context;
pub mod discovery;
pub mod hooks;
pub mod navigation;
pub mod pdf_projects;
pub mod scan;
pub mod settings;
pub mod shell;
pub mod slides;
pub mod staleness;
pub mod wsl;

pub use discovery::{course_root, find_decks, open_course, Course, CourseKind, Deck, OpenError};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub use navigation::{html_fragment, most_visible_page, page_index_for_slide, slide_for_page_index, slide_from_fragment};
pub use slides::{changed_slides, parse_slides, Slide};
pub use staleness::{output_stale, stale_kinds, BuildKind};
pub use build::{build_command, wrap_command, wsl_build_command, Argv, Env, Platform, WSL_GROUP_SCRIPT, WSL_KILL_SCRIPT};
pub use settings::{AgentKind, CourseSettings, SettingsStore, DEFAULT_CLAUDE_COMMAND};
pub use shell::sh_quote;
pub use wsl::{distro_of, effective_distro, from_wsl, is_wsl_unc, to_wsl};
pub use context::{context_line, style_guide, TurnContext, NO_COMMIT};
pub use hooks::{claude_settings_json, encode_request, parse_hook, HookEvent, HookRequest, HookResponse, MAX_PAYLOAD, MAX_TOKEN_LINE};
pub use scan::{changed_files, first_changed_slide, scan_tree, TreeState};
