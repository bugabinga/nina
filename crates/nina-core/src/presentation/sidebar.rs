//! Fixed-width sidebar layout, handle-keyed tab/buffer selection, path disambiguation,
//! and WCAG contrast enforcement for Nina-owned chrome.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use smol_str::SmolStr;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::font::DEFAULT_FONT_SIZE_PX;
use crate::presentation::scene::{Rect, Tuning};
use crate::state::{PresentedFrame, TabSnapshot};

/// Fixed sidebar width in logical pixels (outside the editor grid).
pub const SIDEBAR_WIDTH_PX: f32 = 260.0;

/// Sidebar outer padding in logical pixels.
pub const SIDEBAR_PADDING_PX: f32 = 12.0;

/// Fixed height of the workspace title header band in logical pixels.
pub const TITLE_BAND_HEIGHT_PX: f32 = 30.0;

/// Fixed height of one tab card (miniature preview + label) — never shrinks at high tab counts.
pub const TAB_CARD_MINI_HEIGHT_PX: f32 = 106.0;

/// Fixed label area below each tab miniature.
pub const TAB_CARD_LABEL_HEIGHT_PX: f32 = 40.0;

/// Total fixed height of one tab card (`MINI + LABEL`).
pub const TAB_CARD_HEIGHT_PX: f32 = TAB_CARD_MINI_HEIGHT_PX + TAB_CARD_LABEL_HEIGHT_PX;

/// Vertical gap between consecutive tab cards.
pub const TAB_CARD_GAP_PX: f32 = 16.0;

/// Fixed height of one buffer list row.
pub const BUFFER_ROW_HEIGHT_PX: f32 = 22.0;

/// Minimum WCAG contrast ratio for the primary basename level (`4.5:1`).
pub const MIN_CONTRAST_BASE: f64 = 4.5;

/// Minimum WCAG contrast ratio for distinguishing directory segments (`3.0:1`).
pub const MIN_CONTRAST_DISTINGUISHING: f64 = 3.0;

/// Minimum WCAG contrast ratio for remaining quiet path/index text (`1.8:1`).
pub const MIN_CONTRAST_REMAINING: f64 = 1.8;

const DEFAULT_FG: u32 = 0x00d4_d4d4;
const DEFAULT_BG: u32 = 0x0016_181d;
const BUFFER_LABEL_COLUMNS: usize = 24;

/// 24-bit RGB color (`0xRRGGBB`) with WCAG 2.1 luminance and contrast helpers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rgb(pub u32);

impl Rgb {
    /// Resolve an inactive split color against the workspace canvas.
    /// Half the original color remains; the rest mixes luma and canvas (65:35).
    #[must_use]
    pub fn inactive(self, canvas: Self) -> Self {
        let gray = (299 * u32::from(self.r())
            + 587 * u32::from(self.g())
            + 114 * u32::from(self.b())
            + 500)
            / 1000;
        self.mix(Self(gray * 0x01_01_01).mix(canvas, 0.65), 0.5)
    }

    /// Extracts red channel (`0..=255`).
    pub const fn r(self) -> u8 {
        ((self.0 >> 16) & 0xff) as u8
    }

    /// Extracts green channel (`0..=255`).
    pub const fn g(self) -> u8 {
        ((self.0 >> 8) & 0xff) as u8
    }

    /// Extracts blue channel (`0..=255`).
    pub const fn b(self) -> u8 {
        (self.0 & 0xff) as u8
    }

    /// Linearly blends `self` toward `bg` using alpha `a` in `[0.0, 1.0]`.
    #[must_use]
    pub fn mix(self, bg: Self, a: f64) -> Self {
        let a = a.clamp(0.0, 1.0);
        let blend = |fg_c: u8, bg_c: u8| -> u32 {
            let v = (f64::from(fg_c) * a + f64::from(bg_c) * (1.0 - a))
                .round()
                .clamp(0.0, 255.0);
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "value is clamped to finite range [0.0, 255.0]"
            )]
            let byte = v as u32;
            byte
        };
        let r = blend(self.r(), bg.r());
        let g = blend(self.g(), bg.g());
        let b = blend(self.b(), bg.b());
        Self((r << 16) | (g << 8) | b)
    }

    /// Computes WCAG 2.1 relative luminance in `[0.0, 1.0]`.
    pub fn relative_luminance(self) -> f64 {
        let lin = |c: u8| -> f64 {
            let s = f64::from(c) / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(self.r()) + 0.7152 * lin(self.g()) + 0.0722 * lin(self.b())
    }

    /// Computes WCAG 2.1 contrast ratio (`1.0..=21.0`) between two RGB colors.
    pub fn contrast_ratio(self, other: Self) -> f64 {
        let l1 = self.relative_luminance();
        let l2 = other.relative_luminance();
        let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }
}

/// Emphasis tier for sidebar typography.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EmphasisLevel {
    /// Primary basename (`>= 4.5:1`).
    Base,
    /// Nearest distinguishing directory segment (`>= 3.0:1`).
    Distinguishing,
    /// Quiet remaining path segments and index digits (`>= 1.8:1`).
    Remaining,
}

impl EmphasisLevel {
    /// Required WCAG contrast floor for this emphasis level.
    pub const fn min_contrast(self) -> f64 {
        match self {
            Self::Base => MIN_CONTRAST_BASE,
            Self::Distinguishing => MIN_CONTRAST_DISTINGUISHING,
            Self::Remaining => MIN_CONTRAST_REMAINING,
        }
    }

    /// Reference alpha ladder `[inactive, active]` from the workspace mockup.
    pub const fn reference_alpha(self, active: bool) -> f64 {
        match (self, active) {
            (Self::Base, true) => 1.0,
            (Self::Base, false) | (Self::Distinguishing, true) => 0.72,
            (Self::Distinguishing, false) => 0.50,
            (Self::Remaining, false) => 0.24,
            (Self::Remaining, true) => 0.40,
        }
    }
}

/// Recorded fallback substitution exposed to the development inspector when theme mixing
/// cannot satisfy a contrast floor for Nina-owned chrome.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContrastSubstitution {
    /// Emphasis level that required a contrasting fallback.
    pub level: EmphasisLevel,
    /// Whether this entry applies to the selected (`TabLineSel`) or inactive (`TabLine`) row.
    pub active: bool,
    /// Unmodified theme foreground color.
    pub theme_fg: Rgb,
    /// Background color the text sits on.
    pub background: Rgb,
    /// Substituted high-contrast fallback color used for Nina-owned chrome only.
    pub fallback_fg: Rgb,
    /// Minimum required contrast ratio.
    pub required_ratio: f64,
    /// Maximum contrast achievable using theme foreground alone.
    pub achievable_theme_ratio: f64,
    /// Contrast ratio achieved by `fallback_fg`.
    pub resolved_ratio: f64,
}

/// Resolved 3-tier typography colors for either an active or inactive sidebar row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowPalette {
    /// Row background RGB.
    pub background: Rgb,
    /// Primary basename color (`>= 4.5:1`).
    pub base: Rgb,
    /// Distinguishing directory segment color (`>= 3.0:1`).
    pub distinguishing: Rgb,
    /// Remaining quiet path/index color (`>= 1.8:1`).
    pub remaining: Rgb,
}

/// Resolved sidebar theme derived from `TabLine`, `TabLineSel`, and `TabLineFill`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SidebarTheme {
    /// Inspector-visible palette override, independent of automatic contrast fallbacks.
    #[serde(default)]
    pub high_contrast: bool,
    /// Sidebar fill background (`TabLineFill`).
    pub fill_bg: Rgb,
    /// Title and section labels sit directly on the fill, not on a tab row.
    pub fill_fg: Rgb,
    /// Hairline border separating sidebar from editor area.
    pub border: Rgb,
    /// Inactive tab/buffer row palette (`TabLine`).
    pub inactive: RowPalette,
    /// Selected tab/buffer row palette (`TabLineSel`).
    pub active: RowPalette,
    /// Inspector-visible record of any contrast fallback substitutions made for Nina chrome.
    pub substitutions: Vec<ContrastSubstitution>,
}

impl SidebarTheme {
    /// Resolves sidebar colors from `frame`'s `TabLineFill`, `TabLine`, and `TabLineSel`
    /// highlight groups while guaranteeing all contrast floors (`4.5:1`, `3.0:1`, `1.8:1`).
    /// Resolves sidebar colors with the built-in contrast floors.
    pub fn resolve(frame: &PresentedFrame) -> Self {
        Self::resolve_with(frame, &Tuning::default())
    }

