//! Pure logic for M+Code (no UI, no process spawning).

pub mod discovery;
pub mod navigation;
pub mod pdf_projects;
pub mod slides;
pub mod staleness;

pub use discovery::{course_root, find_decks, open_course, Course, CourseKind, Deck, OpenError};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub use navigation::{html_fragment, most_visible_page, page_index_for_slide, slide_for_page_index, slide_from_fragment};
pub use slides::{changed_slides, parse_slides, Slide};
pub use staleness::{stale_kinds, BuildKind};
