//! Protocol-authoritative cell placement and glyph painting for GPUI 0.3.
//!
//! Every cell in a Neovim linegrid row is positioned strictly at
//! `row_origin_x + col * cell_width`, regardless of fallback font advances
//! (CJK wide characters, emoji, Nerd Font icons).

use std::collections::HashMap;
use std::sync::Arc;

use gpui::{
    App, Bounds, Font, FontFallbacks, FontFeatures, FontId, FontStyle, FontWeight, Hsla,
    PathBuilder, Pixels, Point, ShapedLine, SharedString, Size, TextRun, Window, fill, point, px,
    size,
};
use nina_core::font::{GridFace, GuifontCandidate};
use nina_core::presentation::scene::{CellMetrics, Rect, TiledWindowSurface};
use nina_core::presentation::sidebar::Rgb;
use nina_core::protocol::HlAttr;
use nina_core::state::{CursorPosition, Grid, GridCell, PresentedFrame};
use nina_core::typography::Ink;
use smol_str::SmolStr;

const MAX_GLYPH_CACHE_ENTRIES: usize = 4096;

// One immutable snapshot per resolved role. Keep it alive while cached so
// cell lookups never hash whole style maps or alias a reused allocation.
#[derive(Debug, Clone)]
struct InkKey(Arc<Ink>);

impl PartialEq for InkKey {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for InkKey {}

impl std::hash::Hash for InkKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::ptr::hash(Arc::as_ptr(&self.0), state);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct GlyphKey {
    family: SmolStr,
    fallbacks: [Option<SmolStr>; 2],
    user_fallbacks: Option<FontFallbacks>,
    ink: Option<InkKey>,
    bold: bool,
    italic: bool,
    size_bits: u32,
    text: SmolStr,
}

#[derive(Debug)]
struct CachedGlyph {
    line: ShapedLine,
    missing: bool,
    scales: Vec<(FontId, u16)>,
    ink_fit: Option<(InkCell, Option<InkFit>)>,
}

/// Native rasterizer shared by GPUI's text system and Nina's icon fitting.
pub struct GridRasterizer(pub Arc<dyn gpui::PlatformTextSystem>);

impl gpui::Global for GridRasterizer {}

#[derive(Debug, Clone, Copy, PartialEq)]
struct InkCell {
    dpi: f32,
    span: Size<f32>,
    dilation: u8,
}

#[derive(Debug, Clone, Copy)]
struct InkFit {
    size: Pixels,
    offset: Point<f32>,
}

/// Shaping evidence from the glyphs submitted by the grid painter, not a font request.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) enum FontEvidence {
    #[default]
    Unknown,
    MissingGlyph,
    Shaped {
        faces: Vec<(FontId, Option<SharedString>, Pixels, u16)>,
        /// Why the painted ink differs from the request: fitted to the cell, a weight
        /// that the host rounded to another installed face, `wght` under bold.
        reasons: Vec<nina_core::typography::Reason>,
    },
}

/// Palette and shaping observed at the grid layer, before cursor and effect overlays.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct CellEvidence {
    pub(crate) font: FontEvidence,
    pub(crate) colors: Option<(Rgb, Rgb)>,
}

/// A single inspector-selected chrome label. Never retain the shaped text.
#[derive(Clone, PartialEq)]
pub(crate) struct ChromeSample {
    pub id: nina_core::inspection::ObjectId,
    pub choice: Option<usize>,
    pub ink: Option<ChromeInk>,
}

#[derive(Clone, PartialEq)]
pub(crate) struct ChromeInk {
    pub submitted: SharedString,
    pub size: f32,
    pub font: FontEvidence,
    pub active: bool,
    pub colors: (Rgb, Rgb),
}

#[derive(Debug)]
struct RowSample {
    grid: Arc<Grid>,
    row: u32,
    evidence: Vec<CellEvidence>,
}

/// Bounded per-cell shaped-glyph cache eliminating redundant `shape_line` calls on steady frames.
#[derive(Default)]
pub struct GlyphCache {
    entries: HashMap<GlyphKey, CachedGlyph>,
    installed: Option<Vec<String>>,
    row_sample: Option<RowSample>,
    pub(crate) chrome_sample: Option<ChromeSample>,
    rasterizer: Option<Arc<dyn gpui::PlatformTextSystem>>,
}

impl GlyphCache {
    /// Creates a new [`GlyphCache`] with upfront reusable capacity.
    pub fn new() -> Self {
        Self {
            entries: HashMap::with_capacity(512),
            ..Self::default()
        }
    }

    /// Observes one grid row during the next paint without changing shaping policy.
    pub(crate) fn sample_row(&mut self, frame: &PresentedFrame, target: CursorPosition) {
        self.row_sample = frame.grids.get(&target.grid).and_then(|grid| {
            let row = grid.row_slice(target.row)?;
            Some(RowSample {
                grid: Arc::clone(grid),
                row: target.row,
                evidence: vec![CellEvidence::default(); row.len()],
            })
        });
    }

    /// Ends the current observation, leaving skipped cells unknown.
    pub(crate) fn take_row_sample(&mut self) -> Vec<CellEvidence> {
        self.row_sample
            .take()
            .map_or_else(Vec::new, |sample| sample.evidence)
    }

    /// Uses the same platform rasterizer as the window so shaped font IDs remain valid.
    pub(crate) fn for_app(cx: &App) -> Self {
        let mut cache = Self::new();
        cache.rasterizer = cx.try_global::<GridRasterizer>().map(|r| r.0.clone());
        cache
    }

    /// Returns a cached [`ShapedLine`] for plain text, shaping once on miss.
    pub fn get_or_shape(
        &mut self,
        window: &Window,
        family: &str,
        bold: bool,
        italic: bool,
        font_size_px: f32,
        text: &SmolStr,
    ) -> &ShapedLine {
        &self
            .shape(
                window.text_system(),
                family,
                [None, None],
                None,
                None,
                GridFace { bold, italic },
                font_size_px,
                text,
            )
            .line
    }

    // A family can be installed but usable only as a fallback (e.g. symbol-only on Linux).
    pub(crate) fn can_use_primary_font(&self, family: &str) -> bool {
        self.rasterizer
            .as_ref()
            .is_none_or(|platform| platform.font_id(&gpui::font(family.to_owned())).is_ok())
    }

    fn shape_cell(
        &mut self,
        system: &gpui::WindowTextSystem,
        grid_font: GridFont<'_>,
        attr: Option<&HlAttr>,
        is_wide: bool,
        text: &SmolStr,
    ) -> &mut CachedGlyph {
        let (family, size, face) = grid_font.for_span(is_wide, attr);
        // GPUI falls back to its own default when the requested family cannot load,
        // bypassing that family's custom cascade. Skip uninstalled highlight families.
        let highlight = attr.and_then(|attr| attr.font.as_deref()).and_then(|name| {
            self.installed
                .get_or_insert_with(|| system.all_font_names())
                .iter()
                .find(|installed| installed.eq_ignore_ascii_case(name))
                .map(SmolStr::new)
        });
        let regular = (family != grid_font.family).then_some(grid_font.family);
        let (family, fallbacks) = if let Some(highlight) = highlight.as_deref() {
            (highlight, [Some(family), regular])
        } else {
            (family, [regular, None])
        };
        self.shape(
            system,
            family,
            fallbacks,
            grid_font.fallbacks,
            grid_font.ink,
            face,
            size,
            text,
        )
    }

    #[expect(clippy::too_many_arguments, reason = "explicit cache-key inputs")]
    fn shape(
        &mut self,
        system: &gpui::WindowTextSystem,
        family: &str,
        fallbacks: [Option<&str>; 2],
        user_fallbacks: Option<&FontFallbacks>,
        ink: Option<&Arc<Ink>>,
        face: GridFace,
        font_size_px: f32,
        text: &SmolStr,
    ) -> &mut CachedGlyph {
        let key = GlyphKey {
            family: SmolStr::new(family),
            fallbacks: fallbacks.map(|name| name.map(SmolStr::new)),
            user_fallbacks: user_fallbacks.cloned(),
            ink: ink.cloned().map(InkKey),
            bold: face.bold,
            italic: face.italic,
            size_bits: font_size_px.to_bits(),
            text: text.clone(),
        };
        if self.entries.len() >= MAX_GLYPH_CACHE_ENTRIES && !self.entries.contains_key(&key) {
            self.entries.clear();
        }
        self.entries.entry(key).or_insert_with(|| {
            let mut font = configured_font(family, face, ink.map(AsRef::as_ref));
            if fallbacks[0].is_some() || user_fallbacks.is_some() {
                font.fallbacks = Some(FontFallbacks::from_fonts(
                    fallbacks
                        .into_iter()
                        .flatten()
                        .chain(
                            user_fallbacks
                                .into_iter()
                                .flat_map(FontFallbacks::fallback_list)
                                .map(String::as_str),
                        )
                        .chain([DEFAULT_FONT_FAMILY, ICON_FAMILY])
                        .filter(|fallback| !fallback.eq_ignore_ascii_case(family))
                        .map(str::to_owned)
                        .collect(),
                ));
            }
            // GPUI only reverse-maps directly resolved descriptors. Register the
            // configured fallback faces without nested cascades, then trust only
            // actual shaped run IDs, never codepoint ranges or fallback position.
            let scales = ink.filter(|ink| !ink.fallback_scales.is_empty());
            if let Some(ink) = scales {
                for name in font.fallbacks.iter().flat_map(FontFallbacks::fallback_list) {
                    if ink.fallback_scales.contains_key(name) {
                        let mut probe = configured_font(name, GridFace::default(), None);
                        probe.fallbacks = None;
                        probe.features = font.features.clone();
                        system.resolve_font(&probe);
                        probe.weight = font.weight;
                        probe.style = font.style;
                        system.resolve_font(&probe);
                    }
                }
            }
            let run = TextRun {
                len: text.len(),
                font,
                color: gpui::white(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let line = system.shape_line(
                SharedString::from(text.as_str().to_string()),
                px(font_size_px),
                &[run],
                None,
            );
            let mut glyphs = line.runs.iter().flat_map(|run| &run.glyphs).peekable();
            let missing = glyphs.peek().is_none() || glyphs.any(|glyph| glyph.id.0 == 0);
            let mut matched = Vec::new();
            if let Some(ink) = scales {
                for run in &line.runs {
                    if let Some(actual) = system.get_font_for_id(run.font_id)
                        && !actual.family.eq_ignore_ascii_case(family)
                        && let Some(&pct) = ink.fallback_scales.get(actual.family.as_str())
                    {
                        matched.push((run.font_id, pct));
                    }
                }
            }
            CachedGlyph {
                line,
                missing,
                scales: matched,
                ink_fit: None,
            }
        })
    }
}

fn ink_raster_bounds(
    rasterizer: &dyn gpui::PlatformTextSystem,
    params: &gpui::RenderGlyphParams,
) -> Option<Bounds<gpui::DevicePixels>> {
    let bounds = rasterizer.glyph_raster_bounds(params).ok()?;
    if bounds.is_empty() {
        return None;
    }
    // Linux retains the bitmap until consumed; sizing probes are not atlas lookups.
    rasterizer.rasterize_glyph(params, bounds).ok()?;
    Some(bounds)
}

/// A ratio at or below one as whole percent, for the inspector's fitting note.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a ratio in 0..=1 rounded to a whole percent"
)]
fn whole_percent(ratio: f32) -> u16 {
    (ratio.clamp(0.0, 1.0) * 100.0).round() as u16
}