    /// Resolves sidebar colors against the contrast floors in `tuning`.
    pub fn resolve_with(frame: &PresentedFrame, tuning: &Tuning) -> Self {
        if frame.high_contrast {
            let inactive = RowPalette {
                background: Rgb(0),
                base: Rgb(0x00ff_ffff),
                distinguishing: Rgb(0x0000_ffff),
                remaining: Rgb(0x00b0_b0b0),
            };
            let active = RowPalette {
                background: Rgb(0x0000_2050),
                ..inactive
            };
            return Self {
                high_contrast: true,
                fill_bg: Rgb(0),
                fill_fg: inactive.base,
                border: Rgb(0x00b0_b0b0),
                inactive,
                active,
                substitutions: Vec::new(),
            };
        }
        let (default_ink, default_canvas, _) =
            frame.default_colors.unwrap_or((DEFAULT_FG, DEFAULT_BG, 0));
        let default_ink = Rgb(default_ink);
        let default_canvas = Rgb(default_canvas);

        let group_attr = |name: &str| {
            frame
                .hl_groups
                .get(name)
                .and_then(|id| frame.hl_attrs.get(id))
        };

        let fill_bg = group_attr("TabLineFill")
            .and_then(|a| a.background)
            .map_or_else(|| default_ink.mix(default_canvas, 0.03), Rgb);
        let border = default_ink.mix(fill_bg, 0.08);

        let tab_attr = group_attr("TabLine");
        let sel_attr = group_attr("TabLineSel");

        let inactive_surface = tab_attr.and_then(|a| a.background).map_or(fill_bg, Rgb);
        let inactive_text = tab_attr.and_then(|a| a.foreground).map_or(default_ink, Rgb);

        let active_surface = sel_attr
            .and_then(|a| a.background)
            .map_or_else(|| default_ink.mix(fill_bg, 0.09), Rgb);
        let active_text = sel_attr.and_then(|a| a.foreground).map_or(default_ink, Rgb);

        let mut substitutions = Vec::new();
        let floors = [
            tuning.contrast_base,
            tuning.contrast_distinguishing,
            tuning.contrast_remaining,
        ];
        let inactive = resolve_row_palette(
            inactive_text,
            inactive_surface,
            false,
            floors,
            &mut substitutions,
        );
        let active = resolve_row_palette(
            active_text,
            active_surface,
            true,
            floors,
            &mut substitutions,
        );

        let heading = resolve_emphasis(
            group_attr("TabLineFill")
                .and_then(|a| a.foreground)
                .map_or(default_ink, Rgb),
            fill_bg,
            EmphasisLevel::Base,
            floors[0],
            false,
            &mut substitutions,
        );
        Self {
            high_contrast: false,
            fill_bg,
            fill_fg: heading,
            border,
            inactive,
            active,
            substitutions,
        }
    }
}

fn resolve_row_palette(
    theme_fg: Rgb,
    bg: Rgb,
    active: bool,
    floors: [f64; 3],
    substitutions: &mut Vec<ContrastSubstitution>,
) -> RowPalette {
    let base = resolve_emphasis(
        theme_fg,
        bg,
        EmphasisLevel::Base,
        floors[0],
        active,
        substitutions,
    );
    let distinguishing = resolve_emphasis(
        theme_fg,
        bg,
        EmphasisLevel::Distinguishing,
        floors[1],
        active,
        substitutions,
    );
    let remaining = resolve_emphasis(
        theme_fg,
        bg,
        EmphasisLevel::Remaining,
        floors[2],
        active,
        substitutions,
    );
    RowPalette {
        background: bg,
        base,
        distinguishing,
        remaining,
    }
}

fn resolve_emphasis(
    theme_fg: Rgb,
    bg: Rgb,
    level: EmphasisLevel,
    required: f64,
    active: bool,
    substitutions: &mut Vec<ContrastSubstitution>,
) -> Rgb {
    let mut alpha = level.reference_alpha(active);
    let mut candidate = theme_fg.mix(bg, alpha);

    while candidate.contrast_ratio(bg) < required && alpha < 1.0 {
        alpha = (alpha + 0.04).min(1.0);
        candidate = theme_fg.mix(bg, alpha);
    }

    if candidate.contrast_ratio(bg) >= required {
        return candidate;
    }

    // Theme foreground itself cannot meet the floor against bg -> pick high-contrast fallback
    // for Nina-owned chrome only, preserving descending emphasis and recording the substitution.
    let achievable_theme_ratio = theme_fg.contrast_ratio(bg);
    let white = Rgb(0x00ff_ffff);
    let black = Rgb(0x0000_0000);
    let pole = if white.contrast_ratio(bg) >= black.contrast_ratio(bg) {
        white
    } else {
        black
    };

    let mut fb_alpha = level.reference_alpha(active);
    let mut fallback = pole.mix(bg, fb_alpha);
    while fallback.contrast_ratio(bg) < required && fb_alpha < 1.0 {
        fb_alpha = (fb_alpha + 0.04).min(1.0);
        fallback = pole.mix(bg, fb_alpha);
    }

    let resolved_ratio = fallback.contrast_ratio(bg);
    tracing::warn!(
        level = ?level,
        active,
        required_ratio = required,
        achievable_theme_ratio,
        resolved_ratio,
        "substituted contrasting fallback for Nina sidebar chrome"
    );
    substitutions.push(ContrastSubstitution {
        level,
        active,
        theme_fg,
        background: bg,
        fallback_fg: fallback,
        required_ratio: required,
        achievable_theme_ratio,
        resolved_ratio,
    });

    fallback
}

/// One directory or URI-scheme prefix segment inside a [`DisambiguatedLabel`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathSegment {
    /// Display text including trailing `/` (or `:` for URI scheme).
    pub text: String,
    /// `true` when this segment distinguishes duplicate basenames.
    pub distinguishing: bool,
}

/// Formatted sidebar label separating basename from distinguishing/remaining path context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisambiguatedLabel {
    /// Original unedited display string reported by Neovim (exposed on hover/focus).
    pub full_name: String,
    /// Displayed basename (possibly middle-ellipsized preserving extension).
    pub basename: String,
    /// Ordered directory or URI-scheme segments (unmarked leading segments may collapse to `…/`).
    pub segments: Vec<PathSegment>,
    /// `true` when `full_name` was parsed as a `scheme://...` URI.
    pub is_uri: bool,
    /// `true` when basename or directory segments were truncated to fit the column budget.
    pub truncated: bool,
}

/// Separates basename from directory, marks nearest distinguishing segments across duplicate
/// basenames, handles root-level `./` peers and opaque URIs, collapses only unmarked leading
/// segments to `…/`, and middle-ellipsizes oversized basenames preserving extensions.
pub fn disambiguate_label(
    name: &str,
    all_names: &[String],
    max_basename_chars: usize,
    max_dir_chars: usize,
) -> DisambiguatedLabel {
    format_path_label(name, all_names, max_basename_chars, max_dir_chars, false)
}

