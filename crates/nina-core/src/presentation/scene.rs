//! Full deterministic workspace presentation scene (`NINA-SPEC-RUIBTQWT`).
//!
//! Combines the sidebar, tiled editor windows, `cmdheight` / `ui2` role surfaces,
//! external popupmenu, plugin/LSP floats, motion/feedback policies, redraw load-shedding,
//! and pixel-to-cell hit testing in one pure structure shared by headless tests, replay,
//! and native GPU renderers.

use std::collections::BTreeMap;
use std::sync::Arc;

use bumpalo::Bump;
use bumpalo::collections::Vec as BumpVec;
use serde::{Deserialize, Serialize};
use smol_str::SmolStr;
use unicode_width::UnicodeWidthStr;

use crate::presentation::sidebar::{
    MIN_CONTRAST_BASE, MIN_CONTRAST_DISTINGUISHING, MIN_CONTRAST_REMAINING, Rgb, SidebarLayout,
    SidebarTarget,
};
use crate::presentation::typography::{ChromeRole, TypeScale};
use crate::protocol::{CursorShape, HlAttr, OptionValue};
use crate::state::{CursorPosition, GridPlacement, HitTarget, PresentedFrame};

/// Maximum visible completion rows before scrolling (`NINA-SPEC-RUIBTQWT`).
pub const MAX_PUM_ROWS: usize = 10;

/// Maximum column width of the floating `cmdheight == 0` command box.
pub const MAX_FLOATING_CMD_COLS: u32 = 84;

/// Queued redraw-batch threshold above which nonessential decorative effects are shed first.
pub const LOAD_SHED_BACKLOG_THRESHOLD: usize = 4;

/// Horizontal padding between a padded float's outer rect and its first text cell.
pub const FLOAT_CONTENT_INSET_X_PX: f32 = 12.0;

/// Vertical padding between a padded float's outer rect and its first text line
/// (dialog, message and pager surfaces).
pub const FLOAT_CONTENT_INSET_Y_PX: f32 = 10.0;

/// Vertical padding of the command surface when `'cmdheight'` is `0`.
pub const COMMAND_CONTENT_INSET_Y_PX: f32 = 7.0;

const DEFAULT_FG: u32 = 0x00d4_d4d4;
const DEFAULT_BG: u32 = 0x0016_181d;

/// Logical pixel rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    /// Left X coordinate in logical pixels.
    pub x: f32,
    /// Top Y coordinate in logical pixels.
    pub y: f32,
    /// Width in logical pixels.
    pub width: f32,
    /// Height in logical pixels.
    pub height: f32,
}

impl Rect {
    /// Creates a new [`Rect`].
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Returns `true` when `(px, py)` lies inside `[x, x + width) × [y, y + height)`.
    pub fn contains(self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.x + self.width && py >= self.y && py < self.y + self.height
    }
}

/// Primary monospace cell geometry in logical pixels.
///
/// Protocol cell positions are always `origin + col * cell_width` and `origin + row * line_height`;
/// fallback font ink never alters these coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CellMetrics {
    /// Primary cell advance width in logical pixels (`> 0`).
    pub cell_width: f32,
    /// Primary cell line height in logical pixels (`> 0`).
    pub line_height: f32,
}

impl Default for CellMetrics {
    fn default() -> Self {
        Self {
            cell_width: 9.0,
            line_height: 22.0,
        }
    }
}

/// User-configured motion policy (`NINA-SPEC-RUIBTQWT`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MotionMode {
    /// Keep interactive motion; follow OS `reduce-motion` for decorative motion only.
    #[default]
    Auto,
    /// Enable both interactive and decorative motion.
    Full,
    /// Keep interactive motion only; disable decorative motion.
    Reduced,
    /// Disable both interactive and decorative motion.
    None,
}

impl std::fmt::Display for MotionMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Auto => "auto",
            Self::Full => "full",
            Self::Reduced => "reduced",
            Self::None => "none",
        })
    }
}

/// Independently toggleable visual feedback switches (`NINA-SPEC-RUIBTQWT`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectsConfig {
    /// Brief tapered streak on large cursor jumps.
    pub cursor_trail: bool,
    /// Dim and desaturate inactive windows when `>= 2` tiled windows are visible.
    pub focus_dim: bool,
    /// Soft inner mode tint from `MoreMsg`/`Question` colors.
    pub mode_tint: bool,
    /// Elevation shadows distinguishing layered surfaces.
    pub elevation: bool,
    /// Open a single verified inspection into available editor space.
    #[serde(default = "default_interline")]
    pub interline: bool,
    /// Fade top/bottom viewport edges only while scrolling.
    pub scroll_fade: bool,
    /// Busy shimmer animation (degrades to static bar without decorative motion).
    pub busy_shimmer: bool,
    /// Cursor-origin bell ripple animation.
    pub bell_ripple: bool,
    /// Brief glow on localized non-insert, non-scroll edits.
    pub change_glow: bool,
    /// Brief dim-and-restore on insert-mode typed cells.
    pub typing_ghost: bool,
}

const fn default_interline() -> bool {
    true
}

impl Default for EffectsConfig {
    fn default() -> Self {
        Self {
            cursor_trail: true,
            focus_dim: true,
            mode_tint: true,
            elevation: true,
            interline: true,
            scroll_fade: true,
            busy_shimmer: true,
            bell_ripple: true,
            change_glow: true,
            typing_ghost: true,
        }
    }
}

/// Resolved busy indicator state after applying motion policy and load-shedding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BusyIndicator {
    /// Editor is not busy.
    Hidden,
    /// Static progress bar (used when decorative motion is disabled or shed).
    StaticBar,
    /// Animated shimmer bar.
    Shimmer,
}

/// Effective feedback flags active for one rendered frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveFeedback {
    /// Whether interactive motion (scroll glide, cursor glide) is active.
    pub interactive_motion: bool,
    /// Whether decorative motion is active before load shedding.
    pub decorative_motion: bool,
    /// `true` when nonessential decorative effects were shed due to redraw backlog.
    pub effects_shed: bool,
    /// Whether cursor trail may render.
    pub cursor_trail: bool,
    /// Whether inactive tiled windows should dim (requires `>= 2` tiled windows).
    pub focus_dim: bool,
    /// Whether mode tint glow is active.
    pub mode_tint: bool,
    /// Whether shadows render.
    pub elevation: bool,
    /// Whether scroll edge fades are active.
    pub scroll_fade: bool,
    /// Busy indicator mode.
    pub busy_indicator: BusyIndicator,
    /// Whether bell ripple may animate.
    pub bell_ripple: bool,
    /// Filtered cell coordinates eligible for `change_glow` on this flush.
    pub change_glow_cells: Vec<(u64, u32, u32)>,
    /// Whether typing ghost is active on this flush.
    pub typing_ghost: bool,
}

/// Classification of a floating window without transferring role identity blindly across replacements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FloatRole {
    /// Active `ui2` command surface.
    Command,
    /// Modal `ui2` dialog over dimmed workspace (cells left verbatim).
    Dialog,
    /// Transient `ui2` top-right message card clear of pager.
    Message,
    /// Right-docked full-height `ui2` pager (focused or peek).
    Pager,
    /// Plugin or LSP anchored float (`NormalFloat`/`FloatBorder`).
    PluginFloat,
    /// Unfamiliar or replaced float rendered verbatim as readable cells.
    UnknownFloat,
}

#[derive(Debug, Clone, PartialEq)]
struct SidebarCacheKey {
    high_contrast: bool,
    tabline_epoch: u64,
    buffer_metadata_version: u64,
    terminals: Arc<BTreeMap<i64, crate::terminal::TerminalState>>,
    snapshot_flush_max: usize,
    default_colors: Option<(u32, u32, u32)>,
    hl_groups: Arc<BTreeMap<String, u64>>,
    hl_attrs: Arc<BTreeMap<u64, HlAttr>>,
    title: SmolStr,
    viewport_height_bits: u32,
    scroll_offset_bits: u32,
    font_size_bits: u32,
    sidebar_size_bits: Option<u32>,
    tuning: Tuning,
}

/// Persistent cross-frame UI presentation state (bump scratch arena, cached sidebar,
/// widest PUM width and pixel scroll offsets).
#[derive(Debug)]
pub struct PresentationMemory {
    arena: Bump,
    cached_sidebar: Option<(SidebarCacheKey, Arc<SidebarLayout>)>,
    pum_widest_px: f32,
    /// Popup scale the remembered width was measured at; a change starts a new measurement.
    pum_scale: f32,
    scroll_offsets_px: BTreeMap<u64, f32>,
}

impl Default for PresentationMemory {
    fn default() -> Self {
        Self {
            arena: Bump::with_capacity(8 * 1024),
            cached_sidebar: None,
            pum_widest_px: 0.0,
            pum_scale: 1.0,
            scroll_offsets_px: BTreeMap::new(),
        }
    }
}

impl Clone for PresentationMemory {
    fn clone(&self) -> Self {
        Self {
            arena: Bump::with_capacity(8 * 1024),
            cached_sidebar: self.cached_sidebar.clone(),
            pum_widest_px: self.pum_widest_px,
            pum_scale: self.pum_scale,
            scroll_offsets_px: self.scroll_offsets_px.clone(),
        }
    }
}

impl PresentationMemory {
    /// Creates empty [`PresentationMemory`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the fractional pixel scroll offset for tiled window `grid` with EOF/cursor clamping.
    ///
    /// Guarantees overscroll is bounded (`<= 4 * line_height`), stops when the last line reaches
    /// the bottom, and never lets a partial row hide the cursor cell.
    pub fn set_scroll_offset(
        &mut self,
        frame: &PresentedFrame,
        grid: u64,
        requested_px: f32,
        metrics: CellMetrics,
        spring_released: bool,
    ) -> f32 {
        let max_scroll = max_scroll_px(frame, grid, metrics);
        let max_overscroll = metrics.line_height * 4.0;
        let mut clamped = if spring_released {
            requested_px.clamp(0.0, max_scroll)
        } else {
            requested_px.clamp(-max_overscroll, max_scroll + max_overscroll)
        };

        // Ensure a partial row offset never hides the cursor inside this window (including at EOF
        // with scrolloff).
        if let Some(cursor) = frame.cursor
            && cursor.grid == grid
            && let Some(placement) = frame.placements.get(&grid)
        {
            let margin_top = frame.viewport_margins.get(&grid).map_or(0, |m| m.top);
            let cur_y =
                f32::from(u16::try_from(cursor.row).unwrap_or(u16::MAX)) * metrics.line_height;
            let min_visible_y =
                f32::from(u16::try_from(margin_top).unwrap_or(u16::MAX)) * metrics.line_height;
            let max_visible_y = f32::from(u16::try_from(placement.height).unwrap_or(u16::MAX))
                * metrics.line_height
                - metrics.line_height;
            let top_px = frame
                .viewports
                .get(&grid)
                .map_or(0.0, |v| u64_px(v.topline, metrics.line_height));
            let frac = clamped - top_px;
            let drawn_cur_y = cur_y - frac;
            if drawn_cur_y < min_visible_y || drawn_cur_y > max_visible_y {
                clamped = top_px.clamp(0.0, max_scroll);
            }
        }

        self.scroll_offsets_px.insert(grid, clamped);
        clamped
    }

    /// Returns the active fractional pixel scroll shift (`pos - topline * line_height`) for `grid`.
    pub fn fractional_scroll_px(
        &self,
        frame: &PresentedFrame,
        grid: u64,
        metrics: CellMetrics,
    ) -> f32 {
        scroll_offset_frac_px(&self.scroll_offsets_px, frame, grid, metrics)
    }
}

fn scroll_offset_frac_px(
    scroll_offsets_px: &BTreeMap<u64, f32>,
    frame: &PresentedFrame,
    grid: u64,
    metrics: CellMetrics,
) -> f32 {
    let Some(&pos) = scroll_offsets_px.get(&grid) else {
        return 0.0;
    };
    let top_px = frame
        .viewports
        .get(&grid)
        .map_or(0.0, |v| u64_px(v.topline, metrics.line_height));
    pos - top_px
}

impl crate::state::Ui2Windows {
    /// Resolve a floating window against Nvim's observed registry, not its stacking order.
    pub fn role(self, win: i64) -> Option<FloatRole> {
        if self.command == Some(win) {
            Some(FloatRole::Command)
        } else if self.dialog == Some(win) {
            Some(FloatRole::Dialog)
        } else if self.message == Some(win) {
            Some(FloatRole::Message)
        } else if self.pager == Some(win) {
            Some(FloatRole::Pager)
        } else {
            None
        }
    }
}

fn max_scroll_px(frame: &PresentedFrame, grid: u64, metrics: CellMetrics) -> f32 {
    let Some(vp) = frame.viewports.get(&grid) else {
        return 0.0;
    };
    let Some(placement) = frame.placements.get(&grid) else {
        return 0.0;
    };
    let margin_top = frame.viewport_margins.get(&grid).map_or(0, |m| m.top);
    let visible_rows = u64::from(placement.height.saturating_sub(margin_top));
    let total_lines = vp.line_count.unwrap_or(vp.botline);
    let max_top = total_lines.saturating_sub(visible_rows);
    u64_px(max_top, metrics.line_height)
}

fn u64_px(lines: u64, step: f32) -> f32 {
    #[expect(
        clippy::cast_precision_loss,
        reason = "scroll offset in pixels is represented in f32 layout coordinates"
    )]
    let px = (lines as f32) * step;
    px
}

pub use super::motion::TilePiece;

impl TilePiece {
    /// Cell-aligned paint origin and source indices for this clip.
    /// Includes one preceding column so an intersecting wide glyph keeps its leading cell.
    /// Apply `clip` as a mask when painting the result.
    pub fn paint_region(self, tile: Rect, metrics: CellMetrics) -> (Rect, (u32, u32)) {
        let origin_x = tile.x + self.offset[0];
        let origin_y = tile.y + self.offset[1];
        let row = px_to_index(self.clip.y - origin_y, metrics.line_height);
        let col = px_to_index(self.clip.x - origin_x, metrics.cell_width).saturating_sub(1);
        let x = origin_x + col_px(col, metrics.cell_width);
        let y = origin_y + row_px(row, metrics.line_height);
        (
            Rect::new(
                x,
                y,
                (self.clip.x + self.clip.width - x).max(0.0),
                (self.clip.y + self.clip.height - y).max(0.0),
            ),
            (row, col),
        )
    }
}

/// Positioned editor grid with a scrolling viewport, tiled or on its own native surface.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TiledWindowSurface {
    /// Grid handle.
    pub grid: u64,
    /// Neovim window handle.
    pub win: i64,
    /// Bounding rectangle in logical pixels.
    pub rect: Rect,
    /// Whether this window currently holds focus/cursor.
    pub focused: bool,
    /// Whether focus dimming applies to this inactive window.
    pub dimmed: bool,
    /// Rows outside this pixel band (winbar, status margins) stay stationary.
    pub scroll_rect: Rect,
    /// Fractional vertical scroll shift in pixels (0 when aligned).
    pub scroll_frac_px: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pieces: Option<[Option<TilePiece>; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seam: Option<([Option<Rect>; 3], f32)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    incision: Option<Rect>,
}

impl TiledWindowSurface {
    fn new(
        frame: &PresentedFrame,
        grid: u64,
        win: i64,
        rect: Rect,
        height: u32,
        metrics: CellMetrics,
        interactive: bool,
    ) -> Self {
        let margins = frame
            .viewport_margins
            .get(&grid)
            .copied()
            .unwrap_or_default();
        let top = margins.top.min(height);
        let end = height.saturating_sub(margins.bottom);
        let scroll_rect = Rect::new(
            rect.x,
            rect.y + row_px(top, metrics.line_height),
            rect.width,
            row_px(end.saturating_sub(top), metrics.line_height),
        );
        let scroll_frac_px = frame
            .scroll
            .get(&grid)
            .filter(|motion| interactive && motion.matches(win))
            .map_or(0.0, |motion| {
                motion.offset(frame, grid, top..end, metrics.line_height)
            });
        Self {
            grid,
            win,
            rect,
            focused: frame.cursor.is_some_and(|c| c.grid == grid),
            dimmed: false,
            scroll_rect,
            scroll_frac_px,
            pieces: None,
            seam: None,
            incision: None,
        }
    }

    pub(crate) fn set_motion(
        &mut self,
        pieces: [Option<TilePiece>; 3],
        seam: [Option<Rect>; 3],
        intensity: f32,
    ) {
        self.pieces = Some(pieces);
        self.seam = Some((seam, intensity));
        self.scroll_frac_px = 0.0;
    }

    pub(crate) fn set_incision(&mut self, incision: Option<Rect>) {
        self.incision = incision;
    }

    /// The growing separator itself, distinct from the moving contour of live cells.
    pub fn motion_incision(&self) -> Option<Rect> {
        self.incision
    }

    /// Motion clips with their live-cell translations. `None` means paint the settled rectangle.
    pub fn motion_pieces(&self) -> Option<&[Option<TilePiece>; 3]> {
        self.pieces.as_ref()
    }

    /// Stepped edge segments and their intensity, for paint only.
    pub fn motion_seam(&self) -> Option<(&[Option<Rect>; 3], f32)> {
        self.seam
            .as_ref()
            .map(|(segments, opacity)| (segments, *opacity))
    }

    /// Bounding box of visible live pieces, excluding light and retiring geometry.
    pub fn visible_bounds(&self) -> Rect {
        let Some(pieces) = self.motion_pieces() else {
            return self.rect;
        };
        pieces
            .iter()
            .flatten()
            .map(|piece| piece.clip)
            .reduce(|a, b| {
                let x = a.x.min(b.x);
                let y = a.y.min(b.y);
                Rect::new(
                    x,
                    y,
                    (a.x + a.width).max(b.x + b.width) - x,
                    (a.y + a.height).max(b.y + b.height) - y,
                )
            })
            .unwrap_or(Rect::new(self.rect.x, self.rect.y, 0.0, 0.0))
    }

    /// Whether a pixel belongs to a painted piece, rather than a masked portion or edge.
    pub fn contains_painted(&self, x: f32, y: f32) -> bool {
        self.pieces.as_ref().map_or_else(
            || self.rect.contains(x, y),
            |pieces| {
                pieces
                    .iter()
                    .flatten()
                    .any(|piece| piece.clip.contains(x, y))
            },
        )
    }

    /// Positions an external editor grid at the native content bounds, excluding window chrome.
    /// Unlike a tiled grid, dimensions come from the grid itself, not a `win_pos` placement.
    /// Returns `None` if the grid is no longer external or its cells have not arrived.
    pub fn external(
        frame: &PresentedFrame,
        grid: u64,
        rect: Rect,
        metrics: CellMetrics,
        font_resizing: bool,
    ) -> Option<Self> {
        let win = *frame.external_windows.get(&grid)?;
        let height = frame.grids.get(&grid)?.height;
        Some(Self::new(
            frame,
            grid,
            win,
            rect,
            height,
            metrics,
            interactive_motion(frame.tuning, font_resizing),
        ))
    }

    /// Resolves a pixel against this surface and its matching painted frame.
    /// Exposed gaps and outgoing historical rows are never input targets.
    pub fn hit_test_px(
        &self,
        frame: &PresentedFrame,
        metrics: CellMetrics,
        x: f32,
        y: f32,
    ) -> Option<HitTarget> {
        let (row, col) = self.source_cell(metrics, x, y)?;
        frame.grid_cell_target(self.grid, row, col)
    }

    pub(super) fn source_cell(&self, metrics: CellMetrics, x: f32, y: f32) -> Option<(u32, u32)> {
        let (x, y) = if let Some(pieces) = &self.pieces {
            let [dx, dy] = pieces
                .iter()
                .flatten()
                .find(|p| p.clip.contains(x, y))?
                .offset;
            (x - dx, y - dy)
        } else {
            (x, y)
        };
        if !self.rect.contains(x, y) {
            return None;
        }
        let source_y = if self.scroll_rect.contains(x, y) {
            let source = y + self.scroll_frac_px;
            if !self.scroll_rect.contains(x, source) {
                return None;
            }
            source
        } else {
            y
        };
        let row = px_to_index(source_y - self.rect.y, metrics.line_height);
        let col = px_to_index(x - self.rect.x, metrics.cell_width);
        Some((row, col))
    }

    /// Resolve wheel input over the outgoing strip to the adjacent live viewport edge.
    /// Unlike clicks, scrolling targets the window even as old rows pass under the pointer.
    /// Never route a wheel event through a margin or to a historical grid cell.
    pub fn wheel_edge_target(
        &self,
        frame: &PresentedFrame,
        metrics: CellMetrics,
        x: f32,
        y: f32,
    ) -> Option<HitTarget> {
        if !self.scroll_rect.contains(x, y) || self.scroll_rect.contains(x, y + self.scroll_frac_px)
        {
            return None;
        }
        let edge = if self.scroll_frac_px < 0.0 {
            self.scroll_rect.y + metrics.line_height * 0.5
        } else {
            self.scroll_rect.y + self.scroll_rect.height - metrics.line_height * 0.5
        };
        let row = px_to_index(edge - self.rect.y, metrics.line_height);
        let col = px_to_index(x - self.rect.x, metrics.cell_width);
        frame.grid_cell_target(self.grid, row, col)
    }

    /// The painted cell rectangle, including viewport displacement but not cursor shape.
    pub fn cell_rect(&self, row: u32, col: u32, metrics: CellMetrics) -> Rect {
        let r = self.untranslated_cell(row, col, metrics);
        self.translated_cell(r).unwrap_or(r)
    }

    /// Cell bounds when the entire cell is painted, excluding clipped viewport filler.
    pub fn painted_cell_rect(&self, row: u32, col: u32, metrics: CellMetrics) -> Option<Rect> {
        self.translated_cell(self.untranslated_cell(row, col, metrics))
    }

    fn translated_cell(&self, mut r: Rect) -> Option<Rect> {
        let [dx, dy] = self.visible_cell_offset(r)?;
        r.x += dx;
        r.y += dy;
        Some(r)
    }

    fn untranslated_cell(&self, row: u32, col: u32, metrics: CellMetrics) -> Rect {
        let y = self.rect.y + row_px(row, metrics.line_height);
        let shift = if self
            .scroll_rect
            .contains(self.rect.x, y + metrics.line_height * 0.5)
        {
            self.scroll_frac_px
        } else {
            0.0
        };
        Rect::new(
            self.rect.x + col_px(col, metrics.cell_width),
            y - shift,
            metrics.cell_width,
            metrics.line_height,
        )
    }
    fn visible_cell_offset(&self, cell: Rect) -> Option<[f32; 2]> {
        let Some(pieces) = &self.pieces else {
            return Some([0.0; 2]);
        };
        pieces.iter().flatten().find_map(|piece| {
            let [dx, dy] = piece.offset;
            (piece.clip.contains(cell.x + dx + 0.01, cell.y + dy + 0.01)
                && piece.clip.contains(
                    cell.x + dx + cell.width - 0.01,
                    cell.y + dy + cell.height - 0.01,
                ))
            .then_some([dx, dy])
        })
    }
}

/// Positioned `ui2` or floating surface in [`PresentationScene`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FloatingSurface {
    /// Grid handle.
    pub grid: u64,
    /// Neovim window handle.
    pub win: i64,
    /// Classified role.
    pub role: FloatRole,
    /// Bounding rectangle in logical pixels (constrained within viewport).
    pub rect: Rect,
    /// Unpadded dialog or dialog-associated prompt extent in pixels; padding yields to these cells.
    #[serde(default)]
    pub dialog_extent: Option<(f32, f32)>,
    /// Tighter row pitch when a widened dialog needs to share height with its prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dialog_line_height: Option<f32>,
    /// For wrapped floats, each visual row's original (row, column, cell count).
    /// Empty when the protocol rows fit intact.
    #[serde(default)]
    pub wrapped_rows: Vec<(u32, u32, u32)>,
    /// Additional visual rows hidden below the command output limit.
    #[serde(default)]
    pub overflow_rows: u32,
    /// First row visible after revealing the focused cell in a constrained float.
    #[serde(default)]
    pub scroll_row_start: u32,
    /// First column visible after revealing the focused cell.
    pub scroll_col_start: u32,
    /// Remaining edge emphasis (zero once settled); does not affect content opacity.
    #[serde(default)]
    pub edge_emphasis: f32,
    /// Paint and input reveal for an interline preview; the backing grid stays intact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inspection_clip: Option<Rect>,
    /// Whether the workspace behind this surface should dim (true for Dialog).
    pub dim_workspace: bool,
    /// Whether this surface currently holds focus (relevant for Pager accent vs peek dim).
    pub focused: bool,
    /// Panel background RGB (`Pmenu` / `NormalFloat`).
    pub background: Rgb,
    /// Layering z-index.
    pub zindex: u32,
}

impl FloatingSurface {
    /// Visible pixels; the text origin remains relative to the full rectangle.
    pub fn visible_rect(&self) -> Rect {
        self.inspection_clip.unwrap_or(self.rect)
    }

    /// Cell geometry shared by painting, accessibility and pointer mapping.
    pub fn cell_metrics(&self, mut metrics: CellMetrics) -> CellMetrics {
        metrics.line_height = self.dialog_line_height.unwrap_or(metrics.line_height);
        metrics
    }

    fn visual_cell(&self, cursor: CursorPosition) -> (u32, u32) {
        for (index, &(row, start, len)) in self.wrapped_rows.iter().enumerate() {
            if row == cursor.row && (start..start + len).contains(&cursor.col) {
                return (u32::try_from(index).unwrap_or(u32::MAX), cursor.col - start);
            }
        }
        (cursor.row, cursor.col)
    }

    /// Rectangle of the text cells inside [`Self::rect`].
    ///
    /// Dialog, message and pager surfaces and the zero-`'cmdheight'` command surface are drawn
    /// with padding, so painting, cursor placement and [`PresentationScene::hit_test_px`] must
    /// all derive their cell geometry from this one rectangle; every other float fills `rect`.
    /// Padding yields to the last visible cell before the viewport clips it.
    pub fn content_rect(&self, cmdheight: u32, metrics: CellMetrics) -> Rect {
        let (inset_x, inset_y) = match self.role {
            FloatRole::Dialog | FloatRole::Message | FloatRole::Pager => {
                (FLOAT_CONTENT_INSET_X_PX, FLOAT_CONTENT_INSET_Y_PX)
            }
            FloatRole::Command if cmdheight == 0 => {
                (FLOAT_CONTENT_INSET_X_PX, COMMAND_CONTENT_INSET_Y_PX)
            }
            FloatRole::Command | FloatRole::PluginFloat | FloatRole::UnknownFloat => {
                return self.rect;
            }
        };
        let (width, height) = self
            .dialog_extent
            .unwrap_or((metrics.cell_width, metrics.line_height));
        let inset_x = inset_x.min(((self.rect.width - width) * 0.5).max(0.0));
        let inset_y = inset_y.min(((self.rect.height - height) * 0.5).max(0.0));
        Rect::new(
            self.rect.x + inset_x,
            self.rect.y + inset_y,
            self.rect.width - 2.0 * inset_x,
            self.rect.height - 2.0 * inset_y,
        )
    }
}

/// Insert completion span, measured in protocol cells rather than item-label bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletionWord {
    /// Grid receiving the edit.
    pub grid: u64,
    /// Row shared by the popup anchor and cursor.
    pub row: u32,
    /// First cell at the reported anchor.
    pub start: u32,
    /// Exclusive cursor column after the completed text.
    pub end: u32,
    /// Menu background for completed cells except reverse-video highlights.
    pub background: Rgb,
}

/// External completion border, with Nvim's clockwise order for custom cells.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PopupBorderStyle {
    /// A one-stroke box.
    Single,
    /// A heavier one-stroke box.
    Bold,
    /// Two concentric strokes.
    Double,
    /// A one-stroke box with curved corners.
    Rounded,
    /// Whitespace padding only.
    Solid,
    /// Right and bottom shading only.
    Shadow,
    /// Eight entries starting at top left; empty sides take no space.
    Custom(Box<[SmolStr; 8]>),
}

impl PopupBorderStyle {
    fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "" | "none" => return None,
            "single" => Self::Single,
            "bold" => Self::Bold,
            "double" => Self::Double,
            "rounded" => Self::Rounded,
            "solid" => Self::Solid,
            "shadow" => Self::Shadow,
            custom => {
                let mut entries = custom.split(',');
                let cells =
                    std::array::from_fn(|_| SmolStr::from(entries.next().unwrap_or_default()));
                if custom.matches(',').count() != 7 || cells.iter().all(SmolStr::is_empty) {
                    return None;
                }
                Self::Custom(Box::new(cells))
            }
        })
    }

    fn insets(&self, width: f32, height: f32) -> [f32; 4] {
        let mut sides = [height, width, height, width];
        match self {
            Self::Shadow => return [0.0, width, height, 0.0],
            Self::Custom(cells) => {
                for (i, side) in sides.iter_mut().enumerate() {
                    if cells[i * 2 + 1].is_empty() {
                        *side = 0.0;
                    }
                }
            }
            _ => {}
        }
        sides
    }
}