fn run_percent(scales: &[(FontId, u16)], id: FontId) -> u16 {
    scales
        .iter()
        .find(|(font, _)| *font == id)
        .map_or(100, |(_, pct)| *pct)
}

fn run_size(base: Pixels, percent: u16) -> Pixels {
    base * (f32::from(percent) / 100.0)
}

fn device_offset(position: Point<Pixels>, size: Pixels, base: Pixels, dpi: f32) -> Point<f32> {
    let factor = f32::from(size) / f32::from(base) * dpi;
    position.map(|p| (f32::from(p) * factor).round())
}

#[expect(
    clippy::cast_precision_loss,
    reason = "glyph extents are small device pixel counts"
)]
fn cluster_bounds(
    rasterizer: &dyn gpui::PlatformTextSystem,
    line: &ShapedLine,
    scales: &[(FontId, u16)],
    cell: InkCell,
    base: Pixels,
) -> Option<Bounds<f32>> {
    let mut union: Option<Bounds<f32>> = None;
    for run in &line.runs {
        let font_size = run_size(base, run_percent(scales, run.font_id));
        for glyph in &run.glyphs {
            let mut params = gpui::RenderGlyphParams {
                font_id: run.font_id,
                glyph_id: glyph.id,
                font_size,
                subpixel_variant: point(0, 0),
                scale_factor: cell.dpi,
                is_emoji: glyph.is_emoji,
                subpixel_rendering: false,
                dilation: cell.dilation,
            };
            let mut ink = ink_raster_bounds(rasterizer, &params)?;
            if !glyph.is_emoji
                && rasterizer.recommended_rendering_mode(run.font_id, font_size)
                    == gpui::TextRenderingMode::Subpixel
            {
                params.subpixel_rendering = true;
                ink = ink.union(&ink_raster_bounds(rasterizer, &params)?);
            }
            let bounds = Bounds {
                origin: ink.origin.map(|p| p.0 as f32)
                    + device_offset(glyph.position, font_size, line.font_size, cell.dpi),
                size: ink.size.map(|p| p.0 as f32),
            };
            union = Some(union.map_or(bounds, |previous| previous.union(&bounds)));
        }
    }
    union
}

// Measure all runs together so combining marks retain their offsets and a
// large fallback cannot spill into a continuation or a neighboring cell.
fn fit_ink(
    rasterizer: &dyn gpui::PlatformTextSystem,
    line: &ShapedLine,
    scales: &[(FontId, u16)],
    cell: InkCell,
) -> Option<InkFit> {
    let mut lo = px(0.0);
    let mut hi = line.font_size;
    let mut candidate = hi;
    let mut best = None;
    for _ in 0..8 {
        if let Some(bounds) = cluster_bounds(rasterizer, line, scales, cell, candidate) {
            let w = bounds.size.width;
            let h = bounds.size.height;
            if w <= cell.span.width && h <= cell.span.height {
                best = Some(InkFit {
                    size: candidate,
                    offset: point(
                        ((cell.span.width - w) * 0.5).floor() - bounds.origin.x,
                        ((cell.span.height - h) * 0.5).floor() - bounds.origin.y,
                    ),
                });
                lo = candidate;
            } else {
                hi = candidate;
            }
        } else {
            // At a tiny size hinting can erase a glyph; try larger, not smaller.
            lo = candidate;
        }
        if hi - lo <= px(0.25 / cell.dpi) {
            break;
        }
        candidate = (lo + hi) * 0.5;
    }
    best
}

/// Default monospace font family requested from the host font system (single source: `nina_core::font`).
pub const DEFAULT_FONT_FAMILY: &str = nina_core::font::DEFAULT_FONT_FAMILY;

/// Default base font size in logical pixels (single source: `nina_core::font`).
pub const DEFAULT_FONT_SIZE_PX: f32 = nina_core::font::DEFAULT_FONT_SIZE_PX;

/// Converts a 24-bit [`Rgb`] and opacity `[0.0, 1.0]` into a GPUI [`Hsla`] color.
pub fn rgb_to_hsla(rgb: Rgb, alpha: f32) -> Hsla {
    let mut color: Hsla = gpui::rgb(rgb.0).into();
    color.a = alpha.clamp(0.0, 1.0);
    color
}

/// Converts a [`Rect`] into GPUI [`Bounds<Pixels>`].
pub fn rect_to_bounds(rect: Rect) -> Bounds<Pixels> {
    Bounds {
        origin: point(px(rect.x), px(rect.y)),
        size: size(px(rect.width.max(0.0)), px(rect.height.max(0.0))),
    }
}

const ICON_FAMILY: &str = "Symbols Nerd Font Mono";

/// Register all bundled static Nugu families and `Symbols Nerd Font Mono` faces before opening a window.
/// Installed families take precedence. A platform rejection leaves system fallback available.
pub fn install_fonts(system: &gpui::TextSystem) {
    use std::borrow::Cow;
    let installed = system.all_font_names();
    let mut fonts: Vec<Cow<'static, [u8]>> = Vec::new();
    for face in crate::nugu::FACES {
        if !face.variable && !installed.iter().any(|name| name == face.family) {
            fonts.push(Cow::Borrowed(face.bytes()));
        }
    }
    if !installed.iter().any(|name| name == ICON_FAMILY) {
        fonts.push(Cow::Borrowed(include_bytes!(
            "../fonts/SymbolsNerdFontMono-Regular.ttf"
        )));
    }
    if !fonts.is_empty()
        && let Err(error) = system.add_fonts(fonts)
    {
        tracing::warn!(%error, "could not register bundled fonts");
    }
}

/// Builds a GPUI [`Font`] from family name and highlight style flags.
pub fn make_font(family: &str, bold: bool, italic: bool) -> Font {
    static FALLBACKS: std::sync::LazyLock<FontFallbacks> = std::sync::LazyLock::new(|| {
        FontFallbacks::from_fonts(vec![DEFAULT_FONT_FAMILY.into(), ICON_FAMILY.into()])
    });
    Font {
        family: SharedString::from(family.to_string()),
        features: FontFeatures::default(),
        fallbacks: Some(FALLBACKS.clone()),
        weight: if bold {
            FontWeight::BOLD
        } else {
            FontWeight::NORMAL
        },
        style: if italic {
            FontStyle::Italic
        } else {
            FontStyle::Normal
        },
    }
}

fn configured_font(family: &str, face: GridFace, ink: Option<&Ink>) -> Font {
    let mut font = make_font(family, face.bold, face.italic);
    if let Some(ink) = ink {
        if let Some(weight) = ink.weight(face) {
            font.weight = FontWeight(f32::from(weight));
        }
        if !ink.features.is_empty() {
            font.features = FontFeatures(Arc::new(
                ink.features
                    .iter()
                    .map(|(tag, enabled)| (tag.clone(), u32::from(*enabled)))
                    .collect(),
            ));
        }
    }
    font
}

/// Host-selected grid font. All cells retain the measured primary advance.
#[derive(Clone, Copy)]
pub struct GridFont<'a> {
    /// Installed primary family.
    pub family: &'a str,
    /// Host-resolved options for this role. Absent for legacy sessions.
    pub ink: Option<&'a Arc<Ink>>,
    /// Logical text size.
    pub size_px: f32,
    /// Base emphasis before highlight attributes.
    pub face: GridFace,
    /// Later available `'guifont'` families in user order, before bundled fallback.
    pub fallbacks: Option<&'a FontFallbacks>,
    /// Installed wide candidate, used only for protocol cells with a continuation.
    /// It affects glyph ink, never the primary cell metrics.
    pub wide: Option<&'a GuifontCandidate>,
}

impl<'a> GridFont<'a> {
    /// Apply the role's recorded ink without changing the grid's metrics or wide face.
    pub(crate) fn for_role(
        self,
        frame: &'a PresentedFrame,
        role: nina_core::typography::Role,
        fallbacks: Option<&'a FontFallbacks>,
    ) -> Self {
        use nina_core::typography::Role;
        if let Some(font) = frame.role_fonts.get(&role)
            && let Some(family) = font.families.first()
        {
            Self {
                family,
                ink: Some(&font.ink),
                size_px: font.size_px,
                face: font.face,
                fallbacks,
                ..self
            }
        } else if frame.role_fonts.is_empty() && matches!(role, Role::Sidebar | Role::Completion) {
            // With no declarations, keep the original regular chrome face.
            Self {
                face: GridFace::default(),
                fallbacks: None,
                ..self
            }
        } else {
            self
        }
    }

    /// Family for the final emphasis, before explicit wide and highlight font overrides.
    fn family_for(self, face: GridFace) -> &'a str {
        self.ink
            .and_then(|ink| ink.faces.get(&face.into()))
            .map_or(self.family, String::as_str)
    }

    pub(crate) fn styled(self, bold: bool) -> Font {
        let face = GridFace {
            bold: bold || self.face.bold,
            ..self.face
        };
        configured_font(self.family_for(face), face, self.ink.map(AsRef::as_ref))
    }

    /// Base font request after emphasis, before the highlight family override.
    pub(crate) fn for_span(self, is_wide: bool, attr: Option<&HlAttr>) -> (&'a str, f32, GridFace) {
        if let Some(font) = self.wide.filter(|_| is_wide) {
            (
                font.family.as_str(),
                font.height_pt.map_or(self.size_px, |pt| pt * 4.0 / 3.0),
                GridFace {
                    bold: font.bold,
                    italic: font.italic,
                }
                .highlighted(attr),
            )
        } else {
            let face = self.face.highlighted(attr);
            (self.family_for(face), self.size_px, face)
        }
    }
}

/// Measures primary monospace [`CellMetrics`] via GPUI's active `WindowTextSystem`.
pub fn measure_cell_metrics(
    window: &Window,
    grid_font: GridFont<'_>,
    linespace_px: f32,
) -> CellMetrics {
    measure_font_metrics(
        window,
        grid_font.styled(false),
        grid_font.size_px,
        linespace_px,
    )
}