fn format_path_label(
    name: &str,
    all_names: &[String],
    max_basename_chars: usize,
    max_dir_chars: usize,
    buffer_row: bool,
) -> DisambiguatedLabel {
    if let Some((scheme, rest)) = parse_uri(name) {
        let (basename, base_truncated) = middle_ellipsize(rest, max_basename_chars, None);
        return DisambiguatedLabel {
            full_name: name.to_string(),
            basename,
            segments: vec![PathSegment {
                text: format!("{scheme}:"),
                distinguishing: false,
            }],
            is_uri: true,
            truncated: base_truncated,
        };
    }

    let trimmed = name.trim_end_matches('/');
    let mut segs: Vec<&str> = trimmed.split('/').collect();
    let base_raw = segs.pop().unwrap_or("");
    let mut marked: BTreeMap<usize, Vec<&str>> = BTreeMap::new();

    // Root-level file sharing a basename with a peer in another directory -> `./` emphasized.
    if segs.is_empty()
        && all_names.iter().any(|other| {
            other != name
                && parse_uri(other).is_none()
                && other.trim_end_matches('/').rsplit('/').next() == Some(base_raw)
        })
    {
        segs.push(".");
        marked.entry(0).or_default();
    }

    for other in all_names {
        if other == name || parse_uri(other).is_some() {
            continue;
        }
        let mut other_segs: Vec<&str> = other.trim_end_matches('/').split('/').collect();
        let other_base = other_segs.pop().unwrap_or("");
        if other_base != base_raw {
            continue;
        }
        let max_depth = segs.len().max(other_segs.len());
        for depth in 1..=max_depth {
            let idx = segs.len().checked_sub(depth);
            let a = idx.map(|i| segs[i]);
            let b = other_segs.len().checked_sub(depth).map(|i| other_segs[i]);
            if a != b {
                if let Some(idx) = idx {
                    let peers = marked.entry(idx).or_default();
                    if buffer_row && let Some(b) = b {
                        peers.push(b);
                    }
                }
                break;
            }
        }
    }

    let mut parts: Vec<PathSegment> = segs
        .into_iter()
        .enumerate()
        .map(|(i, s)| PathSegment {
            text: format!("{s}/"),
            distinguishing: marked.contains_key(&i),
        })
        .collect();

    let mut width = dir_char_len(&parts);
    let dir_truncated = width > max_dir_chars;
    let mut base_budget = max_basename_chars;
    if buffer_row
        && dir_truncated
        && let Some((&last, _)) = marked.last_key_value()
    {
        // Collapse common context leading to a distinguishing segment. Keep the
        // trailing path lower priority and leave it to the existing sidebar clip.
        for part in &mut parts[..last] {
            if !part.distinguishing {
                part.text = "…/".into();
            }
        }
        let quiet_chars = 2 * parts[..=last]
            .chunk_by(|a, b| !a.distinguishing && !b.distinguishing)
            .filter(|run| !run[0].distinguishing)
            .count();
        let marked_chars = marked
            .keys()
            .map(|&i| parts[i].text.chars().count())
            .sum::<usize>();
        let min_base = base_raw.rfind('.').filter(|&dot| dot > 0).map_or(4, |dot| {
            (base_raw[dot..].chars().count() + 3).clamp(4, max_basename_chars)
        });
        let marked_budget = (BUFFER_LABEL_COLUMNS - min_base).saturating_sub(quiet_chars);
        if marked_chars > marked_budget {
            for (idx, peers) in marked {
                let part = &mut parts[idx].text;
                let segment = part.strip_suffix('/').unwrap_or(part);
                let span = distinguishing_excerpt(segment, &peers, marked_budget);
                *part = format!(
                    "{}{}{}/",
                    if span.start > 0 { "…" } else { "" },
                    &segment[span.clone()],
                    if span.end < segment.len() && !span.is_empty() {
                        "…"
                    } else {
                        ""
                    },
                );
            }
        }
        parts.dedup_by(|a, b| !a.distinguishing && a == b && a.text == "…/");
        let prefix_chars = fit_priority_path(&mut parts, BUFFER_LABEL_COLUMNS - min_base);
        base_budget = (BUFFER_LABEL_COLUMNS - prefix_chars).min(max_basename_chars);
    } else if dir_truncated {
        // Only a prefix may disappear. Never turn a suffix after a marked
        // directory into an ellipsis, even when the remaining path overflows.
        let mut leading = 0;
        for part in &parts {
            if part.distinguishing || width + 2 <= max_dir_chars {
                break;
            }
            width -= part.text.chars().count();
            leading += 1;
        }
        if leading > 0 {
            parts.splice(
                ..leading,
                [PathSegment {
                    text: "…/".into(),
                    distinguishing: false,
                }],
            );
        }
    }

    let (basename, base_truncated) = middle_ellipsize(base_raw, base_budget, base_raw.rfind('.'));
    DisambiguatedLabel {
        full_name: name.to_string(),
        basename,
        segments: parts,
        is_uri: false,
        truncated: base_truncated || dir_truncated,
    }
}

// If even compacted differences exceed the budget, abbreviate the first
// overflowing segment and stop. The original path is still available on focus.
fn fit_priority_path(parts: &mut Vec<PathSegment>, budget: usize) -> usize {
    let Some(last) = parts.iter().rposition(|p| p.distinguishing) else {
        return 0;
    };
    let mut used = 0;
    for (idx, part) in parts[..=last].iter_mut().enumerate() {
        let room = budget - used;
        let width = part.text.chars().count();
        if width <= room {
            used += width;
            continue;
        }
        if room < 2 {
            parts.truncate(idx);
            return used;
        }
        part.text = if room < 5 {
            "…/".into()
        } else {
            let segment = part.text.trim_end_matches('/');
            format!("{}/", middle_ellipsize(segment, room - 1, None).0)
        };
        used += part.text.chars().count();
        parts.truncate(idx + 1);
        break;
    }
    used
}

fn distinguishing_excerpt(segment: &str, peers: &[&str], budget: usize) -> Range<usize> {
    let Some(seed) = peers
        .iter()
        .map(|peer| differing_span(segment, peer))
        .min_by_key(|span| segment[span.clone()].chars().count())
    else {
        return 0..segment.len();
    };
    if !peers
        .iter()
        .any(|peer| peer.contains(&segment[seed.clone()]))
    {
        return seed;
    }
    // Start at the closest difference, but keep adding context until the excerpt
    // cannot occur in any competing segment. Then two abbreviated peers cannot
    // produce the same excerpt merely because they share a local difference.
    let mut offsets: Vec<_> = segment.char_indices().map(|(i, _)| i).collect();
    let chars = offsets.len();
    offsets.push(segment.len());
    let start = offsets.partition_point(|&i| i < seed.start);
    let end = offsets.partition_point(|&i| i < seed.end);
    for len in (end - start).max(1)..=chars.min(budget.saturating_sub(1)) {
        for left in end.saturating_sub(len)..=start.min(chars - len) {
            let right = left + len;
            let suffix = usize::from(right < chars);
            let prefix = usize::from(left > 0);
            let span = offsets[left]..offsets[right];
            if len + prefix + suffix < budget
                && !peers
                    .iter()
                    .any(|peer| peer.contains(&segment[span.clone()]))
            {
                return span;
            }
        }
    }
    seed
}

fn differing_span(a: &str, b: &str) -> Range<usize> {
    let prefix = a
        .chars()
        .zip(b.chars())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum::<usize>();
    let suffix = a[prefix..]
        .chars()
        .rev()
        .zip(b[prefix..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum::<usize>();
    prefix..a.len() - suffix
}

fn dir_char_len(parts: &[PathSegment]) -> usize {
    parts.iter().map(|p| p.text.chars().count()).sum()
}

fn parse_uri(name: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = name.split_once("://")?;
    let mut chars = scheme.chars();
    let first = chars.next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-' | '_')) {
        return None;
    }
    Some((scheme, rest))
}

fn middle_ellipsize(
    name: &str,
    max_chars: usize,
    extension_start: Option<usize>,
) -> (String, bool) {
    let total_chars = name.chars().count();
    if total_chars <= max_chars || max_chars < 4 {
        return (name.to_string(), total_chars > max_chars);
    }

    // Keep the extension whenever there is also room for an ellipsis and both ends of the stem.
    let (stem, ext) = match extension_start {
        Some(dot) if dot > 0 && name[dot..].chars().count() + 3 <= max_chars => name.split_at(dot),
        _ => (name, ""),
    };
    let stem_chars: Vec<char> = stem.chars().collect();
    let avail = max_chars - ext.chars().count() - 1;
    let left_len = avail.div_ceil(2);
    let right_len = avail / 2;
    let left: String = stem_chars[..left_len].iter().collect();
    let right: String = stem_chars[stem_chars.len() - right_len..].iter().collect();
    (format!("{left}…{right}{ext}"), true)
}

impl DisambiguatedLabel {
    /// Basename, then directory or scheme segments, as the path-label painter draws them
    /// before any renderer clipping. Terminal rows paint title and context instead.
    #[must_use]
    pub fn visible_text(&self) -> String {
        let mut text = self.basename.clone();
        if !self.segments.is_empty() {
            text.push(' ');
            text.extend(self.segments.iter().map(|segment| segment.text.as_str()));
        }
        text
    }

    /// The name this label was built from, when the painted text elides part of it.
    #[must_use]
    pub fn elided_name(&self) -> Option<&str> {
        self.truncated.then_some(self.full_name.as_str())
    }
}

// A character budget alone can leave a wide basename covering the directory
// or clipping its own suffix. Fit the original, not an already elided string.
impl DisambiguatedLabel {
    fn fit_columns(&mut self, columns: usize) {
        if self.basename.is_ascii() || self.basename.width() <= columns {
            return;
        }
        let (stem, extension) = if let Some((_, rest)) = parse_uri(&self.full_name) {
            (rest, "")
        } else {
            let base = self
                .full_name
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or_default();
            match base.rfind('.') {
                Some(dot) if dot > 0 && base[dot..].width() + 5 <= columns => base.split_at(dot),
                _ => (base, ""),
            }
        };
        self.basename = elide_columns(stem, columns - extension.width());
        self.basename.push_str(extension);
        self.truncated = true;
    }
}

fn elide_columns(text: &str, columns: usize) -> String {
    fn fitting_bytes(chars: impl Iterator<Item = char>, mut remaining: usize) -> usize {
        chars
            .take_while(|c| {
                let Some(left) = remaining.checked_sub(c.width().unwrap_or_default()) else {
                    return false;
                };
                remaining = left;
                true
            })
            .map(char::len_utf8)
            .sum::<usize>()
    }
    let head = fitting_bytes(text.chars(), columns / 2);
    let tail = fitting_bytes(text.chars().rev(), (columns - 1) / 2);
    format!("{}…{}", &text[..head], &text[text.len() - tail..])
}

// The terminal status slot leaves roughly sixteen monospace columns at reference size.
fn terminal_ellipsize(text: &str) -> (String, bool) {
    if text.width() <= 16 {
        (text.to_owned(), false)
    } else {
        (elide_columns(text, 16), true)
    }
}

// Retain the familiar ends for unrelated paths. When both ends coincide,
// spend the space on the differing component instead of the common root.
fn terminal_directory(
    directory: &str,
    directories: &BTreeMap<String, Vec<&str>>,
) -> (String, bool) {
    let (short, truncated) = terminal_ellipsize(directory);
    let Some(group) = directories.get(&short).filter(|group| group.len() > 1) else {
        return (short, truncated);
    };
    let peers: Vec<_> = group
        .iter()
        .copied()
        .filter(|&other| other != directory)
        .collect();
    if peers.is_empty() {
        return (short, true);
    }
    let span = distinguishing_excerpt(directory, &peers, 16);
    let start = directory[..span.start].rfind('/').map_or(0, |i| i + 1);
    let end = directory[span.end..]
        .find('/')
        .map_or(directory.len(), |i| span.end + i);
    let context = if directory[start..end].width() <= 14 {
        &directory[start..end]
    } else {
        &directory[span]
    };
    (terminal_ellipsize(&format!("…{context}…")).0, true)
}

/// Interactive target hit inside the sidebar (always handle-keyed, never label-keyed).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SidebarTarget {
    /// Persistent Neovim tabpage handle.
    Tab(i64),
    /// Listed Neovim buffer handle.
    Buffer(i64),
}

