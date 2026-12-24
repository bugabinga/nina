//! Parsing of Neovim's `'guifont'` and `'linespace'` UI options into effective cell-font settings.
//!
//! Neovim reports both via `option_set` (`runtime/doc/options.txt`, `'guifont'`):
//! a comma-separated candidate list where the first loadable font sets cell metrics.
//! Entries may carry `:hXX` (height in points), `:b`, `:i`; `_` replaces spaces.
//! Nina resolves one [`EffectiveFont`] per change and keeps grid geometry authoritative
//! (`col × cell_width`, `row × line_height`) so fallback fonts never shift cells.

use serde::{Deserialize, Serialize};

/// Built-in fallback family when `'guifont'` is empty or names no usable font.
pub const DEFAULT_FONT_FAMILY: &str = "Nugu Code";

/// Default family for native labels, not Neovim grid cells.
pub const UI_FONT_FAMILY: &str = "Nugu Sans Condensed";

/// Built-in font size in logical pixels when `'guifont'` carries no `:h` height.
pub const DEFAULT_FONT_SIZE_PX: f32 = 15.0;

/// Base grid face selected by the host from the available font candidates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridFace {
    /// Use the bold face even for unhighlighted cells.
    pub bold: bool,
    /// Use the italic face even for unhighlighted cells.
    pub italic: bool,
}

impl GridFace {
    /// Highlight emphasis adds to, rather than replaces, the selected face.
    #[must_use]
    pub fn highlighted(self, attr: Option<&crate::protocol::HlAttr>) -> Self {
        Self {
            bold: self.bold || attr.is_some_and(|a| a.bold),
            italic: self.italic || attr.is_some_and(|a| a.italic),
        }
    }
}

/// One parsed `'guifont'` candidate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GuifontCandidate {
    /// Font family name with underscores already turned back into spaces.
    pub family: String,
    /// Requested height in points (`:hXX`), if any.
    pub height_pt: Option<f32>,
    /// Bold modifier (`:b`).
    pub bold: bool,
    /// Italic modifier (`:i`).
    pub italic: bool,
}

/// Effective text settings derived from Neovim's `option_set` payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EffectiveFont {
    /// First parsed family, or the host-selected family after applying [`Self::with_candidate`].
    pub family: String,
    /// Font size in logical pixels derived from `height_pt` at the window scale.
    pub size_px: f32,
    /// Extra vertical cell padding in pixels (`'linespace'`).
    pub linespace_px: f32,
    /// Bold modifier from `'guifont'`.
    pub bold: bool,
    /// Italic modifier from `'guifont'`.
    pub italic: bool,
    /// `true` when every value is a Nina built-in default rather than reported by Neovim.
    pub from_defaults: bool,
    /// Window scale this font was resolved for (`1.0` = logical pixels), kept so a fallback
    /// candidate can be swapped in with the same scale.
    #[serde(default = "unity_scale")]
    pub scale: f32,
    /// Every `'guifont'` candidate in the user's order, each with its own height and style.
    /// `family`/`size_px` describe the first one; a host that can probe installed fonts picks
    /// the first available with [`pick_available_candidate`] and applies it with
    /// [`EffectiveFont::with_candidate`], so a later candidate's `:h` governs the size too.
    #[serde(default)]
    pub candidates: Vec<GuifontCandidate>,
}

fn unity_scale() -> f32 {
    1.0
}

impl EffectiveFont {
    /// Nina's built-in default font at `scale`.
    pub fn default_with_scale(scale: f32) -> Self {
        Self {
            family: DEFAULT_FONT_FAMILY.to_string(),
            size_px: DEFAULT_FONT_SIZE_PX * scale,
            linespace_px: 0.0,
            bold: false,
            italic: false,
            from_defaults: true,
            scale,
            candidates: Vec::new(),
        }
    }