/// Decoration outside the candidate panel, never part of a selectable row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PopupBorder {
    /// Effective style after fitting the viewport.
    pub style: PopupBorderStyle,
    /// Inner panel in the same logical coordinates as the outer menu.
    pub panel: Rect,
    /// Border glyph or stroke color.
    pub foreground: Rgb,
    /// Border cell or shadow fill.
    pub background: Rgb,
    /// Transparency percentage of the fill, independent of the glyphs.
    pub blend: u8,
    /// Shadow tip background and transparency, top right and bottom left.
    pub through: (Rgb, u8),
}

/// Positioned external completion popupmenu (`Pmenu` / `PmenuSel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PopupmenuSurface {
    /// Word joined to this menu when the insert cursor confirms its extent.
    #[serde(default)]
    pub word: Option<CompletionWord>,
    /// Menu bounding rectangle in logical pixels (kept strictly on-screen).
    pub rect: Rect,
    /// Optional border included in `rect`, excluded from candidate sizing.
    #[serde(default)]
    pub border: Option<PopupBorder>,
    /// Optional info panel rectangle, shrunk or omitted when neither side has room.
    pub info_rect: Option<Rect>,
    /// Whether this menu is joined to the active command area with shared background.
    pub joined_to_command: bool,
    /// Whether the menu flipped above its anchor to stay on-screen.
    pub flipped_above: bool,
    /// First visible item index (`0..items.len()`).
    pub scroll_top: usize,
    /// Number of visible rows (`<= MAX_PUM_ROWS`).
    pub visible_rows: usize,
    /// Whether the candidate list exceeds the visible row count.
    pub has_scrollbar: bool,
    /// Height of one entry in logical pixels, including the popup scale.
    pub row_height_px: f32,
    /// Width of one character cell in logical pixels, including the popup scale.
    pub cell_width_px: f32,
    /// Background RGB (`Pmenu`).
    pub background: Rgb,
    /// Selected row background RGB (`PmenuSel`).
    pub selected_background: Rgb,
    /// Default item foreground RGB (`Pmenu`).
    pub foreground: Rgb,
    /// Selected item foreground RGB (`PmenuSel`).
    pub selected_foreground: Rgb,
    /// Effective transparency percentage for unselected backgrounds.
    #[serde(default)]
    pub background_blend: u8,
    /// Effective transparency percentage for the selected background.
    #[serde(default)]
    pub selected_blend: u8,
}

impl PopupmenuSurface {
    /// Decorative elevation must not tint translucent rows or double an explicit border.
    pub fn allows_elevation(&self) -> bool {
        self.border.is_none() && self.background_blend == 0 && self.selected_blend == 0
    }

    /// Paint bounds during an insert-menu entrance. Grow away from the word
    /// without reflowing entries or delaying selection or accessible content.
    pub fn reveal(&self, progress: f32) -> Rect {
        let mut r = self.rect;
        if self.word.is_some() {
            r.height *= progress.clamp(0.0, 1.0);
            if self.flipped_above {
                r.y += self.rect.height - r.height;
            }
        }
        r
    }

    /// Candidate panel excluding border cells, including any padding and scrollbar.
    pub fn panel(&self) -> Rect {
        self.border
            .as_ref()
            .map_or(self.rect, |border| border.panel)
    }

    /// Scrollbar gutter. Use the right border when present, except for shadows.
    pub fn scrollbar(&self) -> Option<Rect> {
        if !self.has_scrollbar {
            return None;
        }
        let panel = self.panel();
        let right = panel.x + panel.width;
        let edge = self.rect.x + self.rect.width - right;
        let (x, width) = if edge >= self.cell_width_px * 0.5
            && self
                .border
                .as_ref()
                .is_some_and(|b| b.style != PopupBorderStyle::Shadow)
        {
            (right, edge)
        } else {
            let width = 8.0_f32.min(panel.width * 0.25);
            (right - width, width)
        };
        Some(Rect::new(x, panel.y, width, panel.height))
    }

    /// Logical Y of the first row, excluding the menu's outer vertical padding.
    pub fn first_row_y(&self) -> f32 {
        #[expect(clippy::cast_precision_loss, reason = "at most ten visible rows")]
        let rows_height = self.visible_rows as f32 * self.row_height_px;
        let panel = self.panel();
        panel.y + (panel.height - rows_height).clamp(0.0, 8.0) * 0.5
    }

    /// Resolve a click in this surface's coordinate space, including its painted reveal.
    /// Visible padding, scrollbar and documentation consume clicks without selecting an item.
    pub fn hit_test_px(&self, frame: &PresentedFrame, x: f32, y: f32) -> Option<SceneHit> {
        let menu = frame.popupmenu.as_ref()?;
        if frame.menu_alpha <= 0.0 {
            return None;
        }
        let revealed = self.reveal(frame.menu_alpha);
        if revealed.contains(x, y) {
            let start = self.first_row_y();
            let panel = self.panel();
            let is_row =
                panel.contains(x, y) && y >= start && self.scrollbar().is_none_or(|bar| x < bar.x);
            let item = is_row
                .then(|| px_to_index(y - start, self.row_height_px) as usize)
                .filter(|&row| row < self.visible_rows)
                .map(|row| self.scroll_top + row)
                .filter(|&item| item < menu.items.len());
            return Some(SceneHit::Completion { item });
        }
        let info = self.info_rect?;
        let selected = menu.items.get(usize::try_from(menu.selected).ok()?)?;
        let clip = Rect::new(info.x, revealed.y, info.width, revealed.height);
        (clip.contains(x, y) && !selected.info.trim().is_empty())
            .then_some(SceneHit::Completion { item: None })
    }
}

/// Resolved command area reservation and active command geometry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommandAreaSummary {
    /// Effective `'cmdheight'` option (`0` means no reserved bottom bar).
    pub cmdheight: u32,
    /// Reserved bottom bar height in logical pixels (`0.0` when `cmdheight == 0`).
    pub reserved_bottom_px: f32,
    /// Active command surface rectangle if currently visible.
    pub active_rect: Option<Rect>,
    /// Grid handle of active command surface if visible.
    pub active_grid: Option<u64>,
}

/// Result of pixel-space hit-testing against a [`PresentationScene`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SceneHit {
    /// Clicked a sidebar tab card or buffer row (handle-keyed).
    Sidebar(SidebarTarget),
    /// Clicked visible completion chrome, which does not forward editor mouse input.
    Completion {
        /// Absolute item index for a visible row, or `None` for nonselectable chrome.
        item: Option<usize>,
    },
    /// Clicked a protocol grid cell in the presented frame.
    EditorCell(HitTarget),
}

/// Session-local presentation overrides tried from the development inspector.
///
/// Each field is the effective value: the built-in baseline unless a developer overrides it.
/// Overrides never reach Nvim options or Nina's launch settings, and every change is recorded in
/// a development capture so replay reproduces the experiment.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tuning {
    /// Sidebar title band scale relative to the editor font.
    pub title_scale: f32,
    /// Tab and buffer label scale.
    pub label_scale: f32,
    /// Section header and path segment scale.
    pub header_scale: f32,
    /// Status banner scale.
    pub status_scale: f32,
    /// Completion popup scale.
    pub popupmenu_scale: f32,
    /// Sidebar geometry scale applied on top of the editor font scale.
    pub sidebar_scale: f32,
    /// Keep the sidebar at its reference size when the editor font grows.
    pub compact_sidebar: bool,
    /// Minimum contrast ratio for the primary basename text.
    pub contrast_base: f64,
    /// Minimum contrast ratio for distinguishing directory segments.
    pub contrast_distinguishing: f64,
    /// Minimum contrast ratio for remaining quiet path and index text.
    pub contrast_remaining: f64,
    /// Mode that interactive and decorative motion resolve from.
    pub motion_mode: MotionMode,
    /// Duration of decorative transitions in milliseconds; zero, the built-in value, is
    /// instant. Input and editor state never wait for it.
    pub motion_duration_ms: u32,
    /// Time before a fractional wheel offset starts settling, in milliseconds.
    pub scroll_hold_ms: u16,
    /// Time for an editor scroll or released wheel offset to settle, in milliseconds.
    pub scroll_settle_ms: u16,
    /// Cursor glide duration in milliseconds; zero snaps to the target.
    pub cursor_glide_ms: u16,
    /// Maximum changed cells per update for localized glow and typing feedback.
    pub glow_cell_limit: u16,
    /// Toggleable feedback effects.
    pub effects: EffectsConfig,
}

impl Default for Tuning {
    fn default() -> Self {
        let scale = TypeScale::default();
        Self {
            title_scale: scale.title,
            label_scale: scale.label,
            header_scale: scale.header,
            status_scale: scale.status,
            popupmenu_scale: scale.popupmenu,
            sidebar_scale: 1.0,
            compact_sidebar: false,
            contrast_base: MIN_CONTRAST_BASE,
            contrast_distinguishing: MIN_CONTRAST_DISTINGUISHING,
            contrast_remaining: MIN_CONTRAST_REMAINING,
            motion_mode: MotionMode::Auto,
            motion_duration_ms: 0,
            scroll_hold_ms: 80,
            scroll_settle_ms: 120,
            cursor_glide_ms: 85,
            glow_cell_limit: 64,
            effects: EffectsConfig::default(),
        }
    }
}

impl SceneParams {
    /// Baseline with explicit presentation overrides, overriding any recorded on the frame.
    #[must_use]
    pub fn with_tuning(mut self, tuning: Tuning) -> Self {
        self.tuning = Some(tuning);
        self
    }

    /// Baseline with a different editor font size in logical pixels.
    #[must_use]
    pub fn with_font_size(mut self, font_size_px: f32) -> Self {
        self.font_size_px = font_size_px;
        self
    }

    /// Baseline parameters for a `width × height` viewport with `metrics` cell geometry.
    pub fn baseline(width: f32, height: f32, metrics: CellMetrics) -> Self {
        Self {
            viewport_width_px: width,
            viewport_height_px: height,
            metrics,
            font_size_px: crate::font::DEFAULT_FONT_SIZE_PX,
            sidebar_scroll_px: 0.0,
            grid_face: crate::font::GridFace::default(),
            os_reduce_motion: false,
            pending_redraw_backlog: 0,
            font_resizing: false,
            tuning: None,
        }
    }
}

impl Tuning {
    /// Effective chrome type scale.
    /// Baseline with one chrome role scaled by `factor`.
    #[must_use]
    pub fn with_role_scale(self, role: ChromeRole, factor: f32) -> Self {
        let mut scale = self.type_scale();
        match role {
            ChromeRole::Title => scale.title = factor,
            ChromeRole::Label => scale.label = factor,
            ChromeRole::Header => scale.header = factor,
            ChromeRole::Status => scale.status = factor,
            ChromeRole::Popupmenu => scale.popupmenu = factor,
        }
        self.with_type_scale(scale)
    }

    /// Baseline with an explicit chrome type scale.
    #[must_use]
    pub fn with_type_scale(mut self, scale: TypeScale) -> Self {
        self.title_scale = scale.title;
        self.label_scale = scale.label;
        self.header_scale = scale.header;
        self.status_scale = scale.status;
        self.popupmenu_scale = scale.popupmenu;
        self
    }

    /// Baseline with a sidebar geometry scale.
    #[must_use]
    pub fn with_sidebar_scale(mut self, factor: f32) -> Self {
        self.sidebar_scale = factor.clamp(0.5, 2.0);
        self
    }

    /// Effective chrome type scale.
    pub fn type_scale(&self) -> TypeScale {
        TypeScale {
            title: self.title_scale,
            label: self.label_scale,
            header: self.header_scale,
            status: self.status_scale,
            popupmenu: self.popupmenu_scale,
        }
    }
}

/// Layout inputs the host measures and the core does not own: viewport size, cell geometry,
/// editor font size and sidebar scroll.
///
/// The live view records these whenever they change, so a replay lays every frame out exactly
/// as it was painted instead of at a normalized viewport.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutParams {
    /// Viewport width in logical pixels.
    pub viewport_width_px: f32,
    /// Viewport height in logical pixels.
    pub viewport_height_px: f32,
    /// Primary monospace cell geometry.
    pub metrics: CellMetrics,
    /// Editor font size in logical pixels.
    pub font_size_px: f32,
    /// Base editor face selected on the recording host.
    #[serde(default)]
    pub grid_face: crate::font::GridFace,
    /// Sidebar scroll offset in logical pixels.
    pub sidebar_scroll_px: f32,
}

impl Default for LayoutParams {
    /// The fixed 1200 × 700 viewport with default metrics that headless replay used before
    /// captures recorded their own.
    fn default() -> Self {
        Self {
            viewport_width_px: 1200.0,
            viewport_height_px: 700.0,
            metrics: CellMetrics::default(),
            font_size_px: crate::font::DEFAULT_FONT_SIZE_PX,
            sidebar_scroll_px: 0.0,
            grid_face: crate::font::GridFace::default(),
        }
    }
}

impl LayoutParams {
    /// Scene parameters for this layout. `tuning` is `None` for a frame's own recorded values.
    #[must_use]
    pub fn scene_params(self, tuning: Option<Tuning>) -> SceneParams {
        SceneParams {
            viewport_width_px: self.viewport_width_px,
            viewport_height_px: self.viewport_height_px,
            metrics: self.metrics,
            font_size_px: self.font_size_px,
            grid_face: self.grid_face,
            sidebar_scroll_px: self.sidebar_scroll_px,
            tuning,
            os_reduce_motion: false,
            pending_redraw_backlog: 0,
            font_resizing: false,
        }
    }
}

/// Inputs governing one deterministic [`PresentationScene::build`] pass.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SceneParams {
    /// Viewport width in logical pixels.
    pub viewport_width_px: f32,
    /// Viewport height in logical pixels.
    pub viewport_height_px: f32,
    /// Primary monospace cell geometry.
    pub metrics: CellMetrics,
    /// Editor font size in logical pixels resolved from `'guifont'`. Neovim owns the font, so
    /// the native chrome scales its text and sidebar geometry from this base.
    pub font_size_px: f32,
    /// Base editor face selected on the recording host.
    #[serde(default)]
    pub grid_face: crate::font::GridFace,
    /// Sidebar vertical scroll offset in pixels.
    pub sidebar_scroll_px: f32,
    /// Session-local presentation overrides. `None` uses the values recorded on the frame, so
    /// live painting and replay resolve identical geometry from the same input.
    pub tuning: Option<Tuning>,
    /// OS `reduce-motion` preference.
    pub os_reduce_motion: bool,
    /// Pending redraw batch backlog (triggers load-shedding when `>= LOAD_SHED_BACKLOG_THRESHOLD`).
    pub pending_redraw_backlog: usize,
    /// Whether a font-driven resize is currently in progress (suppresses size animation).
    pub font_resizing: bool,
}

/// Complete deterministic scene built from a [`PresentedFrame`] for rendering, replay, and hit-testing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PresentationScene {
    /// Flush index of the source [`PresentedFrame`].
    pub flush_index: usize,
    /// Viewport rectangle in logical pixels.
    pub viewport: Rect,
    /// Editor canvas rectangle (to the right of the fixed-width sidebar).
    pub editor_rect: Rect,
    /// Primary cell metrics used to place every grid cell.
    pub metrics: CellMetrics,
    /// Default foreground and background RGB.
    pub default_fg: Rgb,
    /// Default background RGB.
    pub default_bg: Rgb,
    /// Fixed-width sidebar layout (shared via `Arc` when tabline epoch is unchanged).
    pub sidebar: Arc<SidebarLayout>,
    /// Tiled editor window surfaces.
    pub windows: Vec<TiledWindowSurface>,
    /// Region in which moving tiles replace default-grid decoration and input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tile_motion_rect: Option<Rect>,
    /// Open inspection space, with no editor input target outside its preview.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inspection_gap: Option<Rect>,
    /// Command area reservation (`cmdheight == 0` vs `N > 0`) and active box.
    pub command_area: CommandAreaSummary,
    /// Ordered floating and `ui2` surfaces (sorted back-to-front by z-index).
    pub floats: Vec<FloatingSurface>,
    /// External completion popupmenu layout, if open.
    pub popupmenu: Option<PopupmenuSurface>,
    /// Completion owned by a separate grid, in pixels relative to its first cell.
    #[serde(default)]
    pub external_popupmenu: Option<(u64, PopupmenuSurface)>,
    /// Visible cursor rectangle in logical pixels (`None` while busy or cursor absent).
    pub cursor_rect: Option<Rect>,
    /// Active cursor geometry.
    pub cursor_shape: CursorShape,
    /// Effective chrome type scale after applying `tuning`.
    pub type_scale: TypeScale,
    /// Base editor face selected on the recording host.
    #[serde(default)]
    pub grid_face: crate::font::GridFace,

    /// Effective feedback/animation flags after motion policy and load-shedding.
    pub feedback: ActiveFeedback,
    /// Whether the scene is currently editable (`false` when disconnected or refused).
    pub editable: bool,
}

impl PresentationScene {
    /// Builds a fresh [`PresentationScene`] from `frame`, persistent `memory`, and `params`.
    ///
    /// For zero-allocation steady-state rendering loops, prefer [`Self::build_into`] with a
    /// long-lived reusable scene buffer.
    pub fn build(
        frame: &PresentedFrame,
        memory: &mut PresentationMemory,
        params: SceneParams,
    ) -> Self {
        let mut scene = Self::empty(frame, memory, params);
        Self::build_into(frame, memory, params, &mut scene);
        scene
    }

    fn empty(frame: &PresentedFrame, memory: &mut PresentationMemory, params: SceneParams) -> Self {
        let sidebar = resolve_cached_sidebar(frame, memory, params);
        Self {
            flush_index: 0,
            viewport: Rect::new(0.0, 0.0, 0.0, 0.0),
            editor_rect: Rect::new(0.0, 0.0, 0.0, 0.0),
            metrics: params.metrics,
            default_fg: Rgb(DEFAULT_FG),
            default_bg: Rgb(DEFAULT_BG),
            sidebar,
            windows: Vec::with_capacity(frame.placements.len().max(4)),
            tile_motion_rect: None,
            inspection_gap: None,
            command_area: CommandAreaSummary {
                cmdheight: 0,
                reserved_bottom_px: 0.0,
                active_rect: None,
                active_grid: None,
            },
            floats: Vec::with_capacity(4),
            popupmenu: None,
            external_popupmenu: None,
            cursor_rect: None,
            cursor_shape: CursorShape::Block,
            type_scale: TypeScale::default(),
            grid_face: crate::font::GridFace::default(),
            feedback: ActiveFeedback {
                interactive_motion: true,
                decorative_motion: true,
                effects_shed: false,
                cursor_trail: false,
                focus_dim: false,
                mode_tint: false,
                elevation: false,
                scroll_fade: false,
                busy_indicator: BusyIndicator::Hidden,
                bell_ripple: false,
                change_glow_cells: Vec::new(),
                typing_ghost: false,
            },
            editable: false,
        }
    }