/// Rendered tab card inside [`SidebarLayout`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TabCardItem {
    /// Persistent Neovim tabpage handle used for selection.
    pub tab: i64,
    /// Right-aligned 2-digit 1-based tab position (e.g., `" 1"`, `"14"`).
    pub index_label: String,
    /// Disambiguated tab label.
    pub label: DisambiguatedLabel,
    /// Whether this card is the active tab.
    pub active: bool,
    /// Historical layout/content snapshot (`None` if no tiled layout was captured).
    pub snapshot: Option<Arc<TabSnapshot>>,
    /// Unscrolled vertical origin in pixels.
    pub y: f32,
    /// Fixed card height in pixels (`TAB_CARD_HEIGHT_PX`).
    pub height: f32,
}

impl TabCardItem {
    /// Explains why an inactive card has no preview from this editor instance.
    /// Active cards can briefly lack a snapshot while their first redraw arrives.
    #[must_use]
    pub fn preview_status(&self) -> Option<&'static str> {
        (!self.active && self.snapshot.is_none()).then_some("No preview yet")
    }
}

/// Rendered buffer row inside [`SidebarLayout`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BufferRowItem {
    /// Neovim buffer handle used for selection.
    pub buffer: i64,
    /// Right-aligned 4-digit buffer number (e.g., `"   1"`, `"  60"`).
    pub index_label: String,
    /// Disambiguated buffer label.
    pub label: DisambiguatedLabel,
    /// Whether this buffer is the current buffer.
    pub active: bool,
    /// Non-blocking modified flag when known (`None` while metadata is pending or unavailable).
    pub modified: Option<bool>,
    /// Terminal presentation, present only for confirmed terminals.
    #[serde(default)]
    pub terminal: Option<TerminalRow>,
    /// Unscrolled vertical origin in pixels.
    pub y: f32,
    /// Fixed row height in pixels (`BUFFER_ROW_HEIGHT_PX`).
    pub height: f32,
}

/// Text and attention marker for a terminal row. None of these fields affects row geometry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalRow {
    /// Best available command or job status, or empty when neither is known.
    pub status: String,
    /// Concise progress text, independent from status and attention.
    pub progress: String,
    /// Display-sized reported directory context, separate from the title.
    pub context: Option<String>,
    /// Whether to paint the unread notification marker.
    pub unread: bool,
    /// Full status for the accessible option, including live job and command independently.
    pub accessible_status: String,
}

impl TerminalRow {
    fn build(
        state: &crate::terminal::TerminalState,
        label: &mut DisambiguatedLabel,
        directories: &BTreeMap<String, Vec<&str>>,
    ) -> Self {
        use crate::terminal::{Command, Job, Progress};
        let job = match state.job {
            Job::Unknown => String::new(),
            Job::Live => "Job live".into(),
            Job::Exited(code) => format!("Exit {code}"),
        };
        let status = match state.command {
            Command::Unknown => job.clone(),
            Command::Running => "Running".into(),
            Command::Finished(None) => "Done".into(),
            Command::Finished(Some(code)) => format!("Done {code}"),
        };
        let progress = match state.progress {
            None => String::new(),
            Some(Progress::Percent(percent)) => format!("{percent}%"),
            Some(Progress::Indeterminate) => "Working…".into(),
            Some(Progress::Error(None)) => "Error".into(),
            Some(Progress::Error(Some(percent))) => format!("Err {percent}%"),
            Some(Progress::Paused(None)) => "Paused".into(),
            Some(Progress::Paused(Some(percent))) => format!("Pause {percent}%"),
        };
        let command = match state.command {
            Command::Unknown => String::new(),
            Command::Running => "Command running".into(),
            Command::Finished(None) => "Command finished".into(),
            Command::Finished(Some(code)) => format!("Command finished: {code}"),
        };
        let accessible_status = [
            job.as_str(),
            command.as_str(),
            progress.as_str(),
            if state.unread { "Unread attention" } else { "" },
        ]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
        let context = state.directory.as_ref().map(|directory| {
            label.full_name.push_str(" · ");
            label.full_name.push_str(directory);
            let (context, truncated) = terminal_directory(directory, directories);
            label.truncated |= truncated;
            context
        });
        Self {
            status,
            progress,
            context,
            unread: state.unread,
            accessible_status,
        }
    }
}

/// Complete fixed-width scrollable sidebar layout derived from a [`PresentedFrame`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SidebarLayout {
    /// Fixed sidebar width in logical pixels.
    pub width_px: f32,
    /// Visible viewport height in logical pixels.
    pub viewport_height_px: f32,
    /// Clamped vertical scroll offset in logical pixels.
    pub scroll_offset_px: f32,
    /// Total scrollable content height in logical pixels.
    pub content_height_px: f32,
    /// Workspace title displayed in the fixed header band.
    pub title: SmolStr,
    /// Resolved WCAG-verified sidebar color theme.
    pub theme: SidebarTheme,
    /// Fixed-size tab cards in Neovim's reported order.
    pub tabs: Vec<TabCardItem>,
    /// Global listed buffers in visual order (ordinary, then terminal).
    pub buffers: Vec<BufferRowItem>,
    /// Scale applied to every reference geometry constant: the resolved `'guifont'` size
    /// divided by the default font size. Neovim owns the font, so a larger editor font
    /// enlarges the whole sidebar instead of overflowing fixed-height cards.
    #[serde(default = "unity_scale")]
    pub font_scale: f32,
}

fn unity_scale() -> f32 {
    1.0
}

impl SidebarLayout {
    /// Computes the fixed-width sidebar layout from `frame`.
    ///
    /// Card and row heights stay fixed regardless of tab or buffer count; overflow scrolls
    /// vertically rather than shrinking previews. Every height is a reference value at the
    /// default editor font size, scaled by `font_size_px / DEFAULT_FONT_SIZE_PX`.
    pub fn build(
        frame: &PresentedFrame,
        viewport_height_px: f32,
        scroll_offset_px: f32,
        font_size_px: f32,
    ) -> Self {
        Self::build_tuned(
            frame,
            viewport_height_px,
            scroll_offset_px,
            font_size_px,
            &Tuning::default(),
        )
    }