/// Measures the nominal advance and row pitch of a configured surface font.
pub(crate) fn measure_font_metrics(
    window: &Window,
    font: Font,
    font_size_px: f32,
    linespace_px: f32,
) -> CellMetrics {
    let run = TextRun {
        len: 1,
        font,
        color: gpui::white(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let shaped =
        window
            .text_system()
            .shape_line(SharedString::from("M"), px(font_size_px), &[run], None);
    let cell_width = f32::from(shaped.width).max(1.0);
    let line_height = (font_size_px * 1.45).round() + linespace_px;
    CellMetrics {
        cell_width,
        line_height: line_height.max(1.0),
    }
}

/// Deterministic record of one protocol-positioned cell shaped through GPUI.
#[derive(Debug, Clone, PartialEq)]
pub struct PositionedCell {
    /// Zero-based protocol column index.
    pub col: u32,
    /// Protocol X origin in logical pixels (`row_origin_x + col * cell_width`).
    pub x_px: f32,
    /// Protocol Y origin in logical pixels.
    pub y_px: f32,
    /// Allocated protocol cell span width (`cell_width`, or `2 * cell_width` for wide glyphs).
    pub span_width_px: f32,
    /// Cell UTF-8 text.
    pub text: String,
    /// `true` when followed by an empty continuation cell (`""`).
    pub is_wide: bool,
    /// Shaped advance width reported by GPUI's text system for this cell's cluster.
    pub shaped_advance_px: f32,
    /// Number of shaped glyphs emitted for this cell.
    pub glyph_count: usize,
}

/// Shapes a single grid row through GPUI's `WindowTextSystem` and computes exact protocol-locked
/// cell origins without painting.
///
/// Uses the same shaping path as [`paint_grid_row`] for cell-alignment verification.
pub fn layout_row_cells(
    window: &Window,
    row: &[GridCell],
    row_origin_x: f32,
    row_origin_y: f32,
    metrics: CellMetrics,
    grid_font: GridFont<'_>,
    hl_attrs: &std::collections::BTreeMap<u64, HlAttr>,
) -> Vec<PositionedCell> {
    let mut out = Vec::new();
    let mut cache = GlyphCache::new();
    for (idx, cell) in row.iter().enumerate() {
        if cell.text.is_empty() {
            // Empty right-half continuation of a double-width glyph: never paint or shift.
            continue;
        }
        let col = u32::try_from(idx).unwrap_or(u32::MAX);
        #[expect(
            clippy::cast_precision_loss,
            reason = "grid column indices fit cleanly in exact f32 integer range"
        )]
        let x_px = row_origin_x + (col as f32) * metrics.cell_width;
        let is_wide = row.get(idx + 1).is_some_and(|next| next.text.is_empty());
        let span_width_px = if is_wide {
            metrics.cell_width * 2.0
        } else {
            metrics.cell_width
        };

        if cell.text == " " {
            out.push(PositionedCell {
                col,
                x_px,
                y_px: row_origin_y,
                span_width_px,
                text: cell.text.to_string(),
                is_wide,
                shaped_advance_px: metrics.cell_width,
                glyph_count: 0,
            });
            continue;
        }

        let attr = hl_attrs.get(&cell.hl_id);
        let shaped = &cache
            .shape_cell(window.text_system(), grid_font, attr, is_wide, &cell.text)
            .line;
        let glyph_count: usize = shaped.runs.iter().map(|r| r.glyphs.len()).sum();
        out.push(PositionedCell {
            col,
            x_px,
            y_px: row_origin_y,
            span_width_px,
            text: cell.text.to_string(),
            is_wide,
            shaped_advance_px: f32::from(shaped.width),
            glyph_count,
        });
    }
    out
}

/// Distinguishes translucent surfaces from opaque, muted editor splits.
#[derive(Clone, Copy)]
pub enum GridPaint<'a> {
    /// Resolve blended ordinary cells against lower scene layers, not the panel fill.
    Float {
        /// Geometry for this paint.
        scene: &'a nina_core::presentation::scene::PresentationScene,
        /// Published grids and highlights for this scene.
        frame: &'a PresentedFrame,
        /// Ordinary float being drawn.
        surface: &'a nina_core::presentation::scene::FloatingSurface,
        /// Completion span, only on its own row.
        word: Option<nina_core::presentation::scene::CompletionWord>,
    },
    /// Preserve highlight colors at this opacity (0 to 1).
    Opacity(f32),
    /// Desaturate against the workspace canvas without showing underlying grids.
    Inactive(Rgb),
    /// Opaque grid with the completed span joined to its menu.
    Completing(nina_core::presentation::scene::CompletionWord),
    /// Repaint the glyph within a clipped caret, over an already painted cursor background.
    Cursor {
        /// Ink color within the caret bounds.
        foreground: Rgb,
        /// Opacity of the painted ink (0 to 1).
        alpha: f32,
    },
}

impl GridPaint<'_> {
    fn palette(self, rgb: Rgb) -> Rgb {
        match self {
            Self::Inactive(canvas) => rgb.inactive(canvas),
            _ => rgb,
        }
    }

    fn color(self, rgb: Rgb) -> Hsla {
        let alpha = match self {
            Self::Opacity(alpha) | Self::Cursor { alpha, .. } => alpha,
            _ => 1.0,
        };
        rgb_to_hsla(self.palette(rgb), alpha)
    }
}

// U+2592 is a cell-wide, 50% checker rather than a font outline. Use an even
// number of rows so adjacent signs meet with the same pattern at any linespace.
fn shade_tiles(cell: Rect, dpi: f32) -> impl Iterator<Item = Rect> {
    let x = move |n: f32| ((cell.x + cell.width * (n / 4.0)) * dpi).round() / dpi;
    let y = move |n: f32| ((cell.y + cell.height * (n / 8.0)) * dpi).round() / dpi;
    (0_u8..8).flat_map(move |row| {
        let col = f32::from(row % 2);
        let top = y(f32::from(row));
        let height = y(f32::from(row + 1)) - top;
        [col, col + 2.0].into_iter().map(move |col| {
            let left = x(col);
            Rect::new(left, top, x(col + 1.0) - left, height)
        })
    })
}

// Light box-drawing glyphs must reach the cell edges, even when Nvim's
// linespace or the selected font leaves gaps between font outlines.
fn box_strokes(text: &str, cell: Rect, dpi: f32) -> Option<impl Iterator<Item = Rect>> {
    let (left, right, up, down) = match text {
        "─" => (true, true, false, false),
        "│" => (false, false, true, true),
        "┌" => (false, true, false, true),
        "┐" => (true, false, false, true),
        "└" => (false, true, true, false),
        "┘" => (true, false, true, false),
        "┬" => (true, true, false, true),
        "┴" => (true, true, true, false),
        "├" => (false, true, true, true),
        "┤" => (true, false, true, true),
        "┼" => (true, true, true, true),
        _ => return None,
    };
    let snap = |p: f32| (p * dpi).round();
    let x0 = snap(cell.x);
    let x1 = snap(cell.x + cell.width);
    let y0 = snap(cell.y);
    let y1 = snap(cell.y + cell.height);
    let weight = dpi.round().max(1.0);
    let w = weight.min(x1 - x0);
    let h = weight.min(y1 - y0);
    let x = ((x0 + x1 - w) * 0.5).floor();
    let y = ((y0 + y1 - h) * 0.5).floor();
    let rect = |x0: f32, y0: f32, x1: f32, y1: f32| {
        Rect::new(x0 / dpi, y0 / dpi, (x1 - x0) / dpi, (y1 - y0) / dpi)
    };
    if !(left || right) {
        return Some(
            [Some(rect(x, y0, x + w, y1)), None, None]
                .into_iter()
                .flatten(),
        );
    }
    let main = rect(
        if left { x0 } else { x },
        y,
        if right { x1 } else { x + w },
        y + h,
    );
    // Avoid painting the joint twice on translucent surfaces.
    Some(
        [
            Some(main),
            up.then(|| rect(x, y0, x + w, y)),
            down.then(|| rect(x, y + h, x + w, y1)),
        ]
        .into_iter()
        .flatten(),
    )
}

