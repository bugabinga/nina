//! Protocol-authoritative cell placement and glyph painting for GPUI 0.3.
//!
//! Every cell in a Neovim linegrid row is positioned strictly at
//! `row_origin_x + col * cell_width`, regardless of fallback font advances
//! (CJK wide characters, emoji, Nerd Font icons).

use std::collections::HashMap;

use gpui::{
    App, Bounds, Font, FontFeatures, FontStyle, FontWeight, Hsla, PathBuilder, Pixels, Point,
    ShapedLine, SharedString, Size, TextRun, Window, fill, point, px, size,
};
use nina_core::presentation::scene::{CellMetrics, Rect};
use nina_core::presentation::sidebar::Rgb;
use nina_core::protocol::HlAttr;
use nina_core::state::{Grid, GridCell};
use smol_str::SmolStr;

const MAX_GLYPH_CACHE_ENTRIES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct GlyphKey {
    family: SmolStr,
    bold: bool,
    italic: bool,
    size_bits: u32,
    text: SmolStr,
}

/// Bounded per-cell shaped-glyph cache eliminating redundant `shape_line` calls on steady frames.
#[derive(Debug, Default)]
pub struct GlyphCache {
    entries: HashMap<GlyphKey, ShapedLine>,
}

impl GlyphCache {
    /// Creates a new [`GlyphCache`] with upfront reusable capacity.
    pub fn new() -> Self {
        Self {
            entries: HashMap::with_capacity(512),
        }
    }