    /// Rebuilds `out` in place from `frame`, `memory`, and `params`, reusing `out`'s existing
    /// `Vec` capacities and `memory`'s bump arena so steady-state frames perform zero heap
    /// allocations.
    pub fn build_into(
        frame: &PresentedFrame,
        memory: &mut PresentationMemory,
        params: SceneParams,
        out: &mut Self,
    ) {
        // Reuse one pre-allocated bump arena per frame for transient layout scratch slices.
        memory.arena.reset();

        let (fg_u32, bg_u32, _) = frame.default_colors.unwrap_or((DEFAULT_FG, DEFAULT_BG, 0));
        let default_ink = Rgb(fg_u32);
        let default_canvas = Rgb(bg_u32);

        let viewport = Rect::new(
            0.0,
            0.0,
            params.viewport_width_px,
            params.viewport_height_px,
        );
        let params = resolve_tuning(frame, params);
        let sidebar = resolve_cached_sidebar(frame, memory, params);
        // The sidebar widens with the editor font, so the editor starts at its resolved edge.
        let editor_x = sidebar.width_px.min(params.viewport_width_px);
        let editor_width = (params.viewport_width_px - editor_x).max(0.0);

        let cmdheight = extract_cmdheight(frame);
        let reserved_bottom_px =
            f32::from(u16::try_from(cmdheight).unwrap_or(u16::MAX)) * params.metrics.line_height;
        let editor_rect = Rect::new(editor_x, 0.0, editor_width, params.viewport_height_px);

        resolve_feedback_into(frame, params, &mut out.feedback);

        let active_grid = frame.cursor.map(|c| c.grid);
        out.windows.clear();
        out.tile_motion_rect = None;
        out.inspection_gap = None;
        out.floats.clear();
        let mut active_cmd_rect: Option<Rect> = None;
        let mut active_cmd_grid: Option<u64> = None;
        let mut wrapped_prompt_rect: Option<Rect> = None;
        let mut wide_dialog = false;
        let has_dialog;

        // Resolve panel colors from Neovim highlight groups.
        let panel_bg =
            group_bg(frame, "Pmenu").unwrap_or_else(|| default_ink.mix(default_canvas, 0.08));
        let float_bg = group_bg(frame, "NormalFloat").unwrap_or(panel_bg);

        // Scope bump-arena scratch slices so `memory` is free afterward for `layout_popupmenu`.
        {
            // Tiles are already in presentation order. Only floats need scratch
            // space for sorting, and ordinary editing often has none.
            let mut classified: BumpVec<'_, (&GridPlacement, FloatRole)> =
                BumpVec::new_in(&memory.arena);
            for p in frame.placements.values() {
                if p.floating {
                    let role =
                        frame
                            .ui2_windows
                            .role(p.win)
                            .unwrap_or(if p.anchor_grid.is_some() {
                                FloatRole::PluginFloat
                            } else {
                                FloatRole::UnknownFloat
                            });
                    classified.push((p, role));
                    continue;
                }
                let rect = Rect::new(
                    editor_x + col_px(p.screen_col, params.metrics.cell_width),
                    row_px(p.screen_row, params.metrics.line_height),
                    col_px(p.width, params.metrics.cell_width),
                    row_px(p.height, params.metrics.line_height),
                );
                let mut surface = TiledWindowSurface::new(
                    frame,
                    p.grid,
                    p.win,
                    rect,
                    p.height,
                    params.metrics,
                    out.feedback.interactive_motion,
                );
                surface.dimmed = !frame.high_contrast && out.feedback.focus_dim && !surface.focused;
                if out.feedback.interactive_motion && !frame.scroll.contains_key(&p.grid) {
                    surface.scroll_frac_px = scroll_offset_frac_px(
                        &memory.scroll_offsets_px,
                        frame,
                        p.grid,
                        params.metrics,
                    );
                }
                out.windows.push(surface);
            }
            if let [only] = out.windows.as_mut_slice() {
                only.dimmed = false;
            }
            if out.feedback.decorative_motion
                && !out.feedback.effects_shed
                && !params.font_resizing
                && !frame.high_contrast
                && frame.ime.preedit.is_none()
                && let Some(motion) = frame.feedback.tiles
            {
                for window in &mut out.windows {
                    motion.apply(window, editor_rect, params.metrics, frame);
                }
                // A shrinking clip must never mask the live caret. Keep the whole pair
                // settled if it cannot currently show that cell at native size.
                let covers_cursor = frame.cursor.is_none_or(|c| {
                    out.windows
                        .iter()
                        .find(|window| window.grid == c.grid)
                        .is_none_or(|window| {
                            let cols = if frame
                                .grids
                                .get(&c.grid)
                                .and_then(|grid| grid.cell(c.row, c.col.saturating_add(1)))
                                .is_some_and(|cell| cell.text.is_empty())
                            {
                                2.0
                            } else {
                                1.0
                            };
                            let r = Rect::new(
                                window.rect.x + col_px(c.col, params.metrics.cell_width),
                                window.rect.y + row_px(c.row, params.metrics.line_height),
                                cols * params.metrics.cell_width,
                                params.metrics.line_height,
                            );
                            window.visible_cell_offset(r).is_some()
                        })
                });
                if covers_cursor {
                    out.tile_motion_rect = Some(motion.bounds(editor_rect, params.metrics));
                } else {
                    for window in &mut out.windows {
                        window.pieces = None;
                        window.seam = None;
                        window.incision = None;
                    }
                }
            }

            classified.sort_by_key(|(p, _)| (p.zindex, p.compindex, p.grid));
            let pager_rect = classified
                .iter()
                .any(|&(_, role)| role == FloatRole::Pager)
                .then(|| {
                    let pw = (editor_width * 0.55).clamp(0.0, 620.0).min(editor_width);
                    Rect::new(
                        params.viewport_width_px - pw,
                        0.0,
                        pw,
                        params.viewport_height_px,
                    )
                });

            has_dialog = classified
                .iter()
                .any(|&(_, role)| role == FloatRole::Dialog);
            for &(p, role) in &classified {
                let grid_data = frame.grids.get(&p.grid).map(AsRef::as_ref);
                let cursor = frame.cursor.filter(|c| c.grid == p.grid);
                let content_cols = grid_data
                    .map_or(p.width.max(1), grid_content_cols)
                    .max(cursor.map_or(0, |c| c.col.saturating_add(1)));
                let grid_rows = grid_data.map_or(p.height.max(1), |g| g.height.max(1));

                let mut dialog_extent = None;
                let mut wrapped_rows = Vec::new();
                let mut overflow_rows = 0;
                let (rect, dim_workspace, bg) = match role {
                    FloatRole::Pager => {
                        let r = pager_rect.unwrap_or(editor_rect);
                        let cols = px_to_index(
                            r.width - 2.0 * FLOAT_CONTENT_INSET_X_PX,
                            params.metrics.cell_width,
                        );
                        if content_cols > cols
                            && let Some(grid) = grid_data
                        {
                            wrapped_rows = wrap_output(grid, cols, cursor);
                        }
                        (r, false, panel_bg)
                    }
                    FloatRole::Message => {
                        let right_edge = pager_rect.map_or(params.viewport_width_px, |pr| pr.x);
                        let avail_w =
                            (right_edge - editor_x - 32.0).max(params.metrics.cell_width * 4.0);
                        let desired_w = col_px(content_cols + 3, params.metrics.cell_width);
                        let w = desired_w.min(520.0).min(avail_w);
                        let h = (row_px(grid_rows, params.metrics.line_height) + 20.0).min(
                            (params.viewport_height_px - 32.0).max(params.metrics.line_height),
                        );
                        let x = (right_edge - 16.0 - w).max(editor_x + 8.0);
                        (Rect::new(x, 16.0, w, h), false, panel_bg)
                    }
                    FloatRole::Dialog => {
                        let metrics = params.metrics;
                        let mut text_w = col_px(content_cols, metrics.cell_width);
                        let mut bounds = editor_rect;
                        if text_w > editor_width
                            && let Some(grid) = grid_data
                        {
                            let editor_cols = px_to_index(editor_width, metrics.cell_width);
                            wrapped_rows = wrap_output(grid, editor_cols, cursor);
                            // Extra wraps must not make Nina's page shorter than Nvim's
                            // paging step. Borrow width from the sidebar before clipping.
                            let full_cols = px_to_index(viewport.width, metrics.cell_width);
                            let fit_rows = px_to_index(viewport.height, metrics.line_height);
                            if wrapped_rows.len() > fit_rows as usize && full_cols > editor_cols {
                                wide_dialog = true;
                                bounds = viewport;
                                wrapped_rows = wrap_output(grid, full_cols, cursor);
                                text_w = col_px(wrapped_cols(&wrapped_rows), metrics.cell_width);
                            }
                        }
                        let height = if wrapped_rows.is_empty() {
                            grid_rows
                        } else {
                            u32::try_from(wrapped_rows.len()).unwrap_or(u32::MAX)
                        };
                        let text_h = row_px(height, metrics.line_height);
                        dialog_extent = Some((text_w, text_h));
                        let w = (text_w + 4.0 * metrics.cell_width).min(bounds.width);
                        let h = (text_h + 28.0).min(bounds.height);
                        let x = bounds.x + (bounds.width - w) * 0.5;
                        let y = ((params.viewport_height_px - h) * 0.5).max(0.0);
                        (Rect::new(x, y, w, h), true, panel_bg)
                    }
                    FloatRole::Command => {
                        let editing = frame.mode.starts_with("cmdline");
                        if !editing
                            && cmdheight == 0
                            && !grid_data.is_some_and(grid_has_non_blank_text)
                        {
                            continue;
                        }
                        let layout = |rows| {
                            layout_command_box(frame, rows, cmdheight, editor_rect, params.metrics)
                        };
                        let mut r = layout(grid_rows);
                        let padding = if cmdheight == 0 {
                            2.0 * FLOAT_CONTENT_INSET_X_PX
                        } else {
                            0.0
                        };
                        let cols = px_to_index(r.width - padding, params.metrics.cell_width);
                        // ui2 can split a modal interaction across the dialog and the command
                        // grid. A fixed prompt prefix can't be reached by moving the caret.
                        // Use the companion dialog as a layout hint, not as a control parser.
                        // Standalone command input still scrolls horizontally.
                        let prompt = wide_dialog || (editing && has_dialog && cursor.is_some());
                        if (wide_dialog || ((!editing || prompt) && content_cols > cols))
                            && let Some(grid) = grid_data
                        {
                            let width = if wide_dialog {
                                viewport
                                    .width
                                    .min(col_px(MAX_FLOATING_CMD_COLS, params.metrics.cell_width))
                            } else if prompt && cmdheight == 0 {
                                editor_width
                                    .min(col_px(MAX_FLOATING_CMD_COLS, params.metrics.cell_width))
                            } else {
                                r.width
                            };
                            let columns = if prompt {
                                px_to_index(width, params.metrics.cell_width)
                            } else {
                                cols
                            };
                            wrapped_rows = wrap_output(grid, columns, cursor);
                            let n = u32::try_from(wrapped_rows.len()).unwrap_or(u32::MAX);
                            let inset = if cmdheight == 0 && !wide_dialog {
                                2.0 * COMMAND_CONTENT_INSET_Y_PX
                            } else {
                                0.0
                            };
                            let visible_height = if prompt {
                                let text_h = row_px(n, params.metrics.line_height);
                                let max_cols = wrapped_cols(&wrapped_rows);
                                dialog_extent =
                                    Some((col_px(max_cols, params.metrics.cell_width), text_h));
                                // Stack the surfaces rather than growing over the choices.
                                let max_height = (editor_rect.height - params.metrics.line_height)
                                    .max(params.metrics.line_height)
                                    .min(editor_rect.height);
                                let height =
                                    (text_h.max(reserved_bottom_px) + inset).min(max_height);
                                let bounds = if wide_dialog { viewport } else { editor_rect };
                                r = Rect::new(
                                    bounds.x + (bounds.width - width) * 0.5,
                                    bounds.height - height,
                                    width,
                                    height,
                                );
                                wrapped_prompt_rect = Some(r);
                                height
                            } else {
                                let limit = command_output_limit(
                                    frame,
                                    px_to_index(editor_rect.height, params.metrics.line_height),
                                );
                                let upstream_capped =
                                    frame.viewports.get(&p.grid).is_some_and(|v| {
                                        v.win == p.win
                                            && v.line_count.is_some_and(|lines| v.botline < lines)
                                    });
                                // Neovim has already limited the source rows. Their local
                                // wrapping must not hide the end of that preview a second time.
                                let rows = if upstream_capped {
                                    n
                                } else {
                                    n.min(limit.max(grid_rows))
                                };
                                r = layout(rows);
                                let available = r.height - inset;
                                let shown =
                                    px_to_index(available, params.metrics.line_height) as usize;
                                if upstream_capped && shown > 1 && shown < wrapped_rows.len() {
                                    // If the screen itself is too short, keep the beginning
                                    // and end of the published preview in source order.
                                    let end = wrapped_rows.len() - 1;
                                    wrapped_rows.drain(shown - 1..end);
                                }
                                available
                            };
                            overflow_rows = n.saturating_sub(px_to_index(
                                visible_height,
                                params.metrics.line_height,
                            ));
                        }
                        active_cmd_rect = Some(r);
                        active_cmd_grid = Some(p.grid);
                        (r, false, panel_bg)
                    }
                    FloatRole::PluginFloat | FloatRole::UnknownFloat => (
                        plugin_bounds(p, editor_rect, params.metrics),
                        false,
                        float_bg,
                    ),
                };

                out.floats.push(FloatingSurface {
                    grid: p.grid,
                    win: p.win,
                    role,
                    rect,
                    scroll_col_start: 0,
                    scroll_row_start: 0,
                    edge_emphasis: 0.0,
                    inspection_clip: None,
                    dialog_extent,
                    dialog_line_height: None,
                    wrapped_rows,
                    overflow_rows,
                    dim_workspace,
                    focused: active_grid == Some(p.grid),
                    background: bg,
                    zindex: p.zindex,
                });
            }
        }

        // Starting another command can move the preceding output into a dialog.
        // Keep even a one-cell prompt clear of it. Prefer moving the dialog
        // over moving the prompt away from the editor cursor.
        if wrapped_prompt_rect.is_none()
            && let Some(prompt) = active_cmd_rect
            && let Some(dialog) = out.floats.iter_mut().find(|f| f.role == FloatRole::Dialog)
            && dialog.rect.y < prompt.y + prompt.height
            && dialog.rect.y + dialog.rect.height > prompt.y
        {
            if dialog.rect.height <= prompt.y {
                dialog.rect.y = prompt.y - dialog.rect.height;
            } else if prompt.y + prompt.height + dialog.rect.height <= editor_rect.height {
                dialog.rect.y = prompt.y + prompt.height;
            } else if let Some(cmd) = out.floats.iter_mut().find(|f| f.role == FloatRole::Command) {
                cmd.rect.y = editor_rect.height - prompt.height;
                active_cmd_rect = Some(cmd.rect);
                wrapped_prompt_rect = Some(cmd.rect);
            }
        }

        // A dialog without a cursor cannot scroll to rows we crop locally.
        // If stacking would hide choices, borrow the sidebar for the prompt
        // instead. Keep the dialog's entire Nvim viewport and scrolling intact.
        if !wide_dialog
            && let Some(prompt) = wrapped_prompt_rect
            && out.floats.iter().any(|f| {
                f.role == FloatRole::Dialog && f.dialog_extent.is_some_and(|(_, h)| h > prompt.y)
            })
            && let Some(cmd) = out.floats.iter_mut().find(|f| f.role == FloatRole::Command)
            && let Some(grid) = frame.grids.get(&cmd.grid)
        {
            let cols = px_to_index(editor_x, params.metrics.cell_width).max(1);
            cmd.wrapped_rows = wrap_output(grid, cols, frame.cursor.filter(|c| c.grid == cmd.grid));
            let rows = u32::try_from(cmd.wrapped_rows.len()).unwrap_or(u32::MAX);
            let height = row_px(rows, params.metrics.line_height).min(editor_rect.height);
            cmd.rect = Rect::new(0.0, editor_rect.height - height, editor_x, height);
            cmd.dialog_extent = Some((editor_x, height));
            cmd.overflow_rows =
                rows.saturating_sub(px_to_index(height, params.metrics.line_height));
            active_cmd_rect = Some(cmd.rect);
            wrapped_prompt_rect = Some(cmd.rect);
        }

        for surface in &mut out.floats {
            if surface.role == FloatRole::Dialog {
                let height = wrapped_prompt_rect
                    .filter(|prompt| wide_dialog || prompt.x >= editor_x)
                    .map_or(viewport.height, |prompt| prompt.y);
                if wide_dialog
                    && let Some((w, nominal)) = surface.dialog_extent
                    && nominal > height
                    && height >= nominal * 0.9
                {
                    // Give back leading, not a row of text. Round down so the last
                    // row fits both pixel clipping and integer hit-testing.
                    let pitch = (params.metrics.line_height * height / nominal)
                        .floor()
                        .max(1.0);
                    let rows = u32::try_from(surface.wrapped_rows.len()).unwrap_or(u32::MAX);
                    surface.dialog_line_height = Some(pitch);
                    surface.dialog_extent = Some((w, row_px(rows, pitch)));
                }
                surface.rect.height = surface.rect.height.min(height);
                surface.rect.y = surface.rect.y.min(height - surface.rect.height);
            }
            if surface.role == FloatRole::Pager && cmdheight > 0 {
                surface.rect.height = active_cmd_rect.map_or_else(
                    || (editor_rect.height - reserved_bottom_px).max(0.0),
                    |cmd| cmd.y,
                );
            }
            if out.feedback.decorative_motion
                && !out.feedback.effects_shed
                && !params.font_resizing
                && !frame.high_contrast
            {
                use super::feedback::{STRUCTURAL_MS, remaining};
                if let Some(&age) = frame.feedback.float_edges.get(&surface.grid) {
                    surface.edge_emphasis = remaining(age, STRUCTURAL_MS);
                }
                if matches!(
                    surface.role,
                    FloatRole::PluginFloat | FloatRole::UnknownFloat
                ) && let Some(mv) = frame.feedback.float_moves.get(&surface.grid)
                {
                    let [x, y] = mv.offset();
                    let r = &mut surface.rect;
                    r.x = (r.x + x * params.metrics.cell_width)
                        .clamp(editor_x, editor_x + (editor_rect.width - r.width).max(0.0));
                    r.y = (r.y + y * params.metrics.line_height).clamp(
                        editor_rect.y,
                        editor_rect.y + (editor_rect.height - r.height).max(0.0),
                    );
                }
            }
            if let Some(cursor) = frame.cursor.filter(|c| c.grid == surface.grid) {
                let metrics = surface.cell_metrics(params.metrics);
                let content = surface.content_rect(cmdheight, metrics);
                let cols = px_to_index(content.width, metrics.cell_width);
                let rows = px_to_index(content.height, metrics.line_height);
                let (row, col) = surface.visual_cell(cursor);
                surface.scroll_col_start = col.saturating_sub(cols.saturating_sub(1));
                surface.scroll_row_start = row.saturating_sub(rows.saturating_sub(1));
            } else if surface.role == FloatRole::Pager
                && let Some(origin) = frame
                    .feedback
                    .origins
                    .iter()
                    .find(|c| c.grid == surface.grid)
                && let Some(grid) = frame.grids.get(&surface.grid)
            {
                let content = surface.content_rect(cmdheight, params.metrics);
                let cols = px_to_index(content.width, params.metrics.cell_width).max(1);
                let rows = px_to_index(content.height, params.metrics.line_height).max(1);
                if surface.wrapped_rows.is_empty() {
                    surface.scroll_row_start = origin.row.min(grid.height.saturating_sub(rows));
                    surface.scroll_col_start = origin.col.min(grid.width.saturating_sub(cols));
                } else {
                    let height = u32::try_from(surface.wrapped_rows.len()).unwrap_or(u32::MAX);
                    surface.scroll_row_start = origin.row.min(height.saturating_sub(rows));
                }
            }
        }

        if out.tile_motion_rect.is_none()
            && !params.font_resizing
            && !out.feedback.effects_shed
            && params.tuning.unwrap_or_default().effects.interline
            && super::interline::allowed(frame)
            && let Some(inspection) = frame.feedback.inspection
        {
            inspection.apply(out, editor_rect, params.metrics);
        }

        let command_area = CommandAreaSummary {
            cmdheight,
            reserved_bottom_px,
            active_rect: active_cmd_rect,
            active_grid: active_cmd_grid,
        };

        let external_anchor = frame
            .popupmenu
            .as_ref()
            .and_then(|menu| u64::try_from(menu.grid).ok())
            .filter(|grid| frame.external_windows.contains_key(grid));
        let menu_bounds = external_anchor
            .and_then(|grid| frame.grids.get(&grid))
            .map_or(editor_rect, |cells| {
                Rect::new(
                    0.0,
                    0.0,
                    col_px(cells.width, params.metrics.cell_width),
                    row_px(cells.height, params.metrics.line_height),
                )
            });
        let anchor_cell = frame.popupmenu.as_ref().map(|menu| {
            let grid = u64::try_from(menu.grid)
                .ok()
                .or(active_cmd_grid)
                .unwrap_or(1);
            compute_cursor_rect(
                CursorPosition {
                    grid,
                    row: u32::try_from(menu.row).unwrap_or(0),
                    col: u32::try_from(menu.col).unwrap_or(0),
                },
                &out.windows,
                &out.floats,
                menu_bounds.x,
                params.metrics,
                cmdheight,
            )
        });
        let anchor_pane = frame.popupmenu.as_ref().and_then(|menu| {
            out.windows
                .iter()
                .find(|pane| pane.focused && u64::try_from(menu.grid) == Ok(pane.grid))
                .map(|pane| pane.rect)
        });
        let popupmenu = layout_popupmenu(
            frame,
            memory,
            &command_area,
            PopupGeometry {
                editor_rect: menu_bounds,
                anchor_cell,
                anchor_pane,
                metrics: params.metrics,
                type_scale: params.tuning.unwrap_or_default().type_scale(),
            },
            default_ink,
            default_canvas,
            panel_bg,
        );

        let cursor_rect = if frame.busy || frame.active_external_window().is_some() {
            None
        } else {
            frame.cursor.map(|c| {
                compute_cursor_rect(
                    c,
                    &out.windows,
                    &out.floats,
                    editor_x,
                    params.metrics,
                    command_area.cmdheight,
                )
            })
        };

        out.flush_index = frame.flush_index;
        out.viewport = viewport;
        out.editor_rect = editor_rect;
        out.metrics = params.metrics;
        out.default_fg = default_ink;
        out.default_bg = default_canvas;
        out.sidebar = sidebar;
        out.command_area = command_area;
        if let Some(grid) = external_anchor {
            out.external_popupmenu = popupmenu.map(|menu| (grid, menu));
            out.popupmenu = None;
        } else {
            out.external_popupmenu = None;
            out.popupmenu = popupmenu;
        }
        out.cursor_rect = cursor_rect;
        if out.feedback.interactive_motion
            && out.tile_motion_rect.is_none()
            && frame.ime.preedit.is_none()
            && let Some([dx, dy]) = frame
                .feedback
                .cursor_displacement(params.tuning.unwrap_or_default().cursor_glide_ms)
            && let Some(rect) = &mut out.cursor_rect
        {
            rect.x += dx * params.metrics.cell_width;
            rect.y += dy * params.metrics.line_height;
        }
        out.cursor_shape = frame.cursor_style.cursor_shape;
        out.grid_face = params.grid_face;
        out.type_scale = params.tuning.unwrap_or_default().type_scale();
        out.editable = frame.editable;
    }

    /// Hit-tests a logical pixel coordinate `(x, y)` against the presented frame the user saw.
    ///
    /// Sidebar clicks return handle-keyed [`SceneHit::Sidebar`]; editor clicks map strictly
    /// through protocol cell geometry (`col * cell_width`, `row * line_height`), so fallback
    /// glyph ink never shifts cell hit targets.
    pub fn hit_test_px(&self, frame: &PresentedFrame, x: f32, y: f32) -> Option<SceneHit> {
        if let Some(hit) = self
            .popupmenu
            .as_ref()
            .and_then(|menu| menu.hit_test_px(frame, x, y))
        {
            return Some(hit);
        }
        // Front-to-back check over visible floats first. The padding band belongs to the float
        // (a click there must never fall through to the window behind it) and resolves to the
        // nearest edge cell; cell geometry starts at the shared content rectangle.
        for float_surf in self.floats.iter().rev() {
            if float_surf.visible_rect().contains(x, y)
                && let Some(grid) = frame.grids.get(&float_surf.grid)
            {
                if frame
                    .placements
                    .get(&float_surf.grid)
                    .is_some_and(|p| !frame.receives_pointer(p))
                {
                    continue;
                }
                let metrics = float_surf.cell_metrics(self.metrics);
                let content = float_surf.content_rect(self.command_area.cmdheight, metrics);
                let col = px_to_index(x - content.x, metrics.cell_width)
                    .saturating_add(float_surf.scroll_col_start)
                    .min(grid.width.saturating_sub(1));
                let row = px_to_index(y - content.y, metrics.line_height)
                    .saturating_add(float_surf.scroll_row_start)
                    .min(grid.height.saturating_sub(1));
                let (row, col) = if float_surf.wrapped_rows.is_empty() {
                    (row, col)
                } else {
                    let visual = px_to_index(y - content.y, metrics.line_height)
                        .saturating_add(float_surf.scroll_row_start);
                    let &(original, start, len) = float_surf
                        .wrapped_rows
                        .get(visual as usize)
                        .or_else(|| float_surf.wrapped_rows.last())?;
                    (original, start + col.min(len - 1))
                };
                if let Some(cell) = grid.cell(row, col) {
                    let is_wide_continuation = cell.text.is_empty()
                        && col > 0
                        && grid
                            .cell(row, col - 1)
                            .is_some_and(|prev| !prev.text.is_empty());
                    return Some(SceneHit::EditorCell(HitTarget {
                        grid: float_surf.grid,
                        win: Some(float_surf.win),
                        row,
                        col,
                        cell_text: cell.text.to_string(),
                        is_wide_continuation,
                        flush_index: self.flush_index,
                    }));
                }
            }
        }

        if !self.editor_rect.contains(x, y) {
            return self.sidebar.hit_test(x, y).map(SceneHit::Sidebar);
        }

        // Next check tiled editor windows (accounting for active fractional scroll offset).
        for win in &self.windows {
            if win.contains_painted(x, y) && frame.grids.contains_key(&win.grid) {
                // A spring gap contains no editor cell. Never fall through to grid 1.
                return win
                    .hit_test_px(frame, self.metrics, x, y)
                    .map(SceneHit::EditorCell);
            }
        }

        if self
            .tile_motion_rect
            .is_some_and(|region| region.contains(x, y))
        {
            // This canvas belongs to the moving pair, not an invisible editor cell.
            return None;
        }
        // Fall back to visible default grid 1 coordinates.
        let screen_col = px_to_index(x - self.editor_rect.x, self.metrics.cell_width);
        let screen_row = px_to_index(y - self.editor_rect.y, self.metrics.line_height);
        frame
            .grid_cell_target(1, screen_row, screen_col)
            .map(SceneHit::EditorCell)
    }
}

fn interactive_motion(tuning: Tuning, font_resizing: bool) -> bool {
    !font_resizing && tuning.motion_mode != MotionMode::None
}

fn resolve_feedback_into(frame: &PresentedFrame, params: SceneParams, out: &mut ActiveFeedback) {
    let interactive_motion =
        interactive_motion(params.tuning.unwrap_or_default(), params.font_resizing);
    let decorative_base = match params.tuning.unwrap_or_default().motion_mode {
        MotionMode::Full => true,
        MotionMode::Auto => !params.os_reduce_motion && !frame.feedback.reduce_motion,
        MotionMode::Reduced | MotionMode::None => false,
    };
    let backlog = params.pending_redraw_backlog.max(frame.feedback.backlog);
    let effects_shed = backlog >= LOAD_SHED_BACKLOG_THRESHOLD;
    if effects_shed && !out.effects_shed {
        tracing::debug!(
            backlog,
            threshold = LOAD_SHED_BACKLOG_THRESHOLD,
            "shedding nonessential decorative effects under redraw load"
        );
    }
    let decorative = decorative_base && !effects_shed && !frame.high_contrast;

    let busy_indicator = if !frame.busy {
        BusyIndicator::Hidden
    } else if decorative && params.tuning.unwrap_or_default().effects.busy_shimmer {
        BusyIndicator::Shimmer
    } else {
        BusyIndicator::StaticBar
    };

    let is_insert = frame.mode.starts_with("insert");
    out.change_glow_cells.clear();
    if decorative
        && params.tuning.unwrap_or_default().effects.change_glow
        && !is_insert
        && frame.changed_cells.len()
            <= usize::from(params.tuning.unwrap_or_default().glow_cell_limit)
    {
        out.change_glow_cells
            .extend_from_slice(&frame.changed_cells);
    }

    let bell_fired = frame.feedback.bell.is_some();

    out.interactive_motion = interactive_motion;
    out.decorative_motion = decorative_base;
    out.effects_shed = effects_shed;
    out.cursor_trail = decorative && params.tuning.unwrap_or_default().effects.cursor_trail;
    out.focus_dim = params.tuning.unwrap_or_default().effects.focus_dim;
    out.mode_tint = params.tuning.unwrap_or_default().effects.mode_tint;
    out.elevation = !effects_shed
        && !frame.high_contrast
        && params.tuning.unwrap_or_default().effects.elevation;
    out.scroll_fade = decorative && params.tuning.unwrap_or_default().effects.scroll_fade;
    out.busy_indicator = busy_indicator;
    out.bell_ripple =
        decorative && params.tuning.unwrap_or_default().effects.bell_ripple && bell_fired;
    out.typing_ghost =
        decorative && params.tuning.unwrap_or_default().effects.typing_ghost && is_insert;
}

fn layout_command_box(
    frame: &PresentedFrame,
    grid_rows: u32,
    cmdheight: u32,
    editor_rect: Rect,
    metrics: CellMetrics,
) -> Rect {
    if cmdheight > 0 {
        let h = (row_px(grid_rows.max(cmdheight), metrics.line_height)).min(editor_rect.height);
        let y = (editor_rect.height - h).max(0.0);
        return Rect::new(editor_rect.x, y, editor_rect.width, h);
    }

    // cmdheight == 0: centered on last editor cursor line, <= 84 columns.
    let max_w = (editor_rect.width - 48.0).max(metrics.cell_width * 8.0);
    let w = col_px(MAX_FLOATING_CMD_COLS, metrics.cell_width)
        .min(max_w)
        .min(editor_rect.width);
    let h = (row_px(grid_rows, metrics.line_height) + 2.0 * COMMAND_CONTENT_INSET_Y_PX)
        .min((editor_rect.height - 16.0).max(metrics.line_height))
        .min(editor_rect.height);

    let anchor_y = frame
        .last_editor_cursor
        .and_then(|c| {
            let p = frame.placements.get(&c.grid)?;
            Some(row_px(
                p.screen_row.saturating_add(c.row),
                metrics.line_height,
            ))
        })
        .unwrap_or(editor_rect.height * 0.5);

    let x = editor_rect.x + ((editor_rect.width - w) * 0.5).max(0.0);
    let free = editor_rect.height - h;
    let margin = (free * 0.5).min(8.0);
    let y = (anchor_y - COMMAND_CONTENT_INSET_Y_PX).clamp(margin, free - margin);
    Rect::new(x, y, w, h)
}

/// Where a popupmenu is laid out: the editor it is anchored in and the cell geometry of its
/// own text, which scales with the popup override while the anchor stays in editor cells.
#[derive(Clone, Copy)]
struct PopupGeometry {
    editor_rect: Rect,
    anchor_cell: Option<Rect>,
    anchor_pane: Option<Rect>,
    metrics: CellMetrics,
    type_scale: TypeScale,
}

fn layout_popupmenu(
    frame: &PresentedFrame,
    memory: &mut PresentationMemory,
    command_area: &CommandAreaSummary,
    geometry: PopupGeometry,
    default_ink: Rgb,
    default_canvas: Rgb,
    panel_bg: Rgb,
) -> Option<PopupmenuSurface> {
    let Some(pum) = &frame.popupmenu else {
        memory.pum_widest_px = 0.0;
        return None;
    };
    if pum.items.is_empty() {
        memory.pum_widest_px = 0.0;
        return None;
    }

    let PopupGeometry {
        editor_rect,
        anchor_cell,
        anchor_pane,
        metrics,
        type_scale,
    } = geometry;
    // Use the completion face's recorded geometry when available. The anchor was already
    // resolved in editor cells and must not move to this independent row and column pitch.
    let baseline = TypeScale::default();
    let (metrics, popup_scale) = frame
        .role_fonts
        .get(&crate::typography::Role::Completion)
        .and_then(|font| {
            font.completion_metrics
                .map(|metrics| (font.size_px, metrics))
        })
        .map_or_else(
            || (metrics, type_scale.popupmenu / baseline.popupmenu),
            |(size, metrics)| {
                let size_at = |scale: TypeScale| scale.size_px(size, ChromeRole::Popupmenu);
                (metrics, size_at(type_scale) / size_at(baseline))
            },
        );
    let row_height = metrics.line_height * popup_scale;
    let cell_width = metrics.cell_width * popup_scale;
    if (memory.pum_scale - popup_scale).abs() > f32::EPSILON {
        memory.pum_widest_px = 0.0;
        memory.pum_scale = popup_scale;
    }

    let command = command_area.active_rect.filter(|_| {
        pum.grid == -1
            || command_area
                .active_grid
                .is_some_and(|grid| u64::try_from(pum.grid) == Ok(grid))
    });
    // Keep the entire prompt or completed word clear. The menu may shrink and
    // scroll, but must not cover the cell the user is editing.
    let cell = anchor_cell?;
    let anchor = command.unwrap_or(cell);
    let above = anchor.y.clamp(0.0, editor_rect.height);
    let below = (anchor.y + anchor.height).clamp(0.0, editor_rect.height);
    let available = above.max(editor_rect.height - below);
    // Sacrifice padding before text. If even one row cannot fit, keep the prompt.
    if available < row_height {
        return None;
    }
    // Size options count candidates and columns, not surrounding border cells.
    // Drop decoration rather than losing the last usable row or column.
    let style = frame
        .options
        .get("pumborder")
        .and_then(OptionValue::as_str)
        .and_then(PopupBorderStyle::parse)
        .filter(|style| {
            let [t, r, b, l] = style.insets(cell_width, row_height);
            available >= t + row_height + b && editor_rect.width >= l + cell_width + r
        });
    let [top, right_edge, bottom, left_edge] = style
        .as_ref()
        .map_or([0.0; 4], |s| s.insets(cell_width, row_height));
    let padding = if style.is_some() {
        top + bottom
    } else {
        (available - row_height).min(8.0)
    };
    let rows_fit = usize::try_from(px_to_index(available - padding, row_height))
        .unwrap_or(1)
        .max(1);
    let configured_rows = match frame.options.get("pumheight") {
        Some(OptionValue::Int(rows)) if *rows > 0 => usize::try_from(*rows).unwrap_or(usize::MAX),
        _ => usize::MAX,
    };
    let visible_rows = pum
        .items
        .len()
        .min(MAX_PUM_ROWS)
        .min(rows_fit)
        .min(configured_rows);
    let has_scrollbar = pum.items.len() > visible_rows;
    let selected = usize::try_from(pum.selected).unwrap_or(0);
    let scroll_top = if selected >= visible_rows {
        selected + 1 - visible_rows
    } else {
        0
    };

    // Deterministic preferred width in display cells. The native painter budgets
    // against actual shaped advances, which can differ with font/fallback.
    let max_item_columns = pum
        .items
        .iter()
        .map(|it| it.word.width() + it.kind.width() + it.menu.width() + 4)
        .max()
        .unwrap_or(8);
    let raw_w = col_px(u32::try_from(max_item_columns).unwrap_or(80), cell_width) + 28.0;
    memory.pum_widest_px = memory.pum_widest_px.max(raw_w);
    let width_limit = |option| {
        let cols = frame.options.get(option)?.as_int()?;
        (cols > 0).then(|| col_px(u32::try_from(cols).unwrap_or(u32::MAX), cell_width))
    };
    let panel_width = memory
        .pum_widest_px
        .max(width_limit("pumwidth").unwrap_or(0.0))
        .min(width_limit("pummaxwidth").unwrap_or(f32::INFINITY))
        .min(editor_rect.width - left_edge - right_edge);
    let pw = panel_width + left_edge + right_edge;
    let ph =
        (row_px(u32::try_from(visible_rows).unwrap_or(1), row_height) + padding).min(available);

    let joined_to_command = command.is_some();
    let flipped_above = below + ph > editor_rect.height;
    let ay = if flipped_above {
        (above - ph).max(0.0)
    } else {
        below
    };
    let editor_right = editor_rect.x + editor_rect.width;
    let mut left = editor_rect.x;
    let mut right = editor_right;
    // Move the entire choice list only if it fits beside the same word without
    // shrinking or changing rows. Keep floats, external windows and commands on
    // their existing paths; an attached documentation panel uses viewport space.
    if !joined_to_command
        && frame.mode.starts_with("insert")
        && let Some(pane) = anchor_pane
        && pane.contains(cell.x, cell.y)
        && editor_rect.contains(cell.x, cell.y)
        && ay >= pane.y
        && ay + ph <= pane.y + pane.height
    {
        let pane_left = pane.x.max(left);
        let pane_right = (pane.x + pane.width).min(right);
        if pw <= pane_right - pane_left {
            left = pane_left;
            right = pane_right;
        }
    }
    let rect = Rect::new(
        (cell.x - left_edge).clamp(left, (right - pw).max(left)),
        ay,
        pw,
        ph,
    );

    // Attach to one side without covering any choices. Prefer the right when the
    // full panel fits; otherwise use whichever side can show more documentation.
    let info_rect = if pum.items.iter().any(|it| !it.info.trim().is_empty()) {
        let right_edge = rect.x + rect.width;
        let right = editor_rect.x + editor_rect.width - right_edge;
        let left = rect.x - editor_rect.x;
        let desired = col_px(36, cell_width);
        let on_right = right >= desired || right >= left;
        let info_w = desired.min(if on_right { right } else { left });
        (info_w >= cell_width * 8.0).then(|| {
            let x = if on_right {
                right_edge
            } else {
                rect.x - info_w
            };
            Rect::new(x, rect.y, info_w, rect.height)
        })
    } else {
        None
    };

    let bg = if joined_to_command {
        panel_bg
    } else {
        group_bg(frame, "Pmenu").unwrap_or(panel_bg)
    };
    let fg = group_fg(frame, "Pmenu").unwrap_or(default_ink);
    let selected_background =
        group_bg(frame, "PmenuSel").unwrap_or_else(|| default_ink.mix(default_canvas, 0.18));
    let selected_foreground = group_fg(frame, "PmenuSel").unwrap_or(default_ink);
    let (bg, fg, selected_background, selected_foreground) = if frame.high_contrast {
        (default_canvas, default_ink, default_ink, default_canvas)
    } else {
        (bg, fg, selected_background, selected_foreground)
    };

    let word = frame
        .cursor
        .filter(|c| {
            !joined_to_command
                && frame.mode.starts_with("insert")
                && u64::try_from(pum.grid) == Ok(c.grid)
                && i64::from(c.row) == pum.row
        })
        .and_then(|c| {
            let start = u32::try_from(pum.col).ok()?;
            (start < c.col).then_some(CompletionWord {
                grid: c.grid,
                row: c.row,
                start,
                end: c.col,
                background: bg,
            })
        });
    let default_blend = match frame.options.get("pumblend") {
        Some(OptionValue::Int(level)) => u8::try_from((*level).clamp(0, 100)).unwrap_or(0),
        _ => 0,
    };
    let blend = |group, fallback| {
        if frame.high_contrast {
            return 0;
        }
        frame
            .hl_groups
            .get(group)
            .and_then(|id| frame.hl_attrs.get(id))
            .and_then(|attr| attr.blend)
            .unwrap_or(fallback)
    };
    let border = style.map(|style| {
        let [shadow, through] = frame.popup_shadows;
        let (background, transparency) = if frame.high_contrast {
            (bg, 0)
        } else if style == PopupBorderStyle::Shadow {
            (
                Rgb(shadow.background.unwrap_or(0)),
                shadow.blend.unwrap_or(80),
            )
        } else {
            (
                group_bg(frame, "PmenuBorder").unwrap_or(bg),
                blend("PmenuBorder", default_blend),
            )
        };
        PopupBorder {
            style,
            panel: Rect::new(rect.x + left_edge, ay + top, panel_width, ph - top - bottom),
            foreground: if frame.high_contrast {
                fg
            } else {
                group_fg(frame, "PmenuBorder").unwrap_or(fg)
            },
            background,
            blend: transparency,
            through: if frame.high_contrast {
                (bg, 0)
            } else {
                (
                    Rgb(through.background.unwrap_or(0)),
                    through.blend.unwrap_or(100),
                )
            },
        }
    });
    Some(PopupmenuSurface {
        border,
        word,
        rect,
        info_rect,
        joined_to_command,
        flipped_above,
        scroll_top,
        visible_rows,
        has_scrollbar,
        row_height_px: row_height,
        cell_width_px: cell_width,
        background: bg,
        selected_background,
        foreground: fg,
        selected_foreground,
        background_blend: blend("Pmenu", default_blend),
        selected_blend: blend("PmenuSel", default_blend),
    })
}