    /// Apply an independent `'linespace'` update at this font's scale.
    /// Missing and negative values clear the extra padding.
    pub fn set_linespace(&mut self, linespace: Option<i64>) {
        #[expect(
            clippy::cast_precision_loss,
            reason = "pixel padding uses f32 coordinates"
        )]
        let padding = linespace.unwrap_or_default().max(0) as f32;
        self.linespace_px = padding * self.scale;
    }

    /// The same settings applied to one of `self.candidates`: its family, its `:h` height (or
    /// the default size at `self.scale` when it has none), its `:b`/`:i`, and the same
    /// `'linespace'`. The candidate list is kept, so the result can be re-resolved later.
    #[must_use]
    pub fn with_candidate(&self, candidate: &GuifontCandidate) -> Self {
        Self {
            family: candidate.family.clone(),
            size_px: candidate
                .height_pt
                .map_or(DEFAULT_FONT_SIZE_PX * self.scale, |pt| {
                    pt * 4.0 / 3.0 * self.scale
                }),
            linespace_px: self.linespace_px,
            bold: candidate.bold,
            italic: candidate.italic,
            from_defaults: false,
            scale: self.scale,
            candidates: self.candidates.clone(),
        }
    }
}

/// Picks the first `'guifont'` candidate the host reports as loadable. Returns `None` when
/// none is, so the caller falls back to its own default instead of handing the grid to an
/// arbitrary platform fallback.
///
/// # Examples
/// ```
/// use nina_core::font::{pick_available_candidate, resolve_effective_font};
///
/// let list = resolve_effective_font(Some("Source Code Pro,DejaVu Sans Mono:h9"), None, 1000);
/// let installed = ["DejaVu Sans Mono".to_string()];
/// let picked = pick_available_candidate(&list.candidates, |name| {
///     installed.iter().any(|f| f == name)
/// })
/// .expect("DejaVu is installed");
/// let effective = list.with_candidate(picked);
/// assert_eq!(effective.family, "DejaVu Sans Mono");
/// assert!((effective.size_px - 12.0).abs() < 1e-3, "the selected candidate's height applies");
/// ```
pub fn pick_available_candidate(
    candidates: &[GuifontCandidate],
    is_available: impl Fn(&str) -> bool,
) -> Option<&GuifontCandidate> {
    candidates
        .iter()
        .find(|candidate| is_available(&candidate.family))
}

/// Parses a `'guifont'` option string into ordered candidates.
///
/// Follows `options.txt`: comma-separated (`\,` for a literal comma), `_` means space,
/// `:` separates modifiers, `hXX` is a floating-point height in points. Unknown modifiers
/// and non-positive heights are ignored rather than rejected; entries without a family
/// name are dropped.
///
/// # Examples
/// ```
/// use nina_core::font::parse_guifont;
///
/// let c = parse_guifont("Andale_Mono:h7.5:w4.5:b, monospace:h12");
/// assert_eq!(c[0].family, "Andale Mono");
/// assert_eq!(c[0].height_pt, Some(7.5));
/// assert!(c[0].bold);
/// assert_eq!(c[1].family, "monospace");
/// ```
pub fn parse_guifont(raw: &str) -> Vec<GuifontCandidate> {
    let mut entries = vec![String::new()];
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == ',' {
            entries.push(String::new());
        } else {
            let ch = if ch == '\\' && matches!(chars.peek(), Some(',' | '\\')) {
                chars.next().unwrap_or(ch)
            } else {
                ch
            };
            if let Some(entry) = entries.last_mut() {
                entry.push(ch);
            }
        }
    }
    entries
        .iter()
        .map(|entry| entry.trim())
        .filter(|s| !s.is_empty())
        .filter_map(|entry| {
            let mut parts = entry.split(':');
            let family = parts.next()?.replace('_', " ").trim().to_string();
            if family.is_empty() {
                return None;
            }
            let mut height_pt = None;
            let mut bold = false;
            let mut italic = false;
            for modifier in parts {
                let mut chars = modifier.chars();
                let Some(key) = chars.next() else { continue };
                let value = chars.as_str().trim();
                match key {
                    'h' => {
                        if let Ok(h) = value.parse::<f32>()
                            && h.is_finite()
                            && h > 0.0
                        {
                            height_pt = Some(h);
                        }
                    }
                    'b' => bold = true,
                    'i' => italic = true,
                    _ => {}
                }
            }
            Some(GuifontCandidate {
                family,
                height_pt,
                bold,
                italic,
            })
        })
        .collect()
}