/// Paints a single Neovim grid row directly via GPUI `paint_quad` + `paint_glyph`/`paint_emoji`,
/// locking every cell origin strictly to `row_origin_x + col * metrics.cell_width`.
#[expect(
    clippy::too_many_arguments,
    reason = "immediate-mode cell painter passing explicit theme and geometry without global state"
)]
pub fn paint_grid_row(
    window: &mut Window,
    glyph_cache: &mut GlyphCache,
    row: &[GridCell],
    row_origin_x: f32,
    row_origin_y: f32,
    col_start: u32,
    max_cols: u32,
    metrics: CellMetrics,
    grid_font: GridFont<'_>,
    default_ink: Rgb,
    default_canvas: Rgb,
    paint: GridPaint<'_>,
    hl_attrs: &std::collections::BTreeMap<u64, HlAttr>,
) {
    let start_idx = col_start as usize;
    let end_idx = start_idx.saturating_add(max_cols as usize).min(row.len());
    let slice = if start_idx < row.len() {
        &row[start_idx..end_idx]
    } else {
        return;
    };

    let rasterizer = glyph_cache.rasterizer.clone();
    let dpi = window.scale_factor();
    // Match the exact grid row, not similar text in another panel or an outgoing scroll row.
    let mut sample = glyph_cache.row_sample.take_if(|sample| {
        !matches!(paint, GridPaint::Cursor { .. })
            && sample
                .grid
                .row_slice(sample.row)
                .is_some_and(|target| std::ptr::eq(row, target))
    });

    let colors = RowColors {
        hl_attrs,
        ink: default_ink,
        canvas: default_canvas,
        last: std::cell::Cell::new(None),
    };
    // Converting a color is costly next to painting one cell; runs share it.
    let mut last_background: Option<(Rgb, Hsla)> = None;
    let mut background_color = |bg: Rgb| match last_background {
        Some((rgb, color)) if rgb == bg => color,
        _ => {
            let color = paint.color(bg);
            last_background = Some((bg, color));
            color
        }
    };
    let mut last_ink: Option<(Rgb, Hsla)> = None;
    #[expect(
        clippy::cast_precision_loss,
        reason = "grid column indices fit cleanly in exact f32 integer range"
    )]
    let x_of = |rel_idx: usize| row_origin_x + (rel_idx as f32) * metrics.cell_width;
    // Columns before this one lie under an already painted background run.
    let mut covered = 0;
    let mut transmitted_tail = false;
    for (rel_idx, cell) in slice.iter().enumerate() {
        if std::mem::take(&mut transmitted_tail) || cell.text.is_empty() {
            continue;
        }
        let cell_x = x_of(rel_idx);
        let r = colors.resolve(
            row,
            start_idx + rel_idx,
            cell_x,
            row_origin_y,
            metrics,
            paint,
        );
        transmitted_tail = r.transmits_tail;
        let span_w = r.span(metrics);
        // One quad per run of equal background, painted before the run's
        // glyphs: a quad per cell made up most of a frame's primitives, each
        // inserted into GPUI's bounds tree. The run covers the same area as
        // the cells' former quads, but no longer clips ink overhanging into
        // the next cell of the run, as default-background text never did.
        if rel_idx >= covered
            && let Some(bg) = r.background
        {
            let color = background_color(bg);
            let (next, last, last_wide) = background_run(slice, rel_idx, r.is_wide, |col| {
                let n = colors.resolve(
                    row,
                    start_idx + col,
                    x_of(col),
                    row_origin_y,
                    metrics,
                    paint,
                );
                (n.background.map(&mut background_color) == Some(color)).then_some(n.is_wide)
            });
            let end = x_of(last)
                + if last_wide {
                    metrics.cell_width * 2.0
                } else {
                    metrics.cell_width
                };
            paint_background(window, cell_x, end, row_origin_y, metrics, color);
            covered = next;
        }
        let (cell, attr, is_wide, fg_rgb, background, special) = (
            r.cell,
            r.attr,
            r.is_wide,
            r.foreground,
            r.background,
            r.special,
        );
        if let Some(sample) = &mut sample {
            let colors = (
                paint.palette(fg_rgb),
                paint.palette(background.unwrap_or(default_canvas)),
            );
            let col = start_idx + rel_idx;
            sample.evidence[col].colors = Some(colors);
            if is_wide {
                sample.evidence[col + 1].colors = Some(colors);
            }
        }
        // Lines overlap the next cell by half a pixel against seams, but only
        // where they continue: the run's background no longer covers them.
        let lines = |attr: Option<&HlAttr>| attr.map(|a| (a.underline, a.strikethrough));
        let overlap = if lines(attr).is_some_and(|l| l != (false, false)) {
            let next = rel_idx + if is_wide { 2 } else { 1 };
            let continues = slice.get(next).is_some_and(|cell| !cell.text.is_empty())
                && lines(
                    colors
                        .resolve(
                            row,
                            start_idx + next,
                            x_of(next),
                            row_origin_y,
                            metrics,
                            paint,
                        )
                        .attr,
                ) == lines(attr);
            if continues { 0.5 } else { 0.0 }
        } else {
            0.0
        };
        paint_cell_decorations(
            window,
            attr,
            cell_x,
            row_origin_y,
            span_w,
            overlap,
            special.unwrap_or(fg_rgb),
            metrics,
            paint,
        );

        if cell.text == " " {
            continue;
        }

        let color = match last_ink {
            Some((rgb, color)) if rgb == fg_rgb => color,
            _ => {
                let color = paint.color(fg_rgb);
                last_ink = Some((fg_rgb, color));
                color
            }
        };
        if cell.text == "▒" {
            let bounds = Rect::new(cell_x, row_origin_y, span_w, metrics.line_height);
            for tile in shade_tiles(bounds, dpi) {
                window.paint_quad(fill(rect_to_bounds(tile), color));
            }
            continue;
        }
        if cell.text.len() == 3 && attr.is_none_or(|attr| attr.font.is_none()) {
            #[expect(clippy::cast_precision_loss, reason = "grid column indices fit in f32")]
            let next_col = (rel_idx + if is_wide { 2 } else { 1 }) as f32;
            let right = row_origin_x + next_col * metrics.cell_width;
            let bounds = Rect::new(cell_x, row_origin_y, right - cell_x, metrics.line_height);
            if let Some(strokes) = box_strokes(&cell.text, bounds, dpi) {
                for stroke in strokes {
                    window.paint_quad(fill(rect_to_bounds(stroke), color));
                }
                continue;
            }
        }
        let glyph =
            glyph_cache.shape_cell(window.text_system(), grid_font, attr, is_wide, &cell.text);
        if glyph.missing {
            if let Some(sample) = &mut sample {
                sample.record(start_idx + rel_idx, is_wide, FontEvidence::MissingGlyph);
            }
            // Font-independent marker inside the original one- or two-column span.
            window.paint_quad(gpui::outline(
                rect_to_bounds(Rect::new(
                    cell_x + span_w * 0.25,
                    row_origin_y + metrics.line_height * 0.2,
                    span_w * 0.5,
                    metrics.line_height * 0.6,
                )),
                color,
                gpui::BorderStyle::Solid,
            ));
            continue;
        }
        let shaped = &glyph.line;

        // Fit fallback ink to its protocol span without changing cell geometry.
        let advance = f32::from(shaped.width);
        let height = f32::from(shaped.ascent + shaped.descent);
        let by_width = span_w / advance;
        let by_height = metrics.line_height / height;
        let clamp = 1.0_f32.min(by_width).min(by_height);
        let mut glyph_size = shaped.font_size * clamp;
        let mut fitted_origin = None;
        let icon = cell
            .text
            .chars()
            .next()
            .is_some_and(|c| matches!(c, '\u{e000}'..='\u{f8ff}' | '\u{f0000}'..='\u{10fffd}'))
            && matches!(&*shaped.runs, [r] if matches!(&*r.glyphs, [g] if !g.is_emoji));
        if let Some(rasterizer) = rasterizer.as_deref()
            && (icon || !glyph.scales.is_empty())
        {
            // Reserve the smaller of the two possible snapped widths.
            let cell = InkCell {
                dpi,
                span: size((span_w * dpi).floor(), (metrics.line_height * dpi).floor()),
                dilation: rasterizer.glyph_dilation_for_color(color),
            };
            if glyph.ink_fit.is_none_or(|(cached, _)| cached != cell) {
                let fit = fit_ink(rasterizer, shaped, &glyph.scales, cell);
                glyph.ink_fit = Some((cell, fit));
            }
            if let Some((_, Some(fit))) = glyph.ink_fit {
                glyph_size = fit.size;
                fitted_origin =
                    Some(point((cell_x * dpi).round(), (row_origin_y * dpi).round()) + fit.offset);
            }
        }
        let size_for = |id| {
            let percent = run_percent(&glyph.scales, id);
            if fitted_origin.is_some() {
                run_size(glyph_size, percent)
            } else {
                // No measured bounds: respect the conservative advance/height cap.
                glyph_size.min(run_size(shaped.font_size, percent))
            }
        };
        let scale = f32::from(glyph_size) / f32::from(shaped.font_size);
        if let Some(sample) = &mut sample {
            use nina_core::typography::Reason;
            let mut faces = Vec::new();
            for run in shaped.runs.iter().filter(|run| !run.glyphs.is_empty()) {
                let id = run.font_id;
                if !faces.iter().any(|(face, _, _, _)| *face == id) {
                    let family = window
                        .text_system()
                        .get_font_for_id(id)
                        .map(|font| font.family);
                    faces.push((id, family, size_for(id), run_percent(&glyph.scales, id)));
                }
            }
            let mut reasons = Vec::new();
            if clamp < 1.0 - 1.0 / 256.0 {
                reasons.push(Reason::Fitted {
                    percent: whole_percent(clamp),
                    taller_than_row: by_height <= by_width,
                });
            }
            if let Some(ink) = grid_font.ink
                && ink
                    .axes
                    .get("wght")
                    .is_some_and(|weight| (1..=1000).contains(weight))
                && grid_font.for_span(is_wide, attr).2.bold
            {
                reasons.push(Reason::WeightUnderBold);
            }
            sample.record(
                start_idx + rel_idx,
                is_wide,
                FontEvidence::Shaped { faces, reasons },
            );
        }
        let extra_x = if is_wide {
            ((span_w - advance * scale) * 0.5).max(0.0)
        } else {
            0.0
        };
        let baseline_y = row_origin_y
            + ((metrics.line_height - f32::from(shaped.ascent + shaped.descent) * scale) * 0.5)
                .max(0.0)
            + f32::from(shaped.ascent) * scale;

        let draw = |window: &mut Window| {
            for shaped_run in &shaped.runs {
                let glyph_size = size_for(shaped_run.font_id);
                for glyph in &shaped_run.glyphs {
                    let origin = if let Some(origin) = fitted_origin {
                        let offset =
                            device_offset(glyph.position, glyph_size, shaped.font_size, dpi);
                        (origin + offset).map(|p| px(p / dpi))
                    } else {
                        point(
                            px(cell_x + extra_x) + glyph.position.x * scale,
                            px(baseline_y) + glyph.position.y * scale,
                        )
                    };
                    if glyph.is_emoji {
                        let _ =
                            window.paint_emoji(origin, shaped_run.font_id, glyph.id, glyph_size);
                    } else {
                        let _ = window.paint_glyph(
                            origin,
                            shaped_run.font_id,
                            glyph.id,
                            glyph_size,
                            color,
                        );
                    }
                }
            }
        };
        // Raster ink can extend beyond even a monospace fallback's reported advance.
        if is_wide
            || !cell.text.is_ascii()
            || attr.is_some_and(|a| a.font.is_some())
            || fitted_origin.is_some()
            || advance > span_w
        {
            // GPUI expands fractional masks outward. Snap both edges to the same
            // device pixel as the adjacent cell rather than leaking one column.
            let left = (cell_x * dpi).round() / dpi;
            let right = ((cell_x + span_w) * dpi).round() / dpi;
            window.with_content_mask(
                Some(gpui::ContentMask {
                    bounds: rect_to_bounds(Rect::new(
                        left,
                        row_origin_y,
                        right - left,
                        metrics.line_height,
                    )),
                }),
                draw,
            );
        } else {
            draw(window);
        }
    }
    if sample.is_some() {
        glyph_cache.row_sample = sample;
    }
}

/// Highlights and default colors shared by one row's cells.
struct RowColors<'a> {
    hl_attrs: &'a std::collections::BTreeMap<u64, HlAttr>,
    ink: Rgb,
    canvas: Rgb,
    /// Neighboring cells mostly share a highlight.
    last: std::cell::Cell<Option<(u64, Option<&'a HlAttr>)>>,
}

/// One cell as painted: possibly a blended glyph from a lower layer.
struct ResolvedCell<'a> {
    cell: &'a GridCell,
    attr: Option<&'a HlAttr>,
    is_wide: bool,
    foreground: Rgb,
    background: Option<Rgb>,
    special: Option<Rgb>,
    /// A wide glyph from below covers the next cell, which paints nothing.
    transmits_tail: bool,
}

impl ResolvedCell<'_> {
    fn span(&self, metrics: CellMetrics) -> f32 {
        if self.is_wide {
            metrics.cell_width * 2.0
        } else {
            metrics.cell_width
        }
    }
}

impl<'a> RowColors<'a> {
    fn attr(&self, id: u64) -> Option<&'a HlAttr> {
        match self.last.get() {
            Some((last, attr)) if last == id => attr,
            _ => {
                let attr = self.hl_attrs.get(&id);
                self.last.set(Some((id, attr)));
                attr
            }
        }
    }

    fn resolve(
        &self,
        row: &'a [GridCell],
        col: usize,
        cell_x: f32,
        row_origin_y: f32,
        metrics: CellMetrics,
        paint: GridPaint<'a>,
    ) -> ResolvedCell<'a> {
        let cell = &row[col];
        let is_wide = row.get(col + 1).is_some_and(|next| next.text.is_empty());
        let attr = self.attr(cell.hl_id);
        let blended = match paint {
            GridPaint::Float {
                scene,
                frame,
                surface,
                ..
            } if attr.is_some_and(|a| a.blend.unwrap_or_default() > 0) => scene.float_cell(
                frame,
                surface,
                cell_x + metrics.cell_width * 0.5,
                row_origin_y + metrics.line_height * 0.5,
            ),
            _ => None,
        };
        let mut resolved = if let Some(b) = blended {
            ResolvedCell {
                cell: b.cell,
                attr: b.attr,
                is_wide: b.wide,
                foreground: b.foreground,
                background: Some(b.background),
                special: b.special,
                transmits_tail: b.wide && !is_wide,
            }
        } else {
            let (foreground, background) = match paint {
                GridPaint::Cursor { foreground, .. } => (foreground, None),
                _ => resolve_cell_colors(attr, self.ink, self.canvas),
            };
            ResolvedCell {
                cell,
                attr,
                is_wide,
                foreground,
                background,
                special: attr.and_then(|a| a.special).map(Rgb),
                transmits_tail: false,
            }
        };
        if let GridPaint::Completing(word)
        | GridPaint::Float {
            word: Some(word), ..
        } = paint
            && (word.start as usize..word.end as usize).contains(&col)
            && !resolved.attr.is_some_and(|a| a.reverse)
        {
            resolved.background = Some(word.background);
        }
        resolved
    }
}

/// Extends a background run from the painted cell at `start` while
/// `continues(col)` reports the next painted cell's width flag, stepping over
/// wide continuations as the painter does. Returns the column after the run
/// and its last cell with that cell's width flag.
fn background_run(
    cells: &[GridCell],
    start: usize,
    start_wide: bool,
    mut continues: impl FnMut(usize) -> Option<bool>,
) -> (usize, usize, bool) {
    let mut last = (start, start_wide);
    let mut next = start + if start_wide { 2 } else { 1 };
    while cells.get(next).is_some_and(|cell| !cell.text.is_empty()) {
        let Some(wide) = continues(next) else {
            break;
        };
        last = (next, wide);
        next += if wide { 2 } else { 1 };
    }
    (next, last.0, last.1)
}