impl PresentationScene {
    /// Ink for depth below floating surfaces: their drop shadows and the backdrop that
    /// dims the workspace behind a dialog.
    ///
    /// Borrowed from the active theme: the canvas at 60% brightness, the same dark ink as
    /// tile seams. Under a light theme this is a tinted grey rather than black, keeping
    /// the dialog edge in the theme's own family. Occlusion, not emphasis: callers do not
    /// alter it for high contrast.
    #[must_use]
    pub fn depth_ink(&self) -> Rgb {
        self.default_bg.mix(Rgb(0), 0.6)
    }

    /// Completion attached to this grid, excluding unrelated native surfaces.
    pub fn completion_word(&self, grid: u64) -> Option<CompletionWord> {
        self.popupmenu
            .as_ref()
            .or_else(|| self.external_popupmenu.as_ref().map(|(_, m)| m))
            .and_then(|m| m.word)
            .filter(|word| word.grid == grid)
    }
}

fn plugin_bounds(p: &GridPlacement, editor: Rect, metrics: CellMetrics) -> Rect {
    let width = col_px(p.width, metrics.cell_width).min(editor.width);
    let height = row_px(p.height, metrics.line_height).min(editor.height);
    let x = editor.x + col_px(p.screen_col, metrics.cell_width).min(editor.width - width);
    let y = row_px(p.screen_row, metrics.line_height).min(editor.height - height);
    Rect::new(x, y, width, height)
}

fn compute_cursor_rect(
    cursor: CursorPosition,
    windows: &[TiledWindowSurface],
    floats: &[FloatingSurface],
    editor_x: f32,
    metrics: CellMetrics,
    cmdheight: u32,
) -> Rect {
    if let Some(f) = floats.iter().find(|f| f.grid == cursor.grid) {
        let metrics = f.cell_metrics(metrics);
        let (row, col) = f.visual_cell(cursor);
        let rel_col = col.saturating_sub(f.scroll_col_start);
        let content = f.content_rect(cmdheight, metrics);
        return Rect::new(
            content.x + col_px(rel_col, metrics.cell_width),
            content.y + row_px(row.saturating_sub(f.scroll_row_start), metrics.line_height),
            metrics.cell_width,
            metrics.line_height,
        );
    }
    if let Some(w) = windows.iter().find(|w| w.grid == cursor.grid) {
        return w.cell_rect(cursor.row, cursor.col, metrics);
    }
    Rect::new(
        editor_x + col_px(cursor.col, metrics.cell_width),
        row_px(cursor.row, metrics.line_height),
        metrics.cell_width,
        metrics.line_height,
    )
}

/// ui2 leaves multiline errors collapsed at positive cmdheight. Request its own
/// temporary expansion so Nvim owns the spill indicator and next-key dismissal.
pub(crate) fn command_overflow(frame: &PresentedFrame) -> Option<crate::state::CoreEffect> {
    let rows = extract_cmdheight(frame).max(1);
    if !frame.editable
        || frame.mode.starts_with("cmdline")
        || command_output_limit(frame, rows) <= rows
    {
        return None;
    }
    frame
        .placements
        .values()
        .filter(|p| p.floating && frame.ui2_windows.command == Some(p.win))
        .find_map(|p| {
            let viewport = frame.viewports.get(&p.grid).filter(|v| v.win == p.win)?;
            let lines = u32::try_from(viewport.line_count?).ok()?;
            (frame.grids.get(&p.grid)?.height == rows && lines > rows).then_some(
                crate::state::CoreEffect::ExpandCommandOutput {
                    win: p.win,
                    rows,
                    lines,
                },
            )
        })
}

fn command_output_limit(frame: &PresentedFrame, fallback_rows: u32) -> u32 {
    let percent = frame
        .options
        .get("messagesopt")
        .and_then(OptionValue::as_str)
        .and_then(|options| {
            options
                .split(',')
                .find_map(|s| s.strip_prefix("maxheight:")?.parse::<u32>().ok())
        })
        .unwrap_or(50)
        .clamp(1, 100);
    let lines = frame
        .grids
        .get(&1)
        .map_or(fallback_rows, |grid| grid.height);
    lines.saturating_mul(percent).div_ceil(100).max(1)
}

fn extract_cmdheight(frame: &PresentedFrame) -> u32 {
    match frame.options.get("cmdheight") {
        Some(OptionValue::Int(v)) => u32::try_from(*v).unwrap_or(0),
        _ => 1,
    }
}

fn group_bg(frame: &PresentedFrame, name: &str) -> Option<Rgb> {
    frame
        .hl_groups
        .get(name)
        .and_then(|id| frame.hl_attrs.get(id))
        .and_then(|a| a.background)
        .map(Rgb)
}

fn group_fg(frame: &PresentedFrame, name: &str) -> Option<Rgb> {
    frame
        .hl_groups
        .get(name)
        .and_then(|id| frame.hl_attrs.get(id))
        .and_then(|a| a.foreground)
        .map(Rgb)
}

/// Resolves the frame-recorded tuning when the caller supplies none.
fn resolve_tuning(frame: &PresentedFrame, mut params: SceneParams) -> SceneParams {
    if params.tuning.is_none() {
        params.tuning = Some(frame.tuning);
    }
    params
}

fn resolve_cached_sidebar(
    frame: &PresentedFrame,
    memory: &mut PresentationMemory,
    params: SceneParams,
) -> Arc<SidebarLayout> {
    let snapshot_flush_max = frame
        .tab_snapshots
        .values()
        .map(|s| s.captured_at_flush)
        .max()
        .unwrap_or(0);
    let viewport_height_bits = params.viewport_height_px.to_bits();
    let scroll_offset_bits = params.sidebar_scroll_px.to_bits();
    let font_size_bits = params.font_size_px.to_bits();
    let sidebar_size_bits = frame
        .role_fonts
        .get(&crate::typography::Role::Sidebar)
        .filter(|font| font.explicit_size)
        .map(|font| font.size_px.to_bits());
    let Some(tuning) = params.tuning else {
        // Callers resolve the frame's recorded values before layout; never guess here.
        return Arc::new(SidebarLayout::build(
            frame,
            params.viewport_height_px,
            params.sidebar_scroll_px,
            params.font_size_px,
        ));
    };
    if let Some((cached_key, cached_layout)) = &memory.cached_sidebar
        && cached_key.high_contrast == frame.high_contrast
        && cached_key.tabline_epoch == frame.tabline.epoch
        && cached_layout.tabs.len() == frame.sidebar_tabs().len()
        && cached_key.buffer_metadata_version == frame.buffer_metadata_version
        && Arc::ptr_eq(&cached_key.terminals, &frame.terminals)
        && cached_key.snapshot_flush_max == snapshot_flush_max
        && cached_key.default_colors == frame.default_colors
        && Arc::ptr_eq(&cached_key.hl_groups, &frame.hl_groups)
        && Arc::ptr_eq(&cached_key.hl_attrs, &frame.hl_attrs)
        && cached_key.viewport_height_bits == viewport_height_bits
        && cached_key.scroll_offset_bits == scroll_offset_bits
        && cached_key.font_size_bits == font_size_bits
        && cached_key.sidebar_size_bits == sidebar_size_bits
        && cached_key.tuning == tuning
        && cached_key.title == frame.title
    {
        return Arc::clone(cached_layout);
    }
    let key = SidebarCacheKey {
        high_contrast: frame.high_contrast,
        tabline_epoch: frame.tabline.epoch,
        buffer_metadata_version: frame.buffer_metadata_version,
        terminals: Arc::clone(&frame.terminals),
        snapshot_flush_max,
        default_colors: frame.default_colors,
        hl_groups: Arc::clone(&frame.hl_groups),
        hl_attrs: Arc::clone(&frame.hl_attrs),
        title: frame.title.clone(),
        viewport_height_bits,
        scroll_offset_bits,
        font_size_bits,
        sidebar_size_bits,
        tuning,
    };
    let built = Arc::new(SidebarLayout::build_tuned(
        frame,
        params.viewport_height_px,
        params.sidebar_scroll_px,
        params.font_size_px,
        &tuning,
    ));
    memory.cached_sidebar = Some((key, Arc::clone(&built)));
    built
}

fn grid_has_non_blank_text(grid: &crate::state::Grid) -> bool {
    grid.cells
        .iter()
        .any(|c| !c.text.is_empty() && c.text != " ")
}

fn row_content_cols(row: &[crate::state::GridCell]) -> u32 {
    // A wide continuation is part of the preceding glyph, not padding.
    let len = row
        .iter()
        .rposition(|cell| cell.text != " ")
        .map_or(1, |i| i + 1);
    u32::try_from(len).unwrap_or(u32::MAX)
}

fn grid_content_cols(grid: &crate::state::Grid) -> u32 {
    grid.rows_iter().map(row_content_cols).max().unwrap_or(1)
}

fn wrapped_cols(rows: &[(u32, u32, u32)]) -> u32 {
    rows.iter().map(|&(_, _, len)| len).max().unwrap_or(1)
}

fn wrap_output(
    grid: &crate::state::Grid,
    columns: u32,
    cursor: Option<CursorPosition>,
) -> Vec<(u32, u32, u32)> {
    let mut lines = Vec::new();
    for row in 0..grid.height {
        let cells = grid.row_slice(row).unwrap_or_default();
        let width = row_content_cols(cells)
            .max(
                cursor
                    .filter(|c| c.row == row)
                    .map_or(0, |c| c.col.saturating_add(1)),
            )
            .min(grid.width);
        let mut start = 0u32;
        while start < width {
            let mut end = start.saturating_add(columns.max(2)).min(width);
            if cells
                .get(end as usize)
                .is_some_and(|cell| cell.text.is_empty())
            {
                end -= 1;
            }
            // Prefer a nearby cell boundary after whitespace without dropping any cells.
            if end < width
                && let Some(split) = (start + (end - start) / 2..end)
                    .rev()
                    .find(|&col| cells[col as usize].text == " ")
            {
                end = split + 1;
            }
            lines.push((row, start, end - start));
            start = end;
        }
    }
    lines
}

pub(super) fn col_px(cols: u32, cell_width: f32) -> f32 {
    #[expect(
        clippy::cast_precision_loss,
        reason = "grid dimensions fit well inside exact f32 integer range"
    )]
    let px = (cols as f32) * cell_width;
    px
}

pub(crate) fn row_px(rows: u32, line_height: f32) -> f32 {
    #[expect(
        clippy::cast_precision_loss,
        reason = "grid dimensions fit well inside exact f32 integer range"
    )]
    let px = (rows as f32) * line_height;
    px
}

