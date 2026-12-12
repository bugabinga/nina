//! Parsing of Neovim's `'guifont'` and `'linespace'` UI options into effective cell-font settings.
//!
//! Neovim reports both via `option_set` (`runtime/doc/options.txt`, `'guifont'`):
//! a comma-separated candidate list where the first loadable font wins, each entry
//! optionally carrying `:hXX` (height in points), `:b`, `:i` modifiers; `_` replaces spaces.
//! Nina resolves one [`EffectiveFont`] per change and keeps grid geometry authoritative
//! (`col × cell_width`, `row × line_height`) so fallback fonts never shift cells.

use serde::{Deserialize, Serialize};

/// Built-in fallback family when `'guifont'` is empty or names no usable font.
pub const DEFAULT_FONT_FAMILY: &str = "JetBrains Mono";

/// Built-in font size in logical pixels when `'guifont'` carries no `:h` height.
pub const DEFAULT_FONT_SIZE_PX: f32 = 15.0;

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
    /// First font family. Nina cannot probe loadability, so it takes the first candidate
    /// and relies on the platform fallback chain for the rest.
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
    /// Every `'guifont'` family in the user's order. `family` is the first one; a host that can
    /// probe installed fonts picks the first available candidate with [`pick_available_family`].
    #[serde(default)]
    pub candidates: Vec<String>,
}

/// Picks the first `'guifont'` candidate the host reports as loadable. Returns `None` when
/// none is, so the caller falls back to its own default instead of handing the grid to an
/// arbitrary platform fallback.
///
/// # Examples
/// ```
/// use nina_core::font::pick_available_family;
///
/// let installed = ["DejaVu Sans Mono".to_string()];
/// let picked = pick_available_family(&["Source Code Pro", "DejaVu Sans Mono"], |name| {
///     installed.iter().any(|f| f == name)
/// });
/// assert_eq!(picked, Some("DejaVu Sans Mono"));
/// ```
pub fn pick_available_family<'a>(
    candidates: &[&'a str],
    is_available: impl Fn(&str) -> bool,
) -> Option<&'a str> {
    candidates
        .iter()
        .copied()
        .find(|family| is_available(family))
}

/// Parses a `'guifont'` option string into ordered candidates.
///
/// Follows `options.txt`: comma-separated, spaces after commas ignored, `_` means space,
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
    raw.split(',')
        .map(str::trim)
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
    let parsed = guifont.map(parse_guifont).unwrap_or_default();
    let candidates: Vec<String> = parsed.iter().map(|c| c.family.clone()).collect();
    let first = parsed.into_iter().next();
    let linespace_px = linespace
        .filter(|l| *l >= 0)
        .map_or(0.0, |l| l as f32 * scale);

    match first {
        Some(candidate) => EffectiveFont {
            family: candidate.family,
            size_px: candidate
                .height_pt
                .map_or(DEFAULT_FONT_SIZE_PX * scale, |pt| pt * 4.0 / 3.0 * scale),
            linespace_px,
            bold: candidate.bold,
            italic: candidate.italic,
            from_defaults: false,
            candidates,
        },
        None => EffectiveFont {
            family: DEFAULT_FONT_FAMILY.to_string(),
            size_px: DEFAULT_FONT_SIZE_PX * scale,
            linespace_px,
            bold: false,
            italic: false,
            from_defaults: true,
            candidates,
        },
    }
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

        // Every candidate survives in order, so a host can skip families that are not installed.
        let list = resolve_effective_font(Some("Source Code Pro,DejaVu Sans Mono:h9"), None, 1000);
        assert_eq!(list.family, "Source Code Pro");
        assert_eq!(list.candidates, ["Source Code Pro", "DejaVu Sans Mono"]);
        let picked = pick_available_family(
            &list
                .candidates
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            |name| name.eq_ignore_ascii_case("dejavu sans mono"),
        );
        assert_eq!(picked, Some("DejaVu Sans Mono"));
        assert_eq!(
            pick_available_family(&["Source Code Pro"], |_| false),
            None,
            "nothing installed means the host must use its own default"
        );
    }
}