/// Fills cells from `start` to `end`, overlapping the next by half a pixel as
/// each cell's quad did, so no seam shows at fractional positions.
fn paint_background(
    window: &mut Window,
    start: f32,
    end: f32,
    row_origin_y: f32,
    metrics: CellMetrics,
    color: Hsla,
) {
    window.paint_quad(fill(
        Bounds {
            origin: point(px(start), px(row_origin_y)),
            size: size(px(end - start + 0.5), px(metrics.line_height)),
        },
        color,
    ));
}

impl RowSample {
    fn record(&mut self, col: usize, is_wide: bool, evidence: FontEvidence) {
        if is_wide {
            self.evidence[col + 1].font = evidence.clone();
        }
        self.evidence[col].font = evidence;
    }
}

/// Measures a text line's shaped width in logical pixels without painting it.
pub fn measure_text_width(
    window: &mut Window,
    glyph_cache: &mut GlyphCache,
    font_family: &str,
    font_size_px: f32,
    text: &str,
) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    f32::from(
        glyph_cache
            .get_or_shape(
                window,
                font_family,
                false,
                false,
                font_size_px,
                &SmolStr::new(text),
            )
            .width,
    )
}

/// Paints a single line of plain chrome text (sidebar labels, indices, status banners) via GPUI.
#[expect(
    clippy::too_many_arguments,
    reason = "immediate-mode chrome text painter taking explicit origin, font, and color"
)]
pub fn paint_text_line(
    window: &mut Window,
    cx: &mut App,
    text: &str,
    origin_x: f32,
    origin_y: f32,
    line_height: f32,
    font: Font,
    font_size_px: f32,
    color: Hsla,
) -> f32 {
    paint_label_line(
        window,
        cx,
        text,
        origin_x,
        origin_y,
        line_height,
        font,
        font_size_px,
        color,
        None,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "chrome line with optional inspector observation"
)]
pub(crate) fn paint_label_line(
    window: &mut Window,
    cx: &mut App,
    text: &str,
    origin_x: f32,
    origin_y: f32,
    line_height: f32,
    font: Font,
    font_size_px: f32,
    color: Hsla,
    sample: Option<(&mut ChromeSample, bool, Rgb, Rgb)>,
) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let submitted = sample.as_ref().map(|_| font.family.clone());
    let run = TextRun {
        len: text.len(),
        font,
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let shaped = window.text_system().shape_line(
        SharedString::from(text.to_string()),
        px(font_size_px),
        &[run],
        None,
    );
    if let (Some((sample, active, fg, bg)), Some(submitted)) = (sample, submitted) {
        let mut faces = Vec::new();
        for run in shaped.runs.iter().filter(|r| !r.glyphs.is_empty()) {
            let id = run.font_id;
            if !faces.iter().any(|(face, _, _, _)| *face == id) {
                let family = window.text_system().get_font_for_id(id).map(|f| f.family);
                faces.push((id, family, shaped.font_size, 100));
            }
        }
        sample.ink = Some(ChromeInk {
            submitted,
            size: font_size_px,
            font: if faces.is_empty() {
                FontEvidence::Unknown
            } else {
                FontEvidence::Shaped {
                    faces,
                    reasons: Vec::new(),
                }
            },
            active,
            colors: (fg, bg),
        });
    }
    let width = f32::from(shaped.width);
    let _ = shaped.paint(
        point(px(origin_x), px(origin_y)),
        px(line_height),
        gpui::TextAlign::Left,
        None,
        window,
        cx,
    );
    width
}

/// Paints the live grid and, during a glide, the outgoing strip behind it.
#[expect(clippy::too_many_arguments, reason = "explicit grid paint inputs")]
pub(crate) fn paint_scrolling_grid(
    window: &mut Window,
    glyph_cache: &mut GlyphCache,
    frame: &PresentedFrame,
    surface: &TiledWindowSurface,
    metrics: CellMetrics,
    font: GridFont<'_>,
    (fg, bg): (Rgb, Rgb),
    style: GridPaint<'_>,
) {
    let Some(grid) = frame.grids.get(&surface.grid) else {
        return;
    };
    let shift = surface.scroll_frac_px;
    if shift != 0.0
        && let Some((old, rows)) = frame
            .scroll
            .get(&surface.grid)
            .and_then(|motion| motion.outgoing())
        && (old.width, old.height) == (grid.width, grid.height)
    {
        let r = surface.scroll_rect;
        let height = shift.abs().min(r.height);
        let y = if shift < 0.0 {
            r.y
        } else {
            r.y + r.height - height
        };
        let strip = Rect::new(r.x, y, r.width, height);
        let previous = Rect {
            y: surface.rect.y + rows * metrics.line_height - shift,
            ..surface.rect
        };
        window.with_content_mask(
            Some(gpui::ContentMask {
                bounds: rect_to_bounds(surface.rect),
            }),
            |window| {
                window.with_content_mask(
                    Some(gpui::ContentMask {
                        bounds: rect_to_bounds(strip),
                    }),
                    |window| {
                        paint_grid(
                            window,
                            glyph_cache,
                            old,
                            previous,
                            (0, 0),
                            None,
                            metrics,
                            font,
                            fg,
                            bg,
                            if surface.dimmed {
                                GridPaint::Inactive(bg)
                            } else {
                                GridPaint::Opacity(1.0)
                            },
                            &frame.hl_attrs,
                        );
                    },
                );
            },
        );
    }
    paint_grid(
        window,
        glyph_cache,
        grid,
        surface.rect,
        (0, 0),
        Some(surface),
        metrics,
        font,
        fg,
        bg,
        style,
        &frame.hl_attrs,
    );
}

/// Paint a disjoint live piece without drawing cells outside its mask.
/// Source indices account for a wide glyph whose continuation is at the left clip edge.
#[expect(clippy::too_many_arguments, reason = "explicit grid paint inputs")]
pub fn paint_grid_piece(
    window: &mut Window,
    glyph_cache: &mut GlyphCache,
    grid: &Grid,
    piece: nina_core::presentation::scene::TilePiece,
    settled: Rect,
    metrics: CellMetrics,
    font: GridFont<'_>,
    (ink, background, canvas): (Rgb, Rgb, Rgb),
    style: GridPaint<'_>,
    attrs: &std::collections::BTreeMap<u64, HlAttr>,
) {
    let (origin, start) = piece.paint_region(settled, metrics);
    window.with_content_mask(
        Some(gpui::ContentMask {
            bounds: rect_to_bounds(piece.clip),
        }),
        |window| {
            window.paint_quad(fill(rect_to_bounds(piece.clip), rgb_to_hsla(canvas, 1.0)));
            paint_grid(
                window,
                glyph_cache,
                grid,
                origin,
                start,
                None,
                metrics,
                font,
                ink,
                background,
                style,
                attrs,
            );
        },
    );
}

/// Paints a grid from the first visible `(row, column)`, moving only rows inside the viewport.
#[expect(
    clippy::too_many_arguments,
    reason = "immediate-mode grid painter passing explicit clip rect, theme, and scroll"
)]
pub fn paint_grid(
    window: &mut Window,
    glyph_cache: &mut GlyphCache,
    grid: &Grid,
    rect: Rect,
    (row_start, col_start): (u32, u32),
    tile: Option<&TiledWindowSurface>,
    metrics: CellMetrics,
    grid_font: GridFont<'_>,
    default_ink: Rgb,
    default_canvas: Rgb,
    style: GridPaint<'_>,
    hl_attrs: &std::collections::BTreeMap<u64, HlAttr>,
) {
    let max_cols = if metrics.cell_width > 0.0 {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "rect.width and cell_width are validated positive finite pixels"
        )]
        let c = (rect.width / metrics.cell_width).ceil().max(1.0) as u32;
        c
    } else {
        grid.width
    };
    let mask = gpui::ContentMask {
        bounds: rect_to_bounds(rect),
    };
    window.with_content_mask(Some(mask), |window| {
        for (row_idx, row) in grid.rows_iter().skip(row_start as usize).enumerate() {
            #[expect(
                clippy::cast_precision_loss,
                reason = "row indices fit cleanly in exact f32 integer range"
            )]
            let y = rect.y + (row_idx as f32) * metrics.line_height;
            let moving = tile.filter(|t| {
                t.scroll_frac_px != 0.0
                    && t.scroll_rect
                        .contains(rect.x, y + metrics.line_height * 0.5)
            });
            let row_y = y - moving.map_or(0.0, |t| t.scroll_frac_px);
            if row_y + metrics.line_height < rect.y || row_y > rect.y + rect.height {
                continue;
            }
            let mut paint = |window: &mut Window| {
                let style = match style {
                    GridPaint::Float {
                        scene,
                        frame,
                        surface,
                        word,
                    } => GridPaint::Float {
                        scene,
                        frame,
                        surface,
                        word: word.filter(|w| {
                            w.row.checked_sub(row_start).map(|r| r as usize) == Some(row_idx)
                        }),
                    },
                    GridPaint::Completing(word)
                        if word.row.checked_sub(row_start).map(|r| r as usize) != Some(row_idx) =>
                    {
                        GridPaint::Opacity(1.0)
                    }
                    _ => style,
                };
                paint_grid_row(
                    window,
                    glyph_cache,
                    row,
                    rect.x,
                    row_y,
                    col_start,
                    max_cols,
                    metrics,
                    grid_font,
                    default_ink,
                    default_canvas,
                    style,
                    hl_attrs,
                );
            };
            if let Some(t) = moving {
                window.with_content_mask(
                    Some(gpui::ContentMask {
                        bounds: rect_to_bounds(t.scroll_rect),
                    }),
                    paint,
                );
            } else {
                paint(window);
            }
        }
    });
}

/// Thickness of a cell decoration relative to the line height (at least 1 logical pixel).
fn decoration_thickness(metrics: CellMetrics) -> f32 {
    (metrics.line_height / 12.0).clamp(1.0, 2.0)
}

/// Paints a highlight's `underline`, `undercurl` and `strikethrough` decorations for one cell
/// span, in `special` when the highlight sets it and otherwise in the cell's ink.
///
/// Runs before the glyphs, across space cells too, so a spelling error or diagnostic that a
/// theme expresses only through a decoration is still visible. The undercurl is a real wave
/// with two arcs per cell, drawn through a stroked path.
#[expect(
    clippy::too_many_arguments,
    reason = "immediate-mode cell painter passing explicit geometry and theme without global state"
)]
fn paint_cell_decorations(
    window: &mut Window,
    attr: Option<&HlAttr>,
    cell_x: f32,
    row_origin_y: f32,
    span_w: f32,
    overlap: f32,
    ink: Rgb,
    metrics: CellMetrics,
    paint: GridPaint<'_>,
) {
    let Some(attr) = attr else {
        return;
    };
    if !(attr.underline || attr.undercurl || attr.strikethrough) {
        return;
    }
    let color = paint.color(ink);
    let thickness = decoration_thickness(metrics);
    if attr.underline {
        window.paint_quad(fill(
            Bounds {
                origin: point(
                    px(cell_x),
                    px(row_origin_y + metrics.line_height - thickness),
                ),
                size: size(px(span_w + overlap), px(thickness)),
            },
            color,
        ));
    }
    if attr.strikethrough {
        window.paint_quad(fill(
            Bounds {
                origin: point(
                    px(cell_x),
                    px(row_origin_y + metrics.line_height * 0.5 - thickness * 0.5),
                ),
                size: size(px(span_w + overlap), px(thickness)),
            },
            color,
        ));
    }
    if attr.undercurl {
        let amplitude = (metrics.line_height / 14.0).max(1.0);
        let rest_y = row_origin_y + metrics.line_height - thickness - amplitude * 0.5;
        let step = metrics.cell_width * 0.5;
        let mut path = PathBuilder::stroke(px(thickness));
        path.move_to(point(px(cell_x), px(rest_y)));
        let end = cell_x + span_w;
        let mut x = cell_x;
        let mut up = true;
        while x + step <= end + 0.01 {
            let control = point(
                px(x + step * 0.5),
                px(if up {
                    rest_y - amplitude
                } else {
                    rest_y + amplitude
                }),
            );
            path.curve_to(point(px(x + step), px(rest_y)), control);
            x += step;
            up = !up;
        }
        if let Ok(path) = path.build() {
            window.paint_path(path, color);
        }
    }
}