pub(crate) fn px_to_index(px: f32, step: f32) -> u32 {
    if px <= 0.0 || step <= 0.0 {
        return 0;
    }
    let idx = (px / step).floor();
    if !idx.is_finite() || idx >= 4_294_967_040.0 {
        return u32::MAX;
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to exact non-negative finite f32 range below u32::MAX above"
    )]
    let out = idx as u32;
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::LaunchMode;
    use crate::protocol::{GridLineCell, NvimVersion, PopupmenuItem, RedrawEvent, Ui2ProbeStatus};
    use crate::state::{AsyncCompletion, CoreEffect, CoreInput, SessionCore, UserAction};

    fn active_core() -> SessionCore {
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
        core
    }

    fn ui2_core(windows: crate::state::Ui2Windows) -> SessionCore {
        let mut core = active_core();
        core.step(CoreInput::AsyncCompletion {
            completion: AsyncCompletion::Ui2Windows { windows },
        });
        core
    }

    fn default_params() -> SceneParams {
        SceneParams::baseline(1200.0, 700.0, CellMetrics::default())
    }

    #[test]
    fn depth_ink_follows_the_active_theme_instead_of_fixed_black() {
        use crate::presentation::sidebar::Rgb;

        let scene_for = |bg: u32| {
            let mut core = active_core();
            core.step(CoreInput::RedrawBatch {
                events: vec![
                    RedrawEvent::DefaultColorsSet {
                        fg: 0xdd_dd_dd,
                        bg,
                        sp: 0xff_00_00,
                    },
                    RedrawEvent::Flush,
                ],
            });
            PresentationScene::build(
                core.presented_frame(),
                &mut PresentationMemory::default(),
                default_params(),
            )
        };
        let dark = scene_for(0x1f_24_30);
        let light = scene_for(0xfa_f4_e8);
        // Independent expectation: 60% of each canvas channel remains, as for tile seams.
        let mixed = |bg: u32| {
            let channel = |shift: u32| {
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "a channel below 256 scaled by 0.6 stays in u8 range"
                )]
                let byte = (f64::from((bg >> shift) & 0xff_u32) * 0.6).round() as u32;
                byte
            };
            Rgb((channel(16) << 16) | (channel(8) << 8) | channel(0))
        };
        assert_eq!(dark.depth_ink(), mixed(0x1f_24_30));
        assert_eq!(light.depth_ink(), mixed(0xfa_f4_e8));
        assert_ne!(dark.depth_ink(), light.depth_ink(), "must follow the theme");
        assert_ne!(dark.depth_ink(), Rgb(0), "not fixed black");
        assert_ne!(dark.depth_ink(), dark.default_bg, "not the canvas itself");
    }

    #[test]
    fn tab_preview_uses_the_first_ink_color_until_a_gap_or_row_end() {
        let mut core = active_core();
        let line = [
            (" ", 7),
            ("a", 7),
            ("界", 0),
            ("", 7),
            ("b", 0),
            (" ", 0),
            ("c", 7),
        ];
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::TablineUpdate {
                    current_tab: 1,
                    tabs: vec![],
                    current_buffer: 1,
                    buffers: vec![],
                },
                RedrawEvent::GridResize {
                    grid: 2,
                    width: 7,
                    height: 1,
                },
                RedrawEvent::WinPos {
                    grid: 2,
                    win: 1,
                    start_row: 0,
                    start_col: 0,
                    width: 7,
                    height: 1,
                },
                RedrawEvent::HlAttrDefine {
                    id: 7,
                    sign_column: false,
                    rgb_attr: BTreeMap::from([(
                        "foreground".into(),
                        OptionValue::Int(0x0012_3456),
                    )]),
                },
                RedrawEvent::GridLine {
                    grid: 2,
                    row: 0,
                    col_start: 0,
                    wrap: false,
                    cells: line
                        .into_iter()
                        .map(|(text, id)| GridLineCell {
                            text: text.into(),
                            hl_id: Some(id),
                            repeat: 1,
                        })
                        .collect(),
                },
                RedrawEvent::Flush,
            ],
        });
        let preview = &core.presented_frame().tab_snapshots[&1];
        let spans: Vec<_> = preview.windows[0]
            .spans
            .iter()
            .map(|s| (s.col, s.len, s.fg_rgb))
            .collect();
        assert_eq!(
            spans,
            [
                (1, 2, 0x0012_3456),
                (4, 1, 0x00d4_d4d4),
                (6, 1, 0x0012_3456)
            ]
        );
    }

    #[test]
    fn warmed_sidebar_uses_rebound_tabline_fill() {
        let mut core = active_core();
        let bind = |id| RedrawEvent::HlGroupSet {
            name: "TabLineFill".into(),
            id,
        };
        let define = |id, background| RedrawEvent::HlAttrDefine {
            id,
            sign_column: false,
            rgb_attr: BTreeMap::from([("background".into(), OptionValue::Int(background))]),
        };
        core.step(CoreInput::RedrawBatch {
            events: vec![
                define(10, 0x0011_2244),
                define(11, 0x0044_2211),
                bind(10),
                RedrawEvent::Flush,
            ],
        });
        let mut memory = PresentationMemory::new();
        let first = PresentationScene::build(core.presented_frame(), &mut memory, default_params());
        assert_eq!(first.sidebar.theme.fill_bg, Rgb(0x0011_2244));
        core.step(CoreInput::RedrawBatch {
            events: vec![bind(11), RedrawEvent::Flush],
        });
        let next = PresentationScene::build(core.presented_frame(), &mut memory, default_params());
        assert_eq!(next.sidebar.theme.fill_bg, Rgb(0x0044_2211));
    }

    #[test]
    fn cursor_blink_is_clocked_and_restarts_at_live_style_and_mode_boundaries() {
        use crate::protocol::{CursorStyle, ModeCursorInfo};
        let mut core = active_core();
        let publish = |core: &mut SessionCore, events| {
            core.step(CoreInput::RedrawBatch { events });
        };
        let mode = |mode: &str, mode_idx| RedrawEvent::ModeChange {
            mode: mode.into(),
            mode_idx,
        };
        let styles = |enabled, width| RedrawEvent::ModeInfoSet {
            cursor_style_enabled: enabled,
            modes: vec![
                ModeCursorInfo {
                    name: "insert".into(),
                    style: CursorStyle {
                        cursor_shape: CursorShape::Vertical,
                        cell_percentage: width,
                        blinkwait: 100,
                        blinkon: 60,
                        blinkoff: 40,
                        ..CursorStyle::default()
                    },
                },
                ModeCursorInfo {
                    name: "replace".into(),
                    style: CursorStyle {
                        cursor_shape: CursorShape::Horizontal,
                        cell_percentage: 20,
                        ..CursorStyle::default()
                    },
                },
            ],
        };
        publish(
            &mut core,
            vec![
                RedrawEvent::GridResize {
                    grid: 1,
                    width: 80,
                    height: 24,
                },
                RedrawEvent::GridCursorGoto {
                    grid: 1,
                    row: 3,
                    col: 7,
                },
                styles(true, 25),
                mode("insert", 0),
                RedrawEvent::Flush,
            ],
        );
        let scene = |core: &SessionCore| {
            PresentationScene::build(
                core.presented_frame(),
                &mut PresentationMemory::new(),
                default_params(),
            )
        };
        let initial = scene(&core).cursor_rect.unwrap();
        assert_eq!(scene(&core).cursor_shape, CursorShape::Vertical);
        assert!(core.motion_active());
        for (delta_ms, visible) in [(99, true), (1, false), (39, false), (1, true), (60, false)] {
            core.step(CoreInput::FrameTick { delta_ms });
            assert_eq!(core.presented_frame().cursor_visible, visible);
            assert_eq!(
                scene(&core).cursor_rect,
                Some(initial),
                "blink must not move IME geometry"
            );
        }
        publish(&mut core, vec![styles(true, 75)]);
        assert_eq!(core.presented_frame().cursor_style.cell_percentage, 25);
        assert!(!core.presented_frame().cursor_visible);
        publish(&mut core, vec![RedrawEvent::Flush]);
        assert_eq!(core.presented_frame().cursor_style.cell_percentage, 75);
        assert!(core.presented_frame().cursor_visible);
        publish(&mut core, vec![mode("replace", 1), RedrawEvent::Flush]);
        assert_eq!(scene(&core).cursor_shape, CursorShape::Horizontal);
        core.step(CoreInput::FrameTick { delta_ms: 500 });
        assert!(core.presented_frame().cursor_visible);
        publish(
            &mut core,
            vec![styles(false, 75), mode("insert", 0), RedrawEvent::Flush],
        );
        assert_eq!(scene(&core).cursor_shape, CursorShape::Block);
        assert_eq!(scene(&core).cursor_rect, Some(initial));
        assert!(!core.motion_active());
    }

    #[test]
    fn tuning_changes_only_what_it_names_and_reset_restores_baseline() {
        let frame = active_core().presented_frame().clone();
        let base =
            PresentationScene::build(&frame, &mut PresentationMemory::new(), default_params());
        let tuned = Tuning::default().with_role_scale(ChromeRole::Header, 1.4);
        let motion = Tuning {
            motion_mode: MotionMode::None,
            ..Tuning::default()
        };
        let header = PresentationScene::build(
            &frame,
            &mut PresentationMemory::new(),
            default_params().with_tuning(tuned),
        );
        let still = PresentationScene::build(
            &frame,
            &mut PresentationMemory::new(),
            default_params().with_tuning(motion),
        );

        assert_eq!(header.type_scale.header, 1.4);
        assert_eq!(header.type_scale.label, base.type_scale.label);
        assert_eq!(
            header.sidebar, base.sidebar,
            "a font scale must not touch sidebar colors"
        );
        assert_eq!(
            still.type_scale, base.type_scale,
            "a motion change must not touch the type scale"
        );
        assert!(!still.feedback.interactive_motion);
        assert!(base.feedback.interactive_motion);

        let reset =
            PresentationScene::build(&frame, &mut PresentationMemory::new(), default_params());
        assert_eq!(reset, base, "baseline values must return after reset");
    }

    #[test]
    fn sidebar_picker_clamps_counts_releases_prefixes_and_rejects_replaced_handles() {
        use crate::protocol::{BufferEntry, TabEntry};
        use crate::state::SidebarKey as Key;

        let mut core = active_core();
        let redraw = |buffers: &[i64]| CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::TablineUpdate {
                    current_tab: 10,
                    tabs: [10, 20]
                        .map(|tab| TabEntry {
                            tab,
                            name: "same".into(),
                        })
                        .into(),
                    current_buffer: 1,
                    buffers: buffers
                        .iter()
                        .map(|&buffer| BufferEntry {
                            buffer,
                            name: "peer".into(),
                        })
                        .collect(),
                },
                RedrawEvent::Flush,
            ],
        };
        let request = CoreInput::UserAction {
            action: UserAction::SidebarFocusRequest,
        };
        let key = |key| CoreInput::UserAction {
            action: UserAction::SidebarKey { key },
        };
        let focused = |core: &SessionCore| core.presented_frame().sidebar_focus.focused;
        core.step(redraw(&[1, 2, 3, 4]));
        assert_eq!(core.step(request.clone()), Vec::new());
        assert_eq!(focused(&core), Some(SidebarTarget::Buffer(1)));
        for k in [Key::Digit(2), Key::Down] {
            assert_eq!(core.step(key(k)), Vec::new());
        }
        assert_eq!(focused(&core), Some(SidebarTarget::Buffer(3)));
        core.step(request.clone());
        assert_eq!(focused(&core), Some(SidebarTarget::Buffer(3)));
        for k in [Key::Digit(9), Key::Digit(9), Key::Down, Key::Down] {
            assert_eq!(core.step(key(k)), Vec::new());
        }
        assert_eq!(focused(&core), Some(SidebarTarget::Buffer(4)));
        for k in [Key::G, Key::G, Key::Up] {
            assert_eq!(core.step(key(k)), Vec::new());
        }
        assert_eq!(focused(&core), Some(SidebarTarget::Tab(10)));
        assert_eq!(
            core.step(key(Key::Enter)),
            [CoreEffect::SetCurrentTabpage { tab: 10 }]
        );
        assert_eq!(focused(&core), None);
        assert_eq!(core.step(key(Key::Enter)), Vec::new());

        // The latest membership can arrive before the flush that removes the row.
        core.step(request.clone());
        core.step(key(Key::Down));
        let CoreInput::RedrawBatch { mut events } = redraw(&[1, 3, 4]) else {
            unreachable!();
        };
        assert_eq!(events.pop(), Some(RedrawEvent::Flush));
        events.push(RedrawEvent::OptionSet {
            name: "showtabline".into(),
            value: OptionValue::Int(0),
        });
        core.step(CoreInput::RedrawBatch { events });
        for action in [
            UserAction::SelectBuffer { buffer: 2 },
            UserAction::SelectTab { tab: 20 },
            UserAction::SidebarKey { key: Key::Enter },
        ] {
            assert_eq!(core.step(CoreInput::UserAction { action }), Vec::new());
        }
        assert_eq!(focused(&core), None);
        core.step(CoreInput::RedrawBatch {
            events: vec![RedrawEvent::Flush],
        });
        assert_eq!(
            core.presented_frame().sidebar_focus.cancelled,
            Some(SidebarTarget::Buffer(2))
        );
        core.step(CoreInput::RedrawBatch {
            events: vec![RedrawEvent::OptionSet {
                name: "showtabline".into(),
                value: OptionValue::Int(1),
            }],
        });
        core.step(redraw(&[1, 2, 3, 4]));
        assert_eq!(core.presented_frame().sidebar_focus.cancelled, None);

        for prefix in [Key::Digit(3), Key::G] {
            core.step(request.clone());
            core.step(key(prefix));
            assert_eq!(core.step(key(Key::Cancel)), Vec::new());
            core.step(request.clone());
            core.step(key(Key::Down));
            assert_eq!(focused(&core), Some(SidebarTarget::Buffer(2)));
            core.step(redraw(&[4, 3, 2, 1]));
            assert_eq!(focused(&core), Some(SidebarTarget::Buffer(2)));
            core.step(redraw(&[4, 3, 5, 1]));
            assert_eq!(focused(&core), None);
            assert_eq!(core.step(key(Key::Enter)), Vec::new());
            core.step(redraw(&[1, 2, 3, 4]));
        }
        core.step(redraw(&[2]));
        core.step(request);
        assert_eq!(focused(&core), Some(SidebarTarget::Tab(10)));
    }

    #[test]
    fn showtabline_alone_reflows_warm_sidebar_and_cancels_stale_actions() {
        use crate::accessibility::{Announcements, tree};
        use crate::protocol::{BufferEntry, TabEntry};
        use crate::state::{CoreEffect, UserAction};

        let mut core = active_core();
        let mut memory = PresentationMemory::new();
        let option = |value| RedrawEvent::OptionSet {
            name: "showtabline".into(),
            value: OptionValue::Int(value),
        };
        core.step(CoreInput::RedrawBatch {
            events: vec![
                option(2),
                RedrawEvent::TablineUpdate {
                    current_tab: 42,
                    tabs: vec![TabEntry {
                        tab: 42,
                        name: "a".into(),
                    }],
                    current_buffer: 7,
                    buffers: vec![BufferEntry {
                        buffer: 7,
                        name: "a".into(),
                    }],
                },
                RedrawEvent::Flush,
            ],
        });
        let mut build =
            |frame: &PresentedFrame| PresentationScene::build(frame, &mut memory, default_params());
        let shown = build(core.presented_frame());
        let y = shown.sidebar.tabs[0].y;
        let action = |action| CoreInput::UserAction { action };
        core.step(action(UserAction::SidebarFocusToggle));
        let tab = SidebarTarget::Tab(42);
        assert_eq!(core.presented_frame().sidebar_focus.focused, Some(tab));
        core.step(CoreInput::RedrawBatch {
            events: vec![option(0)],
        });
        assert_eq!(core.presented_frame().sidebar_focus.focused, Some(tab));
        assert_eq!(
            core.step(CoreInput::RedrawBatch {
                events: vec![RedrawEvent::Flush]
            }),
            Vec::new()
        );

        let frame = core.presented_frame();
        let hidden = build(frame);
        assert!(frame.sidebar_focus.focused.is_none());
        assert_eq!(hidden.sidebar.tabs, Vec::new());
        assert_eq!(hidden.sidebar.hit_test(40.0, y + 5.0), None);
        let row = &hidden.sidebar.buffers[0];
        assert!((row.y - y - 24.0 * hidden.sidebar.font_scale).abs() < 0.01);
        assert_eq!(
            hidden.sidebar.hit_test(40.0, row.y + 5.0),
            Some(SidebarTarget::Buffer(7))
        );
        let mut speech = Announcements::default();
        let root = tree(frame, &hidden, None);
        assert_eq!(
            speech.update(frame, &root, false),
            ["Focused tab hidden. Nothing activated."]
        );
        assert_eq!(speech.update(frame, &root, false), Vec::<String>::new());
        for stale in [
            UserAction::SidebarFocusItem { target: tab },
            UserAction::SidebarActivate,
            UserAction::SelectTab { tab: 42 },
        ] {
            assert_eq!(core.step(action(stale)), Vec::new());
            assert!(core.presented_frame().sidebar_focus.focused.is_none());
        }
        core.step(action(UserAction::SidebarFocusToggle));
        core.step(action(UserAction::SidebarMove { delta: 1 }));
        assert_eq!(
            core.presented_frame().sidebar_focus.focused,
            Some(SidebarTarget::Buffer(7))
        );
        core.step(CoreInput::RedrawBatch {
            events: vec![option(2), RedrawEvent::Flush],
        });
        assert!(build(core.presented_frame()).sidebar.tabs[0].active);
        assert_eq!(
            core.step(action(UserAction::SidebarActivate)),
            [CoreEffect::SetCurrentBuf { buffer: 7 }]
        );
    }

    #[test]
    fn chrome_keeps_handle_identity_through_rename_and_rejects_vanished_targets() {
        use crate::accessibility::{Announcements, Id, tree};
        use crate::protocol::{BufferEntry, TabEntry};
        use crate::state::{CoreEffect, UserAction};
        let mut core = active_core();
        let mut memory = PresentationMemory::new();
        let mut announcements = Announcements::default();
        let mut project = |frame: &PresentedFrame| {
            tree(
                frame,
                &PresentationScene::build(frame, &mut memory, default_params()),
                None,
            )
        };
        let listed = |name: &str| RedrawEvent::TablineUpdate {
            current_tab: 42,
            tabs: vec![TabEntry {
                tab: 42,
                name: name.into(),
            }],
            current_buffer: 7,
            buffers: vec![BufferEntry {
                buffer: 7,
                name: name.into(),
            }],
        };
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::OptionSet {
                    name: "showtabline".into(),
                    value: OptionValue::Int(2),
                },
                listed("first"),
                RedrawEvent::GridResize {
                    grid: 10,
                    width: 20,
                    height: 3,
                },
                RedrawEvent::WinExternalPos {
                    grid: 10,
                    win: 1001,
                },
                RedrawEvent::GridCursorGoto {
                    grid: 10,
                    row: 0,
                    col: 0,
                },
                RedrawEvent::Flush,
            ],
        });
        core.step(CoreInput::UserAction {
            action: UserAction::SidebarFocusToggle,
        });
        let first = project(core.presented_frame());
        assert_eq!(first.children[0].active, Some(Id::Tab(42)));
        let win = core.presented_frame().active_external_window().unwrap();
        let scene = PresentationScene::build(
            core.presented_frame(),
            &mut PresentationMemory::new(),
            default_params(),
        );
        assert_eq!(scene.cursor_rect, None);
        let external = crate::accessibility::external_window(
            core.presented_frame(),
            &scene,
            10,
            scene.viewport,
        )
        .unwrap();
        assert_eq!(external.id, Id::Window(win));
        assert_eq!(external.active, Some(Id::Cursor(win)));
        assert_eq!(
            core.presented_frame()
                .grid_cell_target(10, 0, 0)
                .unwrap()
                .win,
            Some(win)
        );
        assert_eq!(
            core.step(CoreInput::UserAction {
                action: UserAction::CloseExternalWindow { win }
            }),
            [CoreEffect::CloseWindow { win: 1001 }]
        );
        core.step(CoreInput::RedrawBatch {
            events: vec![listed("second"), RedrawEvent::Flush],
        });
        let renamed = project(core.presented_frame());
        let mut batched = Announcements::default();
        batched.update(core.presented_frame(), &renamed, false);
        for (i, key) in [Id::Tab(42), Id::Buffer(7)].into_iter().enumerate() {
            let before = &first.children[i].children[0];
            let after = &renamed.children[i].children[0];
            assert_eq!(before.id, key);
            assert_eq!(after.id, key);
            assert_eq!(before.name, "first");
            assert_eq!(after.name, "second");
        }
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::TablineUpdate {
                    current_tab: 0,
                    tabs: vec![],
                    current_buffer: 0,
                    buffers: vec![],
                },
                RedrawEvent::WinClose { grid: 10 },
                RedrawEvent::Flush,
            ],
        });
        let closed = project(core.presented_frame());
        assert_eq!(closed.children.len(), 1);
        assert_eq!(closed.children[0].id, Id::Buffers);
        assert_eq!(closed.children[0].children, Vec::new());
        assert!(core.presented_frame().sidebar_focus.focused.is_none());
        assert_eq!(
            announcements.update(core.presented_frame(), &closed, false),
            ["Focused item closed. Nothing activated."]
        );
        // A single transport wake can drain several flushes before the next paint.
        core.step(CoreInput::RedrawBatch {
            events: vec![RedrawEvent::Flush, RedrawEvent::Flush],
        });
        let latest = project(core.presented_frame());
        assert_eq!(
            batched.update(core.presented_frame(), &latest, false),
            ["Focused item closed. Nothing activated."]
        );
        for mut tracker in [announcements, batched, Announcements::default()] {
            assert_eq!(
                tracker.update(core.presented_frame(), &latest, false),
                Vec::<String>::new()
            );
        }
        for action in [
            UserAction::SidebarActivate,
            UserAction::CloseExternalWindow { win },
        ] {
            assert_eq!(core.step(CoreInput::UserAction { action }), Vec::new());
        }
    }

    #[test]
    fn spoken_changes_are_coalesced_across_surfaces_and_silent_while_busy() {
        use crate::accessibility::{Announcements, Id, tree};
        let mut core = ui2_core(crate::state::Ui2Windows {
            dialog: Some(112),
            message: Some(113),
            ..Default::default()
        });
        let mut events = vec![RedrawEvent::OptionSet {
            name: "ext_messages".into(),
            value: OptionValue::Bool(true),
        }];
        for (grid, win, zindex) in [(12, 112, 199), (13, 113, 198)] {
            events.extend([
                RedrawEvent::GridResize {
                    grid,
                    width: 12,
                    height: 1,
                },
                RedrawEvent::WinFloatPos {
                    grid,
                    win,
                    anchor: "NW".into(),
                    anchor_grid: 1,
                    anchor_row: 0.0,
                    anchor_col: 0.0,
                    focusable: false,
                    zindex,
                    compindex: Some(1),
                    screen_row: Some(0),
                    screen_col: Some(0),
                },
            ]);
        }
        events.extend([
            RedrawEvent::PopupmenuShow {
                items: vec![PopupmenuItem {
                    word: "open".into(),
                    kind: "f".into(),
                    menu: "io".into(),
                    info: String::new(),
                }],
                selected: 0,
                row: 0,
                col: 0,
                grid: 1,
            },
            RedrawEvent::Flush,
        ]);
        core.step(CoreInput::RedrawBatch { events });
        let mut frame = core.presented_frame().clone();
        let scene =
            PresentationScene::build(&frame, &mut PresentationMemory::new(), default_params());
        let root = tree(&frame, &scene, None);
        let mut changes = Announcements::default();
        let speech = changes.update(&frame, &root, false);
        assert_eq!(speech, ["Message", "Dialog", "Completion, 1 items"]);
        let completion = root
            .children
            .iter()
            .find(|node| node.id == Id::Completion)
            .unwrap();
        assert_eq!(completion.active, Some(Id::Item(0)));
        assert_eq!(completion.children[0].name, "open, f, io");
        assert_eq!(changes.update(&frame, &root, false), Vec::<String>::new());
        // Busy defers announcements; it never loses them (spec XA8JNXMP L33, L48).
        frame.busy = true;
        let mut muted = Announcements::default();
        assert_eq!(muted.update(&frame, &root, true), Vec::<String>::new());
        frame.flush_index += 1;
        assert_eq!(muted.update(&frame, &root, true), Vec::<String>::new());
        frame.busy = false;
        frame.flush_index += 1;
        assert_eq!(
            muted.update(&frame, &root, true),
            [
                "Editor ready",
                "Message",
                "Dialog",
                "Completion, 1 items",
                "Ready"
            ]
        );
        assert_eq!(muted.update(&frame, &root, true), Vec::<String>::new());
        // A surface that opened and closed while busy is gone by its end; skip it.
        let mut closed = root.clone();
        closed
            .children
            .retain(|node| !matches!(node.id, Id::Completion | Id::Accept(_)));
        frame.flush_index += 1;
        assert_eq!(muted.update(&frame, &closed, true), Vec::<String>::new());
        frame.busy = true;
        for state in [&root, &closed] {
            frame.flush_index += 1;
            assert_eq!(muted.update(&frame, state, true), Vec::<String>::new());
        }
        frame.busy = false;
        frame.flush_index += 1;
        assert_eq!(muted.update(&frame, &closed, true), ["Ready"]);

        let mut delayed = Announcements::default();
        let mut unknown = root.clone();
        for node in &mut unknown.children {
            if matches!(node.id, Id::Window(_)) {
                node.role = crate::accessibility::Role::MultilineText;
            }
        }
        assert_eq!(
            delayed.update(&frame, &unknown, false),
            ["Completion, 1 items"]
        );
        assert_eq!(delayed.update(&frame, &root, false), ["Message", "Dialog"]);
        assert_eq!(delayed.update(&frame, &root, false), Vec::<String>::new());

        let mut external = Announcements::default();
        assert_eq!(
            external.external(&frame, Some(completion)),
            ["Completion, 1 items"]
        );
        frame.flush_index += 1;
        assert_eq!(
            external.external(&frame, Some(completion)),
            Vec::<String>::new()
        );
        frame.flush_index += 1;
        assert_eq!(external.external(&frame, None), Vec::<String>::new());
        frame.flush_index += 1;
        assert_eq!(
            external.external(&frame, Some(completion)),
            ["Completion, 1 items"]
        );
    }

    #[test]
    fn default_grid_status_lines_belong_to_the_split_nvim_drew_them_for() {
        use crate::accessibility::{Id, tree};
        // Each case: 'laststatus', tiled (grid, win, row, col, width, height), cursor grid,
        // and the status text each window must end with (None: no status row).
        type Case = (
            Option<i64>,
            [(u64, i64, u32, u32, u32, u32); 2],
            u64,
            [Option<&'static str>; 2],
        );
        let stacked = [(2, 1000, 0, 0, 20, 4), (3, 1001, 5, 0, 20, 3)];
        let side = [(2, 1000, 0, 0, 9, 8), (3, 1001, 0, 10, 10, 8)];
        let cases: [Case; 5] = [
            // Unknown 'laststatus': ownership cannot be established, so nothing is attached.
            (None, stacked, 2, [None, None]),
            // Rows 4 and 8 are per-window status lines; row 9 is the command line.
            (
                Some(2),
                stacked,
                2,
                [Some("row 4 row 4 row 4 ro"), Some("row 8 row 8 row 8 ro")],
            ),
            // The cell under the vertical separator belongs to neither window.
            (Some(2), side, 3, [Some("row 8 row"), Some("8 row 8 ro")]),
            // A global status line belongs to the current window only.
            (Some(3), side, 3, [None, Some("row 8 row 8 row 8 ro")]),
            // A bottom window without a status line reaches the command line.
            (
                Some(1),
                [(2, 1000, 0, 0, 20, 4), (3, 1001, 5, 0, 20, 4)],
                2,
                [Some("row 4 row 4 row 4 ro"), None],
            ),
        ];
        for (laststatus, windows, cursor, expected) in cases {
            let mut core = active_core();
            if let Some(value) = laststatus {
                core.step(CoreInput::AsyncCompletion {
                    completion: AsyncCompletion::OptionValue {
                        name: "laststatus".into(),
                        value: OptionValue::Int(value),
                    },
                });
            }
            let mut events = vec![RedrawEvent::GridResize {
                grid: 1,
                width: 20,
                height: 10,
            }];
            for row in 0..10 {
                let text = format!("row {row} ").repeat(4);
                events.push(RedrawEvent::GridLine {
                    grid: 1,
                    row,
                    col_start: 0,
                    wrap: false,
                    cells: text
                        .chars()
                        .take(20)
                        .map(|c| GridLineCell {
                            text: c.to_string(),
                            hl_id: Some(0),
                            repeat: 1,
                        })
                        .collect(),
                });
            }
            for (grid, win, start_row, start_col, width, height) in windows {
                events.extend([
                    RedrawEvent::GridResize {
                        grid,
                        width,
                        height,
                    },
                    RedrawEvent::WinPos {
                        grid,
                        win,
                        start_row,
                        start_col,
                        width,
                        height,
                    },
                ]);
            }
            events.extend([
                RedrawEvent::GridCursorGoto {
                    grid: cursor,
                    row: 0,
                    col: 0,
                },
                RedrawEvent::Flush,
            ]);
            core.step(CoreInput::RedrawBatch { events });
            let frame = core.presented_frame();
            let scene =
                PresentationScene::build(frame, &mut PresentationMemory::new(), default_params());
            let root = tree(frame, &scene, None);
            for ((_, win, .., height), expected) in windows.into_iter().zip(expected) {
                let split = root
                    .children
                    .iter()
                    .find(|node| node.id == Id::Window(win))
                    .unwrap();
                let lines: Vec<_> = split.value.split('\n').collect();
                let status = (lines.len() > height as usize).then(|| lines[height as usize].trim());
                assert_eq!(
                    (lines.len() <= height as usize + 1, status),
                    (true, expected),
                    "laststatus {laststatus:?}, window {win}: {:?}",
                    split.value
                );
                let end = split.styles.last().map_or(0, |style| style.bytes.end);
                assert_eq!(end, split.value.len(), "status text carries its styles");
            }
            // Native text ranges must point at the grid-1 cells as painted.
            if laststatus == Some(2) && windows == side {
                let mut cells = crate::accessibility::TextCells::new();
                let root =
                    crate::accessibility::tree_with_cells(frame, &scene, None, Some(&mut cells));
                let right = root
                    .children
                    .iter()
                    .find(|n| n.id == Id::Window(1001))
                    .unwrap();
                let status = right.value.rfind('\n').unwrap() + 1;
                let first = cells[&1001]
                    .iter()
                    .find(|c| c.bytes.start == status)
                    .unwrap();
                let metrics = scene.metrics;
                assert_eq!(
                    first.bounds,
                    Rect::new(
                        scene.editor_rect.x + 10.0 * metrics.cell_width,
                        scene.editor_rect.y + 8.0 * metrics.line_height,
                        metrics.cell_width,
                        metrics.line_height,
                    )
                );
                assert_eq!(&right.value[first.bytes.clone()], "8");
            }
        }
    }

    #[test]
    fn completion_accept_command_is_part_of_the_shared_tree_only_while_editable() {
        let mut core = active_core();
        let show = |selected| RedrawEvent::PopupmenuShow {
            items: ["one", "two", "three"]
                .map(|word| PopupmenuItem {
                    word: word.into(),
                    kind: String::new(),
                    menu: String::new(),
                    info: String::new(),
                })
                .into(),
            selected,
            row: 0,
            col: 0,
            grid: 1,
        };
        let surfaces = |core: &SessionCore| {
            let frame = core.presented_frame();
            let scene =
                PresentationScene::build(frame, &mut PresentationMemory::new(), default_params());
            crate::accessibility::tree(frame, &scene, None)
                .children
                .iter()
                .skip_while(|node| node.id != crate::accessibility::Id::Completion)
                .map(|node| (format!("{:?} {:?}", node.id, node.role), node.name.clone()))
                .collect::<Vec<_>>()
        };
        let list = (
            "Completion ListBox".to_owned(),
            "Completion, 3 items".to_owned(),
        );
        core.step(CoreInput::RedrawBatch {
            events: vec![show(-1), RedrawEvent::Flush],
        });
        assert_eq!(surfaces(&core), std::slice::from_ref(&list));
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::PopupmenuSelect { selected: 1 },
                RedrawEvent::Flush,
            ],
        });
        assert_eq!(
            surfaces(&core),
            [
                list.clone(),
                ("Accept(1) Button".to_owned(), "Accept two".to_owned())
            ]
        );
        core.step(CoreInput::AsyncCompletion {
            completion: AsyncCompletion::TransportLost {
                cause: crate::state::DisconnectCause::ChildExited {
                    executable: "nvim".into(),
                    exit_code: Some(1),
                    signal: None,
                },
            },
        });
        let read_only = surfaces(&core);
        assert_eq!(read_only[0], list);
        assert!(!read_only.iter().any(|(id, _)| id.starts_with("Accept")));
    }

    #[test]
    fn tab_names_are_the_painted_labels_with_elided_paths_described() {
        use crate::accessibility::{Id, tree};
        let mut core = active_core();
        let long = "very/long/directory/structure/that/keeps/going/deeper/file_with_a_long_name.rs";
        let tabs = ["src/a/mod.rs", "src/b/mod.rs", long];
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::OptionSet {
                    name: "showtabline".into(),
                    value: OptionValue::Int(2),
                },
                RedrawEvent::TablineUpdate {
                    current_tab: 1,
                    tabs: (1..)
                        .zip(tabs)
                        .map(|(tab, name)| crate::protocol::TabEntry {
                            tab,
                            name: name.into(),
                        })
                        .collect(),
                    current_buffer: 0,
                    buffers: vec![],
                },
                RedrawEvent::Flush,
            ],
        });
        let frame = core.presented_frame();
        let scene =
            PresentationScene::build(frame, &mut PresentationMemory::new(), default_params());
        let root = tree(frame, &scene, None);
        let list = &root.children[0];
        assert_eq!(list.id, Id::Tabs);
        let names: Vec<_> = list
            .children
            .iter()
            .map(|tab| (tab.name.as_str(), tab.description.as_deref()))
            .collect();
        let described = format!("{long}, No preview yet");
        assert_eq!(
            names,
            [
                ("mod.rs src/a/", None),
                ("mod.rs src/b/", Some("No preview yet")),
                (
                    "file_with_a_long_name.rs …/that/keeps/going/deeper/",
                    Some(described.as_str())
                ),
            ]
        );
    }

    #[test]
    fn disconnect_while_busy_is_announced_without_claiming_readiness() {
        use crate::accessibility::{Announcements, tree};
        let mut core = active_core();
        core.step(CoreInput::RedrawBatch {
            events: vec![RedrawEvent::BusyStart, RedrawEvent::Flush],
        });
        let announce = |core: &SessionCore, changes: &mut Announcements, eligible, banner| {
            let frame = core.presented_frame();
            let scene =
                PresentationScene::build(frame, &mut PresentationMemory::new(), default_params());
            changes.update(frame, &tree(frame, &scene, banner), eligible)
        };
        let mut changes = Announcements::default();
        assert_eq!(
            announce(&core, &mut changes, true, None),
            Vec::<String>::new()
        );
        core.step(CoreInput::AsyncCompletion {
            completion: AsyncCompletion::TransportLost {
                cause: crate::state::DisconnectCause::ChildExited {
                    executable: "nvim".into(),
                    exit_code: Some(137),
                    signal: Some(9),
                },
            },
        });
        // Busy is Nvim's state; the process that set it is gone.
        assert!(!core.presented_frame().busy);
        let speech = announce(&core, &mut changes, false, None);
        assert_eq!(speech.len(), 1, "{speech:?}");
        assert!(speech[0].starts_with("DISCONNECTED"), "{speech:?}");

        // Refusal detaches from an Nvim that may still be busy.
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
        core.step(CoreInput::RedrawBatch {
            events: vec![RedrawEvent::BusyStart, RedrawEvent::Flush],
        });
        assert!(core.presented_frame().busy);
        let mut changes = Announcements::default();
        assert_eq!(
            announce(&core, &mut changes, false, None),
            Vec::<String>::new()
        );
        core.step(CoreInput::AsyncCompletion {
            completion: AsyncCompletion::EligibilityChecked {
                version: NvimVersion::new(0, 12, 0, false),
                ui2: Ui2ProbeStatus::Active,
            },
        });
        assert_eq!(
            announce(&core, &mut changes, false, Some("REFUSED: old")),
            ["REFUSED: old"]
        );
    }

    #[test]
    fn command_entrance_lights_its_edge_without_moving_the_prompt() {
        let entry = |col| {
            let mut core = ui2_core(crate::state::Ui2Windows {
                command: Some(2000),
                ..Default::default()
            });
            core.step(CoreInput::RedrawBatch {
                events: vec![
                    RedrawEvent::OptionSet {
                        name: "ext_messages".into(),
                        value: OptionValue::Bool(true),
                    },
                    RedrawEvent::OptionSet {
                        name: "cmdheight".into(),
                        value: OptionValue::Int(0),
                    },
                    RedrawEvent::GridResize {
                        grid: 3,
                        width: 90,
                        height: 20,
                    },
                    RedrawEvent::WinPos {
                        grid: 3,
                        win: 1001,
                        start_row: 6,
                        start_col: 3,
                        width: 90,
                        height: 20,
                    },
                    RedrawEvent::GridCursorGoto {
                        grid: 3,
                        row: 5,
                        col,
                    },
                    RedrawEvent::Flush,
                ],
            });
            core.step(CoreInput::FramePainted);
            let build = |core: &SessionCore| {
                PresentationScene::build(
                    core.presented_frame(),
                    &mut PresentationMemory::new(),
                    default_params(),
                )
            };
            core.step(CoreInput::RedrawBatch {
                events: vec![
                    RedrawEvent::GridResize {
                        grid: 20,
                        width: 95,
                        height: 1,
                    },
                    RedrawEvent::WinFloatPos {
                        grid: 20,
                        win: 2000,
                        anchor: "NW".into(),
                        anchor_grid: 1,
                        anchor_row: 29.0,
                        anchor_col: 0.0,
                        focusable: false,
                        zindex: 200,
                        compindex: Some(1),
                        screen_row: Some(29),
                        screen_col: Some(0),
                    },
                    RedrawEvent::ModeChange {
                        mode: "cmdline_normal".into(),
                        mode_idx: 1,
                    },
                    RedrawEvent::GridCursorGoto {
                        grid: 20,
                        row: 0,
                        col: 1,
                    },
                    RedrawEvent::Flush,
                ],
            });
            let first = build(&core);
            let surface = &first.floats[0];
            assert!(surface.edge_emphasis > 0.0);
            let start = surface.content_rect(0, first.metrics);
            assert!(start.width >= 2.0 * first.metrics.cell_width);
            core.step(CoreInput::FrameTick { delta_ms: 60 });
            let middle = build(&core);
            assert_eq!(middle.cursor_rect, first.cursor_rect);
            assert_eq!(middle.floats[0].rect, surface.rect);
            assert!(middle.floats[0].edge_emphasis < surface.edge_emphasis);
            core.step(CoreInput::FrameTick { delta_ms: 200 });
            let last = build(&core);
            let settled = last.command_area.active_rect.unwrap();
            assert_eq!(last.cursor_rect, first.cursor_rect);
            assert_eq!(surface.rect, settled);
            assert_eq!(last.floats[0].edge_emphasis, 0.0);
            settled
        };
        assert_eq!(entry(6), entry(72));
    }

    #[test]
    fn held_buffer_metadata_is_announced_once_without_another_flush() {
        use crate::accessibility::{Announcements, Id, tree};
        use crate::protocol::BufferEntry;
        use crate::state::{BufferMetadata, MetadataTarget};

        for busy in [false, true] {
            let mut core = active_core();
            let mut events = vec![RedrawEvent::TablineUpdate {
                current_tab: 1,
                tabs: vec![],
                current_buffer: 7,
                buffers: vec![BufferEntry {
                    buffer: 7,
                    name: "notes.txt".into(),
                }],
            }];
            if busy {
                events.push(RedrawEvent::BusyStart);
            }
            events.push(RedrawEvent::Flush);
            let effects = core.step(CoreInput::RedrawBatch { events });
            let request_id = effects.iter().find_map(|effect| match effect {
                CoreEffect::QueryMetadata {
                    request_id,
                    target: MetadataTarget::Buffer { buffer: 7 },
                    ..
                } => Some(*request_id),
                _ => None,
            });
            let mut announcements = Announcements::default();
            let mut memory = PresentationMemory::new();
            let mut paint = |frame: &PresentedFrame, modified| {
                let scene = PresentationScene::build(frame, &mut memory, default_params());
                let root = tree(frame, &scene, None);
                let list = root
                    .children
                    .iter()
                    .find(|node| node.id == Id::Buffers)
                    .unwrap();
                assert_eq!(list.children[0].id, Id::Buffer(7));
                assert_eq!(list.children[0].modified, modified);
                announcements.update(frame, &root, false)
            };
            let flush = core.presented_frame().flush_index;
            assert_eq!(paint(core.presented_frame(), None), Vec::<String>::new());

            core.step(CoreInput::AsyncCompletion {
                completion: AsyncCompletion::Metadata {
                    request_id: request_id.unwrap(),
                    result: Ok(BufferMetadata {
                        modified: true,
                        full_name: "notes.txt".into(),
                    }),
                },
            });
            let frame = core.presented_frame();
            assert_eq!(frame.flush_index, flush);
            let speech = paint(frame, Some(true));
            if busy {
                assert_eq!(speech, Vec::<String>::new());
            } else {
                assert_eq!(speech, ["notes.txt: modified"]);
            }
            assert_eq!(paint(frame, Some(true)), Vec::<String>::new());
            core.step(CoreInput::RedrawBatch {
                events: vec![RedrawEvent::BusyStop, RedrawEvent::Flush],
            });
            let speech = paint(core.presented_frame(), Some(true));
            if busy {
                // Deferred to busy end, not lost (spec XA8JNXMP L31, L33).
                assert_eq!(speech, ["notes.txt: modified", "Ready"]);
            } else {
                assert_eq!(speech, Vec::<String>::new());
            }
        }
    }

    #[test]
    fn cmdheight_zero_vs_two_and_command_completion_stay_on_screen() {
        let mut core = ui2_core(crate::state::Ui2Windows {
            command: Some(2000),
            ..Default::default()
        });
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::OptionSet {
                    name: "ext_messages".into(),
                    value: OptionValue::Bool(true),
                },
                RedrawEvent::OptionSet {
                    name: "cmdheight".into(),
                    value: OptionValue::Int(0),
                },
                RedrawEvent::GridResize {
                    grid: 2,
                    width: 80,
                    height: 24,
                },
                RedrawEvent::WinPos {
                    grid: 2,
                    win: 1000,
                    start_row: 0,
                    start_col: 0,
                    width: 80,
                    height: 24,
                },
                RedrawEvent::GridCursorGoto {
                    grid: 2,
                    row: 10,
                    col: 4,
                },
                RedrawEvent::GridResize {
                    grid: 20,
                    width: 80,
                    height: 1,
                },
                RedrawEvent::WinFloatPos {
                    grid: 20,
                    win: 2000,
                    anchor: "NW".into(),
                    anchor_grid: 1,
                    anchor_row: 23.0,
                    anchor_col: 0.0,
                    focusable: false,
                    zindex: 200,
                    compindex: Some(1),
                    screen_row: Some(23),
                    screen_col: Some(0),
                },
                RedrawEvent::ModeChange {
                    mode: "cmdline_normal".into(),
                    mode_idx: 1,
                },
                RedrawEvent::GridLine {
                    grid: 20,
                    row: 0,
                    col_start: 0,
                    cells: vec![GridLineCell {
                        text: ":".into(),
                        hl_id: Some(0),
                        repeat: 1,
                    }],
                    wrap: false,
                },
                RedrawEvent::PopupmenuShow {
                    items: (0..15)
                        .map(|i| PopupmenuItem {
                            word: format!("cmd_{i}"),
                            kind: "c".into(),
                            menu: String::new(),
                            info: String::new(),
                        })
                        .collect(),
                    selected: 0,
                    row: 0,
                    col: 1,
                    grid: -1,
                },
                RedrawEvent::Flush,
            ],
        });

        let mut memory = PresentationMemory::new();
        let s0 = PresentationScene::build(core.presented_frame(), &mut memory, default_params());
        assert_eq!(s0.command_area.cmdheight, 0);
        assert!(s0.command_area.reserved_bottom_px.abs() < f32::EPSILON);
        let cmd_rect = s0.command_area.active_rect.unwrap();
        assert!(
            cmd_rect.width <= col_px(MAX_FLOATING_CMD_COLS, default_params().metrics.cell_width)
        );
        let pum0 = s0.popupmenu.as_ref().unwrap();
        assert!(pum0.joined_to_command);
        assert_eq!(pum0.visible_rows, MAX_PUM_ROWS);
        assert!(pum0.has_scrollbar);
        assert!(pum0.info_rect.is_none());

        // A compositor may offer less than one padded command row during resize.
        for height in [1.0, 20.0, 34.0, 60.0, 75.0, 90.0, 110.0, 240.0] {
            let scene = PresentationScene::build(
                core.presented_frame(),
                &mut memory,
                SceneParams::baseline(560.0, height, CellMetrics::default()),
            );
            let cmd = scene.command_area.active_rect.unwrap();
            assert!(cmd.y >= 0.0 && cmd.y + cmd.height <= height);
            if cmd.y.max(height - cmd.y - cmd.height) < scene.metrics.line_height {
                assert!(scene.popupmenu.is_none());
            } else {
                let menu = scene.popupmenu.unwrap();
                assert!(menu.rect.y >= 0.0 && menu.rect.y + menu.rect.height <= height);
                assert!(
                    menu.rect.y + menu.rect.height <= cmd.y || menu.rect.y >= cmd.y + cmd.height,
                    "completion obscures input: {menu:?}, {cmd:?}"
                );
            }
        }

        // Switch to cmdheight = 2 -> reserves 2 rows at bottom; completion flips ABOVE to stay on screen!
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::OptionSet {
                    name: "cmdheight".into(),
                    value: OptionValue::Int(2),
                },
                RedrawEvent::Flush,
            ],
        });
        let s2 = PresentationScene::build(core.presented_frame(), &mut memory, default_params());
        assert_eq!(s2.command_area.cmdheight, 2);
        assert!(
            (s2.command_area.reserved_bottom_px - 2.0 * default_params().metrics.line_height).abs()
                < f32::EPSILON
        );
        let pum2 = s2.popupmenu.as_ref().unwrap();
        assert!(pum2.joined_to_command);
        assert!(
            pum2.flipped_above,
            "bottom command completion must flip above to stay on screen"
        );
        assert!(pum2.rect.y >= 0.0);
        assert!(pum2.rect.y + pum2.rect.height <= default_params().viewport_height_px);
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::PopupmenuHide,
                RedrawEvent::ModeChange {
                    mode: "normal".into(),
                    mode_idx: 0,
                },
                RedrawEvent::OptionSet {
                    name: "messagesopt".into(),
                    value: OptionValue::String("history:500,maxheight:10".into()),
                },
                RedrawEvent::GridLine {
                    grid: 20,
                    row: 0,
                    col_start: 0,
                    cells: vec![GridLineCell {
                        text: "x".into(),
                        hl_id: Some(0),
                        repeat: 80,
                    }],
                    wrap: false,
                },
                RedrawEvent::Flush,
            ],
        });
        let params = SceneParams::baseline(
            440.0,
            440.0,
            CellMetrics {
                cell_width: 10.0,
                line_height: 22.0,
            },
        );
        let expanded = PresentationScene::build(core.presented_frame(), &mut memory, params);
        let output = &expanded.floats[0];
        assert_eq!(output.wrapped_rows.len(), 5);
        assert_eq!(output.overflow_rows, 3);
        assert_eq!(output.rect.height, 44.0);
    }

    fn command_output_resize_session() -> SessionCore {
        let mut core = ui2_core(crate::state::Ui2Windows {
            command: Some(2000),
            ..Default::default()
        });
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::OptionSet {
                    name: "ext_messages".into(),
                    value: OptionValue::Bool(true),
                },
                RedrawEvent::OptionSet {
                    name: "cmdheight".into(),
                    value: OptionValue::Int(1),
                },
                RedrawEvent::OptionSet {
                    name: "messagesopt".into(),
                    value: OptionValue::String("maxheight:50".into()),
                },
                RedrawEvent::GridResize {
                    grid: 1,
                    width: 80,
                    height: 36,
                },
                RedrawEvent::GridResize {
                    grid: 20,
                    width: 80,
                    height: 1,
                },
                RedrawEvent::WinFloatPos {
                    grid: 20,
                    win: 2000,
                    anchor: "NW".into(),
                    anchor_grid: 1,
                    anchor_row: 35.0,
                    anchor_col: 0.0,
                    focusable: false,
                    zindex: 200,
                    compindex: Some(1),
                    screen_row: Some(35),
                    screen_col: Some(0),
                },
            ],
        });
        core
    }

    fn observe_command_output(core: &mut SessionCore, rows: u32, lines: u32) -> Vec<CoreEffect> {
        let mut events = Vec::new();
        if core
            .presented_frame()
            .grids
            .get(&20)
            .is_none_or(|grid| grid.height != rows)
        {
            events.push(RedrawEvent::GridResize {
                grid: 20,
                width: 80,
                height: rows,
            });
        }
        events.extend([
            RedrawEvent::WinViewport {
                grid: 20,
                win: 2000,
                topline: 0,
                botline: u64::from(lines),
                curline: 0,
                curcol: 0,
                line_count: Some(u64::from(lines)),
                scroll_delta: Some(0),
            },
            RedrawEvent::Flush,
        ]);
        core.step(CoreInput::RedrawBatch { events })
    }

    #[test]
    fn narrow_command_preview_keeps_the_end_of_an_upstream_capped_row() {
        let mut core = command_output_resize_session();
        let text = "Manual header with a long title [+81]";
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::OptionSet {
                    name: "messagesopt".into(),
                    value: OptionValue::String("history:500,maxheight:1".into()),
                },
                RedrawEvent::GridLine {
                    grid: 20,
                    row: 0,
                    col_start: 0,
                    cells: text
                        .chars()
                        .map(|c| GridLineCell {
                            text: c.to_string(),
                            hl_id: Some(0),
                            repeat: 1,
                        })
                        .collect(),
                    wrap: false,
                },
                RedrawEvent::WinViewport {
                    grid: 20,
                    win: 2000,
                    topline: 0,
                    botline: 2,
                    curline: 0,
                    curcol: 0,
                    line_count: Some(82),
                    scroll_delta: Some(0),
                },
                RedrawEvent::Flush,
            ],
        });
        let metrics = CellMetrics {
            cell_width: 10.0,
            line_height: 22.0,
        };
        let frame = core.presented_frame();
        for (height, omitted) in [(440.0, false), (44.0, true)] {
            let scene = PresentationScene::build(
                frame,
                &mut PresentationMemory::new(),
                SceneParams::baseline(440.0, height, metrics),
            );
            let preview = &scene.floats[0];
            let content = preview.content_rect(1, metrics);
            let tail = preview.wrapped_rows.len() - 1;
            for (row, col, expected) in [(0, 0, "M"), (tail, preview.wrapped_rows[tail].2 - 1, "]")]
            {
                let x = content.x + col_px(col, metrics.cell_width) + 1.0;
                let y = content.y + row_px(u32::try_from(row).unwrap(), metrics.line_height) + 1.0;
                assert!(
                    content.contains(x, y),
                    "published preview cells must be in frame"
                );
                let Some(SceneHit::EditorCell(hit)) = scene.hit_test_px(frame, x, y) else {
                    panic!("expected preview cell");
                };
                assert_eq!((hit.grid, hit.cell_text.as_str()), (20, expected));
            }
            assert_eq!(preview.overflow_rows != 0, omitted);
        }
    }

    #[test]
    fn float_resized_after_its_position_is_hit_across_the_reported_grid() {
        // Nvim reports a float's new position before reallocating its grid,
        // so the placement must follow the later grid_resize.
        let mut core = command_output_resize_session();
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::WinFloatPos {
                    grid: 20,
                    win: 2000,
                    anchor: "NW".into(),
                    anchor_grid: 1,
                    anchor_row: 26.0,
                    anchor_col: 0.0,
                    focusable: true,
                    zindex: 200,
                    compindex: Some(1),
                    screen_row: Some(26),
                    screen_col: Some(0),
                },
                RedrawEvent::GridResize {
                    grid: 20,
                    width: 80,
                    height: 10,
                },
                RedrawEvent::Flush,
            ],
        });
        let frame = core.presented_frame();
        assert_eq!(
            frame.placements.get(&20).map(|p| (p.width, p.height)),
            Some((80, 10))
        );
        let hit = frame.hit_test(3, 35).unwrap();
        assert_eq!((hit.grid, hit.row, hit.col), (20, 9, 3));
    }

    #[test]
    fn request_ui2_expansion_once_per_overflow_and_never_while_expanded() {
        let mut core = command_output_resize_session();
        for lines in [19, 20] {
            assert_eq!(
                observe_command_output(&mut core, 1, lines),
                [CoreEffect::ExpandCommandOutput {
                    win: 2000,
                    rows: 1,
                    lines
                }]
            );
            assert_eq!(observe_command_output(&mut core, 1, lines), Vec::new());
        }
        assert_eq!(observe_command_output(&mut core, 18, 20), Vec::new());
        assert_eq!(observe_command_output(&mut core, 1, 1), Vec::new());
    }

    #[test]
    fn narrow_prompt_preserves_instructions_choices_and_cursor_target() {
        use crate::accessibility::{Id, tree};

        let mut core = ui2_core(crate::state::Ui2Windows {
            command: Some(120),
            dialog: Some(112),
            ..Default::default()
        });
        let prompt = "Type number and <Enter> (q or empty cancels):";
        let choices = ["", "Choose color", "1: red", "2: green", "3: blue", ""];
        let placement = |grid, win, zindex| RedrawEvent::WinFloatPos {
            grid,
            win,
            anchor: "NW".into(),
            anchor_grid: 1,
            anchor_row: 9.0,
            anchor_col: 0.0,
            focusable: false,
            zindex,
            compindex: Some(1),
            screen_row: Some(9),
            screen_col: Some(0),
        };
        let line = |grid, row, text: &str| RedrawEvent::GridLine {
            grid,
            row,
            col_start: 0,
            cells: text
                .chars()
                .map(|c| GridLineCell {
                    text: c.to_string(),
                    hl_id: Some(0),
                    repeat: 1,
                })
                .collect(),
            wrap: false,
        };
        let caret = u32::try_from(prompt.len()).unwrap();
        let mut events = vec![
            RedrawEvent::OptionSet {
                name: "ext_messages".into(),
                value: OptionValue::Bool(true),
            },
            RedrawEvent::ModeChange {
                mode: "cmdline_normal".into(),
                mode_idx: 1,
            },
            RedrawEvent::GridResize {
                grid: 12,
                width: 80,
                height: u32::try_from(choices.len()).unwrap(),
            },
            placement(12, 112, 199),
            RedrawEvent::GridResize {
                grid: 20,
                width: 80,
                height: 1,
            },
            placement(20, 120, 200),
            line(20, 0, prompt),
            RedrawEvent::GridCursorGoto {
                grid: 20,
                row: 0,
                col: caret,
            },
        ];
        events.extend((0..).zip(choices).map(|(row, text)| line(12, row, text)));
        events.push(RedrawEvent::Flush);
        core.step(CoreInput::RedrawBatch { events });

        let metrics = CellMetrics {
            cell_width: 10.0,
            line_height: 22.0,
        };
        let params = SceneParams::baseline(400.0, 240.0, metrics);
        let mut memory = PresentationMemory::new();
        for cmdheight in [0, 1] {
            core.step(CoreInput::RedrawBatch {
                events: vec![
                    RedrawEvent::OptionSet {
                        name: "cmdheight".into(),
                        value: OptionValue::Int(cmdheight),
                    },
                    RedrawEvent::Flush,
                ],
            });
            let frame = core.presented_frame();
            let scene = PresentationScene::build(frame, &mut memory, params);
            let [dialog, command] = scene.floats.as_slice() else {
                panic!("expected one dialog and one command surface");
            };
            assert!(dialog.rect.y + dialog.rect.height <= command.rect.y);
            assert!(command.rect.y + command.rect.height <= 240.0);
            let accessibility = tree(frame, &scene, None);
            let content = |win| {
                accessibility
                    .children
                    .iter()
                    .find(|node| node.id == Id::Window(win))
                    .unwrap()
                    .value
                    .as_str()
            };
            assert_eq!(content(120).trim_end(), prompt);
            for choice in choices.into_iter().filter(|s| !s.is_empty()) {
                assert!(content(112).contains(choice));
            }
            let cursor = scene.cursor_rect.unwrap();
            let hit = scene.hit_test_px(frame, cursor.x + 1.0, cursor.y + 1.0);
            let Some(SceneHit::EditorCell(cell)) = hit else {
                panic!("prompt cursor must target an editor cell");
            };
            assert_eq!((cell.grid, cell.row, cell.col), (20, 0, caret));
        }

        // A shorter viewport still fits all six dialog rows by themselves,
        // but stacking the prompt would hide the last choice.
        let frame = core.presented_frame();
        let short = SceneParams::baseline(400.0, 180.0, metrics);
        let scene = PresentationScene::build(frame, &mut memory, short);
        let [dialog, command] = scene.floats.as_slice() else {
            panic!("expected both surfaces");
        };
        assert!(command.rect.x + command.rect.width <= dialog.rect.x);
        let root = tree(frame, &scene, None);
        assert!(root.children.iter().any(|n| n.value.contains("3: blue")));
        assert!(root.children.iter().any(|n| n.value.trim_end() == prompt));
        let cursor = scene.cursor_rect.unwrap();
        let hit = scene.hit_test_px(frame, cursor.x + 1.0, cursor.y + 1.0);
        assert!(matches!(hit, Some(SceneHit::EditorCell(t)) if t.grid == 20 && t.col == caret));

        let command = ":call setline(1, 'a command long enough to scroll')";
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::WinHide { grid: 12 },
                line(20, 0, command),
                RedrawEvent::GridCursorGoto {
                    grid: 20,
                    row: 0,
                    col: u32::try_from(command.len()).unwrap(),
                },
                RedrawEvent::Flush,
            ],
        });
        let frame = core.presented_frame();
        let scene = PresentationScene::build(frame, &mut memory, params);
        let command_text = |frame: &PresentedFrame, scene: &PresentationScene| {
            tree(frame, scene, None)
                .children
                .into_iter()
                .find(|n| n.id == Id::Window(120))
                .unwrap()
                .value
        };
        let value = command_text(frame, &scene);
        assert!(!value.contains(":call"));
        assert!(value.trim_end().ends_with("scroll')"));
        assert_eq!(value.lines().count(), 1);

        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::GridCursorGoto {
                    grid: 20,
                    row: 0,
                    col: 0,
                },
                RedrawEvent::Flush,
            ],
        });
        let frame = core.presented_frame();
        let scene = PresentationScene::build(frame, &mut memory, params);
        let value = command_text(frame, &scene);
        assert!(value.starts_with(":call"));
        assert_eq!(value.lines().count(), 1);
        let cursor = scene.cursor_rect.unwrap();
        let hit = scene.hit_test_px(frame, cursor.x + 1.0, cursor.y + 1.0);
        assert!(
            matches!(hit, Some(SceneHit::EditorCell(t)) if (t.grid, t.row, t.col) == (20, 0, 0))
        );
    }

    #[test]
    fn constrained_dialog_keeps_the_last_column_visible_and_clickable() {
        let mut core = ui2_core(crate::state::Ui2Windows {
            dialog: Some(112),
            ..Default::default()
        });
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::OptionSet {
                    name: "ext_messages".into(),
                    value: OptionValue::Bool(true),
                },
                RedrawEvent::GridResize {
                    grid: 12,
                    width: 40,
                    height: 2,
                },
                RedrawEvent::WinFloatPos {
                    grid: 12,
                    win: 112,
                    anchor: "NW".into(),
                    anchor_grid: 1,
                    anchor_row: 0.0,
                    anchor_col: 0.0,
                    focusable: false,
                    zindex: 199,
                    compindex: Some(1),
                    screen_row: Some(0),
                    screen_col: Some(0),
                },
                RedrawEvent::GridLine {
                    grid: 12,
                    row: 1,
                    col_start: 39,
                    cells: vec![GridLineCell {
                        text: "?".into(),
                        hl_id: Some(0),
                        repeat: 1,
                    }],
                    wrap: false,
                },
                RedrawEvent::Flush,
            ],
        });
        let frame = core.presented_frame();
        let mut memory = PresentationMemory::new();
        let mut params = default_params();
        let full = PresentationScene::build(frame, &mut memory, params);
        let m = params.metrics;
        params.viewport_width_px = full.editor_rect.x + m.cell_width * 40.0;
        params.viewport_height_px = m.line_height * 2.0;
        let scene = PresentationScene::build(frame, &mut memory, params);
        let content = scene.floats[0].content_rect(0, m);
        assert!(content.width >= m.cell_width * 40.0 && content.height >= m.line_height * 2.0);
        let hit = scene.hit_test_px(
            frame,
            content.x + 39.5 * m.cell_width,
            content.y + 1.5 * m.line_height,
        );
        assert!(matches!(hit, Some(SceneHit::EditorCell(t)) if t.cell_text == "?"));
        let tree = crate::accessibility::tree(frame, &scene, None);
        assert!(tree.children.iter().any(|node| node.value.ends_with('?')));

        // A protocol row may exceed the viewport even with all padding removed.
        params.viewport_width_px = full.editor_rect.x + m.cell_width * 20.0;
        params.viewport_height_px = m.line_height * 6.0;
        let scene = PresentationScene::build(frame, &mut memory, params);
        let content = scene.floats[0].content_rect(0, m);
        let hit = scene.hit_test_px(
            frame,
            content.x + 19.5 * m.cell_width,
            content.y + 2.5 * m.line_height,
        );
        assert!(matches!(hit, Some(SceneHit::EditorCell(t)) if (t.grid,t.row,t.col)==(12,1,39)));
        let tree = crate::accessibility::tree(frame, &scene, None);
        assert!(tree.children.iter().any(|node| node.value.ends_with('?')));

        // A cursor on trailing whitespace still owns a cell on its visual row.
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::GridCursorGoto {
                    grid: 12,
                    row: 0,
                    col: 29,
                },
                RedrawEvent::Flush,
            ],
        });
        let frame = core.presented_frame();
        let scene = PresentationScene::build(frame, &mut memory, params);
        let cursor = scene.cursor_rect.unwrap();
        assert_eq!(scene.floats[0].scroll_col_start, 0);
        let hit = scene.hit_test_px(frame, cursor.x + 1.0, cursor.y + 1.0);
        assert!(matches!(hit,Some(SceneHit::EditorCell(t)) if (t.row,t.col)==(0,29)));
    }

    #[test]
    fn padded_float_content_rect_drives_painting_geometry_cursor_and_hit_test() {
        let mut core = ui2_core(crate::state::Ui2Windows {
            command: Some(2000),
            ..Default::default()
        });
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::OptionSet {
                    name: "ext_messages".into(),
                    value: OptionValue::Bool(true),
                },
                RedrawEvent::OptionSet {
                    name: "cmdheight".into(),
                    value: OptionValue::Int(0),
                },
                RedrawEvent::GridResize {
                    grid: 20,
                    width: 80,
                    height: 1,
                },
                RedrawEvent::WinFloatPos {
                    grid: 20,
                    win: 2000,
                    anchor: "NW".into(),
                    anchor_grid: 1,
                    anchor_row: 23.0,
                    anchor_col: 0.0,
                    focusable: false,
                    zindex: 200,
                    compindex: Some(1),
                    screen_row: Some(23),
                    screen_col: Some(0),
                },
                RedrawEvent::ModeChange {
                    mode: "cmdline_normal".into(),
                    mode_idx: 1,
                },
                RedrawEvent::GridLine {
                    grid: 20,
                    row: 0,
                    col_start: 0,
                    cells: vec![GridLineCell {
                        text: ":".into(),
                        hl_id: Some(0),
                        repeat: 1,
                    }],
                    wrap: false,
                },
                RedrawEvent::GridCursorGoto {
                    grid: 20,
                    row: 0,
                    col: 0,
                },
                RedrawEvent::Flush,
            ],
        });
        let mut memory = PresentationMemory::new();
        let scene = PresentationScene::build(core.presented_frame(), &mut memory, default_params());
        let metrics = scene.metrics;
        let float = scene
            .floats
            .iter()
            .find(|f| f.grid == 20)
            .expect("zero-cmdheight command surface");
        let content = float.content_rect(scene.command_area.cmdheight, metrics);

        // Painting geometry: the first text cell sits inside the padded content rectangle.
        assert!((content.x - (float.rect.x + FLOAT_CONTENT_INSET_X_PX)).abs() < f32::EPSILON);
        assert!((content.y - (float.rect.y + COMMAND_CONTENT_INSET_Y_PX)).abs() < f32::EPSILON);
        // Cursor: the cursor for (0, 0) starts exactly at the first text cell.
        let cursor = scene.cursor_rect.expect("cursor on the command surface");
        assert!((cursor.x - content.x).abs() < f32::EPSILON);
        assert!((cursor.y - content.y).abs() < f32::EPSILON);
        // Hit-testing: a click on the first visible glyph resolves to (0, 0), not one cell off.
        let x = content.x + col_px(0, metrics.cell_width) + 0.5 * metrics.cell_width;
        let y = content.y + 0.5 * metrics.line_height;
        let hit = scene
            .hit_test_px(core.presented_frame(), x, y)
            .expect("click inside the command surface");
        let SceneHit::EditorCell(target) = hit else {
            panic!("expected an editor cell, got {hit:?}");
        };
        assert_eq!((target.grid, target.row, target.col), (20, 0, 0));
        // The padding band belongs to the float instead of falling through to the window behind.
        let pad = scene
            .hit_test_px(core.presented_frame(), float.rect.x + 1.0, y)
            .expect("padding still belongs to the float");
        assert!(
            matches!(&pad, SceneHit::EditorCell(t) if t.grid == 20),
            "{pad:?}"
        );

        // Forwarding: the presenter-resolved cell reaches the command grid. The same cell sent
        // as screen coordinates is re-resolved by the core against its own placements and never
        // reaches the command surface.
        let screen = core.step(CoreInput::UserAction {
            action: UserAction::PointerClick {
                button: "left".into(),
                action: "press".into(),
                modifier: String::new(),
                screen_col: target.col,
                screen_row: target.row,
            },
        });
        assert!(
            !screen
                .iter()
                .any(|e| matches!(e, CoreEffect::SendMouse { grid: 20, .. })),
            "screen-cell re-resolution unexpectedly reached the command surface: {screen:?}"
        );
        let resolved = core.step(CoreInput::UserAction {
            action: UserAction::PointerCellClick {
                button: "left".into(),
                action: "press".into(),
                modifier: String::new(),
                grid: target.grid,
                row: target.row,
                col: target.col,
            },
        });
        assert!(
            resolved.iter().any(|e| matches!(
                e,
                CoreEffect::SendMouse {
                    grid: 20,
                    row: 0,
                    col: 0,
                    button,
                    action,
                    ..
                } if button == "left" && action == "press"
            )),
            "{resolved:?}"
        );
    }

    #[test]
    fn half_page_and_whole_wheel_steps_glide_by_the_displayed_distance() {
        for (delta, wheel) in [(10, false), (-10, false), (3, true), (-3, true)] {
            let mut core = active_core();
            let viewport = |topline, scroll_delta| RedrawEvent::WinViewport {
                grid: 3,
                win: 31,
                topline,
                botline: topline + 20,
                curline: topline + 9,
                curcol: 0,
                line_count: Some(500),
                scroll_delta: Some(scroll_delta),
            };
            core.step(CoreInput::RedrawBatch {
                events: vec![
                    RedrawEvent::GridResize {
                        grid: 3,
                        width: 10,
                        height: 20,
                    },
                    RedrawEvent::WinPos {
                        grid: 3,
                        win: 31,
                        start_row: 0,
                        start_col: 0,
                        width: 10,
                        height: 20,
                    },
                    RedrawEvent::GridCursorGoto {
                        grid: 3,
                        row: 9,
                        col: 0,
                    },
                    viewport(200, 0),
                    RedrawEvent::Flush,
                ],
            });
            if wheel {
                core.step(CoreInput::WheelOffset {
                    grid: 3,
                    win: 31,
                    rows: 0.0,
                });
            }
            core.step(CoreInput::RedrawBatch {
                events: vec![
                    viewport(200_u64.saturating_add_signed(delta), delta),
                    RedrawEvent::Flush,
                ],
            });
            let build = |core: &SessionCore| {
                PresentationScene::build(
                    core.presented_frame(),
                    &mut PresentationMemory::new(),
                    default_params(),
                )
            };
            let scene = build(&core);
            let h = scene.metrics.line_height;
            let surface = &scene.windows[0];
            let (_, rows) = core.presented_frame().scroll[&3].outgoing().unwrap();
            assert_eq!(rows, -f32::from(i16::try_from(delta).unwrap()));
            assert_eq!(surface.scroll_frac_px, (rows * h).min(9.0 * h));
            let (pointer, edge) = if delta > 0 { (0.5, 0) } else { (19.5, 19) };
            let x = surface.rect.x + 1.0;
            let y = pointer * h;
            let frame = core.presented_frame();
            assert!(scene.hit_test_px(frame, x, y).is_none());
            let target = surface
                .wheel_edge_target(frame, scene.metrics, x, y)
                .unwrap();
            assert_eq!((target.grid, target.row), (3, edge));
            core.step(CoreInput::FrameTick { delta_ms: 60 });
            let scene = build(&core);
            let surface = &scene.windows[0];
            assert_eq!(surface.scroll_frac_px, rows * h / 8.0);
            let cell = surface.cell_rect(7, 0, scene.metrics);
            let hit = surface
                .hit_test_px(
                    core.presented_frame(),
                    scene.metrics,
                    cell.x + 1.0,
                    cell.y + h * 0.5,
                )
                .unwrap();
            assert_eq!((hit.grid, hit.row), (3, 7));
            core.step(CoreInput::FrameTick { delta_ms: 60 });
            assert_eq!(build(&core).windows[0].scroll_frac_px, 0.0);
        }
    }

    #[test]
    fn scroll_pixels_move_cursor_and_hit_as_one_without_replaying_wheel_acknowledgement() {
        let mut core = active_core();
        let viewport = |topline, delta| RedrawEvent::WinViewport {
            grid: 3,
            win: 31,
            topline,
            botline: topline + 6,
            curline: topline + 2,
            curcol: 0,
            line_count: Some(20),
            scroll_delta: Some(delta),
        };
        let redraw = |events| CoreInput::RedrawBatch { events };
        core.step(redraw(vec![
            RedrawEvent::GridResize {
                grid: 3,
                width: 10,
                height: 8,
            },
            RedrawEvent::WinPos {
                grid: 3,
                win: 31,
                start_row: 0,
                start_col: 0,
                width: 10,
                height: 8,
            },
            RedrawEvent::WinViewportMargins {
                grid: 3,
                win: 31,
                top: 1,
                bottom: 1,
                left: 0,
                right: 0,
            },
            RedrawEvent::GridCursorGoto {
                grid: 3,
                row: 3,
                col: 0,
            },
            viewport(2, 0),
            RedrawEvent::Flush,
        ]));
        let wheel = CoreInput::WheelOffset {
            grid: 3,
            win: 31,
            rows: 0.5,
        };
        core.step(wheel.clone());
        let build = |core: &SessionCore| {
            PresentationScene::build(
                core.presented_frame(),
                &mut PresentationMemory::new(),
                default_params(),
            )
        };
        let scene = build(&core);
        let h = scene.metrics.line_height;
        let x = scene.editor_rect.x + 1.0;
        assert_eq!(scene.cursor_rect.unwrap().y, 2.5 * h);
        let at = |y| scene.hit_test_px(core.presented_frame(), x, y * h);
        assert!(matches!(at(0.9), Some(SceneHit::EditorCell(hit)) if hit.row == 0));
        assert!(matches!(at(2.6), Some(SceneHit::EditorCell(hit)) if hit.row == 3));
        assert_eq!(at(6.8), None);
        assert!(matches!(at(7.1), Some(SceneHit::EditorCell(hit)) if hit.row == 7));
        core.step(redraw(vec![viewport(5, 3), RedrawEvent::Flush]));
        assert_eq!(build(&core).windows[0].scroll_frac_px, h * 0.5);
        core.step(CoreInput::FrameTick { delta_ms: 200 });
        assert!(!core.motion_active());
        core.step(redraw(vec![viewport(6, 1), RedrawEvent::Flush]));
        assert_eq!(build(&core).windows[0].scroll_frac_px, -h);
        core.step(CoreInput::FrameTick { delta_ms: 60 });
        assert_eq!(build(&core).windows[0].scroll_frac_px, -h / 8.0);
        core.step(redraw(vec![RedrawEvent::Flush]));
        assert_eq!(build(&core).windows[0].scroll_frac_px, -h / 8.0);
        core.step(redraw(vec![viewport(14, 8), RedrawEvent::Flush]));
        // Neither the winbar nor the bottom margin can slide into the outgoing strip.
        assert_eq!(
            core.presented_frame().scroll[&3].outgoing().unwrap().1,
            -6.0
        );
        core.step(wheel.clone());
        assert_eq!(build(&core).windows[0].scroll_frac_px, 0.0);
        core.step(redraw(vec![
            viewport(3, -11),
            RedrawEvent::GridCursorGoto {
                grid: 3,
                row: 1,
                col: 0,
            },
            RedrawEvent::Flush,
        ]));
        core.step(wheel.clone());
        assert_eq!(build(&core).cursor_rect.unwrap().y, h);

        // Motion off must stop scheduling frames, not merely hide the displacement.
        let off = Tuning {
            motion_mode: MotionMode::None,
            ..Tuning::default()
        };
        core.step(CoreInput::Tuning { value: off });
        assert!(core.presented_frame().scroll.is_empty());
        core.step(wheel);
        core.step(redraw(vec![viewport(4, 1), RedrawEvent::Flush]));
        assert!(core.presented_frame().scroll.is_empty());
        assert!(!core.motion_active());
        core.step(CoreInput::Tuning {
            value: Tuning::default(),
        });
        assert_eq!(build(&core).windows[0].scroll_frac_px, 0.0);
        core.step(redraw(vec![viewport(5, 1), RedrawEvent::Flush]));
        assert_eq!(build(&core).windows[0].scroll_frac_px, -h);

        // A stream of editor scrolls must reveal each incoming row instead of
        // staying one full row behind until input stops. Keep the historical
        // strip out of hit testing and keep the live edge interactive.
        for top in 6..10 {
            core.step(CoreInput::FrameTick { delta_ms: 12 });
            core.step(redraw(vec![viewport(top, 1), RedrawEvent::Flush]));
            let scene = build(&core);
            let shift = scene.windows[0].scroll_frac_px;
            assert!(shift > -0.5 * h && shift < 0.0, "{shift}");
            assert_eq!(
                scene.hit_test_px(core.presented_frame(), x, h - shift / 2.0),
                None
            );
            let bottom = scene.hit_test_px(core.presented_frame(), x, 6.5 * h);
            assert!(matches!(bottom, Some(SceneHit::EditorCell(hit)) if hit.row == 6));
        }
        core.step(CoreInput::FrameTick { delta_ms: 200 });
        assert_eq!(build(&core).windows[0].scroll_frac_px, 0.0);
    }

    #[test]
    fn external_scroll_preserves_margins_and_targets_only_live_painted_rows() {
        let mut core = active_core();
        let (grid, win) = (7, 71);
        let metrics = CellMetrics {
            cell_width: 10.0,
            line_height: 20.0,
        };
        let native = Rect::new(0.0, 30.0, 50.0, 120.0);
        let viewport = |topline, delta| RedrawEvent::WinViewport {
            grid,
            win,
            topline,
            botline: topline + 4,
            curline: topline + 2,
            curcol: 2,
            line_count: Some(20),
            scroll_delta: Some(delta),
        };
        let line = |row, texts: &[&str]| RedrawEvent::GridLine {
            grid,
            row,
            col_start: 0,
            cells: texts
                .iter()
                .map(|text| GridLineCell {
                    text: (*text).into(),
                    hl_id: Some(0),
                    repeat: 1,
                })
                .collect(),
            wrap: false,
        };
        let redraw = |events| CoreInput::RedrawBatch { events };
        core.step(redraw(vec![
            RedrawEvent::GridResize {
                grid,
                width: 5,
                height: 6,
            },
            RedrawEvent::WinExternalPos { grid, win },
            RedrawEvent::WinViewportMargins {
                grid,
                win,
                top: 1,
                bottom: 1,
                left: 0,
                right: 0,
            },
            RedrawEvent::GridCursorGoto {
                grid,
                row: 3,
                col: 2,
            },
            RedrawEvent::MouseOn,
            line(1, &["old"]),
            line(3, &["界", "", "x"]),
            viewport(2, 0),
            RedrawEvent::Flush,
        ]));
        let surface = |frame: &PresentedFrame| {
            TiledWindowSurface::external(frame, grid, native, metrics, false).unwrap()
        };
        let wheel = CoreInput::WheelOffset {
            grid,
            win,
            rows: 0.5,
        };
        core.step(wheel.clone());
        core.step(CoreInput::ExternalFramePainted { grid });
        let painted = core.grid_paint(grid).unwrap();
        let window = surface(painted);
        assert_eq!(window.scroll_rect, Rect::new(0.0, 50.0, 50.0, 80.0));
        assert_eq!(window.cell_rect(3, 2, metrics).y, 80.0);
        let at = |x, y| window.hit_test_px(painted, metrics, x, y);
        assert!(at(21.0, 29.0).is_none()); // Native header.
        assert_eq!(at(21.0, 49.0).unwrap().row, 0); // Winbar stays put.
        assert_eq!(at(21.0, 131.0).unwrap().row, 5); // Bottom margin stays put.
        assert!(at(21.0, 125.0).is_none()); // Fractional wheel gap.
        let hit = at(21.0, 85.0).unwrap(); // Crosses from row 2 to row 3, after a wide glyph.
        assert_eq!(
            (hit.win, hit.row, hit.col, hit.cell_text.as_str()),
            (Some(win), 3, 2, "x")
        );
        assert!(at(11.0, 85.0).unwrap().is_wide_continuation);
        assert!(matches!(
            core.step(CoreInput::UserAction {
                action: UserAction::PointerCellClick {
                    button: "wheel".into(),
                    action: "down".into(),
                    modifier: String::new(),
                    grid: hit.grid,
                    row: hit.row,
                    col: hit.col,
                },
            })
            .as_slice(),
            [CoreEffect::SendMouse {
                grid: 7,
                row: 3,
                col: 2,
                ..
            }]
        ));
        core.step(redraw(vec![viewport(5, 3), RedrawEvent::Flush]));
        let frame = core.presented_frame();
        assert_eq!(
            surface(frame).scroll_frac_px,
            10.0,
            "no second animation on wheel acknowledgement"
        );
        assert!(frame.scroll[&grid].outgoing().is_none());
        core.step(CoreInput::FrameTick { delta_ms: 200 });
        assert_eq!(surface(core.presented_frame()).scroll_frac_px, 0.0);
        assert_eq!(
            surface(core.grid_paint(grid).unwrap()).scroll_frac_px,
            10.0,
            "ticks do not change the last painted frame"
        );

        core.step(redraw(vec![
            line(1, &["new"]),
            viewport(6, 1),
            RedrawEvent::Flush,
        ]));
        let frame = core.presented_frame();
        let window = surface(frame);
        let (old, _) = frame.scroll[&grid].outgoing().unwrap();
        assert_eq!(old.cell(1, 0).unwrap().text, "old");
        assert_eq!(window.cell_rect(3, 2, metrics).y, 110.0);
        assert!(
            window.hit_test_px(frame, metrics, 1.0, 60.0).is_none(),
            "historical strip is not clickable"
        );
        assert_eq!(
            window
                .hit_test_px(frame, metrics, 1.0, 75.0)
                .unwrap()
                .cell_text,
            "new"
        );
        core.step(CoreInput::FrameTick { delta_ms: 60 });
        assert_eq!(
            surface(core.presented_frame()).cell_rect(3, 2, metrics).y,
            92.5
        );
        core.step(CoreInput::FrameTick { delta_ms: 60 });
        assert_eq!(
            surface(core.presented_frame()).cell_rect(3, 2, metrics).y,
            90.0
        );
        assert!(core.presented_frame().scroll.is_empty());

        core.step(redraw(vec![viewport(16, 10), RedrawEvent::Flush]));
        core.step(wheel.clone());
        assert_eq!(
            surface(core.presented_frame()).scroll_frac_px,
            0.0,
            "stop at EOF"
        );
        core.step(redraw(vec![
            RedrawEvent::WinHide { grid },
            RedrawEvent::Flush,
        ]));
        core.step(wheel);
        assert!(core.presented_frame().scroll.is_empty());
        assert!(core.grid_paint(grid).is_none());
    }

    #[test]
    fn mouse_mode_changes_at_flush_and_does_not_strand_a_pressed_button() {
        let mut core = active_core();
        let redraw = |events| CoreInput::RedrawBatch { events };
        core.step(redraw(vec![
            RedrawEvent::GridResize {
                grid: 1,
                width: 10,
                height: 4,
            },
            RedrawEvent::MouseOn,
            RedrawEvent::Flush,
            RedrawEvent::MouseOff,
        ]));
        let click = |action: &str| CoreInput::UserAction {
            action: UserAction::PointerCellClick {
                button: "right".into(),
                action: action.into(),
                modifier: String::new(),
                grid: 1,
                row: 0,
                col: 0,
            },
        };
        assert!(matches!(
            core.step(click("press")).as_slice(),
            [CoreEffect::SendMouse { .. }]
        ));
        core.step(redraw(vec![RedrawEvent::Flush]));
        assert!(matches!(
            core.step(click("release")).as_slice(),
            [CoreEffect::SendMouse { .. }]
        ));
        assert_eq!(core.step(click("press")), []);
        assert_eq!(
            core.step(CoreInput::UserAction {
                action: UserAction::PointerClick {
                    button: "right".into(),
                    action: "press".into(),
                    modifier: String::new(),
                    screen_col: 0,
                    screen_row: 0,
                },
            }),
            []
        );
        core.step(redraw(vec![RedrawEvent::MouseOn, RedrawEvent::Flush]));
        assert!(matches!(
            core.step(click("press")).as_slice(),
            [CoreEffect::SendMouse { .. }]
        ));
    }

    #[test]
    fn compact_sidebar_reclaims_columns_without_changing_editor_metrics() {
        let core = active_core();
        let mut params = default_params();
        params.font_size_px = 30.0;
        let mut memory = PresentationMemory::new();
        let scaled = PresentationScene::build(core.presented_frame(), &mut memory, params);
        params.tuning = Some(Tuning {
            compact_sidebar: true,
            ..Tuning::default()
        });
        let compact = PresentationScene::build(core.presented_frame(), &mut memory, params);
        assert_eq!(compact.sidebar.width_px, 260.0);
        assert_eq!(compact.editor_rect.x, 260.0);
        assert_eq!(compact.editor_rect.width, scaled.editor_rect.width + 260.0);
        assert_eq!(compact.metrics, scaled.metrics);
    }

    #[test]
    fn editor_starts_at_the_scaled_sidebar_edge_and_uses_the_remaining_width() {
        let core = active_core();
        let mut large = default_params();
        large.font_size_px = 30.0;
        let mut memory = PresentationMemory::new();
        let scene = PresentationScene::build(core.presented_frame(), &mut memory, large);
        assert!(
            (scene.sidebar.width_px - 520.0).abs() < f32::EPSILON,
            "twice the font doubles the sidebar: {}",
            scene.sidebar.width_px
        );
        assert!(
            (scene.editor_rect.x - scene.sidebar.width_px).abs() < f32::EPSILON,
            "editor must start at the scaled sidebar edge: x={} sidebar={}",
            scene.editor_rect.x,
            scene.sidebar.width_px
        );
        assert!(
            (scene.editor_rect.width - 680.0).abs() < f32::EPSILON,
            "editor keeps the remaining width: {}",
            scene.editor_rect.width
        );
        assert!(
            scene
                .windows
                .iter()
                .all(|w| w.rect.x >= scene.editor_rect.x)
        );
    }

    /// The popup override scales the font the painter uses; rows and columns have to scale
    /// with it, or a larger popup draws clipped and overlapping text.
    #[test]
    fn completion_uses_the_external_grid_origin_without_a_main_window_copy() {
        let mut core = active_core();
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::GridResize {
                    grid: 10,
                    width: 42,
                    height: 7,
                },
                RedrawEvent::WinExternalPos {
                    grid: 10,
                    win: 1001,
                },
                RedrawEvent::ModeChange {
                    mode: "insert".into(),
                    mode_idx: 0,
                },
                RedrawEvent::GridCursorGoto {
                    grid: 10,
                    row: 1,
                    col: 6,
                },
                RedrawEvent::PopupmenuShow {
                    items: vec![PopupmenuItem {
                        word: "choice".into(),
                        kind: String::new(),
                        menu: String::new(),
                        info: String::new(),
                    }],
                    selected: 0,
                    row: 1,
                    col: 3,
                    grid: 10,
                },
                RedrawEvent::Flush,
            ],
        });
        let scene = PresentationScene::build(
            core.presented_frame(),
            &mut PresentationMemory::new(),
            default_params(),
        );
        assert!(scene.popupmenu.is_none());
        let word = scene.completion_word(10).unwrap();
        assert_eq!((word.row, word.start, word.end), (1, 3, 6));
        assert_eq!(scene.completion_word(1), None);
        let (grid, menu) = scene.external_popupmenu.unwrap();
        assert_eq!(grid, 10);
        assert_eq!(menu.rect.x, 3.0 * scene.metrics.cell_width);
        assert_eq!(menu.rect.y, 2.0 * scene.metrics.line_height);
        assert_eq!(menu.reveal(0.5).y, menu.rect.y);
        assert_eq!(menu.reveal(0.5).height, menu.rect.height * 0.5);
        let mut above = menu.clone();
        above.flipped_above = true;
        let half = above.reveal(0.5);
        assert_eq!(half.y + half.height, above.rect.y + above.rect.height);
        assert_eq!(above.reveal(1.0), above.rect);

        let mut frame = core.presented_frame().clone();
        frame.menu_alpha = 0.5;
        let x = menu.rect.x + 5.0;
        let y = menu.rect.y;
        let item = Some(SceneHit::Completion { item: Some(0) });
        let chrome = Some(SceneHit::Completion { item: None });
        assert_eq!(menu.hit_test_px(&frame, x, y + 2.0), chrome);
        assert_eq!(menu.hit_test_px(&frame, x, y + 8.0), item);
        assert_eq!(menu.hit_test_px(&frame, x, y + 20.0), None);
        assert_eq!(above.hit_test_px(&frame, x, y + 8.0), None);
        assert_eq!(above.hit_test_px(&frame, x, y + 20.0), item);
        assert_eq!(above.hit_test_px(&frame, x, y + 28.0), chrome);
    }

    #[test]
    fn popupmenu_rows_and_columns_scale_with_the_override() {
        let mut core = active_core();
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::PopupmenuShow {
                    items: (0..15)
                        .map(|i| PopupmenuItem {
                            word: format!("cmd_{i}"),
                            kind: "f".into(),
                            menu: String::new(),
                            info: String::new(),
                        })
                        .collect(),
                    selected: 0,
                    row: 1,
                    col: 1,
                    grid: 1,
                },
                RedrawEvent::Flush,
            ],
        });
        let frame = core.presented_frame();
        let params = default_params();
        let built = |scale: f32| {
            let mut memory = PresentationMemory::new();
            let scene = PresentationScene::build(
                frame,
                &mut memory,
                params.with_tuning(Tuning {
                    popupmenu_scale: scale,
                    ..Tuning::default()
                }),
            );
            scene.popupmenu.expect("popupmenu")
        };
        let short = PresentationScene::build(
            frame,
            &mut PresentationMemory::new(),
            SceneParams::baseline(660.0, 7.0 * params.metrics.line_height, params.metrics),
        );
        let short_menu = short.popupmenu.unwrap();
        assert_eq!(short_menu.rect.y, 2.0 * params.metrics.line_height);
        assert!(short_menu.visible_rows < MAX_PUM_ROWS && short_menu.has_scrollbar);

        let baseline_scale = Tuning::default().popupmenu_scale;
        let plain = built(baseline_scale);
        let doubled = built(baseline_scale * 2.0);
        assert!((plain.row_height_px - params.metrics.line_height).abs() < f32::EPSILON);
        assert!(
            (doubled.row_height_px - params.metrics.line_height * 2.0).abs() < f32::EPSILON,
            "row height follows the override"
        );
        assert!(
            (doubled.cell_width_px - params.metrics.cell_width * 2.0).abs() < f32::EPSILON,
            "column width follows the override"
        );
        assert!(
            doubled.rect.width > plain.rect.width && doubled.rect.height > plain.rect.height,
            "the menu grows with its text: {:?} vs {:?}",
            doubled.rect,
            plain.rect
        );
        // The painter clips each entry to `row_height_px`, so the menu height must be the
        // rows it shows at that height.
        #[expect(clippy::cast_precision_loss, reason = "row counts are tiny")]
        let rows = doubled.visible_rows as f32;
        assert!((doubled.rect.height - (rows * doubled.row_height_px + 8.0)).abs() < f32::EPSILON);
        // Fewer rows fit at double height, and the remembered width is measured again.
        assert!(doubled.visible_rows <= plain.visible_rows);
        let mut memory = PresentationMemory::new();
        let wide = PresentationScene::build(
            frame,
            &mut memory,
            params.with_tuning(Tuning {
                popupmenu_scale: baseline_scale * 2.0,
                ..Tuning::default()
            }),
        )
        .popupmenu
        .expect("popupmenu");
        let narrow = PresentationScene::build(
            frame,
            &mut memory,
            params.with_tuning(Tuning {
                popupmenu_scale: baseline_scale,
                ..Tuning::default()
            }),
        )
        .popupmenu
        .expect("popupmenu");
        assert!(
            narrow.rect.width <= plain.rect.width + f32::EPSILON,
            "a smaller override must not keep the wider measurement: {:?} vs {:?}",
            narrow.rect,
            wide.rect
        );
    }

    #[test]
    fn popupmenu_preferred_width_accounts_for_wide_words_even_when_unselected() {
        let width = |word: &str, selected| {
            let mut core = active_core();
            core.step(CoreInput::RedrawBatch {
                events: vec![
                    RedrawEvent::PopupmenuShow {
                        items: vec![
                            PopupmenuItem {
                                word: word.into(),
                                kind: "Type".into(),
                                menu: "Source".into(),
                                info: String::new(),
                            },
                            PopupmenuItem {
                                word: "second".into(),
                                kind: String::new(),
                                menu: String::new(),
                                info: String::new(),
                            },
                        ],
                        selected,
                        row: 1,
                        col: 20,
                        grid: 1,
                    },
                    RedrawEvent::Flush,
                ],
            });
            PresentationScene::build(
                core.presented_frame(),
                &mut PresentationMemory::new(),
                SceneParams::baseline(820.0, 500.0, CellMetrics::default()),
            )
            .popupmenu
            .unwrap()
            .rect
            .width
        };
        let single = width(&"w".repeat(16), 0);
        let double = width(&"w".repeat(32), 0);
        assert!(double > single);
        for selected in [0, 1] {
            assert!((width(&"界".repeat(16), selected) - double).abs() < f32::EPSILON);
        }
    }

    #[test]
    fn popupmenu_details_stay_beside_choices_at_either_edge_and_in_the_middle() {
        for (col, expect_left) in [(0, false), (20, false), (79, true)] {
            let mut core = active_core();
            core.step(CoreInput::RedrawBatch {
                events: vec![
                    RedrawEvent::PopupmenuShow {
                        items: vec![PopupmenuItem {
                            word: "short".into(),
                            kind: "Type".into(),
                            menu: "Source".into(),
                            info: "DOCUMENTATION".into(),
                        }],
                        selected: 0,
                        row: 1,
                        col,
                        grid: 1,
                    },
                    RedrawEvent::Flush,
                ],
            });
            let scene = PresentationScene::build(
                core.presented_frame(),
                &mut PresentationMemory::new(),
                SceneParams::baseline(820.0, 500.0, CellMetrics::default()),
            );
            let menu = scene.popupmenu.unwrap();
            let info = menu.info_rect.expect("room for documentation beside menu");
            let menu_right = menu.rect.x + menu.rect.width;
            let info_right = info.x + info.width;
            assert!(info.x >= scene.editor_rect.x);
            assert!(info_right <= scene.editor_rect.x + scene.editor_rect.width);
            if expect_left {
                assert!(info_right <= menu.rect.x);
            } else {
                assert!(info.x >= menu_right);
            }
            if col == 20 {
                assert!(info.width < 36.0 * menu.cell_width_px);
            }
        }
    }

    #[test]
    fn insert_completion_shifts_inside_its_split_only_when_choices_fit() {
        let mut core = active_core();
        let popup = |word: &str| RedrawEvent::PopupmenuShow {
            items: vec![
                PopupmenuItem {
                    word: word.into(),
                    kind: "F".into(),
                    menu: "source".into(),
                    info: String::new(),
                };
                12
            ],
            selected: 11,
            row: 2,
            col: 27,
            grid: 3,
        };
        let mode = |mode: &str| RedrawEvent::ModeChange {
            mode: mode.into(),
            mode_idx: 0,
        };
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::GridResize {
                    grid: 3,
                    width: 30,
                    height: 24,
                },
                RedrawEvent::WinPos {
                    grid: 3,
                    win: 1003,
                    start_row: 0,
                    start_col: 0,
                    width: 30,
                    height: 24,
                },
                RedrawEvent::GridResize {
                    grid: 4,
                    width: 30,
                    height: 24,
                },
                RedrawEvent::WinPos {
                    grid: 4,
                    win: 1004,
                    start_row: 0,
                    start_col: 31,
                    width: 30,
                    height: 24,
                },
                RedrawEvent::GridCursorGoto {
                    grid: 3,
                    row: 2,
                    col: 29,
                },
                mode("insert"),
                popup("twin"),
                RedrawEvent::Flush,
            ],
        });
        let scene = |frame: &PresentedFrame| {
            PresentationScene::build(frame, &mut PresentationMemory::new(), default_params())
        };
        // Sample the settled presentation, independently of entrance animation.
        let mut frame = core.presented_frame().clone();
        frame.menu_alpha = 1.0;
        let placed = scene(&frame);
        let pane = placed.windows.iter().find(|pane| pane.grid == 3).unwrap();
        let split_edge = pane.rect.x + pane.rect.width;
        let anchor = pane.rect.x + 27.0 * placed.metrics.cell_width;
        let menu = placed.popupmenu.as_ref().unwrap();
        assert_eq!(menu.rect.x + menu.rect.width, split_edge);
        assert!(menu.rect.x < anchor && anchor < split_edge);
        let word = menu.word.unwrap();
        assert_eq!((word.grid, word.row, word.start, word.end), (3, 2, 27, 29));
        assert_eq!(menu.scroll_top, 2);
        let x = menu.rect.x + 2.0;
        let y = menu.first_row_y() + 9.5 * menu.row_height_px;
        assert_eq!(
            placed.hit_test_px(&frame, x, y),
            Some(SceneHit::Completion { item: Some(11) })
        );

        for (next_mode, word) in [("cmdline_normal", "twin"), ("insert", &"w".repeat(32))] {
            core.step(CoreInput::RedrawBatch {
                events: vec![mode(next_mode), popup(word), RedrawEvent::Flush],
            });
            let fallback = scene(core.presented_frame()).popupmenu.unwrap();
            assert_eq!(fallback.rect.x, anchor);
            assert!(fallback.rect.x + fallback.rect.width > split_edge);
        }
    }

    #[test]
    fn popupmenu_shrinks_to_the_viewport_and_keeps_the_selected_entry_visible() {
        let mut core = active_core();
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::OptionSet {
                    name: "cmdheight".into(),
                    value: OptionValue::Int(2),
                },
                RedrawEvent::ModeChange {
                    mode: "cmdline_normal".into(),
                    mode_idx: 1,
                },
                RedrawEvent::PopupmenuShow {
                    items: (0..15)
                        .map(|i| PopupmenuItem {
                            word: format!("cmd_{i}"),
                            kind: String::new(),
                            menu: String::new(),
                            info: String::new(),
                        })
                        .collect(),
                    selected: 14,
                    row: 0,
                    col: 1,
                    grid: -1,
                },
                RedrawEvent::Flush,
            ],
        });
        let mut params = default_params();
        // Four text rows in the whole viewport: far fewer than the ten the menu would like.
        params.viewport_height_px = params.metrics.line_height * 4.0;
        let mut memory = PresentationMemory::new();
        let scene = PresentationScene::build(core.presented_frame(), &mut memory, params);
        let pum = scene.popupmenu.as_ref().expect("popupmenu");
        assert!(pum.has_scrollbar);
        assert!(
            pum.visible_rows <= 4,
            "{} rows do not fit a four-row viewport",
            pum.visible_rows
        );
        assert!(pum.rect.y >= 0.0);
        assert!(
            pum.rect.y + pum.rect.height <= params.viewport_height_px + f32::EPSILON,
            "menu exceeds the viewport: {:?}",
            pum.rect
        );
        assert!(
            pum.scroll_top <= 14 && 14 < pum.scroll_top + pum.visible_rows,
            "selected entry scrolled out: top={} rows={}",
            pum.scroll_top,
            pum.visible_rows
        );
    }

    #[test]
    fn replaced_ui2_window_does_not_inherit_role_by_zindex_and_message_clears_pager() {
        let mut core = ui2_core(crate::state::Ui2Windows {
            pager: Some(3001),
            message: Some(3002),
            ..Default::default()
        });
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::OptionSet {
                    name: "ext_messages".into(),
                    value: OptionValue::Bool(true),
                },
                RedrawEvent::GridResize {
                    grid: 21,
                    width: 40,
                    height: 10,
                },
                RedrawEvent::WinFloatPos {
                    grid: 21,
                    win: 3001,
                    anchor: "SE".into(),
                    anchor_grid: 1,
                    anchor_row: 0.0,
                    anchor_col: 0.0,
                    focusable: true,
                    zindex: 197,
                    compindex: Some(1),
                    screen_row: Some(0),
                    screen_col: Some(40),
                },
                RedrawEvent::GridResize {
                    grid: 22,
                    width: 30,
                    height: 2,
                },
                RedrawEvent::WinFloatPos {
                    grid: 22,
                    win: 3002,
                    anchor: "SE".into(),
                    anchor_grid: 1,
                    anchor_row: 0.0,
                    anchor_col: 0.0,
                    focusable: false,
                    zindex: 198,
                    compindex: Some(2),
                    screen_row: Some(0),
                    screen_col: Some(50),
                },
                RedrawEvent::Flush,
            ],
        });

        let mut memory = PresentationMemory::new();
        let s1 = PresentationScene::build(core.presented_frame(), &mut memory, default_params());
        let pager = s1
            .floats
            .iter()
            .find(|f| f.role == FloatRole::Pager)
            .unwrap();
        let msg = s1
            .floats
            .iter()
            .find(|f| f.role == FloatRole::Message)
            .unwrap();
        assert!(
            msg.rect.x + msg.rect.width <= pager.rect.x,
            "message toast must stay clear of pager"
        );

        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::GridLine {
                    grid: 21,
                    row: 9,
                    col_start: 39,
                    cells: vec![GridLineCell {
                        text: "Z".into(),
                        hl_id: Some(0),
                        repeat: 1,
                    }],
                    wrap: false,
                },
                RedrawEvent::GridCursorGoto {
                    grid: 21,
                    row: 9,
                    col: 39,
                },
                RedrawEvent::Flush,
            ],
        });
        let narrow = PresentationScene::build(
            core.presented_frame(),
            &mut memory,
            SceneParams::baseline(560.0, 126.0, CellMetrics::default()),
        );
        let cursor = narrow.cursor_rect.unwrap();
        assert!(cursor.x + cursor.width <= 560.0 && cursor.y + cursor.height <= 126.0);
        let hit = narrow.hit_test_px(core.presented_frame(), cursor.x + 1.0, cursor.y + 1.0);
        assert!(matches!(hit,Some(SceneHit::EditorCell(t)) if (t.grid,t.row,t.col)==(21,9,39)));
        let tree = crate::accessibility::tree(core.presented_frame(), &narrow, None);
        assert!(
            tree.children
                .iter()
                .any(|n| n.name == "Pager" && n.value.ends_with('Z'))
        );

        // Same z-index, unrelated window: ordinary anchored float at its reported cell.
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::WinClose { grid: 22 },
                RedrawEvent::GridResize {
                    grid: 29,
                    width: 25,
                    height: 3,
                },
                RedrawEvent::WinFloatPos {
                    grid: 29,
                    win: 9999,
                    anchor: "NW".into(),
                    anchor_grid: 1,
                    anchor_row: 5.0,
                    anchor_col: 5.0,
                    focusable: true,
                    zindex: 198,
                    compindex: Some(3),
                    screen_row: Some(5),
                    screen_col: Some(5),
                },
                RedrawEvent::Flush,
            ],
        });
        let s2 = PresentationScene::build(core.presented_frame(), &mut memory, default_params());
        let replaced = s2.floats.iter().find(|f| f.grid == 29).unwrap();
        assert_eq!(replaced.role, FloatRole::PluginFloat);
        assert_eq!(
            replaced.rect,
            plugin_bounds(
                &core.presented_frame().placements[&29],
                s2.editor_rect,
                s2.metrics
            )
        );
    }

    #[test]
    fn float_churn_preserves_split_names_and_queries_only_the_new_window() {
        let mut core = active_core();
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::WinPos {
                    grid: 2,
                    win: 20,
                    start_row: 0,
                    start_col: 0,
                    width: 40,
                    height: 10,
                },
                RedrawEvent::Flush,
            ],
        });
        let lookup = |epoch, win, name: &str| CoreInput::AsyncCompletion {
            completion: AsyncCompletion::SplitBuffers {
                epoch,
                result: Some(vec![(
                    win,
                    crate::state::SplitBuffer {
                        inspection: None,
                        buffer: win,
                        name: name.into(),
                        kind: None,
                    },
                )]),
            },
        };
        core.step(lookup(1, 20, "main.rs"));
        let moved = |row| CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::WinFloatPos {
                    grid: 5,
                    win: 50,
                    anchor: "NW".into(),
                    anchor_grid: 1,
                    anchor_row: f64::from(row),
                    anchor_col: 8.0,
                    focusable: true,
                    zindex: 200,
                    compindex: Some(1),
                    screen_row: Some(row),
                    screen_col: Some(8),
                },
                RedrawEvent::Flush,
            ],
        };
        let effects = core.step(moved(1));
        let epoch = core.presented_frame().flush_index;
        assert_eq!(
            effects,
            [CoreEffect::QuerySplitBuffers {
                epoch,
                windows: vec![50]
            }]
        );
        assert_eq!(core.step(moved(2)), vec![]);
        assert_eq!(core.presented_frame().split_buffers[&20].name, "main.rs");
        assert_eq!(core.step(lookup(epoch, 50, "preview")), vec![]);
        assert_eq!(core.step(moved(3)), vec![]);
        assert_eq!(core.presented_frame().split_buffers.len(), 2);

        // A placement change, unlike a move, can change the label for the same handle.
        let tiled = CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::WinPos {
                    grid: 5,
                    win: 50,
                    start_row: 0,
                    start_col: 40,
                    width: 40,
                    height: 10,
                },
                RedrawEvent::Flush,
            ],
        };
        for change in [tiled, moved(4)] {
            let effects = core.step(change);
            let frame = core.presented_frame();
            let epoch = frame.flush_index;
            assert_eq!(frame.split_buffers.len(), 1);
            assert_eq!(frame.split_buffers[&20].name, "main.rs");
            assert_eq!(
                effects,
                [CoreEffect::QuerySplitBuffers {
                    epoch,
                    windows: vec![50]
                }]
            );
            core.step(lookup(epoch, 50, "preview"));
        }
        let close = CoreInput::RedrawBatch {
            events: vec![RedrawEvent::WinClose { grid: 5 }, RedrawEvent::Flush],
        };
        assert_eq!(core.step(close), vec![]);
        assert_eq!(core.presented_frame().split_buffers.len(), 1);
        assert_eq!(core.presented_frame().split_buffers[&20].name, "main.rs");
    }

    #[test]
    fn editor_relative_plugin_floats_keep_their_cells_without_anchor_decoration() {
        for (height, top_left) in [(3, "┌"), (1, "c")] {
            let mut core = active_core();
            core.step(CoreInput::RedrawBatch {
                events: vec![
                    RedrawEvent::GridResize {
                        grid: 5,
                        width: 20,
                        height,
                    },
                    RedrawEvent::WinFloatPos {
                        grid: 5,
                        win: 50,
                        anchor: "NW".into(),
                        anchor_grid: 1,
                        anchor_row: 4.0,
                        anchor_col: 8.0,
                        focusable: true,
                        zindex: 50,
                        compindex: Some(1),
                        screen_row: Some(4),
                        screen_col: Some(8),
                    },
                    RedrawEvent::GridLine {
                        grid: 5,
                        row: 0,
                        col_start: 0,
                        cells: vec![GridLineCell {
                            text: top_left.into(),
                            hl_id: Some(0),
                            repeat: 1,
                        }],
                        wrap: false,
                    },
                    RedrawEvent::Flush,
                ],
            });
            let frame = core.presented_frame();
            let scene =
                PresentationScene::build(frame, &mut PresentationMemory::new(), default_params());
            let float = &scene.floats[0];
            let m = scene.metrics;
            assert_eq!(float.role, FloatRole::PluginFloat);
            assert_eq!(
                float.rect,
                Rect::new(
                    scene.editor_rect.x + 8.0 * m.cell_width,
                    4.0 * m.line_height,
                    20.0 * m.cell_width,
                    row_px(height, m.line_height),
                )
            );
            assert_eq!(frame.grids[&5].cell(0, 0).unwrap().text, top_left);
            assert!(matches!(
                scene.hit_test_px(frame, float.rect.x + 1.0, float.rect.y + 1.0),
                Some(SceneHit::EditorCell(t)) if (t.grid, t.row, t.col) == (5, 0, 0)
            ));
        }
    }

    #[test]
    fn mouse_disabled_floats_pass_through_to_the_first_eligible_window() {
        let mut core = active_core();
        let float = |grid, win, focusable, zindex| RedrawEvent::WinFloatPos {
            grid,
            win,
            anchor: "NW".into(),
            anchor_grid: 1,
            anchor_row: 2.0,
            anchor_col: 3.0,
            focusable,
            zindex,
            compindex: None,
            screen_row: Some(2),
            screen_col: Some(3),
        };
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::GridResize {
                    grid: 2,
                    width: 40,
                    height: 20,
                },
                RedrawEvent::WinPos {
                    grid: 2,
                    win: 20,
                    start_row: 0,
                    start_col: 0,
                    width: 40,
                    height: 20,
                },
                RedrawEvent::GridResize {
                    grid: 3,
                    width: 12,
                    height: 4,
                },
                RedrawEvent::GridResize {
                    grid: 4,
                    width: 12,
                    height: 4,
                },
                RedrawEvent::Flush,
            ],
        });
        for (lower, upper, expected) in [
            (true, true, (4, 1, 1)),
            (true, false, (3, 1, 1)),
            (false, false, (2, 3, 4)),
        ] {
            core.step(CoreInput::RedrawBatch {
                events: vec![
                    float(3, 30, lower, 50),
                    float(4, 40, upper, 60),
                    RedrawEvent::Flush,
                ],
            });
            let frame = core.presented_frame();
            let scene =
                PresentationScene::build(frame, &mut PresentationMemory::new(), default_params());
            let x = scene.editor_rect.x + 4.5 * scene.metrics.cell_width;
            let y = 3.5 * scene.metrics.line_height;
            let Some(SceneHit::EditorCell(hit)) = scene.hit_test_px(frame, x, y) else {
                panic!("no target for {lower}/{upper}")
            };
            assert_eq!((hit.grid, hit.row, hit.col), expected);
            let raw = frame.hit_test(4, 3).unwrap();
            assert_eq!((raw.grid, raw.row, raw.col), expected);
            let effects = core.step(CoreInput::UserAction {
                action: UserAction::PointerClick {
                    button: "left".into(),
                    action: "press".into(),
                    modifier: String::new(),
                    screen_col: 4,
                    screen_row: 3,
                },
            });
            let [CoreEffect::SendMouse { grid, row, col, .. }] = effects.as_slice() else {
                panic!("expected one mouse event, got {effects:?}");
            };
            assert_eq!((*grid, *row, *col), expected);
        }
    }

    #[test]
    fn floats_restack_retarget_and_restore_without_inheriting_old_paint() {
        let mut core = active_core();
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::GridResize {
                    grid: 3,
                    width: 60,
                    height: 20,
                },
                RedrawEvent::WinPos {
                    grid: 3,
                    win: 30,
                    start_row: 1,
                    start_col: 2,
                    width: 60,
                    height: 20,
                },
                RedrawEvent::Flush,
            ],
        });
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::GridResize {
                    grid: 5,
                    width: 20,
                    height: 4,
                },
                RedrawEvent::WinFloatPos {
                    grid: 5,
                    win: 50,
                    anchor: "NW".into(),
                    anchor_grid: 3,
                    anchor_row: 4.0,
                    anchor_col: 2.0,
                    focusable: true,
                    zindex: 50,
                    compindex: Some(1),
                    screen_row: Some(6),
                    screen_col: Some(8),
                },
                RedrawEvent::Flush,
            ],
        });
        let build = |core: &SessionCore| {
            PresentationScene::build(
                core.presented_frame(),
                &mut PresentationMemory::new(),
                default_params(),
            )
        };
        let first = build(&core);
        let m = first.metrics;
        let x = first.editor_rect.x;
        let original = first.floats[0].rect;
        assert_eq!(original.x, x + 8.0 * m.cell_width);
        assert_eq!(original.y, 6.0 * m.line_height);
        assert!(first.floats[0].edge_emphasis > 0.0);
        core.step(CoreInput::FrameTick { delta_ms: 200 });
        let event = |grid, win, screen_col, compindex| RedrawEvent::WinFloatPos {
            grid,
            win,
            anchor: "NW".into(),
            anchor_grid: 3,
            anchor_row: 5.0,
            anchor_col: 4.0,
            focusable: true,
            zindex: 50,
            compindex: Some(compindex),
            screen_row: Some(6),
            screen_col: Some(screen_col),
        };
        let publish = |core: &mut SessionCore, mut events: Vec<RedrawEvent>| {
            events.push(RedrawEvent::Flush);
            core.step(CoreInput::RedrawBatch { events });
            core.step(CoreInput::FramePainted);
            build(core)
        };
        let first = publish(
            &mut core,
            vec![
                RedrawEvent::GridResize {
                    grid: 6,
                    width: 10,
                    height: 3,
                },
                event(5, 50, 8, 1),
                event(6, 1003, 10, 2),
            ],
        );
        assert_eq!(
            first.floats.iter().map(|f| f.grid).collect::<Vec<_>>(),
            [5, 6]
        );
        core.step(CoreInput::FrameTick { delta_ms: 200 });
        let stacked = publish(&mut core, vec![event(5, 50, 8, 3)]);
        assert_eq!(stacked.floats[1].rect, original);
        assert_eq!(stacked.floats[1].grid, 5);
        assert!(stacked.floats[1].edge_emphasis > 0.0);

        let start = publish(&mut core, vec![event(5, 50, 15, 3)]);
        assert_eq!(start.floats[1].rect, original);
        core.step(CoreInput::FrameTick { delta_ms: 72 });
        let mid = build(&core);
        let midway = mid.floats[1].rect;
        assert!(midway.x > original.x && midway.x < x + 15.0 * m.cell_width);
        assert_eq!(midway.width, original.width);
        assert_eq!(mid.floats[0].rect, stacked.floats[0].rect);
        assert!(
            matches!(mid.hit_test_px(core.presented_frame(), midway.x + 1.0, midway.y + 1.0),
            Some(SceneHit::EditorCell(t)) if (t.grid, t.row, t.col) == (5, 0, 0))
        );
        let redirect = publish(&mut core, vec![event(5, 50, 8, 3)]);
        assert!((redirect.floats[1].rect.x - midway.x).abs() < 0.001);
        let closed = publish(&mut core, vec![RedrawEvent::WinHide { grid: 5 }]);
        assert_eq!(closed.floats.len(), 1);
        assert!(!core.motion_active());
        let restored = publish(&mut core, vec![event(5, 50, 8, 3)]);
        assert_eq!(restored.floats[1].rect, original);
        assert_eq!(restored.floats[1].edge_emphasis, 0.0);

        let reused = publish(
            &mut core,
            vec![
                RedrawEvent::WinClose { grid: 5 },
                RedrawEvent::GridDestroy { grid: 5 },
                RedrawEvent::GridResize {
                    grid: 5,
                    width: 20,
                    height: 4,
                },
                event(5, 1004, 20, 3),
            ],
        );
        assert_eq!(reused.floats[1].win, 1004);
        assert_eq!(reused.floats[1].rect.x, x + 20.0 * m.cell_width);
        assert!(reused.floats[1].edge_emphasis > 0.0);
    }

    #[test]
    fn narrow_pager_wraps_manual_cells_without_changing_their_target() {
        let mut core = ui2_core(crate::state::Ui2Windows {
            pager: Some(3001),
            ..Default::default()
        });
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::OptionSet {
                    name: "ext_messages".into(),
                    value: OptionValue::Bool(true),
                },
                RedrawEvent::GridResize {
                    grid: 21,
                    width: 80,
                    height: 2,
                },
                RedrawEvent::WinFloatPos {
                    grid: 21,
                    win: 3001,
                    anchor: "SE".into(),
                    anchor_grid: 1,
                    anchor_row: 0.0,
                    anchor_col: 0.0,
                    focusable: true,
                    zindex: 197,
                    compindex: Some(1),
                    screen_row: Some(0),
                    screen_col: Some(40),
                },
                RedrawEvent::GridLine {
                    grid: 21,
                    row: 1,
                    col_start: 0,
                    cells: vec![
                        GridLineCell {
                            text: "x".into(),
                            hl_id: Some(0),
                            repeat: 78,
                        },
                        GridLineCell {
                            text: "Z".into(),
                            hl_id: Some(0),
                            repeat: 1,
                        },
                    ],
                    wrap: false,
                },
                RedrawEvent::GridCursorGoto {
                    grid: 21,
                    row: 1,
                    col: 78,
                },
                RedrawEvent::Flush,
            ],
        });
        let frame = core.presented_frame();
        let scene = PresentationScene::build(
            frame,
            &mut PresentationMemory::new(),
            SceneParams::baseline(560.0, 110.0, CellMetrics::default()),
        );
        let pager = &scene.floats[0];
        assert_eq!(
            pager.scroll_col_start, 0,
            "manual text should wrap, not pan horizontally"
        );
        let cursor = scene.cursor_rect.unwrap();
        assert!(
            pager
                .content_rect(scene.command_area.cmdheight, scene.metrics)
                .contains(cursor.x + 1.0, cursor.y + 1.0)
        );
        let Some(SceneHit::EditorCell(hit)) =
            scene.hit_test_px(frame, cursor.x + 1.0, cursor.y + 1.0)
        else {
            panic!("expected a pager cell under its caret");
        };
        assert_eq!(
            (hit.grid, hit.row, hit.col, hit.cell_text.as_str()),
            (21, 1, 78, "Z")
        );
    }

    #[test]
    fn opening_pager_tracks_ticks_across_flushes_without_moving_the_hit_target_off_its_cells() {
        let mut core = ui2_core(crate::state::Ui2Windows {
            pager: Some(3001),
            ..Default::default()
        });
        let redraw = |events| CoreInput::RedrawBatch { events };
        core.step(redraw(vec![
            RedrawEvent::OptionSet {
                name: "ext_messages".into(),
                value: OptionValue::Bool(true),
            },
            RedrawEvent::Flush,
        ]));
        core.step(CoreInput::FramePainted);
        core.step(redraw(vec![
            RedrawEvent::GridResize {
                grid: 21,
                width: 40,
                height: 10,
            },
            RedrawEvent::WinFloatPos {
                grid: 21,
                win: 3001,
                anchor: "SE".into(),
                anchor_grid: 1,
                anchor_row: 0.0,
                anchor_col: 0.0,
                focusable: true,
                zindex: 197,
                compindex: Some(1),
                screen_row: Some(0),
                screen_col: Some(40),
            },
            RedrawEvent::Flush,
        ]));
        let build = |core: &SessionCore| {
            PresentationScene::build(
                core.presented_frame(),
                &mut PresentationMemory::new(),
                default_params(),
            )
        };
        let first = build(&core);
        assert!(core.motion_active());
        core.step(CoreInput::FrameTick { delta_ms: 60 });
        let mid = build(&core);
        let r = mid.floats[0].content_rect(0, mid.metrics);
        let hit = mid.hit_test_px(core.presented_frame(), r.x + 1.0, r.y + 1.0);
        assert!(matches!(hit, Some(SceneHit::EditorCell(t)) if (t.grid,t.row,t.col)==(21,0,0)));
        core.step(redraw(vec![RedrawEvent::Flush]));
        assert_eq!(build(&core).floats[0].rect, mid.floats[0].rect);
        core.step(CoreInput::FrameTick { delta_ms: 200 });
        let last = build(&core);
        assert_eq!(first.floats[0].rect.width, last.floats[0].rect.width);
        assert_eq!(first.floats[0].rect, mid.floats[0].rect);
        assert_eq!(mid.floats[0].rect, last.floats[0].rect);
        assert!(first.floats[0].edge_emphasis > mid.floats[0].edge_emphasis);
        assert_eq!(last.floats[0].edge_emphasis, 0.0);
        core.step(redraw(vec![
            RedrawEvent::GridCursorGoto {
                grid: 21,
                row: 2,
                col: 5,
            },
            RedrawEvent::Flush,
        ]));
        core.step(CoreInput::ScrolledFramePainted {
            origins: vec![CursorPosition {
                grid: 21,
                row: 2,
                col: 5,
            }],
        });
        core.step(redraw(vec![
            RedrawEvent::GridCursorGoto {
                grid: 1,
                row: 0,
                col: 0,
            },
            RedrawEvent::Flush,
        ]));
        let peek = PresentationScene::build(
            core.presented_frame(),
            &mut PresentationMemory::new(),
            SceneParams::baseline(560.0, 110.0, CellMetrics::default()),
        );
        assert_eq!(
            (
                peek.floats[0].scroll_row_start,
                peek.floats[0].scroll_col_start
            ),
            (2, 5)
        );
        assert!(peek.floats[0].edge_emphasis > 0.0);
    }

    #[test]
    fn feedback_expires_on_ticks_and_distinguishes_typing_from_insert_redraws() {
        let mut core = active_core();
        let redraw = |events| CoreInput::RedrawBatch { events };
        let cursor = |col| RedrawEvent::GridCursorGoto {
            grid: 3,
            row: 1,
            col,
        };
        let change = |col, text: &str| RedrawEvent::GridLine {
            grid: 3,
            row: 1,
            col_start: col,
            wrap: false,
            cells: vec![GridLineCell {
                text: text.into(),
                hl_id: Some(0),
                repeat: 1,
            }],
        };
        core.step(redraw(vec![
            RedrawEvent::GridResize {
                grid: 3,
                width: 20,
                height: 5,
            },
            RedrawEvent::WinPos {
                grid: 3,
                win: 31,
                start_row: 0,
                start_col: 0,
                width: 20,
                height: 5,
            },
            cursor(0),
            RedrawEvent::Flush,
        ]));
        core.step(redraw(vec![
            cursor(10),
            change(0, "a"),
            RedrawEvent::Bell,
            RedrawEvent::Flush,
        ]));
        let build = |core: &SessionCore| {
            PresentationScene::build(
                core.presented_frame(),
                &mut PresentationMemory::new(),
                default_params(),
            )
        };
        let start = build(&core);
        assert!(start.feedback.bell_ripple);
        assert_eq!(core.presented_frame().feedback.cells.len(), 1);
        assert_eq!(start.cursor_rect.unwrap().x, start.editor_rect.x);
        core.step(CoreInput::UserAction {
            action: UserAction::ImePreedit { text: "に".into() },
        });
        assert_eq!(
            build(&core).cursor_rect.unwrap().x,
            start.editor_rect.x + 10.0 * start.metrics.cell_width
        );
        core.step(CoreInput::UserAction {
            action: UserAction::ImeCancel,
        });
        core.step(CoreInput::FrameTick { delta_ms: 85 });
        assert_eq!(
            build(&core).cursor_rect.unwrap().x,
            start.editor_rect.x + 10.0 * start.metrics.cell_width
        );
        core.step(CoreInput::FrameTick { delta_ms: 95 });
        assert!(!core.motion_active());
        assert!(!build(&core).feedback.bell_ripple);
        core.step(CoreInput::FramePainted);

        core.step(redraw(vec![
            RedrawEvent::ModeChange {
                mode: "insert".into(),
                mode_idx: 0,
            },
            change(10, "x"),
            change(15, "y"),
            cursor(11),
            RedrawEvent::Flush,
        ]));
        core.step(CoreInput::FrameTick { delta_ms: 100 });
        core.step(redraw(vec![
            change(11, "z"),
            cursor(12),
            RedrawEvent::Flush,
        ]));
        let cells = &core.presented_frame().feedback.cells;
        assert_eq!(
            cells
                .iter()
                .map(|p| (p.origin.col, p.age_ms))
                .collect::<Vec<_>>(),
            [(10, 100), (11, 0)]
        );
        core.step(CoreInput::FrameTick { delta_ms: 100 });
        assert_eq!(core.presented_frame().feedback.cells.len(), 1);
        // A single publication can carry a whole word in arbitrary redraw order.
        core.step(redraw(vec![
            change(15, "Z"),
            change(14, ""),
            change(13, "界"),
            change(12, "A"),
            cursor(16),
            RedrawEvent::Flush,
        ]));
        core.step(redraw(vec![
            change(16, "!"),
            cursor(17),
            RedrawEvent::Flush,
        ]));
        core.step(CoreInput::FrameTick { delta_ms: 100 });
        let cells = &core.presented_frame().feedback.cells;
        let ghost = |col| {
            cells
                .iter()
                .find(|p| p.origin.col == col)
                .unwrap()
                .remaining(crate::presentation::feedback::Pulse::TYPING_MS)
        };
        assert!(ghost(12) < ghost(13));
        assert_eq!(ghost(13), ghost(14));
        assert!(ghost(14) < ghost(15));
        assert!(ghost(15) <= ghost(16));
        core.step(CoreInput::FrameTick { delta_ms: 80 });
        assert!(!core.motion_active());
        core.step(CoreInput::FramePainted);
        core.step(CoreInput::EnvironmentChange {
            scale_factor_milli: 1000,
            focused: true,
            reduce_motion: true,
        });
        core.step(redraw(vec![
            RedrawEvent::VisualBell,
            RedrawEvent::BusyStart,
            RedrawEvent::Flush,
        ]));
        assert_eq!(
            build(&core).feedback.busy_indicator,
            BusyIndicator::StaticBar
        );
        assert!(!core.motion_active());
        core.step(CoreInput::Tuning {
            value: Tuning {
                motion_mode: MotionMode::Full,
                ..Tuning::default()
            },
        });
        core.step(CoreInput::FrameTick { delta_ms: 50 });
        assert_eq!(core.presented_frame().feedback.sweep_ms, 50);
        assert_eq!(build(&core).feedback.busy_indicator, BusyIndicator::Shimmer);
        core.step(CoreInput::FramePainted);
        core.step(redraw(vec![
            RedrawEvent::Flush;
            LOAD_SHED_BACKLOG_THRESHOLD + 1
        ]));
        assert!(build(&core).feedback.effects_shed);
        assert_eq!(
            build(&core).feedback.busy_indicator,
            BusyIndicator::StaticBar
        );
        assert!(!core.motion_active());
    }

    #[test]
    fn reduced_motion_and_redraw_load_shed_decorative_effects_without_losing_input_or_ime() {
        let mut core = active_core();
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::GridResize {
                    grid: 2,
                    width: 40,
                    height: 10,
                },
                RedrawEvent::WinPos {
                    grid: 2,
                    win: 1000,
                    start_row: 0,
                    start_col: 0,
                    width: 40,
                    height: 10,
                },
                RedrawEvent::ModeChange {
                    mode: "insert".into(),
                    mode_idx: 0,
                },
                RedrawEvent::GridCursorGoto {
                    grid: 2,
                    row: 0,
                    col: 0,
                },
                RedrawEvent::Flush,
            ],
        });
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::BusyStart,
                RedrawEvent::Bell,
                RedrawEvent::GridCursorGoto {
                    grid: 2,
                    row: 0,
                    col: 1,
                },
                RedrawEvent::GridLine {
                    grid: 2,
                    row: 0,
                    col_start: 0,
                    cells: vec![GridLineCell {
                        text: "a".into(),
                        hl_id: Some(0),
                        repeat: 1,
                    }],
                    wrap: false,
                },
                RedrawEvent::Flush,
            ],
        });

        let mut memory = PresentationMemory::new();
        let frame = core.presented_frame();
        assert_eq!(
            frame.feedback.cells.len(),
            1,
            "a real typing ghost is pending"
        );
        for (motion_mode, os_reduce_motion, interactive, decorative) in [
            (MotionMode::Auto, false, true, true),
            (MotionMode::Auto, true, true, false),
            (MotionMode::Full, true, true, true),
            (MotionMode::Reduced, false, true, false),
            (MotionMode::None, false, false, false),
        ] {
            let mut params = default_params().with_tuning(Tuning {
                motion_mode,
                ..Tuning::default()
            });
            params.os_reduce_motion = os_reduce_motion;
            let feedback = PresentationScene::build(frame, &mut memory, params).feedback;
            assert_eq!(feedback.interactive_motion, interactive, "{motion_mode:?}");
            assert_eq!(feedback.decorative_motion, decorative, "{motion_mode:?}");
            assert_eq!(
                feedback.busy_indicator,
                if decorative {
                    BusyIndicator::Shimmer
                } else {
                    BusyIndicator::StaticBar
                },
                "{motion_mode:?}"
            );
            assert_eq!(feedback.bell_ripple, decorative, "{motion_mode:?}");
            assert_eq!(feedback.typing_ghost, decorative, "{motion_mode:?}");
            assert!(feedback.elevation, "static shadows need no animation");
        }

        // A host backlog can also shed effects on a frame that contains them.
        let mut overloaded = default_params();
        overloaded.tuning = Some(Tuning {
            motion_mode: MotionMode::Full,
            ..Tuning::default()
        });
        overloaded.pending_redraw_backlog = LOAD_SHED_BACKLOG_THRESHOLD;
        let shed_scene = PresentationScene::build(core.presented_frame(), &mut memory, overloaded);
        assert!(shed_scene.feedback.effects_shed);
        assert_eq!(shed_scene.feedback.busy_indicator, BusyIndicator::StaticBar);
        assert!(shed_scene.feedback.interactive_motion);
        assert!(!shed_scene.feedback.cursor_trail);
        assert!(!shed_scene.feedback.bell_ripple);
        assert!(!shed_scene.feedback.typing_ghost);
        assert!(!shed_scene.feedback.elevation);
        let mut flat = Tuning::default();
        flat.effects.elevation = false;
        assert!(
            !PresentationScene::build(
                core.presented_frame(),
                &mut memory,
                default_params().with_tuning(flat)
            )
            .feedback
            .elevation
        );
        assert_eq!(shed_scene.feedback.change_glow_cells, Vec::new());

        // IME commit inserts once; cancel inserts nothing; focus loss clears preedit.
        core.step(CoreInput::UserAction {
            action: UserAction::ImePreedit {
                text: "nihon".into(),
            },
        });
        assert_eq!(core.presented_frame().ime.preedit.as_deref(), Some("nihon"));
        let cancel_eff = core.step(CoreInput::UserAction {
            action: UserAction::ImeCancel,
        });
        assert_eq!(cancel_eff, Vec::new());
        assert!(core.presented_frame().ime.preedit.is_none());

        let commit_eff = core.step(CoreInput::UserAction {
            action: UserAction::ImeCommit {
                text: "日本<tag>".into(),
            },
        });
        assert_eq!(
            commit_eff,
            vec![CoreEffect::SendInput {
                keys: "日本<lt>tag>".into(),
            }]
        );
    }
}