/// Resolves the effective font from Neovim's raw `'guifont'` and `'linespace'` values.
///
/// `scale_factor_milli` is the window scale (`1000` = 1.0×). Height in points converts at
/// the CSS reference of 96 dpi / 72 pt: `px = pt × 4/3 × scale`. Negative `'linespace'`
/// is clamped to `0`. An empty or unparseable `'guifont'` yields built-in defaults with
/// `from_defaults = true`.
///
/// The result is in device pixels only when the caller scales; a logical-pixel UI such as GPUI,
/// whose `Pixels` apply the display scale themselves, passes `1000`.
#[expect(
    clippy::cast_precision_loss,
    reason = "scale and linespace are small values expressed in f32 layout coordinates"
)]
pub fn resolve_effective_font(
    guifont: Option<&str>,
    linespace: Option<i64>,
    scale_factor_milli: u32,
) -> EffectiveFont {
    let scale = scale_factor_milli as f32 / 1000.0;
    let mut effective = EffectiveFont::default_with_scale(scale);
    effective.set_linespace(linespace);
    effective.candidates = guifont.map(parse_guifont).unwrap_or_default();
    if let Some(first) = effective.candidates.first().cloned() {
        effective = effective.with_candidate(&first);
    }
    effective
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_guifont_candidates_modifiers_and_underscores() {
        let c = parse_guifont(
            "Andale_Mono:h7.5:w4.5:b, monospace:h12:i, :h10, bad:h0, cDEFAULT:h9:cRUSSIAN",
        );
        assert_eq!(c.len(), 4, "empty family must be dropped");
        assert_eq!(c[0].family, "Andale Mono");
        assert_eq!(c[0].height_pt, Some(7.5));
        assert!(c[0].bold);
        assert!(!c[0].italic);
        assert_eq!(c[1].family, "monospace");
        assert_eq!(c[1].height_pt, Some(12.0));
        assert!(c[1].italic);
        assert_eq!(c[2].family, "bad");
        assert_eq!(c[2].height_pt, None, "h0 is ignored, not an error");
        assert_eq!(c[3].family, "cDEFAULT");
        assert_eq!(c[3].height_pt, Some(9.0));
        assert_eq!(parse_guifont(""), Vec::new());
    }

    #[test]
    fn literal_comma_in_guifont_family_is_not_a_separator() {
        let fonts = parse_guifont(r"Name\, with comma:h12, fallback:i");
        assert_eq!(fonts.len(), 2);
        assert_eq!(fonts[0].family, "Name, with comma");
        assert_eq!(fonts[0].height_pt, Some(12.0));
        assert_eq!(fonts[1].family, "fallback");
    }

    #[test]
    fn resolves_effective_font_from_nvim_or_defaults_with_linespace_and_scale() {
        let f = resolve_effective_font(Some("JetBrains_Mono:h14:b"), Some(4), 2000);
        assert_eq!(f.family, "JetBrains Mono");
        assert!(
            (f.size_px - 14.0 * 4.0 / 3.0 * 2.0).abs() < 1e-3,
            "{}",
            f.size_px
        );
        assert_eq!(f.linespace_px, 8.0);
        assert!(f.bold);
        assert!(!f.from_defaults);

        let d = resolve_effective_font(Some(""), None, 1000);
        assert!(d.from_defaults);
        assert_eq!(d.family, DEFAULT_FONT_FAMILY);
        assert_eq!(d.size_px, DEFAULT_FONT_SIZE_PX);
        assert_eq!(d.linespace_px, 0.0);

        let neg = resolve_effective_font(None, Some(-2), 1000);
        assert_eq!(neg.linespace_px, 0.0, "negative linespace is clamped to 0");

        // Every candidate survives with its own height, so a host can skip families that are
        // not installed and still honour the selected candidate's size.
        let list = resolve_effective_font(Some("Source Code Pro,DejaVu Sans Mono:h9"), None, 1000);
        assert_eq!(list.family, "Source Code Pro");
        assert_eq!(list.candidates.len(), 2);
        assert_eq!(list.candidates[1].family, "DejaVu Sans Mono");
        assert_eq!(list.candidates[1].height_pt, Some(9.0));
        let picked = pick_available_candidate(&list.candidates, |name| {
            name.eq_ignore_ascii_case("dejavu sans mono")
        })
        .expect("second candidate is installed");
        let selected = list.with_candidate(picked);
        assert_eq!(selected.family, "DejaVu Sans Mono");
        assert!(
            (selected.size_px - 12.0).abs() < 1e-3,
            "the selected candidate's height governs the size: {}",
            selected.size_px
        );
        assert!(!selected.from_defaults);
        assert_eq!(
            pick_available_candidate(&list.candidates, |_| false),
            None,
            "nothing installed means the host must use its own default"
        );
    }
}