pub(crate) use nina_core::presentation::blend::resolve_cell_colors;

/// Computes deterministic `Size<Pixels>` from logical pixel dimensions.
pub fn size_px(width: f32, height: f32) -> Size<Pixels> {
    size(px(width), px(height))
}

#[cfg(test)]
mod tests {
    #[test]
    fn background_runs_join_equal_cells_and_step_over_wide_tails() {
        use super::{GridCell, background_run};
        // Background per column; wide cells are followed by an empty tail.
        let row: Vec<GridCell> = ["a", "界", "", "b", "c", "d", "e"]
            .into_iter()
            .map(|text| GridCell {
                text: text.into(),
                hl_id: 0,
            })
            .collect();
        let backgrounds = [1, 1, 1, 1, 2, 2, 1];
        let run = |start: usize| {
            let wide = row.get(start + 1).is_some_and(|c| c.text.is_empty());
            background_run(&row, start, wide, |col| {
                (backgrounds[col] == backgrounds[start])
                    .then(|| row.get(col + 1).is_some_and(|c| c.text.is_empty()))
            })
        };
        assert_eq!(run(0), (4, 3, false), "a, wide 界 and b join one run");
        assert_eq!(run(1), (4, 3, false), "a wide start steps over its tail");
        assert_eq!(run(4), (6, 5, false), "a change of color ends a run");
        assert_eq!(run(6), (7, 6, false), "the row end ends a run");
        let gap: Vec<GridCell> = ["a", "", "b"]
            .into_iter()
            .map(|text| GridCell {
                text: text.into(),
                hl_id: 0,
            })
            .collect();
        assert_eq!(
            background_run(&gap, 0, false, |_| Some(false)),
            (1, 0, false),
            "a stray empty cell, painted by nothing, ends a run"
        );
    }

    use std::collections::BTreeMap;

    use gpui::TestAppContext;
    use nina_core::config::LaunchMode;
    use nina_core::presentation::scene::{
        PresentationMemory, PresentationScene, SceneHit, SceneParams,
    };
    use nina_core::presentation::sidebar::SIDEBAR_WIDTH_PX;
    use nina_core::protocol::{GridLineCell, NvimVersion, RedrawEvent, Ui2ProbeStatus};
    use nina_core::state::{AsyncCompletion, CoreInput, SessionCore};

    use super::*;

    #[test]
    fn box_strokes_connect_at_edges_without_overpainting_the_joint() {
        let cell = Rect::new(8.7, 7.3, 9.2, 19.4);
        for (dpi, thickness) in [(1.0, 1), (1.25, 1), (2.0, 2)] {
            let snap = |p: f32| (p * dpi).round();
            let x0 = snap(cell.x);
            let x1 = snap(cell.x + cell.width);
            let y0 = snap(cell.y);
            let y1 = snap(cell.y + cell.height);
            for (symbol, arms) in [
                ("─", "LR"),
                ("│", "UD"),
                ("┌", "RD"),
                ("┐", "LD"),
                ("└", "RU"),
                ("┘", "LU"),
                ("┬", "LRD"),
                ("┴", "LRU"),
                ("├", "RUD"),
                ("┤", "LUD"),
                ("┼", "LRUD"),
            ] {
                let strokes: Vec<_> = box_strokes(symbol, cell, dpi).unwrap().collect();
                let coverage = |x: f32, y: f32| {
                    strokes
                        .iter()
                        .filter(|s| s.contains(x / dpi, y / dpi))
                        .count()
                };
                for (arm, x, y, dx, dy) in [
                    ('L', x0, y0, 0.0, 1.0),
                    ('R', x1 - 1.0, y0, 0.0, 1.0),
                    ('U', x0, y0, 1.0, 0.0),
                    ('D', x0, y1 - 1.0, 1.0, 0.0),
                ] {
                    let pixels = (0_u8..64)
                        .map(f32::from)
                        .map(|n| (x + dx * n + 0.5, y + dy * n + 0.5))
                        .take_while(|&(x, y)| x < x1 && y < y1)
                        .map(|(x, y)| coverage(x, y))
                        .sum::<usize>();
                    assert_eq!(
                        pixels,
                        usize::from(arms.contains(arm)) * thickness,
                        "{symbol} arm {arm} at {dpi}×"
                    );
                }
                for x in (0_u8..32)
                    .map(|p| x0 + f32::from(p) + 0.5)
                    .take_while(|x| *x < x1)
                {
                    for y in (0_u8..64)
                        .map(|p| y0 + f32::from(p) + 0.5)
                        .take_while(|y| *y < y1)
                    {
                        assert!(coverage(x, y) <= 1, "{symbol} draws joint twice at {dpi}×");
                    }
                }
            }
        }
        assert!(box_strokes("|", cell, 1.0).is_none());
    }

