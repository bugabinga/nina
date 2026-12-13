//! Relative type scale for Nina's native chrome against the editor font from `'guifont'`.
//!
//! Neovim owns the font: `'guifont'` (with its fallback list), `'guifontwide'` and `'linespace'`
//! set the editor grid, and the chrome derives from that base, so `:set guifont` changes the
//! whole workspace. Chrome roles only scale the base; nothing in Nina picks a family or an
//! absolute size on its own.

use serde::{Deserialize, Serialize};

/// Native chrome text roles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ChromeRole {
    /// Sidebar title band.
    Title,
    /// Tab and buffer labels, including their index prefix.
    Label,
    /// Section headers such as `buffers`, and the path segments that disambiguate a label.
    Header,
    /// Status banner above the editor (refusal, disconnect).
    Status,
    /// Completion popup rows and information panel.
    Popupmenu,
}

/// Size of each chrome role relative to the editor font.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TypeScale {
    /// Sidebar title band.
    pub title: f32,
    /// Tab and buffer labels.
    pub label: f32,
    /// Section headers and disambiguating path segments.
    pub header: f32,
    /// Status banner.
    pub status: f32,
    /// Completion popup.
    pub popupmenu: f32,
}

impl Default for TypeScale {
    fn default() -> Self {
        Self {
            title: 1.0,
            label: 0.92,
            header: 0.8,
            status: 0.85,
            popupmenu: 0.95,
        }
    }
}

/// Smallest chrome text size in logical pixels; a tiny `'guifont'` never shrinks below it.
pub const MIN_CHROME_SIZE_PX: f32 = 8.0;

impl TypeScale {
    /// Scale factor for `role`, before the minimum chrome size applies.
    pub const fn factor(&self, role: ChromeRole) -> f32 {
        match role {
            ChromeRole::Title => self.title,
            ChromeRole::Label => self.label,
            ChromeRole::Header => self.header,
            ChromeRole::Status => self.status,
            ChromeRole::Popupmenu => self.popupmenu,
        }
    }

    /// Size of `role` in logical pixels for an editor font of `base_font_px`.
    pub fn size_px(&self, base_font_px: f32, role: ChromeRole) -> f32 {
        let factor = match role {
            ChromeRole::Title => self.title,
            ChromeRole::Label => self.label,
            ChromeRole::Header => self.header,
            ChromeRole::Status => self.status,
            ChromeRole::Popupmenu => self.popupmenu,
        };
        (base_font_px * factor).max(MIN_CHROME_SIZE_PX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_scale_steps_down_from_the_editor_font() {
        let scale = TypeScale::default();
        let base = 15.0;
        assert!((scale.size_px(base, ChromeRole::Title) - 15.0).abs() < 1e-6);
        assert!((scale.size_px(base, ChromeRole::Label) - 13.8).abs() < 1e-6);
        assert!((scale.size_px(base, ChromeRole::Header) - 12.0).abs() < 1e-6);
        assert!((scale.size_px(base, ChromeRole::Status) - 12.75).abs() < 1e-6);
        assert!((scale.size_px(base, ChromeRole::Popupmenu) - 14.25).abs() < 1e-6);
    }

    #[test]
    fn every_role_scales_with_the_editor_font_but_never_below_the_minimum() {
        let scale = TypeScale::default();
        assert!((scale.size_px(30.0, ChromeRole::Label) - 27.6).abs() < 1e-6);
        assert_eq!(scale.size_px(6.0, ChromeRole::Header), MIN_CHROME_SIZE_PX);
        assert_eq!(scale.size_px(0.0, ChromeRole::Title), MIN_CHROME_SIZE_PX);
    }
}