    /// Returns a cached [`ShapedLine`] for a single cell, shaping once on miss.
    pub fn get_or_shape(
        &mut self,
        window: &Window,
        family: &str,
        bold: bool,
        italic: bool,
        font_size_px: f32,
        text: &SmolStr,
    ) -> &ShapedLine {
        let key = GlyphKey {
            family: SmolStr::new(family),
            bold,
            italic,
            size_bits: font_size_px.to_bits(),
            text: text.clone(),
        };
        if self.entries.len() >= MAX_GLYPH_CACHE_ENTRIES && !self.entries.contains_key(&key) {
            self.entries.clear();
        }
        self.entries.entry(key).or_insert_with(|| {
            let font = make_font(family, bold, italic);
            let run = TextRun {
                len: text.len(),
                font,
                color: gpui::white(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            window.text_system().shape_line(
                SharedString::from(text.as_str().to_string()),
                px(font_size_px),
                &[run],
                None,
            )
        })
    }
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

/// Register the bundled `JetBrains Mono` and `Symbols Nerd Font Mono` faces before opening a window.
/// Installed families take precedence. A platform rejection leaves system fallback available.
pub fn install_fonts(system: &gpui::TextSystem) {
    use std::borrow::Cow;
    let installed = system.all_font_names();
    let mut fonts: Vec<Cow<'static, [u8]>> = Vec::new();
    if !installed.iter().any(|name| name == DEFAULT_FONT_FAMILY) {
        fonts.push(Cow::Borrowed(include_bytes!(
            "../fonts/JetBrainsMono-Regular.ttf"
        )));
        fonts.push(Cow::Borrowed(include_bytes!(
            "../fonts/JetBrainsMono-Bold.ttf"
        )));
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
    static FALLBACKS: std::sync::LazyLock<gpui::FontFallbacks> = std::sync::LazyLock::new(|| {
        gpui::FontFallbacks::from_fonts(vec![DEFAULT_FONT_FAMILY.into(), ICON_FAMILY.into()])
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

/// Host-selected grid font. All cells retain the measured primary advance.
#[derive(Clone, Copy)]
pub struct GridFont<'a> {
    /// Installed primary family.
    pub family: &'a str,
    /// Logical text size.
    pub size_px: f32,
    /// Base emphasis before highlight attributes.
    pub face: nina_core::font::GridFace,
}

/// Measures primary monospace [`CellMetrics`] via GPUI's active `WindowTextSystem`.
pub fn measure_cell_metrics(
    window: &Window,
    grid_font: GridFont<'_>,
    linespace_px: f32,
) -> CellMetrics {
    let font_size_px = grid_font.size_px;
    let font = make_font(grid_font.family, grid_font.face.bold, grid_font.face.italic);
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
/// Used both by [`paint_grid_row`] and by automated cell-alignment verification tests.
#[expect(
    clippy::too_many_arguments,
    reason = "pure cell layout helper taking explicit font, metrics, and highlight table"
)]
pub fn layout_row_cells(
    window: &Window,
    row: &[GridCell],
    row_origin_x: f32,
    row_origin_y: f32,
    metrics: CellMetrics,
    font_family: &str,
    font_size_px: f32,
    hl_attrs: &std::collections::BTreeMap<u64, HlAttr>,
) -> Vec<PositionedCell> {
    let mut out = Vec::new();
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
        let family = attr.and_then(|a| a.font.as_deref()).unwrap_or(font_family);
        let font = make_font(
            family,
            attr.is_some_and(|a| a.bold),
            attr.is_some_and(|a| a.italic),
        );
        let run = TextRun {
            len: cell.text.len(),
            font,
            color: gpui::white(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let shaped = window.text_system().shape_line(
            SharedString::from(cell.text.as_str().to_string()),
            px(font_size_px),
            &[run],
            None,
        );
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
pub enum GridPaint {
    /// Preserve highlight colors at this opacity (0 to 1).
    Opacity(f32),
    /// Desaturate against the workspace canvas without showing underlying grids.
    Inactive(Rgb),
    /// Opaque grid with the completed span joined to its menu.
    Completing(nina_core::presentation::scene::CompletionWord),
}

impl GridPaint {
    fn color(self, rgb: Rgb) -> Hsla {
        match self {
            Self::Completing(_) => rgb_to_hsla(rgb, 1.0),
            Self::Opacity(alpha) => rgb_to_hsla(rgb, alpha),
            Self::Inactive(canvas) => rgb_to_hsla(rgb.inactive(canvas), 1.0),
        }
    }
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
    paint: GridPaint,
    hl_attrs: &std::collections::BTreeMap<u64, HlAttr>,
) {
    let start_idx = col_start as usize;
    let end_idx = start_idx.saturating_add(max_cols as usize).min(row.len());
    let slice = if start_idx < row.len() {
        &row[start_idx..end_idx]
    } else {
        return;
    };

    for (rel_idx, cell) in slice.iter().enumerate() {
        if cell.text.is_empty() {
            continue;
        }
        #[expect(
            clippy::cast_precision_loss,
            reason = "grid column indices fit cleanly in exact f32 integer range"
        )]
        let cell_x = row_origin_x + (rel_idx as f32) * metrics.cell_width;
        let is_wide = slice
            .get(rel_idx + 1)
            .is_some_and(|next| next.text.is_empty());
        let span_w = if is_wide {
            metrics.cell_width * 2.0
        } else {
            metrics.cell_width
        };

        let attr = hl_attrs.get(&cell.hl_id);
        let (fg_rgb, bg_opt) = resolve_cell_colors(attr, default_ink, default_canvas);
        if let Some(bg_rgb) = bg_opt {
            window.paint_quad(fill(
                Bounds {
                    origin: point(px(cell_x), px(row_origin_y)),
                    size: size(px(span_w + 0.5), px(metrics.line_height)),
                },
                paint.color(bg_rgb),
            ));
        }
        paint_cell_decorations(
            window,
            attr,
            cell_x,
            row_origin_y,
            span_w,
            fg_rgb,
            metrics,
            paint,
        );

        if cell.text == " " {
            continue;
        }

        let family = attr
            .and_then(|a| a.font.as_deref())
            .unwrap_or(grid_font.family);
        let font_size_px = grid_font.size_px;
        let face = grid_font.face.highlighted(attr);
        let color = paint.color(fg_rgb);
        let shaped = glyph_cache.get_or_shape(
            window,
            family,
            face.bold,
            face.italic,
            font_size_px,
            &cell.text,
        );

        // A fallback icon can advance two columns even in a one-cell protocol span.
        // Fit its ink, not the grid: the following glyph retains its Nvim origin.
        let advance = f32::from(shaped.width);
        let scale = if advance > span_w {
            span_w / advance
        } else {
            1.0
        };
        let glyph_size = px(font_size_px * scale);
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
                for glyph in &shaped_run.glyphs {
                    let origin: Point<Pixels> = point(
                        px(cell_x + extra_x) + glyph.position.x * scale,
                        px(baseline_y) + glyph.position.y * scale,
                    );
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
        if !cell.text.is_ascii() || advance > span_w {
            // GPUI expands fractional masks outward. Snap both edges to the same
            // device pixel as the adjacent cell rather than leaking one column.
            let dpi = window.scale_factor();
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
    if text.is_empty() {
        return 0.0;
    }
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

/// Paints a grid from the first visible `(row, column)`, moving only rows inside the tiled viewport.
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
    tile: Option<&nina_core::presentation::scene::TiledWindowSurface>,
    metrics: CellMetrics,
    grid_font: GridFont<'_>,
    default_ink: Rgb,
    default_canvas: Rgb,
    style: GridPaint,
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
                if let GridPaint::Completing(word) = style
                    && usize::try_from(word.row.saturating_sub(row_start)) == Ok(row_idx)
                    && word.row >= row_start
                {
                    let x = |col: u32| {
                        rect.x
                            + f32::from(
                                u16::try_from(col.saturating_sub(col_start)).unwrap_or(u16::MAX),
                            ) * metrics.cell_width
                    };
                    let r = Rect::new(
                        x(word.start),
                        row_y,
                        x(word.end) - x(word.start),
                        metrics.line_height,
                    );
                    window.paint_quad(fill(rect_to_bounds(r), rgb_to_hsla(word.background, 1.0)));
                }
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
    ink: Rgb,
    metrics: CellMetrics,
    paint: GridPaint,
) {
    let Some(attr) = attr else {
        return;
    };
    if !(attr.underline || attr.undercurl || attr.strikethrough) {
        return;
    }
    let color = paint.color(attr.special.map_or(ink, Rgb));
    let thickness = decoration_thickness(metrics);
    if attr.underline {
        window.paint_quad(fill(
            Bounds {
                origin: point(
                    px(cell_x),
                    px(row_origin_y + metrics.line_height - thickness),
                ),
                size: size(px(span_w + 0.5), px(thickness)),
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
                size: size(px(span_w + 0.5), px(thickness)),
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

pub(crate) fn resolve_cell_colors(
    attr: Option<&HlAttr>,
    default_ink: Rgb,
    default_canvas: Rgb,
) -> (Rgb, Option<Rgb>) {
    let Some(a) = attr else {
        return (default_ink, None);
    };
    let fg = a.foreground.map_or(default_ink, Rgb);
    let bg = a.background.map(Rgb);
    if a.reverse {
        (bg.unwrap_or(default_canvas), Some(fg))
    } else {
        (fg, bg)
    }
}

/// Computes deterministic `Size<Pixels>` from logical pixel dimensions.
pub fn size_px(width: f32, height: f32) -> Size<Pixels> {
    size(px(width), px(height))
}

#[cfg(test)]
mod tests {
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

    #[cfg(target_os = "linux")]
    #[test]
    fn bundled_faces_shape_text_and_nerd_icons_without_system_fonts() {
        use std::sync::Arc;
        let platform =
            gpui_renderer_wgpu::CosmicTextSystem::new_without_system_fonts(DEFAULT_FONT_FAMILY);
        let system = Arc::new(gpui::TextSystem::new(Arc::new(platform)));
        install_fonts(&system);
        let text = gpui::WindowTextSystem::new(system);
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
            let metrics = measure_cell_metrics(
                window,
                GridFont {
                    family: DEFAULT_FONT_FAMILY,
                    size_px: DEFAULT_FONT_SIZE_PX,
                    face: nina_core::font::GridFace::default(),
                },
                0.0,
            );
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
                DEFAULT_FONT_FAMILY,
                DEFAULT_FONT_SIZE_PX,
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
                SceneHit::Sidebar(other) => panic!("expected EditorCell, got Sidebar({other:?})"),
            }
        });
    }
}