    #[test]
    fn medium_shade_stipples_the_full_cell_without_row_seams() {
        let dpi = 1.25;
        let width = 8.8;
        for height in [19.4, 25.4] {
            let first = Rect::new(1.6, 3.2, width, height);
            let next = Rect::new(first.x, first.y + height, width, height);
            let tiles: Vec<_> = shade_tiles(first, dpi).collect();
            let next_tile = shade_tiles(next, dpi).next().unwrap();
            assert_eq!(tiles.len(), 16, "a solid bar would lose the sign's shading");
            assert_eq!(tiles[0].y, first.y);
            for row in tiles.as_chunks::<2>().0 {
                assert!(row[0].width > 0.0 && row[1].width > 0.0);
                assert!(row[0].x + row[0].width < row[1].x);
                assert!(row[1].x + row[1].width <= first.x + first.width + 0.5 / dpi);
            }
            for i in (0..14).step_by(2) {
                assert!((tiles[i].y + tiles[i].height - tiles[i + 2].y).abs() < 1e-5);
            }
            assert!((tiles[14].y + tiles[14].height - next_tile.y).abs() < 1e-5);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn bundled_faces_shape_text_and_nerd_icons_without_system_fonts() {
        let platform = Arc::new(
            gpui_renderer_wgpu::CosmicTextSystem::new_without_system_fonts(DEFAULT_FONT_FAMILY),
        );
        let system = Arc::new(gpui::TextSystem::new(platform.clone()));
        install_fonts(&system);
        let text = gpui::WindowTextSystem::new(system);
        for (bold, italic) in [(false, false), (true, false), (false, true), (true, true)] {
            let font = make_font(DEFAULT_FONT_FAMILY, bold, italic);
            let actual = platform
                .font_weight_and_style(text.resolve_font(&font))
                .unwrap();
            assert_eq!(actual, (font.weight, font.style));
        }
        let sample = "A\u{f09d1}Z";
        let run = TextRun {
            len: sample.len(),
            font: make_font(DEFAULT_FONT_FAMILY, false, false),
            color: gpui::white(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let line = text.shape_line(sample.into(), px(15.0), &[run], None);
        let glyphs: Vec<_> = line
            .runs
            .iter()
            .flat_map(|run| run.glyphs.iter().map(|g| (run.font_id, g.id.0)))
            .collect();
        assert_eq!(glyphs.len(), 3);
        assert!(glyphs.iter().all(|(_, id)| *id != 0));
        assert_eq!(glyphs[0].0, glyphs[2].0);
        assert_ne!(glyphs[0].0, glyphs[1].0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn search_icon_respects_the_order_of_symbol_only_and_text_fallbacks() {
        let platform = Arc::new(
            gpui_renderer_wgpu::CosmicTextSystem::new_without_system_fonts(DEFAULT_FONT_FAMILY),
        );
        let system = Arc::new(gpui::TextSystem::new(platform.clone()));
        install_fonts(&system);
        system
            .add_fonts(vec![std::borrow::Cow::Borrowed(include_bytes!(
                "../tests/fixtures/icon-collision.ttf"
            ))])
            .unwrap();
        let text = gpui::WindowTextSystem::new(system);
        let mut cache = GlyphCache {
            rasterizer: Some(platform.clone()),
            ..GlyphCache::new()
        };
        let collision = "Nina Test Collision";
        assert!(!cache.can_use_primary_font(ICON_FAMILY));
        assert!(cache.can_use_primary_font(collision));
        // cmap glyph IDs from the shipped Symbols font (fa-search) and the collision fixture.
        for (families, expected) in [
            ([ICON_FAMILY, collision], 2523),
            ([collision, ICON_FAMILY], 1),
        ] {
            let fallbacks = FontFallbacks::from_fonts(families.map(str::to_owned).to_vec());
            let font = GridFont {
                family: DEFAULT_FONT_FAMILY,
                ink: None,
                size_px: 15.0,
                face: GridFace::default(),
                fallbacks: Some(&fallbacks),
                wide: None,
            };
            let glyph = cache.shape_cell(&text, font, None, false, &"\u{f002}".into());
            assert!(!glyph.missing);
            let run = &glyph.line.runs[0];
            assert_eq!(run.glyphs[0].id.0, expected);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn fallback_file_icon_uses_ink_room_beyond_its_advance_and_fits_both_axes() {
        use gpui::PlatformTextSystem as _;
        let platform = Arc::new(
            gpui_renderer_wgpu::CosmicTextSystem::new_without_system_fonts(DEFAULT_FONT_FAMILY),
        );
        let system = Arc::new(gpui::TextSystem::new(platform.clone()));
        install_fonts(&system);
        let text = gpui::WindowTextSystem::new(system);
        let mut cache = GlyphCache::new();
        let line = &cache
            .shape(
                &text,
                DEFAULT_FONT_FAMILY,
                [None, None],
                None,
                None,
                GridFace::default(),
                15.0,
                &"\u{f0214}".into(),
            )
            .line;
        let run = &line.runs[0];
        let glyph_id = run.glyphs[0].id;
        assert_ne!(glyph_id.0, 0);
        for (dpi, width, height) in [
            (1.0, 9.0, 22.0),
            (1.25, 11.0, 27.0),
            (2.0, 18.0, 44.0),
            (1.0, 9.0, 6.0),
        ] {
            let cell = InkCell {
                dpi,
                span: size(width, height),
                dilation: 0,
            };
            let fit = fit_ink(platform.as_ref(), line, &[], cell)
                .expect("the file icon should fit at a legible size");
            assert!(fit.size <= line.font_size);
            let advance_cap = line.font_size * (width / dpi / f32::from(line.width));
            if height > width {
                assert!(
                    fit.size > advance_cap,
                    "the file outline fits at a larger size than its advance"
                );
            } else {
                assert!(
                    fit.size < advance_cap,
                    "short rows must limit the icon height"
                );
            }
            for subpixel_rendering in [false, true] {
                let params = gpui::RenderGlyphParams {
                    font_id: run.font_id,
                    glyph_id,
                    font_size: fit.size,
                    subpixel_variant: point(0, 0),
                    scale_factor: dpi,
                    is_emoji: false,
                    subpixel_rendering,
                    dilation: 0,
                };
                let bounds = platform.glyph_raster_bounds(&params).unwrap();
                assert!(!bounds.is_empty());
                platform.rasterize_glyph(&params, bounds).unwrap();
                #[expect(clippy::cast_precision_loss, reason = "small device pixel counts")]
                let origin = fit.offset + bounds.origin.map(|p| p.0 as f32);
                #[expect(clippy::cast_precision_loss, reason = "small device pixel counts")]
                let end = fit.offset + bounds.bottom_right().map(|p| p.0 as f32);
                assert!(origin.x >= 0.0 && origin.y >= 0.0 && end.x <= width && end.y <= height);
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn grid_font_shapes_regular_and_wide_cells_and_detects_missing_ink() {
        use std::sync::Arc;
        let platform =
            gpui_renderer_wgpu::CosmicTextSystem::new_without_system_fonts(DEFAULT_FONT_FAMILY);
        let system = Arc::new(gpui::TextSystem::new(Arc::new(platform)));
        install_fonts(&system);
        // Register a second loadable text family without depending on installed host fonts.
        // GPUI's Linux backend requires a Latin 'm' in a primary face, unlike its fallback.
        let wide_family = "Wide Test";
        let utf16 = |s: &str| {
            s.encode_utf16()
                .flat_map(u16::to_be_bytes)
                .collect::<Vec<_>>()
        };
        let from = utf16(DEFAULT_FONT_FAMILY);
        let to = utf16(wide_family);
        let mut bytes = crate::nugu::FACES
            .iter()
            .find(|face| {
                face.family == DEFAULT_FONT_FAMILY
                    && face.weight == 400
                    && !face.italic
                    && !face.variable
            })
            .unwrap()
            .bytes()
            .to_vec();
        let names = bytes
            .windows(from.len())
            .enumerate()
            .filter_map(|(i, name)| (name == from).then_some(i))
            .collect::<Vec<_>>();
        for start in names {
            bytes[start..start + to.len()].copy_from_slice(&to);
        }
        system.add_fonts(vec![bytes.into()]).unwrap();
        let text = gpui::WindowTextSystem::new(system);
        let wide = GuifontCandidate {
            family: wide_family.into(),
            height_pt: Some(12.0),
            bold: false,
            italic: false,
        };
        let font = GridFont {
            ink: None,
            family: DEFAULT_FONT_FAMILY,
            size_px: 15.0,
            face: GridFace::default(),
            fallbacks: None,
            wide: Some(&wide),
        };
        let mut cache = GlyphCache::new();
        let shared = SmolStr::new("A");
        let family = |glyph: &CachedGlyph| {
            assert!(!glyph.missing);
            text.get_font_for_id(glyph.line.runs[0].font_id)
                .unwrap()
                .family
        };
        let regular = cache.shape_cell(&text, font, None, false, &shared);
        assert_eq!(family(regular).as_str(), DEFAULT_FONT_FAMILY);
        let user_fallbacks = FontFallbacks::from_fonts(vec![wide_family.into()]);
        let with_fallback = GridFont {
            fallbacks: Some(&user_fallbacks),
            ..font
        };
        let glyph = cache.shape_cell(&text, with_fallback, None, false, &shared);
        assert_eq!(glyph.line.width, px(9.0));
        let descriptor = text.get_font_for_id(glyph.line.runs[0].font_id).unwrap();
        assert_eq!(descriptor.family.as_str(), DEFAULT_FONT_FAMILY);
        assert_eq!(
            descriptor.fallbacks.unwrap().fallback_list(),
            [wide_family, ICON_FAMILY],
        );
        let wide_glyph = cache.shape_cell(&text, font, None, true, &shared);
        assert_eq!(family(wide_glyph).as_str(), wide_family);
        assert_eq!(wide_glyph.line.font_size, px(16.0));

        let highlight = HlAttr {
            font: Some(DEFAULT_FONT_FAMILY.into()),
            ..HlAttr::default()
        };
        let highlighted = cache.shape_cell(&text, font, Some(&highlight), true, &shared);
        assert_eq!(family(highlighted).as_str(), DEFAULT_FONT_FAMILY);
        let unavailable = HlAttr {
            font: Some("Uninstalled Nina Test Family".into()),
            ..HlAttr::default()
        };
        let fallback = cache.shape_cell(&text, font, Some(&unavailable), true, &shared);
        assert_eq!(family(fallback).as_str(), wide_family);

        for (sample, is_wide) in [("\u{f09d1}", true), ("\u{f09d1}", false)] {
            assert!(
                !cache
                    .shape_cell(&text, font, None, is_wide, &sample.into())
                    .missing
            );
        }
        // A noncharacter has no glyph in this fixture: both spans must choose the marker.
        for is_wide in [false, true] {
            assert!(
                cache
                    .shape_cell(&text, font, None, is_wide, &"\u{10ffff}".into())
                    .missing
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn configured_grid_ink_uses_actual_faces_features_and_fitted_fallback_ink() {
        use gpui::PlatformTextSystem as _;
        use nina_core::config::{CliConfigOverrides, resolve_launch_config_from_parts};
        use nina_core::typography::Role;

        let platform = Arc::new(
            gpui_renderer_wgpu::CosmicTextSystem::new_without_system_fonts(DEFAULT_FONT_FAMILY),
        );
        let system = Arc::new(gpui::TextSystem::new(platform.clone()));
        install_fonts(&system);
        let installed = system.all_font_names();
        let text = gpui::WindowTextSystem::new(system);
        let mut cache = GlyphCache::new();
        let mut zeros = Vec::new();
        let mut alternates = Vec::new();
        let mut heights = Vec::new();
        for (enabled, weight, pct) in [(false, 100_u16, 65), (true, 100, 150), (true, 700, 150)] {
            let config = resolve_launch_config_from_parts(
                &CliConfigOverrides {
                    typography: Some(format!(
                        r#"[{{
                        "role":"editor","size":22,
                        "families":["Nugu Sans Condensed","Nugu Sans Arabic","Nugu Sans Hebrew"],
                        "faces":{{"regular":"Nugu Code","bold":"Nugu Serif","italic":"Nugu Mono",
                                 "bold-italic":"Nugu Sans"}},
                        "features":{{"zero":{enabled},"ss01":{enabled}}},
                        "axes":{{"wght":{weight},"XXXX":42}},
                        "fallback-scales":{{"Nugu Sans Arabic":{pct},"Nugu Sans Hebrew":85,
                                            "Nugu Code":60}}
                    }}]"#
                    )),
                    ..CliConfigOverrides::default()
                },
                &BTreeMap::new(),
                None,
            )
            .unwrap();
            let fonts = config.typography.value.resolve(
                &nina_core::font::EffectiveFont::default_with_scale(1.0),
                &installed,
            );
            let editor = &fonts[&Role::Editor];
            let fallbacks = FontFallbacks::from_fonts(editor.families[1..].to_vec());
            let font = GridFont {
                family: &editor.families[0],
                ink: Some(&editor.ink),
                size_px: editor.size_px,
                face: editor.face,
                fallbacks: Some(&fallbacks),
                wide: None,
            };
            for (bold, italic, family) in [
                (false, false, "Nugu Code"),
                (true, false, "Nugu Serif"),
                (false, true, "Nugu Mono"),
                (true, true, "Nugu Sans"),
            ] {
                let attr = HlAttr {
                    bold,
                    italic,
                    ..HlAttr::default()
                };
                let glyph = cache.shape_cell(&text, font, Some(&attr), false, &"0".into());
                assert_eq!(glyph.scales, []);
                let run = &glyph.line.runs[0];
                assert_eq!(
                    text.get_font_for_id(run.font_id).unwrap().family.as_str(),
                    family
                );
                let (actual_weight, style) = platform.font_weight_and_style(run.font_id).unwrap();
                assert_eq!(style == FontStyle::Italic, italic);
                assert_eq!(
                    actual_weight,
                    FontWeight(if bold { 700.0 } else { f32::from(weight) })
                );
                if !bold && !italic {
                    zeros.push(run.glyphs[0].id);
                }
            }
            // Nugu Code's alternate zero has a different ID but the same outline.
            // Verify an actual pixel change for the single-storey a instead.
            let glyph = cache.shape_cell(&text, font, None, false, &"a".into());
            let run = &glyph.line.runs[0];
            let params = gpui::RenderGlyphParams {
                font_id: run.font_id,
                glyph_id: run.glyphs[0].id,
                font_size: glyph.line.font_size,
                subpixel_variant: point(0, 0),
                scale_factor: 2.0,
                is_emoji: false,
                subpixel_rendering: false,
                dilation: 0,
            };
            let bounds = platform.glyph_raster_bounds(&params).unwrap();
            let (_, pixels) = platform.rasterize_glyph(&params, bounds).unwrap();
            assert!(pixels.iter().any(|byte| *byte != 0));
            alternates.push(pixels);
            for (sample, expected, scale) in [
                ("م", "Nugu Sans Arabic", pct),
                ("א", "Nugu Sans Hebrew", 85),
            ] {
                let glyph = cache.shape_cell(&text, font, None, false, &sample.into());
                let run = &glyph.line.runs[0];
                assert_eq!(glyph.scales, [(run.font_id, scale)]);
                assert_eq!(
                    text.get_font_for_id(run.font_id).unwrap().family.as_str(),
                    expected
                );
                for dpi in [1.0, 2.0] {
                    let cell = InkCell {
                        dpi,
                        span: size(14.0 * dpi, 32.0 * dpi),
                        dilation: 0,
                    };
                    let fit = fit_ink(platform.as_ref(), &glyph.line, &glyph.scales, cell).unwrap();
                    let params = gpui::RenderGlyphParams {
                        font_id: run.font_id,
                        glyph_id: run.glyphs[0].id,
                        font_size: run_size(fit.size, scale),
                        subpixel_variant: point(0, 0),
                        scale_factor: dpi,
                        is_emoji: false,
                        subpixel_rendering: false,
                        dilation: 0,
                    };
                    let bounds = platform.glyph_raster_bounds(&params).unwrap();
                    let (_, bitmap) = platform.rasterize_glyph(&params, bounds).unwrap();
                    assert!(bitmap.iter().any(|byte| *byte != 0));
                    #[expect(clippy::cast_precision_loss, reason = "small device pixel counts")]
                    let start = fit.offset + bounds.origin.map(|p| p.0 as f32);
                    #[expect(clippy::cast_precision_loss, reason = "small device pixel counts")]
                    let end = fit.offset + bounds.bottom_right().map(|p| p.0 as f32);
                    assert!(start.x >= 0.0 && start.y >= 0.0);
                    assert!(end.x <= cell.span.width && end.y <= cell.span.height);
                    if sample == "م" && dpi > 1.0 {
                        heights.push(bounds.size.height.0);
                    }
                }
            }
        }
        assert_ne!(zeros[0], zeros[1], "zero must substitute a different glyph");
        assert_ne!(alternates[0], alternates[1], "ss01 must change raster ink");
        assert!(heights[1] > heights[0], "same Arabic face: {heights:?}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn workshop_shapes_role_faces_without_system_fonts_or_stale_terminal_ink() {
        use nina_core::config::{CliConfigOverrides, resolve_launch_config_from_parts};
        use nina_core::state::WindowKind;
        use nina_core::typography::Role;

        let config = resolve_launch_config_from_parts(
            &CliConfigOverrides::default(),
            &BTreeMap::new(),
            Some((
                std::path::Path::new("workshop.kdl"),
                include_str!("../../../docs/workshop.kdl"),
            )),
        )
        .unwrap();
        let system = Arc::new(gpui::TextSystem::new(Arc::new(
            gpui_renderer_wgpu::CosmicTextSystem::new_without_system_fonts(DEFAULT_FONT_FAMILY),
        )));
        install_fonts(&system);
        let fonts = config.typography.value.resolve(
            &nina_core::font::EffectiveFont::default_with_scale(1.0),
            &system.all_font_names(),
        );
        let mut core = SessionCore::new(config.launch_mode(), 80, 24);
        core.step(CoreInput::Typography {
            fonts: fonts.into(),
        });
        let text = gpui::WindowTextSystem::new(system);
        let mut cache = GlyphCache::new();
        let base = GridFont {
            ink: None,
            family: DEFAULT_FONT_FAMILY,
            size_px: DEFAULT_FONT_SIZE_PX,
            face: GridFace::default(),
            fallbacks: None,
            wide: None,
        };
        for (role, family, size) in [
            (
                Role::window(Some(WindowKind::Terminal), None),
                "Nugu Mono",
                19.2,
            ),
            (Role::window(None, None), "Nugu Code", 24.0),
            (Role::Sidebar, "Nugu Sans", 15.0),
            (Role::Signature, "Nugu Sans Condensed", 21.6),
        ] {
            let ink = base.for_role(core.presented_frame(), role, None);
            let glyph = cache.shape_cell(&text, ink, None, false, &"M".into());
            let actual = text.get_font_for_id(glyph.line.runs[0].font_id).unwrap();
            assert_eq!(actual.family.as_str(), family);
            assert_eq!(actual.weight == FontWeight::BOLD, role == Role::Signature);
            assert!((f32::from(glyph.line.font_size) - size).abs() < 0.001);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn same_size_terminal_ink_follows_verified_buffers_between_splits() {
        use nina_core::config::{CliConfigOverrides, resolve_launch_config_from_parts};
        use nina_core::state::{CoreEffect, SplitBuffer, WindowKind};
        use nina_core::typography::Role;

        let config = resolve_launch_config_from_parts(
            &CliConfigOverrides {
                typography: Some(r#"[{"role":"terminal","families":["Nugu Mono"]}]"#.into()),
                ..CliConfigOverrides::default()
            },
            &BTreeMap::new(),
            None,
        )
        .unwrap();
        let system = Arc::new(gpui::TextSystem::new(Arc::new(
            gpui_renderer_wgpu::CosmicTextSystem::new_without_system_fonts(DEFAULT_FONT_FAMILY),
        )));
        install_fonts(&system);
        let fonts = config.typography.value.resolve(
            &nina_core::font::EffectiveFont::default_with_scale(1.0),
            &system.all_font_names(),
        );
        let text = gpui::WindowTextSystem::new(system);
        let mut core = SessionCore::new(config.launch_mode(), 80, 24);
        core.step(CoreInput::AsyncCompletion {
            completion: AsyncCompletion::UiAttached,
        });
        core.step(CoreInput::AsyncCompletion {
            completion: AsyncCompletion::EligibilityChecked {
                version: NvimVersion::new(0, 13, 0, false),
                ui2: Ui2ProbeStatus::Active,
            },
        });
        core.step(CoreInput::Typography {
            fonts: fonts.into(),
        });
        let base = GridFont {
            ink: None,
            family: DEFAULT_FONT_FAMILY,
            size_px: DEFAULT_FONT_SIZE_PX,
            face: GridFace::default(),
            fallbacks: None,
            wide: None,
        };
        let mut warm = GlyphCache::new();
        for (stage, displayed) in [[1, 3], [2, 1], [3, 1], [2, 1], [2, 3]]
            .into_iter()
            .enumerate()
        {
            let mut events = Vec::new();
            if stage == 0 {
                for (grid, win, start_col) in [(2, 1000, 0), (3, 1001, 40)] {
                    events.push(RedrawEvent::GridResize {
                        grid,
                        width: 40,
                        height: 23,
                    });
                    events.push(RedrawEvent::WinPos {
                        grid,
                        win,
                        start_row: 0,
                        start_col,
                        width: 40,
                        height: 23,
                    });
                }
            }
            // Inactive buffer replacement can emit the same tabline payload.
            events.extend([
                RedrawEvent::TablineUpdate {
                    current_tab: 1,
                    tabs: vec![],
                    current_buffer: displayed[1],
                    buffers: vec![],
                },
                RedrawEvent::Flush,
            ]);
            let effects = core.step(CoreInput::RedrawBatch { events });
            let (epoch, windows) = effects
                .iter()
                .find_map(|effect| match effect {
                    CoreEffect::QuerySplitBuffers { epoch, windows } => Some((*epoch, windows)),
                    _ => None,
                })
                .expect("request fresh split identities");
            assert_eq!(windows, &[1000, 1001]);
            let check = |frame: &PresentedFrame, warm: &mut GlyphCache, verified: bool| {
                for (win, buffer) in [1000, 1001].into_iter().zip(displayed) {
                    let metadata = frame.split_buffers.get(&win);
                    assert_eq!(metadata.map(|b| b.buffer), verified.then_some(buffer));
                    let role = Role::window(metadata.and_then(|b| b.kind), None);
                    let font = base.for_role(frame, role, None);
                    let sample = "M".into();
                    let shape = |cache: &mut GlyphCache| {
                        let line = &cache.shape_cell(&text, font, None, false, &sample).line;
                        (line.runs[0].font_id, line.font_size)
                    };
                    let (id, size) = shape(warm);
                    assert_eq!((id, size), shape(&mut GlyphCache::new()));
                    assert_eq!(size, px(DEFAULT_FONT_SIZE_PX));
                    assert_eq!(
                        text.get_font_for_id(id).unwrap().family.as_str(),
                        if verified && buffer == 3 {
                            "Nugu Mono"
                        } else {
                            "Nugu Code"
                        }
                    );
                }
            };
            check(core.presented_frame(), &mut warm, false);
            let result = [1000, 1001]
                .into_iter()
                .zip(displayed)
                .map(|(win, buffer)| {
                    (
                        win,
                        SplitBuffer {
                            buffer,
                            kind: (buffer == 3).then_some(WindowKind::Terminal),
                            name: String::new(),
                            inspection: None,
                        },
                    )
                })
                .collect();
            core.step(CoreInput::AsyncCompletion {
                completion: AsyncCompletion::SplitBuffers {
                    epoch,
                    result: Some(result),
                },
            });
            check(core.presented_frame(), &mut warm, true);
        }
    }

    #[gpui::test]
    fn gpui_wide_glyph_does_not_shift_following_cell_or_hit_target(cx: &mut TestAppContext) {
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
                version: NvimVersion::new(0, 13, 0, false),
                ui2: Ui2ProbeStatus::Active,
            },
        });
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::GridResize {
                    grid: 2,
                    width: 40,
                    height: 22,
                },
                RedrawEvent::GridResize {
                    grid: 4,
                    width: 39,
                    height: 22,
                },
                RedrawEvent::WinPos {
                    grid: 2,
                    win: 1000,
                    start_row: 0,
                    start_col: 0,
                    width: 40,
                    height: 22,
                },
                RedrawEvent::WinPos {
                    grid: 4,
                    win: 1001,
                    start_row: 0,
                    start_col: 41,
                    width: 39,
                    height: 22,
                },
                RedrawEvent::GridLine {
                    grid: 4,
                    row: 0,
                    col_start: 0,
                    cells: vec![
                        GridLineCell {
                            text: "n".into(),
                            hl_id: Some(0),
                            repeat: 1,
                        },
                        GridLineCell {
                            text: "i".into(),
                            hl_id: None,
                            repeat: 1,
                        },
                        GridLineCell {
                            text: "n".into(),
                            hl_id: None,
                            repeat: 1,
                        },
                        GridLineCell {
                            text: "a".into(),
                            hl_id: None,
                            repeat: 1,
                        },
                        GridLineCell {
                            text: "界".into(),
                            hl_id: None,
                            repeat: 1,
                        },
                        GridLineCell {
                            text: String::new(),
                            hl_id: None,
                            repeat: 1,
                        },
                        GridLineCell {
                            text: "Z".into(),
                            hl_id: None,
                            repeat: 1,
                        },
                    ],
                    wrap: false,
                },
                RedrawEvent::Flush,
            ],
        });

        let frame = core.presented_frame().clone();
        let (_view, cx) = cx.add_window_view(|_window, _cx| gpui::Empty);
        cx.update(|window, _app| {
            let wide = GuifontCandidate {
                family: ICON_FAMILY.into(),
                height_pt: Some(24.0),
                bold: false,
                italic: false,
            };
            let font = GridFont {
                ink: None,
                family: DEFAULT_FONT_FAMILY,
                size_px: DEFAULT_FONT_SIZE_PX,
                face: GridFace::default(),
                fallbacks: None,
                wide: Some(&wide),
            };
            let metrics = measure_cell_metrics(window, font, 0.0);
            assert!(metrics.cell_width > 0.0);
            assert!(metrics.line_height > 0.0);

            let mut memory = PresentationMemory::new();
            let scene = PresentationScene::build(
                &frame,
                &mut memory,
                SceneParams::baseline(1200.0, 700.0, metrics),
            );

            let split4 = scene.windows.iter().find(|w| w.grid == 4).unwrap();
            let row0 = frame.grids.get(&4).unwrap().row_slice(0).unwrap();
            let positioned = layout_row_cells(
                window,
                row0,
                split4.rect.x,
                split4.rect.y,
                metrics,
                font,
                &BTreeMap::new(),
            );

            let wide_cell = positioned.iter().find(|c| c.text == "界").unwrap();
            let z_cell = positioned.iter().find(|c| c.text == "Z").unwrap();
            assert_eq!(wide_cell.col, 4);
            assert!(wide_cell.is_wide);
            assert!((wide_cell.span_width_px - metrics.cell_width * 2.0).abs() < 1e-4);

            // `Z` MUST start strictly at protocol col 6 (`split4.rect.x + 6 * cell_width`),
            // never shifted by `界`'s fallback shaped advance!
            assert_eq!(z_cell.col, 6);
            let expected_z_x = split4.rect.x + 6.0 * metrics.cell_width;
            assert!(
                (z_cell.x_px - expected_z_x).abs() < 1e-4,
                "expected Z at {expected_z_x}, got {}",
                z_cell.x_px
            );

            // Clicking the midpoint of `Z` in pixel space hits grid 4, row 0, col 6 ("Z")!
            let click_x = z_cell.x_px + metrics.cell_width * 0.5;
            let click_y = z_cell.y_px + metrics.line_height * 0.5;
            assert!(click_x > SIDEBAR_WIDTH_PX);
            let hit = scene.hit_test_px(&frame, click_x, click_y).unwrap();
            match hit {
                SceneHit::EditorCell(target) => {
                    assert_eq!(target.grid, 4);
                    assert_eq!(target.row, 0);
                    assert_eq!(target.col, 6);
                    assert_eq!(target.cell_text, "Z");
                    assert!(!target.is_wide_continuation);
                }
                other => panic!("expected EditorCell, got {other:?}"),
            }
        });
    }
}
