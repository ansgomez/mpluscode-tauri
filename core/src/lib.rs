//! Pure logic for M+Code (no UI, no process spawning).

pub mod discovery;
pub mod pdf_projects;

pub use discovery::{course_root, find_decks, open_course, Course, CourseKind, Deck, OpenError};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