    /// Builds the sidebar layout with session-local contrast floors from `tuning`.
    ///
    /// Chrome text scale is applied by the renderer; this layout only scales with the editor font.
    pub fn build_tuned(
        frame: &PresentedFrame,
        viewport_height_px: f32,
        scroll_offset_px: f32,
        font_size_px: f32,
        tuning: &Tuning,
    ) -> Self {
        let theme = SidebarTheme::resolve_with(frame, tuning);
        let font_size_px = if let Some(sidebar) = frame
            .role_fonts
            .get(&crate::typography::Role::Sidebar)
            .filter(|font| font.explicit_size)
        {
            sidebar.size_px
        } else if tuning.compact_sidebar {
            font_size_px.min(DEFAULT_FONT_SIZE_PX)
        } else {
            font_size_px
        };
        let font_scale = (font_size_px.max(1.0) / DEFAULT_FONT_SIZE_PX).max(f32::MIN_POSITIVE)
            * tuning.sidebar_scale;
        let padding = SIDEBAR_PADDING_PX * font_scale;
        let title_band = TITLE_BAND_HEIGHT_PX * font_scale;
        let card_height = TAB_CARD_HEIGHT_PX * font_scale;
        let card_gap = TAB_CARD_GAP_PX * font_scale;
        let row_height = BUFFER_ROW_HEIGHT_PX * font_scale;
        let mut all_names: Vec<String> = Vec::new();
        let mut seen = BTreeSet::new();
        for b in &frame.tabline.buffers {
            if seen.insert(b.name.clone()) {
                all_names.push(b.name.clone());
            }
        }
        let cards = frame.sidebar_tabs();
        for t in cards {
            if seen.insert(t.name.clone()) {
                all_names.push(t.name.clone());
            }
        }

        let mut y = padding + title_band;
        let mut tabs = Vec::with_capacity(cards.len());
        for (idx, entry) in cards.iter().enumerate() {
            let mut label = disambiguate_label(&entry.name, &all_names, 24, 26);
            label.fit_columns(24);
            tabs.push(TabCardItem {
                tab: entry.tab,
                index_label: format!("{:>2}", idx + 1),
                label,
                active: entry.tab == frame.tabline.current_tab,
                snapshot: frame.tab_snapshots.get(&entry.tab).cloned(),
                y,
                height: card_height,
            });
            y += card_height + card_gap;
        }

        let mut directories = BTreeMap::<String, Vec<&str>>::new();
        if frame.terminals.len() > 1 {
            for path in frame
                .tabline
                .buffers
                .iter()
                .filter_map(|entry| frame.terminals.get(&entry.buffer)?.directory.as_deref())
            {
                directories
                    .entry(terminal_ellipsize(path).0)
                    .or_default()
                    .push(path);
            }
        }
        let mut buffers = Vec::with_capacity(frame.tabline.buffers.len());
        let mut section = None;
        for entry in frame.listed_buffers_in_sidebar_order() {
            let terminal = frame.terminals.get(&entry.buffer);
            let is_terminal = terminal.is_some();
            if section != Some(is_terminal) {
                y += 24.0 * font_scale;
                section = Some(is_terminal);
            }
            // Buffer names share one line with their directory; reserve space
            // for the number and gap before spending the rest on path segments.
            let basename = entry
                .name
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or_default();
            let dir_budget = BUFFER_LABEL_COLUMNS
                .saturating_sub(basename.chars().take(16).count())
                .min(18);
            let mut label = if let Some(title) = terminal.and_then(|t| t.title.as_ref()) {
                let (basename, truncated) = terminal_ellipsize(title);
                DisambiguatedLabel {
                    full_name: title.clone(),
                    basename,
                    segments: Vec::new(),
                    is_uri: false,
                    truncated,
                }
            } else {
                let mut label = format_path_label(&entry.name, &all_names, 16, dir_budget, true);
                label.fit_columns(16);
                label
            };
            let terminal =
                terminal.map(|state| TerminalRow::build(state, &mut label, &directories));
            let modified = frame.buffer_metadata.get(&entry.buffer).map(|m| m.modified);
            buffers.push(BufferRowItem {
                buffer: entry.buffer,
                index_label: format!("{:>4}", entry.buffer),
                label,
                active: entry.buffer == frame.tabline.current_buffer,
                modified,
                terminal,
                y,
                height: row_height,
            });
            y += row_height;
        }

        let content_height_px = y + padding;
        let max_scroll = (content_height_px - viewport_height_px).max(0.0);
        let clamped_scroll = scroll_offset_px.clamp(0.0, max_scroll);

        Self {
            width_px: SIDEBAR_WIDTH_PX * font_scale,
            viewport_height_px,
            scroll_offset_px: clamped_scroll,
            content_height_px,
            title: frame.title.clone(),
            theme,
            tabs,
            buffers,
            font_scale,
        }
    }

    /// Returns `true` when sidebar content overflows `viewport_height_px` and scrolls.
    pub fn overflows(&self) -> bool {
        self.content_height_px > self.viewport_height_px
    }

    /// Passive overflow indicator in the outer gutter. It adds no input target.
    pub fn scroll_thumb(&self) -> Option<Rect> {
        let height = self.viewport_height_px;
        if !self.overflows() || height <= 4.0 {
            return None;
        }
        let extent = (height * height / self.content_height_px)
            .max(24.0)
            .min(height);
        let travel = height - extent;
        let progress = self.scroll_offset_px / (self.content_height_px - height);
        Some(Rect::new(
            self.width_px - 6.0,
            2.0 + progress * travel,
            3.0,
            extent - 4.0,
        ))
    }

    /// Inner padding in pixels, scaled with the editor font.
    pub fn padding_px(&self) -> f32 {
        SIDEBAR_PADDING_PX * self.font_scale
    }

    /// Title band height in pixels, scaled with the editor font.
    pub fn title_band_height_px(&self) -> f32 {
        TITLE_BAND_HEIGHT_PX * self.font_scale
    }

    /// Tab card preview height in pixels, scaled with the editor font.
    pub fn tab_card_mini_height_px(&self) -> f32 {
        TAB_CARD_MINI_HEIGHT_PX * self.font_scale
    }

    /// Resolves a logical pixel coordinate `(x, y)` inside the sidebar to its handle-keyed target.
    pub fn hit_test(&self, x: f32, y: f32) -> Option<SidebarTarget> {
        if !(0.0..self.width_px).contains(&x) || !(0.0..self.viewport_height_px).contains(&y) {
            return None;
        }
        let content_y = y + self.scroll_offset_px;
        for card in &self.tabs {
            if content_y >= card.y && content_y < card.y + card.height {
                return Some(SidebarTarget::Tab(card.tab));
            }
        }
        for row in &self.buffers {
            if content_y >= row.y && content_y < row.y + row.height {
                return Some(SidebarTarget::Buffer(row.buffer));
            }
        }
        None
    }

