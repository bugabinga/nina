//! GPUI 0.3 desktop renderer consuming [`nina_core::presentation::scene::PresentationScene`]
//! and driving a live [`nina::session::LiveSession`].
//!
//! All cell placement uses protocol coordinates (`col * cell_width`, `row * line_height`) so
//! fallback glyphs (CJK wide characters, emoji, Nerd Font icons) never shift subsequent cells
//! or hit-test targets.

mod accessibility;
pub mod cell_painter;
pub mod failure;
mod feedback;
pub mod inspector;
pub mod nugu;
pub mod workspace_view;

#[cfg(test)]
#[path = "../../../tests/support/nvim.rs"]
mod test_nvim;
