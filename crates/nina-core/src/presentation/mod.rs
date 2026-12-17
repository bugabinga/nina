//! Deterministic, renderer-independent presentation model for Nina (`NINA-SPEC-RUIBTQWT`).
//!
//! All sidebar layout, path disambiguation, WCAG contrast enforcement, command/ui2 role
//! geometry, popupmenu/float placement, motion/feedback policy, and redraw load-shedding
//! live here so headless tests, replay, and native GPU renderers (such as GPUI) execute
//! identical layout and hit-testing rules.

pub mod blend;
pub mod feedback;
pub(crate) mod interline;
mod motion;
pub mod scene;
pub mod scroll;
pub mod sidebar;
pub mod typography;

pub use typography::{ChromeRole, TypeScale};