    /// Every selectable sidebar item in visual order (tabs first, then buffers), for keyboard navigation.
    pub fn items(&self) -> impl Iterator<Item = (SidebarTarget, f32, f32)> + '_ {
        self.tabs
            .iter()
            .map(|c| (SidebarTarget::Tab(c.tab), c.y, c.height))
            .chain(
                self.buffers
                    .iter()
                    .map(|r| (SidebarTarget::Buffer(r.buffer), r.y, r.height)),
            )
    }

    /// Index of `target` in [`Self::items`], or `None` if it is no longer listed.
    pub fn index_of(&self, target: &SidebarTarget) -> Option<usize> {
        self.items().position(|(t, _, _)| &t == target)
    }

    /// Vertical scroll offset that brings the item at `index` fully into view, keeping it clamped.
    pub fn scroll_to_reveal(&self, index: usize) -> f32 {
        let Some((_, y, height)) = self.items().nth(index) else {
            return self.scroll_offset_px;
        };
        let max_scroll = (self.content_height_px - self.viewport_height_px).max(0.0);
        if y < self.scroll_offset_px {
            y.clamp(0.0, max_scroll)
        } else if y + height > self.scroll_offset_px + self.viewport_height_px {
            (y + height - self.viewport_height_px).clamp(0.0, max_scroll)
        } else {
            self.scroll_offset_px
        }
    }

    /// Label and actual row palette for the focused handle, independent of scroll position.
    pub fn focused_item(
        &self,
        target: &SidebarTarget,
    ) -> Option<(&DisambiguatedLabel, RowPalette)> {
        let (label, active) = match target {
            SidebarTarget::Tab(tab) => self
                .tabs
                .iter()
                .find(|t| t.tab == *tab)
                .map(|t| (&t.label, t.active)),
            SidebarTarget::Buffer(buffer) => self
                .buffers
                .iter()
                .find(|b| b.buffer == *buffer)
                .map(|b| (&b.label, b.active)),
        }?;
        Some((
            label,
            if active {
                self.theme.active
            } else {
                self.theme.inactive
            },
        ))
    }

    /// Rect of the focused item for drawing a keyboard focus ring, in viewport coordinates.
    pub fn focus_ring(&self, target: &SidebarTarget) -> Option<Rect> {
        self.items()
            .find(|(t, _, _)| t == target)
            .and_then(|(_, y, height)| {
                let top = y - self.scroll_offset_px;
                let bottom = (top + height).min(self.viewport_height_px);
                let visible = bottom - top.max(0.0);
                (visible > 4.0).then(|| Rect::new(0.0, top.max(0.0), self.width_px, visible))
            })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::config::LaunchMode;
    use crate::protocol::{
        BufferEntry, GridLineCell, OptionValue, RedrawEvent, TabEntry, Ui2ProbeStatus,
    };
    use crate::state::{AsyncCompletion, CoreEffect, CoreInput, SessionCore, UserAction};

    #[test]
    fn narrow_terminal_rows_keep_the_distinguishing_directory() {
        let core = SessionCore::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
        );
        let mut frame = core.presented_frame().clone();
        let twins = [(7, "alpha"), (9, "bravo"), (10, "日本語")];
        for (buffer, project) in twins {
            Arc::make_mut(&mut frame.tabline).buffers.push(BufferEntry {
                buffer,
                name: "shell".into(),
            });
            Arc::make_mut(&mut frame.terminals).insert(
                buffer,
                crate::terminal::TerminalState {
                    title: Some("shared title".into()),
                    directory: Some(format!("/var/tmp/same/{project}/same-tail")),
                    ..Default::default()
                },
            );
        }
        let layout = SidebarLayout::build(&frame, 760.0, 0.0, DEFAULT_FONT_SIZE_PX);
        assert_eq!(layout.buffers.len(), twins.len());
        for (row, (buffer, project)) in layout.buffers.iter().zip(twins) {
            let context = row.terminal.as_ref().unwrap().context.as_deref().unwrap();
            assert_eq!(row.buffer, buffer);
            assert!(context.contains(project), "{context} lost {project}");
            assert!(context.width() <= 16);
            assert!(
                row.label
                    .full_name
                    .ends_with(&format!("/var/tmp/same/{project}/same-tail"))
            );
        }
    }

    #[test]
    fn terminal_only_sidebar_uses_the_same_height_as_an_ordinary_only_sidebar() {
        use crate::presentation::scene::{
            CellMetrics, PresentationMemory, PresentationScene, SceneParams,
        };
        use crate::terminal::{Job, TerminalState};

        let mut core = SessionCore::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
        );
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::TablineUpdate {
                    current_tab: 1,
                    tabs: vec![TabEntry {
                        tab: 1,
                        name: "review".into(),
                    }],
                    current_buffer: 7,
                    buffers: vec![BufferEntry {
                        buffer: 7,
                        name: "review".into(),
                    }],
                },
                RedrawEvent::Flush,
            ],
        });
        let mut frame = core.presented_frame().clone();
        let viewport =
            SidebarLayout::build(&frame, 600.0, 0.0, DEFAULT_FONT_SIZE_PX).content_height_px;
        let mut memory = PresentationMemory::new();
        let params = SceneParams::baseline(800.0, viewport, CellMetrics::default());
        let ordinary = PresentationScene::build(&frame, &mut memory, params).sidebar;

        // The tabline and theme stay unchanged: an asynchronous observation alone
        // must invalidate the warmed sidebar and update its visible status.
        Arc::make_mut(&mut frame.terminals).insert(7, TerminalState::default());
        let terminal = PresentationScene::build(&frame, &mut memory, params).sidebar;
        assert_eq!(
            terminal.buffers[0].y.to_bits(),
            ordinary.buffers[0].y.to_bits()
        );
        assert_eq!(terminal.content_height_px.to_bits(), viewport.to_bits());
        assert!(!terminal.overflows());
        assert!(terminal.buffers[0].terminal.is_some());
        Arc::make_mut(&mut frame.terminals).insert(
            7,
            TerminalState {
                title: Some("Renamed".into()),
                job: Job::Live,
                ..Default::default()
            },
        );
        let updated = PresentationScene::build(&frame, &mut memory, params).sidebar;
        assert_eq!(updated.buffers[0].label.basename, "Renamed");
        assert_eq!(
            updated.buffers[0].terminal.as_ref().unwrap().status,
            "Job live"
        );
        assert_eq!(
            updated.buffers[0].y.to_bits(),
            terminal.buffers[0].y.to_bits()
        );
    }

    #[test]
    fn path_disambiguation_handles_duplicates_root_peer_uris_unicode_and_truncation() {
        let all = vec![
            "init.lua".to_string(),
            "a/deep/nested/alpha/init.lua".to_string(),
            "a/deep/nested/beta/init.lua".to_string(),
            "term://~/proj//1234:/bin/nu".to_string(),
            "src/日本語/とても長いファイル名テスト.rs".to_string(),
        ];

        // Root-level peer gets `./` emphasized.
        let root = disambiguate_label("init.lua", &all, 20, 20);
        assert_eq!(root.basename, "init.lua");
        assert_eq!(root.segments.len(), 1);
        assert_eq!(root.segments[0].text, "./");
        assert!(root.segments[0].distinguishing);

        // Duplicate nested paths emphasize ONLY the nearest differing segment (`alpha/` vs `beta/`)
        // and collapse only unmarked leading segments to `…/` under tight width.
        let alpha = disambiguate_label("a/deep/nested/alpha/init.lua", &all, 20, 10);
        assert_eq!(alpha.basename, "init.lua");
        assert!(alpha.truncated);
        assert_eq!(alpha.segments[0].text, "…/");
        assert!(!alpha.segments[0].distinguishing);
        assert_eq!(alpha.segments.last().unwrap().text, "alpha/");
        assert!(alpha.segments.last().unwrap().distinguishing);
        assert_eq!(alpha.full_name, "a/deep/nested/alpha/init.lua");

        // URI keeps scheme separate and treats the rest as opaque.
        let uri = disambiguate_label("term://~/proj//1234:/bin/nu", &all, 40, 20);
        assert!(uri.is_uri);
        assert_eq!(uri.segments[0].text, "term:");
        assert_eq!(uri.basename, "~/proj//1234:/bin/nu");

        let opaque = disambiguate_label("oil://host/a//", &[], 40, 20);
        assert_eq!(opaque.basename, "host/a//");
        let uri = "oil://host/これは長い名前です.typescript";
        let dotted = disambiguate_label(uri, &[], 14, 20);
        assert_eq!(dotted.basename, "host/これ…script");

        let peers = ["one/shared/deep/file", "two/shared/deep/file"].map(String::from);
        let tight = disambiguate_label(&peers[0], &peers, 10, 4);
        assert!(tight.truncated);
        assert!(tight.segments[0].distinguishing);
        assert_eq!(
            tight
                .segments
                .iter()
                .map(|p| p.text.as_str())
                .collect::<String>(),
            "one/shared/deep/"
        );

        // Long Unicode basename middle-ellipsizes while preserving `.rs` extension.
        let unicode_path = "src/日本語/とても長いファイル名テスト.rs";
        let uni = disambiguate_label(unicode_path, &all, 10, 20);
        assert!(uni.truncated);
        assert!(
            std::path::Path::new(&uni.basename)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("rs")),
            "got {}",
            uni.basename
        );
        assert!(uni.basename.contains('…'), "got {}", uni.basename);
        assert!(uni.basename.chars().count() <= 10, "got {}", uni.basename);
    }

    #[test]
    fn duplicate_buffer_rows_budget_for_the_difference_before_common_text() {
        let core = SessionCore::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
        );
        let mut frame = core.presented_frame().clone();
        let names = [
            ("book/chapter-01", "chapter-01", "md"),
            ("book/chapter-02", "chapter-02", "md"),
            ("book/chapter-03", "chapter-03", "md"),
            (
                "editions/shared-long-prefix-甲-shared-long-suffix",
                "甲",
                "rs",
            ),
            (
                "editions/shared-long-prefix-乙-shared-long-suffix",
                "乙",
                "rs",
            ),
            ("editions/other", "other", "rs"),
            ("ref/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-A", "A", "txt"),
            ("ref/zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz-B", "B", "txt"),
            ("ref/long-common-directory-prefix-alpha-01", "1", "lua"),
            ("ref/long-common-directory-prefix-alpha-02", "2", "lua"),
            ("ref/long-common-directory-prefix-beta-01", "1", "lua"),
            ("ref/long-common-directory-prefix-beta-02", "2", "lua"),
            ("ref/other", "other", "lua"),
        ];
        Arc::make_mut(&mut frame.tabline).buffers = names
            .iter()
            .zip(1..)
            .map(|((dir, _, ext), buffer)| BufferEntry {
                buffer,
                name: format!(
                    "{dir}/shared-reference-material/extended-illustrated-edition/\
                     an-extraordinarily-long-identical-document-title.{ext}"
                ),
            })
            .collect();

        let layout = SidebarLayout::build(&frame, 600.0, 0.0, DEFAULT_FONT_SIZE_PX);
        assert_eq!(layout.buffers.len(), names.len());
        let mut visible_labels = BTreeSet::new();
        for ((row, entry), (_, expected, ext)) in
            layout.buffers.iter().zip(&frame.tabline.buffers).zip(names)
        {
            let label = &row.label;
            assert_eq!(label.full_name, entry.name);
            assert!(label.basename.ends_with(&format!(".{ext}")));
            assert!(label.truncated);
            let marked = label
                .segments
                .iter()
                .position(|part| part.distinguishing)
                .unwrap();
            let distinguishing = &label.segments[marked];
            let visible = format!(
                "{} {}",
                label.basename,
                label.segments[..=marked]
                    .iter()
                    .map(|part| part.text.as_str())
                    .collect::<String>()
            );
            assert!(
                visible_labels.insert(visible.clone()),
                "duplicate label: {visible}"
            );
            assert!(distinguishing.text.contains(expected), "{label:?}");
            assert!(
                visible.chars().count() - 1 <= BUFFER_LABEL_COLUMNS,
                "distinguishing characters must fit without clipping: {visible}"
            );
        }
    }

    #[test]
    fn wide_sidebar_names_leave_room_for_extensions_and_duplicate_directories() {
        let core = SessionCore::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
        );
        let mut frame = core.presented_frame().clone();
        let tabline = Arc::make_mut(&mut frame.tabline);
        let file = "見積書編集画面支払者確認書鑑定結果記録一覧表明細.rs";
        for (tab, directory) in [(1, "受付"), (2, "経理")] {
            let name = format!("{directory}/{file}");
            tabline.tabs.push(TabEntry {
                tab,
                name: name.clone(),
            });
            tabline.buffers.push(BufferEntry { buffer: tab, name });
        }
        let layout = SidebarLayout::build(&frame, 760.0, 0.0, DEFAULT_FONT_SIZE_PX);
        assert_eq!(layout.tabs.len(), 2);
        for (card, row) in layout.tabs.iter().zip(&layout.buffers) {
            for (label, columns) in [(&card.label, 24), (&row.label, 16)] {
                assert!(label.basename.width() <= columns, "{}", label.basename);
                assert!(label.basename.ends_with("細.rs"));
                assert_eq!(label.basename.matches('…').count(), 1);
                assert!(label.segments[0].distinguishing);
                assert!(label.full_name.ends_with(file));
            }
        }
    }

    #[test]
    fn ellipsized_unicode_basename_keeps_a_long_extension_that_fits() {
        let label = disambiguate_label("src/これは長い名前です.typescript", &[], 14, 18);
        assert_eq!(label.basename, "こ…す.typescript");
        assert_eq!(label.full_name, "src/これは長い名前です.typescript");
        assert!(label.truncated);
    }

    #[test]
    fn inactive_split_desaturates_highlights_and_preserves_a_neutral_canvas() {
        let canvas = Rgb(0x10_10_10);
        assert_eq!(Rgb(0xff_00_00).inactive(canvas), Rgb(0x9b_1c_1c));
        assert_eq!(Rgb(0xff_ff_ff).inactive(canvas), Rgb(0xd5_d5_d5));
        assert_eq!(canvas.inactive(canvas), canvas);
    }

    #[test]
    fn sidebar_theme_enforces_wcag_floors_and_records_fallback_substitutions() {
        let mut core = SessionCore::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
        );
        // Deliberately low-contrast TabLine (grey on nearly identical grey) -> must substitute!
        let mut low_contrast = BTreeMap::new();
        low_contrast.insert("foreground".into(), OptionValue::Int(0x0044_4444));
        low_contrast.insert("background".into(), OptionValue::Int(0x0040_4040));

        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::DefaultColorsSet {
                    fg: 0x00d4_d4d4,
                    bg: 0x0016_181d,
                    sp: 0x00ff_0000,
                },
                RedrawEvent::HlAttrDefine {
                    sign_column: false,
                    id: 10,
                    rgb_attr: low_contrast,
                },
                RedrawEvent::HlGroupSet {
                    name: "TabLine".into(),
                    id: 10,
                },
                RedrawEvent::Flush,
            ],
        });

        let theme = SidebarTheme::resolve(core.presented_frame());
        assert!(
            theme
                .inactive
                .base
                .contrast_ratio(theme.inactive.background)
                >= MIN_CONTRAST_BASE
        );
        assert!(
            theme
                .inactive
                .distinguishing
                .contrast_ratio(theme.inactive.background)
                >= MIN_CONTRAST_DISTINGUISHING
        );
        assert!(
            theme
                .inactive
                .remaining
                .contrast_ratio(theme.inactive.background)
                >= MIN_CONTRAST_REMAINING
        );
        assert!(
            !theme.substitutions.is_empty(),
            "low-contrast theme must expose substitution for inspector"
        );
    }

    #[test]
    fn fourteen_tabs_and_sixty_buffers_keep_fixed_card_geometry_handles_and_snapshots() {
        let mut core = SessionCore::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
        );
        core.step(CoreInput::AsyncCompletion {
            completion: AsyncCompletion::UiAttached,
        });
        core.step(CoreInput::AsyncCompletion {
            completion: AsyncCompletion::EligibilityChecked {
                version: crate::protocol::NvimVersion::new(0, 13, 0, false),
                ui2: Ui2ProbeStatus::Active,
            },
        });

        let tabs: Vec<TabEntry> = (1..=14)
            .map(|i| TabEntry {
                tab: i * 10,
                name: format!("dir{i}/init.lua"),
            })
            .collect();
        let buffers: Vec<BufferEntry> = (1..=60)
            .map(|i| BufferEntry {
                buffer: i,
                name: format!("pkg{i}/mod.rs"),
            })
            .collect();

        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::GridResize {
                    grid: 2,
                    width: 80,
                    height: 22,
                },
                RedrawEvent::WinPos {
                    grid: 2,
                    win: 1000,
                    start_row: 0,
                    start_col: 0,
                    width: 80,
                    height: 22,
                },
                RedrawEvent::GridLine {
                    grid: 2,
                    row: 0,
                    col_start: 0,
                    cells: vec![GridLineCell {
                        text: "fn".into(),
                        hl_id: Some(0),
                        repeat: 1,
                    }],
                    wrap: false,
                },
                RedrawEvent::TablineUpdate {
                    current_tab: 10,
                    tabs: tabs.clone(),
                    current_buffer: 1,
                    buffers: buffers.clone(),
                },
                RedrawEvent::Flush,
            ],
        });

        let layout = SidebarLayout::build(core.presented_frame(), 600.0, 0.0, DEFAULT_FONT_SIZE_PX);
        assert_eq!(layout.tabs.len(), 14);
        assert_eq!(layout.buffers.len(), 60);
        assert!(layout.overflows(), "14 tabs + 60 buffers must scroll");

        // Every tab card keeps fixed height (no shrinking!) and right-aligned 2-digit index.
        assert!(
            layout
                .tabs
                .iter()
                .all(|t| (t.height - TAB_CARD_HEIGHT_PX).abs() < f32::EPSILON)
        );
        assert_eq!(layout.tabs[0].index_label, " 1");
        assert_eq!(layout.tabs[13].index_label, "14");
        assert_eq!(layout.buffers[0].index_label, "   1");
        assert_eq!(layout.buffers[59].index_label, "  60");

        let original = layout.tabs[0].snapshot.as_ref().unwrap();
        assert!(layout.tabs[1].snapshot.is_none());
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::DefaultColorsSet {
                    fg: 0x0011_2233,
                    bg: 0x00ee_ddcc,
                    sp: 0,
                },
                RedrawEvent::Flush,
            ],
        });
        let recolored = &core.presented_frame().tab_snapshots[&10];
        assert_eq!(recolored.fg_rgb, Some(0x0011_2233));
        assert_eq!(recolored.bg_rgb, 0x00ee_ddcc);
        assert_eq!(recolored.windows[0].spans[0].fg_rgb, 0x0011_2233);
        assert_ne!(original.bg_rgb, recolored.bg_rgb);

        let first = SidebarTarget::Tab(10);
        assert_eq!(
            layout.focused_item(&first).unwrap().0.full_name,
            tabs[0].name
        );
        let mut scrolled = layout.clone();
        let top = layout.scroll_thumb().unwrap();
        assert_eq!(top.y, 2.0);
        scrolled.scroll_offset_px = layout.content_height_px - layout.viewport_height_px;
        let bottom = scrolled.scroll_thumb().unwrap();
        assert_eq!(bottom.height, top.height);
        assert!((bottom.y + bottom.height - (layout.viewport_height_px - 2.0)).abs() < 0.001);
        scrolled.scroll_offset_px = layout.tabs[0].y + TAB_CARD_HEIGHT_PX - 10.0;
        assert_eq!(
            scrolled.focus_ring(&first),
            Some(Rect::new(0.0, 0.0, layout.width_px, 10.0))
        );
        scrolled.scroll_offset_px += 10.0;
        assert_eq!(scrolled.focus_ring(&first), None);

        // Hit-testing selects by persistent handle, even after renaming tab 10.
        let hit_tab = layout.hit_test(40.0, layout.tabs[0].y + 10.0);
        assert_eq!(hit_tab, Some(SidebarTarget::Tab(10)));

        let mut renamed_tabs = tabs;
        renamed_tabs[0].name = "renamed/other.lua".to_string();
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::TablineUpdate {
                    current_tab: 10,
                    tabs: renamed_tabs,
                    current_buffer: 1,
                    buffers,
                },
                RedrawEvent::Flush,
            ],
        });
        let layout2 =
            SidebarLayout::build(core.presented_frame(), 600.0, 0.0, DEFAULT_FONT_SIZE_PX);
        assert_eq!(
            layout2.hit_test(40.0, layout2.tabs[0].y + 10.0),
            Some(SidebarTarget::Tab(10))
        );

        let eff = core.step(CoreInput::UserAction {
            action: UserAction::SelectTab { tab: 20 },
        });
        assert_eq!(eff, vec![CoreEffect::SetCurrentTabpage { tab: 20 }]);
    }

    #[test]
    fn keyboard_sidebar_focus_starts_at_current_tab_or_first_available_item() {
        let mut core = SessionCore::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
        );
        core.step(CoreInput::AsyncCompletion {
            completion: AsyncCompletion::UiAttached,
        });
        core.step(CoreInput::AsyncCompletion {
            completion: AsyncCompletion::EligibilityChecked {
                version: crate::protocol::NvimVersion::new(0, 13, 0, false),
                ui2: Ui2ProbeStatus::Active,
            },
        });
        let tabs = vec![
            TabEntry {
                tab: 10,
                name: "a".into(),
            },
            TabEntry {
                tab: 20,
                name: "b".into(),
            },
        ];
        let buffers = vec![BufferEntry {
            buffer: 1,
            name: "x".into(),
        }];
        for (current_tab, tabs, buffers, expected) in [
            (
                20,
                tabs.clone(),
                buffers.clone(),
                Some(SidebarTarget::Tab(20)),
            ),
            (
                99,
                tabs.clone(),
                buffers.clone(),
                Some(SidebarTarget::Tab(10)),
            ),
            (0, vec![], buffers.clone(), Some(SidebarTarget::Buffer(1))),
            (0, vec![], vec![], None),
        ] {
            core.step(CoreInput::RedrawBatch {
                events: vec![
                    RedrawEvent::TablineUpdate {
                        current_tab,
                        tabs,
                        current_buffer: 1,
                        buffers,
                    },
                    RedrawEvent::Flush,
                ],
            });
            assert_eq!(
                core.step(CoreInput::UserAction {
                    action: UserAction::SidebarFocusToggle
                }),
                Vec::new()
            );
            assert_eq!(core.presented_frame().sidebar_focus.focused, expected);
            if expected == Some(SidebarTarget::Tab(20)) {
                core.step(CoreInput::UserAction {
                    action: UserAction::SidebarMove { delta: -2 },
                });
                assert_eq!(
                    core.presented_frame().sidebar_focus.focused,
                    Some(SidebarTarget::Buffer(1))
                );
                core.step(CoreInput::UserAction {
                    action: UserAction::SidebarMove { delta: 1 },
                });
                assert_eq!(
                    core.presented_frame().sidebar_focus.focused,
                    Some(SidebarTarget::Tab(10))
                );
            }
            if expected.is_some() {
                core.step(CoreInput::UserAction {
                    action: UserAction::SidebarFocusToggle,
                });
            }
        }
    }

    #[test]
    fn keyboard_sidebar_navigation_is_handle_keyed_wraps_and_never_leaks_keys_to_nvim() {
        let mut core = SessionCore::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
        );
        core.step(CoreInput::AsyncCompletion {
            completion: AsyncCompletion::UiAttached,
        });
        core.step(CoreInput::AsyncCompletion {
            completion: AsyncCompletion::EligibilityChecked {
                version: crate::protocol::NvimVersion::new(0, 13, 0, false),
                ui2: Ui2ProbeStatus::Active,
            },
        });
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::TablineUpdate {
                    current_tab: 10,
                    tabs: vec![
                        TabEntry {
                            tab: 10,
                            name: "a".into(),
                        },
                        TabEntry {
                            tab: 20,
                            name: "b".into(),
                        },
                    ],
                    current_buffer: 1,
                    buffers: vec![
                        BufferEntry {
                            buffer: 1,
                            name: "x.rs".into(),
                        },
                        BufferEntry {
                            buffer: 2,
                            name: "y.rs".into(),
                        },
                        BufferEntry {
                            buffer: 3,
                            name: "z.rs".into(),
                        },
                    ],
                },
                RedrawEvent::Flush,
            ],
        });

        // Before focus: no sidebar focus in the published frame.
        assert!(core.presented_frame().sidebar_focus.focused.is_none());

        // Toggle -> first tab focused. Emits no effect (nothing sent to Nvim).
        assert_eq!(
            core.step(CoreInput::UserAction {
                action: UserAction::SidebarFocusToggle,
            }),
            Vec::new()
        );
        assert_eq!(
            core.presented_frame().sidebar_focus.focused,
            Some(SidebarTarget::Tab(10))
        );

        // Down x4: tab20 -> buf1 -> buf2 -> buf3; Activate on buffer 3 emits SetCurrentBuf by handle.
        for _ in 0..4 {
            core.step(CoreInput::UserAction {
                action: UserAction::SidebarMove { delta: 1 },
            });
        }
        assert_eq!(
            core.presented_frame().sidebar_focus.focused,
            Some(SidebarTarget::Buffer(3))
        );
        let eff = core.step(CoreInput::UserAction {
            action: UserAction::SidebarActivate,
        });
        assert_eq!(eff, vec![CoreEffect::SetCurrentBuf { buffer: 3 }]);

        // Down once more wraps around to the first tab (fully reachable without a mouse).
        core.step(CoreInput::UserAction {
            action: UserAction::SidebarMove { delta: 1 },
        });
        assert_eq!(
            core.presented_frame().sidebar_focus.focused,
            Some(SidebarTarget::Tab(10))
        );

        // Home/End jump to the first/last item from anywhere.
        core.step(CoreInput::UserAction {
            action: UserAction::SidebarJump { to_first: false },
        });
        assert_eq!(
            core.presented_frame().sidebar_focus.focused,
            Some(SidebarTarget::Buffer(3))
        );
        core.step(CoreInput::UserAction {
            action: UserAction::SidebarJump { to_first: true },
        });
        assert_eq!(
            core.presented_frame().sidebar_focus.focused,
            Some(SidebarTarget::Tab(10))
        );

        // A focused handle that vanished from the tabline activates nothing (no wrong selection).
        core.step(CoreInput::UserAction {
            action: UserAction::SidebarMove { delta: 1 },
        });
        assert_eq!(
            core.presented_frame().sidebar_focus.focused,
            Some(SidebarTarget::Tab(20))
        );
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::TablineUpdate {
                    current_tab: 10,
                    tabs: vec![TabEntry {
                        tab: 10,
                        name: "a".into(),
                    }],
                    current_buffer: 1,
                    buffers: vec![BufferEntry {
                        buffer: 1,
                        name: "x.rs".into(),
                    }],
                },
                RedrawEvent::Flush,
            ],
        });
        assert_eq!(
            core.step(CoreInput::UserAction {
                action: UserAction::SidebarActivate,
            }),
            Vec::new(),
            "stale focus must not select a different object"
        );

        assert!(core.presented_frame().sidebar_focus.focused.is_none());
        core.step(CoreInput::UserAction {
            action: UserAction::SidebarFocusToggle,
        });
        assert_eq!(
            core.presented_frame().sidebar_focus.focused,
            Some(SidebarTarget::Buffer(1))
        );

        // Toggle again -> released, keys flow back to Nvim.
        core.step(CoreInput::UserAction {
            action: UserAction::SidebarFocusToggle,
        });
        assert!(core.presented_frame().sidebar_focus.focused.is_none());
        let eff = core.step(CoreInput::UserAction {
            action: UserAction::KeyInput { keys: "j".into() },
        });
        assert_eq!(eff, vec![CoreEffect::SendInput { keys: "j".into() }]);
    }
}
