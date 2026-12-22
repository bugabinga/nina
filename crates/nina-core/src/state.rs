//! Deterministic session lifecycle, workspace presentation, hit testing,
//! and non-blocking metadata correlation.
//!
//! [`SessionCore`] is the single logical state machine shared by live sessions and offline
//! replay. It performs no I/O, never reads a wall clock, and never accesses OS resources:
//! every external observation enters via [`CoreInput`], and every requested side effect
//! leaves as a [`CoreEffect`].

use crate::presentation::feedback::FeedbackClock;
use crate::presentation::scroll::ScrollMotion;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use smol_str::SmolStr;

use crate::config::LaunchMode;
use crate::presentation::sidebar::SidebarTarget;
use crate::protocol::{
    BufferEntry, CursorStyle, HlAttr, ModeCursorInfo, NvimVersion, OptionValue, PopupmenuItem,
    RedrawEvent, RefusalReason, TabEntry, Ui2ProbeStatus, UiAttachOptions,
};

/// Cause of an unexpected session disconnect.
///
/// Distinguishes an observed child exit from transport loss without process status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum DisconnectCause {
    /// Owned Nvim child exited unexpectedly with known process status.
    ChildExited {
        /// Executable launched for this owned session.
        executable: String,
        /// Process exit code if terminated normally.
        exit_code: Option<i32>,
        /// Terminating signal number if killed by signal (Unix).
        signal: Option<i32>,
    },
    /// Owned transport dropped without observing a child exit status.
    ChildStatusUnknown {
        /// Executable launched for this owned session.
        executable: String,
        /// Transport error or EOF detail.
        detail: String,
    },
    /// Attached server transport dropped; server state is unknown.
    ServerStateUnknown {
        /// Server endpoint that was connected.
        endpoint: String,
        /// Transport error or EOF detail.
        detail: String,
    },
}

/// Explicit retry action offered after an unexpected disconnect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum RetryOffer {
    /// Retry connecting to the configured server endpoint.
    RetryServer {
        /// Configured server endpoint.
        endpoint: String,
    },
    /// Start a brand-new owned Nvim process (never replaying pending edits).
    NewOwnedLaunch {
        /// Configured executable, or `None` for `PATH` lookup.
        executable: Option<String>,
        /// Extra arguments passed to the new owned Nvim process.
        args: Vec<String>,
    },
}

/// What the transport can establish about an interrupted send.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DispatchOutcome {
    /// No bytes from the interrupted batch entered the stream.
    NotSent,
    /// The batch or its prefix may have had effects. Do not send it again.
    PossiblyApplied,
}

/// Dispatch evidence, separate from the reason Nina lost the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct InterruptedDispatch {
    /// Outcome of the failed batch, if a send itself failed.
    pub outcome: Option<DispatchOutcome>,
    /// Nina previously sent an editor action without proof that Nvim applied it.
    pub earlier_action_unconfirmed: bool,
}

/// Disconnect metadata attached to a visibly disconnected, non-editable retained frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisconnectInfo {
    /// Human-readable session identifier (executable or server endpoint).
    pub session_id: String,
    /// What was observed when the connection closed.
    pub cause: DisconnectCause,
    /// Dispatch evidence if captured. Older captures did not record this information.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch: Option<InterruptedDispatch>,
    /// Explicit recovery action offered to the user.
    pub retry: RetryOffer,
    /// Number of input events dropped after disconnection began.
    pub dropped_inputs: u64,
    /// Progress of the offered recovery.
    #[serde(default)]
    pub retry_status: RetryStatus,
}

/// Progress of the explicit recovery offered after an unexpected disconnect.
///
/// The original disconnect stays identified while a retry runs and after it fails.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum RetryStatus {
    /// Recovery is offered and has not been attempted.
    #[default]
    Offered,
    /// The user requested recovery; the replacement session is starting.
    Pending,
    /// The last recovery attempt failed; recovery is offered again.
    Failed {
        /// Why the replacement session did not become editable.
        detail: String,
    },
}

impl std::fmt::Display for DisconnectCause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ChildExited {
                exit_code, signal, ..
            } => write!(f, "child exited (code {exit_code:?}, signal {signal:?})"),
            Self::ChildStatusUnknown { detail, .. } => {
                write!(f, "connection lost (child status unknown): {detail}")
            }
            Self::ServerStateUnknown { detail, .. } => {
                write!(f, "server state unknown: {detail}")
            }
        }
    }
}

/// High-level lifecycle state of a Nina session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state")]
pub enum SessionLifecycle {
    /// Waiting for transport startup / initial `nvim_ui_attach`.
    Starting,
    /// Owned Nvim UI is attached while startup and eligibility verification complete.
    ///
    /// Startup prompts remain visible and answerable in this state.
    StartupPrompting,
    /// Session verified eligible (`Nvim >= 0.13` with `ui2` active); editing active.
    Active,
    /// Owned session requested `:qall` and is waiting for Nvim to accept or refuse (e.g. E37).
    QuitPending,
    /// Attached view detached cleanly; server was left untouched.
    Detached,
    /// Owned session exited cleanly after an accepted quit request.
    ExitedCleanly,
    /// Session was refused due to ineligibility or launch/connection failure.
    Refused {
        /// Specific refusal reason.
        reason: RefusalReason,
    },
    /// Transport dropped unexpectedly; retained frame is visibly disconnected and read-only.
    Disconnected {
        /// Structured disconnect diagnostic and retry offer.
        info: DisconnectInfo,
    },
}

impl SessionLifecycle {
    /// Returns `true` when user editing/prompt input may be forwarded to Nvim.
    pub fn accepts_input(&self) -> bool {
        matches!(
            self,
            Self::StartupPrompting | Self::Active | Self::QuitPending
        )
    }

    /// Returns a compact discriminant tag suitable for replay expectations.
    pub fn kind(&self) -> SessionLifecycleKind {
        match self {
            Self::Starting => SessionLifecycleKind::Starting,
            Self::StartupPrompting => SessionLifecycleKind::StartupPrompting,
            Self::Active => SessionLifecycleKind::Active,
            Self::QuitPending => SessionLifecycleKind::QuitPending,
            Self::Detached => SessionLifecycleKind::Detached,
            Self::ExitedCleanly => SessionLifecycleKind::ExitedCleanly,
            Self::Refused { .. } => SessionLifecycleKind::Refused,
            Self::Disconnected { .. } => SessionLifecycleKind::Disconnected,
        }
    }
}

/// Discriminant tag for [`SessionLifecycle`] used in expectations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionLifecycleKind {
    /// [`SessionLifecycle::Starting`]
    Starting,
    /// [`SessionLifecycle::StartupPrompting`]
    StartupPrompting,
    /// [`SessionLifecycle::Active`]
    Active,
    /// [`SessionLifecycle::QuitPending`]
    QuitPending,
    /// [`SessionLifecycle::Detached`]
    Detached,
    /// [`SessionLifecycle::ExitedCleanly`]
    ExitedCleanly,
    /// [`SessionLifecycle::Refused`]
    Refused,
    /// [`SessionLifecycle::Disconnected`]
    Disconnected,
}

/// Single cell stored in a Neovim UI grid.
///
/// Uses [`SmolStr`] so ASCII, CJK wide glyphs, combining marks, and emoji up to 23 UTF-8 bytes
/// live inline with zero heap allocation and `O(1)` cloning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridCell {
    /// UTF-8 cell text (`""` for wide-character continuation cells).
    pub text: SmolStr,
    /// Highlight attribute ID.
    pub hl_id: u64,
}

impl Default for GridCell {
    fn default() -> Self {
        Self {
            text: SmolStr::new_static(" "),
            hl_id: 0,
        }
    }
}

/// Cache-friendly flat two-dimensional cell grid managed by linegrid events.
///
/// Cells are stored contiguously in row-major order (`cells[row * width + col]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grid {
    /// Width in cells.
    pub width: u32,
    /// Height in cells.
    pub height: u32,
    /// Flat row-major cells (`len == width * height`).
    pub cells: Vec<GridCell>,
}

impl Grid {
    /// Creates a new grid filled with space cells in a single contiguous allocation.
    pub fn new(width: u32, height: u32) -> Self {
        let len = (width as usize).saturating_mul(height as usize);
        Self {
            width,
            height,
            cells: vec![GridCell::default(); len],
        }
    }

    /// Resizes the grid, preserving existing cells within the overlapping rectangle.
    pub fn resize(&mut self, width: u32, height: u32) {
        if self.width == width && self.height == height {
            return;
        }
        let old_w = self.width as usize;
        let old_h = self.height as usize;
        let new_w = width as usize;
        let new_h = height as usize;
        let mut next = vec![GridCell::default(); new_w.saturating_mul(new_h)];
        let copy_h = old_h.min(new_h);
        let copy_w = old_w.min(new_w);
        for y in 0..copy_h {
            let src_start = y * old_w;
            let dst_start = y * new_w;
            next[dst_start..dst_start + copy_w]
                .clone_from_slice(&self.cells[src_start..src_start + copy_w]);
        }
        self.width = width;
        self.height = height;
        self.cells = next;
    }

    /// Clears every cell to a space with default highlight ID `0` without reallocating.
    pub fn clear(&mut self) {
        self.cells.fill(GridCell::default());
    }

    /// Scrolls `[top, bot) x [left, right)` vertically by `rows` (positive moves content up).
    pub fn scroll(&mut self, top: u32, bot: u32, left: u32, right: u32, delta_rows: i32) {
        let w = self.width as usize;
        let top = (top as usize).min(self.height as usize);
        let bot = (bot as usize).min(self.height as usize);
        let left = (left as usize).min(w);
        let right = (right as usize).min(w);
        if top >= bot || left >= right || delta_rows == 0 || w == 0 {
            return;
        }
        let span = right - left;
        let shift = delta_rows.unsigned_abs() as usize;
        if delta_rows > 0 {
            for dst in top..bot {
                let src = dst + shift;
                let dst_off = dst * w + left;
                if src < bot {
                    let src_off = src * w + left;
                    for c in 0..span {
                        self.cells[dst_off + c] = self.cells[src_off + c].clone();
                    }
                } else {
                    self.cells[dst_off..dst_off + span].fill(GridCell::default());
                }
            }
        } else {
            for dst in (top..bot).rev() {
                let dst_off = dst * w + left;
                if dst >= top + shift {
                    let src_off = (dst - shift) * w + left;
                    for c in 0..span {
                        self.cells[dst_off + c] = self.cells[src_off + c].clone();
                    }
                } else {
                    self.cells[dst_off..dst_off + span].fill(GridCell::default());
                }
            }
        }
    }

    /// Returns a contiguous slice of cells for `row`, if in bounds.
    pub fn row_slice(&self, row: u32) -> Option<&[GridCell]> {
        if row >= self.height {
            return None;
        }
        let w = self.width as usize;
        let start = (row as usize).checked_mul(w)?;
        self.cells.get(start..start + w)
    }

    // Avoid copying a whole shared grid when Nvim repeats a line verbatim.
    // Zip against the destination first so even an oversized repeat stops at the edge.
    fn matches_line(&self, row: u32, start: u32, runs: &[crate::protocol::GridLineCell]) -> bool {
        let Some(dest) = self
            .row_slice(row)
            .and_then(|line| line.get(start as usize..))
        else {
            return true;
        };
        let mut hl = 0;
        let incoming = runs.iter().flat_map(|run| {
            hl = run.hl_id.unwrap_or(hl);
            std::iter::repeat_n((hl, run.text.as_str()), run.repeat as usize)
        });
        dest.iter()
            .zip(incoming)
            .all(|(cell, (id, text))| cell.hl_id == id && cell.text == text)
    }

    /// Returns a mutable contiguous slice of cells for `row`, if in bounds.
    pub fn row_slice_mut(&mut self, row: u32) -> Option<&mut [GridCell]> {
        if row >= self.height {
            return None;
        }
        let w = self.width as usize;
        let start = (row as usize).checked_mul(w)?;
        self.cells.get_mut(start..start + w)
    }

    /// Iterates over every row slice from `0..height` with zero allocations.
    pub fn rows_iter(&self) -> impl Iterator<Item = &[GridCell]> {
        let w = self.width as usize;
        let count = if w == 0 { 0 } else { self.height as usize };
        (0..count).filter_map(move |r| {
            let start = r * w;
            self.cells.get(start..start + w)
        })
    }

    /// Copies dimensions and cells from `other`, reusing `self.cells` capacity when sufficient.
    pub fn copy_from(&mut self, other: &Self) {
        self.width = other.width;
        self.height = other.height;
        self.cells.clear();
        self.cells.extend_from_slice(&other.cells);
    }

    /// Returns the cell at `(row, col)` if in bounds.
    pub fn cell(&self, row: u32, col: u32) -> Option<&GridCell> {
        if row >= self.height || col >= self.width {
            return None;
        }
        let idx = (row as usize)
            .checked_mul(self.width as usize)?
            .checked_add(col as usize)?;
        self.cells.get(idx)
    }
}

/// Screen placement for a visible multigrid window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridPlacement {
    /// Grid handle.
    pub grid: u64,
    /// Neovim window handle.
    pub win: i64,
    /// Zero-based screen row on the composite canvas.
    pub screen_row: u32,
    /// Zero-based screen column on the composite canvas.
    pub screen_col: u32,
    /// Width in cells.
    pub width: u32,
    /// Height in cells.
    pub height: u32,
    /// Whether this placement is a floating window.
    pub floating: bool,
    /// Layering z-index (`0` for tiled windows).
    pub zindex: u32,
    /// Composition tie-breaker index.
    pub compindex: u32,
    /// Whether this window can receive pointer focus.
    pub focusable: bool,
    /// Float anchor corner (`"NW"`, `"NE"`, `"SW"`, `"SE"`) when floating.
    #[serde(default)]
    pub anchor: Option<String>,
    /// Float anchor grid handle when floating.
    #[serde(default)]
    pub anchor_grid: Option<u64>,
    /// Float anchor row (integer cell) when floating.
    #[serde(default)]
    pub anchor_row: Option<u32>,
    /// Float anchor column (integer cell) when floating.
    #[serde(default)]
    pub anchor_col: Option<u32>,
}

impl GridPlacement {
    fn tile(
        grid: u64,
        win: i64,
        screen_row: u32,
        screen_col: u32,
        width: u32,
        height: u32,
    ) -> Self {
        Self {
            grid,
            win,
            screen_row,
            screen_col,
            width,
            height,
            floating: false,
            zindex: 0,
            compindex: 0,
            focusable: true,
            anchor: None,
            anchor_grid: None,
            anchor_row: None,
            anchor_col: None,
        }
    }
}

/// Active cursor coordinates in grid space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CursorPosition {
    /// Grid containing the cursor.
    pub grid: u64,
    /// Zero-based row.
    pub row: u32,
    /// Zero-based column.
    pub col: u32,
}

/// Result of hit-testing a screen cell coordinate against a [`PresentedFrame`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HitTarget {
    /// Resolved grid handle (`1` for default grid, or window/float grid handle).
    pub grid: u64,
    /// Neovim window handle when known (`None` on default grid `1`).
    pub win: Option<i64>,
    /// Zero-based grid-local row.
    pub row: u32,
    /// Zero-based grid-local column.
    pub col: u32,
    /// Cell text at `(row, col)` (`""` when hitting the right half of a wide glyph).
    pub cell_text: String,
    /// `true` when `(row, col)` is the continuation cell of a double-width glyph.
    pub is_wide_continuation: bool,
    /// Flush index of the frame against which hit-testing ran.
    pub flush_index: usize,
}

/// External tabline snapshot received via `tabline_update`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TablineState {
    /// Monotonically incremented each time `tabline_update` arrives.
    pub epoch: u64,
    /// Current tabpage handle.
    pub current_tab: i64,
    /// Ordered tabs.
    pub tabs: Vec<TabEntry>,
    /// Current buffer handle.
    pub current_buffer: i64,
    /// Listed buffers.
    pub buffers: Vec<BufferEntry>,
}

impl TablineState {
    fn visible_tabs(&self, options: &BTreeMap<String, OptionValue>) -> &[TabEntry] {
        match options.get("showtabline") {
            Some(OptionValue::Int(0)) => &[],
            // Nvim's tabline_height() treats every integer except 0 and 1 as always on.
            Some(OptionValue::Int(value)) if *value != 1 => &self.tabs,
            _ if self.tabs.len() < 2 => &[],
            _ => &self.tabs,
        }
    }

    fn lists(&self, target: SidebarTarget, options: &BTreeMap<String, OptionValue>) -> bool {
        match target {
            SidebarTarget::Tab(tab) => self.visible_tabs(options).iter().any(|t| t.tab == tab),
            SidebarTarget::Buffer(buffer) => self.buffers.iter().any(|b| b.buffer == buffer),
        }
    }
}

/// Optional metadata fetched asynchronously for a listed buffer without blocking input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BufferMetadata {
    /// Whether the buffer has unsaved modifications (`'modified'`).
    pub modified: bool,
    /// Full buffer name reported by `nvim_buf_get_name`.
    pub full_name: String,
}

/// Active external completion popupmenu snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PopupmenuState {
    /// Identity of the `popupmenu_show` that supplied these item indices.
    #[serde(default)]
    pub generation: u64,
    /// Items in the menu.
    pub items: Vec<PopupmenuItem>,
    /// Selected index (`-1` when none).
    pub selected: i64,
    /// Anchor row.
    pub row: i64,
    /// Anchor column.
    pub col: i64,
    /// Anchor grid (`-1` for external cmdline).
    pub grid: i64,
}

/// Presentation environment inputs supplied explicitly for deterministic replay.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnvironmentState {
    /// Explicit high-contrast palette preference.
    #[serde(default)]
    pub high_contrast: bool,
    /// Session-local presentation overrides from the development inspector.
    #[serde(default)]
    pub tuning: crate::presentation::scene::Tuning,
    /// Layout inputs the host last measured.
    #[serde(default)]
    pub layout: crate::presentation::scene::LayoutParams,
    /// Display scale factor in thousandths (e.g., `1000` = 1.0x, `2000` = 2.0x).
    pub scale_factor_milli: u32,
    /// Whether the native window currently has focus.
    pub focused: bool,
    /// Whether the host requested reduced motion.
    pub reduce_motion: bool,
    /// Viewport width in cells.
    pub columns: u16,
    /// Viewport height in cells.
    pub lines: u16,
}

/// Semantic labels from Nvim metadata, independent of tiled or floating placement.
/// LSP labels rely on the builtin preview's private, reciprocal window and buffer variables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WindowKind {
    /// Terminal emulator buffer.
    Terminal,
    /// Nvim help buffer.
    Help,
    /// Global quickfix list.
    Quickfix,
    /// Window-local location list.
    LocationList,
    /// Preview window.
    Preview,
    /// Command history window (`q:`), distinct from the ui2 command surface.
    CommandHistory,
    /// Builtin LSP floating preview without a recognized focus identifier.
    LspPreview,
    /// Builtin hover documentation.
    LspHover,
    /// Builtin signature help.
    LspSignature,
    /// A builtin diagnostic float linked to an explicit cursor inspection.
    DiagnosticInspection,
}

impl WindowKind {
    /// Human-readable name for inspection and assistive technology.
    pub fn label(self) -> &'static str {
        match self {
            Self::Terminal => "Terminal",
            Self::Help => "Help",
            Self::Quickfix => "Quickfix",
            Self::LocationList => "Location list",
            Self::Preview => "Preview",
            Self::CommandHistory => "Command history",
            Self::LspPreview => "LSP preview",
            Self::LspHover => "LSP hover",
            Self::LspSignature => "LSP signature help",
            Self::DiagnosticInspection => "Diagnostic details",
        }
    }
}

/// Verified source of a builtin cursor-relative inspection, sampled by the window metadata RPC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct InspectionAnchor {
    /// Nvim source window handle, distinct from other views of the same buffer.
    pub window: i64,
    /// Buffer observed in the source window.
    pub buffer: i64,
    /// Zero-based row within the source grid.
    pub row: u32,
    /// Zero-based column within the source grid.
    pub col: u32,
    /// Buffer topline when the anchor and text extent were checked.
    pub topline: u64,
    /// Rendered text rows from that topline, including wraps and virtual lines.
    pub text_rows: u32,
    /// Source window height at the time of the observation.
    pub height: u32,
    /// Displayed filler before the first buffer row; lending it also requires blank cells.
    #[serde(default)]
    pub leading_fill: u32,
    /// Original configured anchor column when a signature keeps it across argument changes.
    #[serde(default)]
    pub fixed_col: Option<u32>,
}

/// Buffer identity and name observed by reading a workspace window directly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SplitBuffer {
    /// Nvim buffer handle displayed by the window.
    pub buffer: i64,
    /// Additional semantic label when supported by window metadata.
    #[serde(default)]
    pub kind: Option<WindowKind>,
    /// Independently observed source, absent for unverified and diagnostic surfaces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inspection: Option<InspectionAnchor>,
    /// Accessible name, empty if the buffer is unnamed.
    pub name: String,
}

/// Viewport line range reported by `win_viewport`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewportState {
    /// Neovim window handle.
    pub win: i64,
    /// First visible buffer line (0-based).
    pub topline: u64,
    /// Line past last visible buffer line.
    pub botline: u64,
    /// Current cursor line.
    pub curline: u64,
    /// Current cursor column.
    pub curcol: u64,
    /// Total buffer line count when supplied.
    pub line_count: Option<u64>,
    /// Approximate displayed-line scroll delta when supplied.
    pub scroll_delta: Option<i64>,
}

impl ViewportState {
    // Nvim measures scroll_delta from the previous numeric topline. An edit above
    // the viewport can renumber every line without moving any displayed row.
    fn pointer_delta(self, previous: Option<&Self>) -> Option<i64> {
        let delta = self.scroll_delta.unwrap_or_default();
        let Some(old) = previous else { return Some(0) };
        let Some((before, after)) = old.line_count.zip(self.line_count) else {
            return Some(delta);
        };
        if before == after || delta == 0 {
            return Some(delta);
        }
        // Only a uniform renumbering supports keeping the same row. Mixed edits
        // and scrolling have no reliable translation until the next paint.
        let shift = i128::from(after) - i128::from(before);
        let shifted = |a: u64, b: u64| i128::from(b) - i128::from(a) == shift;
        (shifted(old.topline, self.topline)
            && shifted(old.botline, self.botline)
            && shifted(old.curline, self.curline))
        .then_some(0)
    }
}

/// Non-viewport cell margins reported by `win_viewport_margins` (e.g., winbar).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewportMargins {
    /// Top margin rows.
    pub top: u32,
    /// Bottom margin rows.
    pub bottom: u32,
    /// Left margin columns.
    pub left: u32,
    /// Right margin columns.
    pub right: u32,
}

/// One frozen non-space text span in a historical tab preview snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotSpan {
    /// Zero-based row within the window.
    pub row: u32,
    /// Zero-based starting column.
    pub col: u32,
    /// Span length in cells.
    pub len: u32,
    /// Resolved 24-bit foreground RGB frozen at capture time (never reinterpreted via later hl IDs).
    pub fg_rgb: u32,
}

/// One frozen tiled window inside a historical [`TabSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotWindow {
    /// Grid handle at capture time.
    pub grid: u64,
    /// Zero-based screen row.
    pub screen_row: u32,
    /// Zero-based screen column.
    pub screen_col: u32,
    /// Width in cells.
    pub width: u32,
    /// Height in cells.
    pub height: u32,
    /// Frozen text runs with resolved RGB colors.
    pub spans: Vec<SnapshotSpan>,
}

/// Historical snapshot of a visited tab's layout and content.
///
/// Never-visited tabs have no snapshot (`None`). Frozen RGB colors prevent stale highlight IDs
/// from being reinterpreted as current palette colors after a colorscheme change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabSnapshot {
    /// Flush index when this tab was last captured.
    pub captured_at_flush: usize,
    /// Total tiled columns across the tab layout.
    pub total_cols: u32,
    /// Total tiled rows across the tab layout.
    pub total_rows: u32,
    /// Frozen background RGB at capture time.
    pub bg_rgb: u32,
    /// Default ink used to tint window footprints, absent in older snapshots.
    #[serde(default)]
    pub fg_rgb: Option<u32>,
    /// Frozen window layouts and text runs.
    pub windows: Vec<SnapshotWindow>,
}

/// Active IME composition state anchored at the visible cursor.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImeState {
    /// Active uncommitted composition string (`None` when idle).
    pub preedit: Option<String>,
}

/// Keyboard focus state of Nina's own sidebar chrome (never an editor mapping).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidebarFocus {
    /// `Some(target)` while the sidebar holds keyboard focus, pointing at the focused item.
    pub focused: Option<SidebarTarget>,
    /// Item removed from navigation by this flush, for a one-time accessibility announcement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancelled: Option<SidebarTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prefix: Option<SidebarPrefix>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum SidebarPrefix {
    Count(u32),
    G,
}

/// Why a [`UserAction::SidebarFocusRequest`] left the editor's keyboard alone.
///
/// Each reason is reported in the originating editor, like a refused buffer switch; a prompt
/// keeps the keyboard and the message area silently, as the Nvim-side bridge already does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarFocusRefusal {
    /// The current buffer is unlisted and the current tab has no card (`NINA-SPEC-YFWXLKEE`
    /// L31 names no third target).
    NoTarget,
    /// Neovim is answering a quit request and the session is not accepting input.
    QuitPending,
}

/// Logical picker input, independent of platform key names and editor mappings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SidebarKey {
    /// Append a decimal digit to the next move. Invalid digits cancel the count.
    Digit(u8),
    /// First `g` waits for a second; `gg` jumps to the first item.
    G,
    /// Move toward the start, stopping at the first item.
    Up,
    /// Move toward the end, stopping at the last item.
    Down,
    /// Jump to the first item.
    First,
    /// Jump to the last item.
    Last,
    /// Activate once and release focus, even if Nvim refuses the switch.
    Enter,
    /// Return to the editor without activation.
    Cancel,
    /// Consume an unrecognized key and forget the incomplete motion.
    Unbound,
}

/// Original highlight definitions retained when a presentation override replaces them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourcePalette {
    /// Editor defaults (foreground, background, special) when reported.
    pub defaults: Option<(u32, u32, u32)>,
    /// Unmodified definitions from this flush, never a later pending palette.
    pub attrs: Arc<BTreeMap<u64, HlAttr>>,
}

/// Serde default for [`PresentedFrame::menu_alpha`]: a capture that predates the field shows
/// its menu fully.
fn fully_visible() -> f32 {
    1.0
}

/// Atomic presented frame published on `RedrawEvent::Flush` (and disconnect/refusal transitions).
///
/// Unflushed redraw updates remain in pending workspace state and never leak here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PresentedFrame {
    /// Available role faces and sizes chosen on the recording host.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub role_fonts: Arc<crate::typography::RoleFonts>,
    /// Original palette when overridden; otherwise the frame colors are already original.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_palette: Option<SourcePalette>,
    /// True when Nina substituted the high-contrast palette at publication.
    #[serde(default)]
    pub high_contrast: bool,
    /// Session-local presentation values in effect at this flush.
    #[serde(default)]
    pub tuning: crate::presentation::scene::Tuning,
    /// Sequential flush number (`0` before the first flush). Monotonic across a retry or
    /// restart, so host-side pins taken before a reset never compare equal afterwards.
    pub flush_index: usize,
    /// Flushes published by the current editor (`0` until this session's first flush).
    /// Motion treats `0` as an initial display, which settles without travel.
    #[serde(default)]
    pub editor_flush_index: usize,
    /// Deterministic map of copy-on-write live grids by handle (`Arc` avoids cloning unchanged grids).
    pub grids: Arc<BTreeMap<u64, Arc<Grid>>>,
    /// Deterministic map of visible window placements by grid handle.
    pub placements: Arc<BTreeMap<u64, GridPlacement>>,
    /// Active cursor position if reported.
    pub cursor: Option<CursorPosition>,
    /// Most recent cursor position inside a tiled editor window.
    #[serde(default)]
    pub last_editor_cursor: Option<CursorPosition>,
    /// Active editor mode name (inline via [`SmolStr`]).
    pub mode: SmolStr,
    /// Active mode table index.
    #[serde(default)]
    pub mode_idx: u64,
    /// Active cursor geometry resolved from `mode_info_set` and `mode_change`.
    #[serde(default)]
    pub cursor_style: CursorStyle,
    /// Whether Nvim is currently applying language mappings.
    #[serde(default)]
    pub language_map: bool,
    /// Whether the blink phase currently shows the caret. Geometry is retained for IME and hit testing.
    pub cursor_visible: bool,
    /// Latest external tabline state (shared via `Arc` across unchanged flushes).
    pub tabline: Arc<TablineState>,
    /// Handles whose buffer-local `buftype` is confirmed terminal.
    #[serde(default)]
    pub terminals: Arc<BTreeMap<i64, crate::terminal::TerminalState>>,
    /// Verified optional metadata keyed by listed buffer handle.
    pub buffer_metadata: Arc<BTreeMap<i64, BufferMetadata>>,
    /// Monotonic revision bumped whenever `buffer_metadata` changes.
    #[serde(default)]
    pub buffer_metadata_version: u64,
    /// Latest observed ui2 identities, including currently hidden windows.
    #[serde(default)]
    pub ui2_windows: Ui2Windows,
    /// Verified buffer associations keyed by non-ui2 window handle, independent of cursor focus.
    #[serde(default)]
    pub split_buffers: Arc<BTreeMap<i64, SplitBuffer>>,
    /// Historical layout/content snapshots for visited tabs, keyed by persistent tab handle.
    #[serde(default)]
    pub tab_snapshots: Arc<BTreeMap<i64, Arc<TabSnapshot>>>,
    /// External completion popupmenu if visible.
    pub popupmenu: Option<Arc<PopupmenuState>>,
    /// Opacity of the completion menu in this frame. It fades in over the motion duration
    /// after it appears; `1.0` is fully visible.
    #[serde(default = "fully_visible")]
    pub menu_alpha: f32,
    /// Observed UI options from `option_set`.
    pub options: Arc<BTreeMap<String, OptionValue>>,
    /// The initial Nvim `guifont` is inherited, not an explicit request to override Nina's default.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inherited_guifont: bool,
    /// Default RGB colors `(fg, bg, sp)` if received.
    pub default_colors: Option<(u32, u32, u32)>,
    /// Defined highlight attributes keyed by highlight ID.
    #[serde(default)]
    pub hl_attrs: Arc<BTreeMap<u64, HlAttr>>,
    /// Built-in highlight group name to attribute ID map (`TabLine`, `Pmenu`, `NormalFloat`, ...).
    #[serde(default)]
    pub hl_groups: Arc<BTreeMap<String, u64>>,
    /// Global shadow fills not published by `hl_group_set`, regular then through.
    #[serde(default)]
    pub popup_shadows: [PopupShadow; 2],
    /// Time-bounded effects computed from published frames and recorded ticks.
    #[serde(default)]
    pub feedback: FeedbackClock,
    /// Current visual displacements keyed by grid. Empty when settled.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub scroll: BTreeMap<u64, ScrollMotion>,
    /// Per-grid viewport state from `win_viewport`.
    #[serde(default)]
    pub viewports: Arc<BTreeMap<u64, ViewportState>>,
    /// Per-grid viewport margins from `win_viewport_margins`.
    #[serde(default)]
    pub viewport_margins: Arc<BTreeMap<u64, ViewportMargins>>,
    /// Externalized windows (`grid -> win`) from `win_external_pos`.
    #[serde(default)]
    pub external_windows: Arc<BTreeMap<u64, i64>>,
    /// Workspace title from `set_title` (inline via [`SmolStr`]).
    #[serde(default)]
    pub title: SmolStr,
    /// Whether Nvim requested mouse events (`mouse_on`/`mouse_off`).
    #[serde(default)]
    pub mouse_enabled: bool,
    /// Monotonic count of audible bell events received.
    #[serde(default)]
    pub bell_count: u64,
    /// Monotonic count of visual bell events received.
    #[serde(default)]
    pub visual_bell_count: u64,
    /// Text changes eligible for edit feedback this flush, excluding sign cells and scroll-exposed rows.
    #[serde(default)]
    pub changed_cells: Vec<(u64, u32, u32)>,
    /// Active IME preedit text, if composing.
    #[serde(default)]
    pub ime: ImeState,
    /// Sidebar keyboard-focus state (`focused == None` means all keys go to Nvim).
    #[serde(default)]
    pub sidebar_focus: SidebarFocus,
    /// Most recent flush and vanished picker target, retained for consumers that
    /// skip intermediate frames. This is historical, never an activation target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sidebar_cancellation: Option<(usize, SidebarTarget)>,
    /// Whether Nvim asked to hide the cursor (`busy_start`). False once disconnected or refused.
    pub busy: bool,
    /// Non-`None` when the retained frame is visibly disconnected and read-only.
    pub disconnected: Option<DisconnectInfo>,
    /// Whether this frame currently accepts editing input.
    pub editable: bool,
}

impl PresentedFrame {
    /// Whether an open menu received a new option snapshot or shadow colors.
    /// These observations can change layout and hit targets without a redraw flush.
    pub fn popup_options_changed(&self, painted: &Self) -> bool {
        self.popupmenu.is_some()
            && (!Arc::ptr_eq(&self.options, &painted.options)
                || self.popup_shadows != painted.popup_shadows)
    }

    /// Effective cursor highlight, including zero for cell inversion.
    pub fn cursor_attr_id(&self) -> u64 {
        if self.language_map
            && let Some(id) = self.cursor_style.attr_id_lm
        {
            return id;
        }
        self.cursor_style.attr_id
    }

    /// Tab cards exposed by the external tabline, in Nvim order.
    /// Until the first option update, use Nvim's default ('showtabline' = 1).
    pub fn sidebar_tabs(&self) -> &[TabEntry] {
        self.tabline.visible_tabs(&self.options)
    }

    fn has_prompt(&self) -> bool {
        self.mode.starts_with("cmdline")
            || self
                .ui2_windows
                .dialog
                .is_some_and(|win| self.placements.values().any(|p| p.win == win))
    }

    fn has_sidebar_tab(&self, tab: i64) -> bool {
        self.sidebar_tabs().iter().any(|entry| entry.tab == tab)
    }

    /// Listed ordinary buffers followed by listed terminal buffers, each in Nvim order.
    pub fn listed_buffers_in_sidebar_order(&self) -> impl Iterator<Item = &BufferEntry> {
        [false, true].into_iter().flat_map(move |terminal| {
            self.tabline
                .buffers
                .iter()
                .filter(move |b| self.terminals.contains_key(&b.buffer) == terminal)
        })
    }

    /// Optional label from the most recent valid window lookup, never from cell text.
    pub fn window_label(&self, win: i64) -> Option<&'static str> {
        self.split_buffers.get(&win)?.kind.map(WindowKind::label)
    }

    /// Role of the window drawn on `grid`, classified from verified metadata only.
    /// The default grid resolves to the editor role.
    pub fn grid_role(&self, grid: u64) -> crate::typography::Role {
        let (win, float) = match self.placements.get(&grid) {
            Some(placement) => (
                Some(placement.win),
                placement.floating.then(|| {
                    self.ui2_windows.role(placement.win).unwrap_or(
                        if placement.anchor_grid.is_some() {
                            crate::presentation::scene::FloatRole::PluginFloat
                        } else {
                            crate::presentation::scene::FloatRole::UnknownFloat
                        },
                    )
                }),
            ),
            None => (self.external_windows.get(&grid).copied(), None),
        };
        crate::typography::Role::window(
            win.and_then(|win| self.split_buffers.get(&win))
                .and_then(|buffer| buffer.kind),
            float,
        )
    }

    /// Cell geometry of the grids drawn for `role`: the host-measured face of the role's
    /// font, or `fallback` for the editor, unmeasured roles and invalid recordings.
    pub fn grid_metrics_for(
        &self,
        role: crate::typography::Role,
        fallback: crate::presentation::scene::CellMetrics,
    ) -> crate::presentation::scene::CellMetrics {
        if role == crate::typography::Role::Editor {
            return fallback;
        }
        self.role_fonts
            .get(&role)
            .and_then(|font| font.grid_metrics)
            .filter(|metrics| metrics.cell_width > 0.0 && metrics.line_height > 0.0)
            .unwrap_or(fallback)
    }

    fn grid_window(&self, grid: u64) -> Option<i64> {
        self.placements
            .get(&grid)
            .map(|p| p.win)
            .or_else(|| self.external_windows.get(&grid).copied())
    }

    /// External window under the editor cursor, if still presented.
    pub fn active_external_window(&self) -> Option<i64> {
        self.external_windows.get(&self.cursor?.grid).copied()
    }

    /// Looks up a cell's text in `grid` at `(row, col)`.
    pub fn cell_text(&self, grid: u64, row: u32, col: u32) -> Option<&str> {
        self.grids
            .get(&grid)?
            .cell(row, col)
            .map(|c| c.text.as_str())
    }

    // win_float_pos reports mouse eligibility, independent of keyboard focus.
    // Nina's own ui2 panels still intercept hits on their displayed surfaces.
    pub(crate) fn receives_pointer(&self, placement: &GridPlacement) -> bool {
        !placement.floating || placement.focusable || self.ui2_windows.role(placement.win).is_some()
    }

    /// Resolves a screen-cell coordinate `(screen_col, screen_row)` to the frontmost pointer target.
    ///
    /// Floating windows are checked highest `(zindex, compindex, grid)` first, followed by
    /// tiled `win_pos` grids, falling back to default grid `1`.
    pub fn hit_test(&self, screen_col: u32, screen_row: u32) -> Option<HitTarget> {
        let front = self
            .placements
            .values()
            .filter_map(|p| {
                let row = screen_row.checked_sub(p.screen_row)?;
                let col = screen_col.checked_sub(p.screen_col)?;
                if row >= p.height || col >= p.width || !self.receives_pointer(p) {
                    return None;
                }
                // A resized placement can outlive its grid or extend beyond it.
                self.grids.get(&p.grid)?.cell(row, col)?;
                Some((p, row, col))
            })
            .max_by_key(|(p, _, _)| {
                if p.floating {
                    (true, p.zindex, p.compindex, p.grid)
                } else {
                    (false, 0, 0, p.grid)
                }
            });
        if let Some((placement, row, col)) = front {
            return self.grid_cell_target(placement.grid, row, col);
        }

        let default_grid = self.grids.get(&1)?;
        let cell = default_grid.cell(screen_row, screen_col)?;
        let is_wide_continuation = cell.text.is_empty()
            && screen_col > 0
            && default_grid
                .cell(screen_row, screen_col - 1)
                .is_some_and(|prev| !prev.text.is_empty());
        Some(HitTarget {
            grid: 1,
            win: None,
            row: screen_row,
            col: screen_col,
            cell_text: cell.text.to_string(),
            is_wide_continuation,
            flush_index: self.flush_index,
        })
    }

    /// Resolves an already chosen grid-local cell into a [`HitTarget`] against this frame.
    ///
    /// Used for input the presenter positioned itself (see [`UserAction::PointerCellClick`]);
    /// Only the default grid `1` and placed windows can be pointer targets.
    pub fn grid_cell_target(&self, grid: u64, row: u32, col: u32) -> Option<HitTarget> {
        let win = self.grid_window(grid);
        if grid != 1 && win.is_none() {
            return None;
        }
        let grid_data = self.grids.get(&grid)?;
        let cell = grid_data.cell(row, col)?;
        let is_wide_continuation = cell.text.is_empty()
            && col > 0
            && grid_data
                .cell(row, col - 1)
                .is_some_and(|prev| !prev.text.is_empty());
        Some(HitTarget {
            grid,
            win,
            row,
            col,
            cell_text: cell.text.to_string(),
            is_wide_continuation,
            flush_index: self.flush_index,
        })
    }

    /// Whether a split can follow the pointer without taking over another input context.
    /// The live editor must still validate its mode and window membership at dispatch.
    pub fn follows_pointer(&self) -> bool {
        self.options.get("mousefocus") == Some(&OptionValue::Bool(true))
            && self.mode == "normal"
            && !self.busy
            && self.ime.preedit.is_none()
            && self.sidebar_focus.focused.is_none()
            && self.popupmenu.is_none()
            && self
                .cursor
                .is_some_and(|c| self.placements.get(&c.grid).is_some_and(|p| !p.floating))
    }

    /// Whether this frame requests unbuttoned `<MouseMove>` input independently of clicks.
    pub fn reports_mouse_move(&self) -> bool {
        self.options
            .get("mousemoveevent")
            .and_then(OptionValue::as_bool)
            == Some(true)
    }
}

pub(crate) fn scroll_window(
    placements: &BTreeMap<u64, GridPlacement>,
    external_windows: &BTreeMap<u64, i64>,
    grid: u64,
) -> Option<i64> {
    placements
        .get(&grid)
        .filter(|p| !p.floating)
        .map(|p| p.win)
        .or_else(|| external_windows.get(&grid).copied())
}

/// Target of a non-blocking metadata read issued to Nvim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum MetadataTarget {
    /// Query `modified` and `nvim_buf_get_name` directly on a buffer handle without switching buffers.
    Buffer {
        /// Neovim buffer handle.
        buffer: i64,
    },
}

/// User-originated action entering [`SessionCore::step`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum UserAction {
    /// Key sequence forwarded to `nvim_input`.
    KeyInput {
        /// Neovim key notation string (e.g., `"ihello<Esc>"` or `"<CR>"`).
        keys: String,
    },
    /// Pointer movement in screen cell coordinates.
    PointerMove {
        /// Zero-based screen column.
        screen_col: u32,
        /// Zero-based screen row.
        screen_row: u32,
    },
    /// Pointer button event in screen cell coordinates.
    PointerClick {
        /// Mouse button (`"left"`, `"right"`, `"middle"`, `"wheel"`).
        button: String,
        /// Mouse action (`"press"`, `"drag"`, `"release"`, `"up"`, `"down"`).
        action: String,
        /// Modifier string (`""`, `"S"`, `"C"`, `"A"`).
        #[serde(default)]
        modifier: String,
        /// Zero-based screen column.
        screen_col: u32,
        /// Zero-based screen row.
        screen_row: u32,
    },
    /// Pointer button event at a grid cell the presenter already resolved against the frame
    /// the user saw.
    ///
    /// ui2 leaves the placement of floating and zero-`cmdheight` command surfaces to the UI, so
    /// only the presenter knows their pixel geometry. This carries the resolved grid-local cell
    /// instead of screen coordinates and skips [`PresentedFrame::hit_test`].
    PointerCellClick {
        /// Mouse button (`"left"`, `"right"`, `"middle"`, `"wheel"`, `"move"`).
        button: String,
        /// Mouse action (`"press"`, `"drag"`, `"release"`, `"up"`, `"down"`, `"left"`, `"right"`).
        action: String,
        /// Modifier string (`""`, `"S"`, `"C"`, `"A"`).
        #[serde(default)]
        modifier: String,
        /// Resolved grid handle.
        grid: u64,
        /// Zero-based grid-local row.
        row: u32,
        /// Zero-based grid-local column.
        col: u32,
    },
    /// Select a row resolved against the painted completion menu, without accepting it.
    SelectCompletion {
        /// Zero-based index in the full menu, not the visible slice.
        item: usize,
        /// Flush of the frame used by the hit test.
        flush_index: usize,
        /// External surface's grid, or `None` for the main workspace.
        external_grid: Option<u64>,
    },
    /// Finish a double-click on the same completion row, if Nvim selected it.
    AcceptCompletion {
        /// Full menu index from both presses.
        item: usize,
        /// Flush under the second press.
        flush_index: usize,
        /// Menu opening under the first press.
        generation: u64,
        /// External grid, or `None` for the main workspace.
        external_grid: Option<u64>,
    },
    /// Operate a completion option exposed by the accessibility tree.
    AccessibleCompletion {
        /// Zero-based index in the full menu, independent of scrolling.
        item: usize,
        /// `popupmenu_show` that supplied the option.
        generation: u64,
        /// External surface's grid, or `None` for the main workspace.
        external_grid: Option<u64>,
        /// Accept the selected entry instead of just moving selection.
        accept: bool,
    },
    /// User resized the host window.
    Resize {
        /// New width in columns.
        columns: u16,
        /// New height in lines.
        lines: u16,
    },
    /// User selected a tab card by persistent Neovim tabpage handle (never by label).
    SelectTab {
        /// Persistent tabpage handle.
        tab: i64,
    },
    /// User selected a buffer row in the sidebar by Neovim buffer handle.
    SelectBuffer {
        /// Buffer handle.
        buffer: i64,
    },
    /// Unbuttoned pointer entered a painted split, independently of mouse mappings.
    HoverSplit {
        /// Painted grid handle.
        grid: u64,
        /// Window handle at the time of hit testing.
        win: i64,
    },
    /// The main surface regained focus. Prefer its last tiled window if still present.
    FocusMainWindow {
        /// Last painted tiled window, if observed before switching away.
        previous: Option<i64>,
    },
    /// A native external window gained focus. Select only its still-published grid.
    FocusExternalWindow {
        /// External grid id.
        grid: u64,
        /// Expected Nvim window handle.
        win: i64,
    },
    /// User closed an external window frame (closes that Nvim window, not the session).
    CloseExternalWindow {
        /// Neovim window handle.
        win: i64,
    },
    /// IME preedit text updated (not yet committed to Nvim).
    ImePreedit {
        /// Active composition text (`""` clears preedit).
        text: String,
    },
    /// IME composition committed: forwarded to Nvim exactly once.
    ImeCommit {
        /// Committed UTF-8 text.
        text: String,
    },
    /// IME composition cancelled: inserts nothing into Nvim.
    ImeCancel,
    /// Discard uncommitted wheel displacement without reversing editor actions.
    CancelWheel,
    /// Native window focus changed; losing focus clears active composition, modifiers, and drag.
    FocusChanged {
        /// `true` when focused, `false` on blur.
        focused: bool,
    },
    /// Focus entered or left the native editor windows belonging to this session.
    EditorFocusChanged {
        /// True if the main window or an owned external editor window has focus.
        focused: bool,
    },
    /// User requested reading the host clipboard (effect-based so replay never touches live OS clipboard).
    RequestClipboardRead,
    /// Request text from the host clipboard for one explicit user paste.
    RequestPaste,
    /// Request picker focus from Nvim. Repeated requests preserve existing focus.
    SidebarFocusRequest,
    /// Consume a logical key locally while the picker holds focus.
    SidebarKey {
        /// Navigation input, never forwarded to Nvim.
        key: SidebarKey,
    },
    /// Keyboard: enter or leave Nina's sidebar focus mode.
    ///
    /// While active, `SidebarMove`/`SidebarActivate` navigate the tab and buffer list and
    /// keystrokes are not forwarded to Nvim. This is Nina-owned chrome, not an editor mapping.
    SidebarFocusToggle,
    /// Focus a listed sidebar item by handle without activating it.
    SidebarFocusItem {
        /// Handle requested by the native accessibility client.
        target: SidebarTarget,
    },
    /// Keyboard: move the sidebar focus by `delta` items (negative = up).
    SidebarMove {
        /// Signed item delta.
        delta: i32,
    },
    /// Keyboard: jump the sidebar focus to the first or last item.
    SidebarJump {
        /// `true` for the first item, `false` for the last.
        to_first: bool,
    },
    /// Keyboard: activate the focused sidebar item (selects the tab or opens the buffer).
    SidebarActivate,
    /// User requested closing the Nina window/view.
    RequestClose,
    /// User explicitly requested retrying after an unexpected disconnect.
    RequestRetry,
}

/// Window handles verified against the corresponding ui2 buffers in one Nvim callback.
/// Missing or unverified handles never confer a role. Visibility comes from grid placements.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ui2Windows {
    /// Command line and output routed there by Nvim.
    pub command: Option<i64>,
    /// Modal prompt.
    pub dialog: Option<i64>,
    /// Transient message.
    pub message: Option<i64>,
    /// Message history or peek.
    pub pager: Option<i64>,
}

/// Background components of a resolved `PmenuShadow` or `PmenuShadowThrough` highlight.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PopupShadow {
    /// Optional RGB background from `nvim_get_hl`.
    pub background: Option<u32>,
    /// Explicit transparency percentage, including zero.
    pub blend: Option<u8>,
}

/// Asynchronous external observation entering [`SessionCore::step`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "completion")]
pub enum AsyncCompletion {
    /// A current-tab split sampled during attach, used only if Nvim omitted `win_pos`.
    AttachedTile {
        /// Nvim window handle, matched against `win_viewport`.
        win: i64,
        /// Zero-based screen row.
        row: u32,
        /// Zero-based screen column.
        col: u32,
        /// Outer width in cells.
        width: u32,
        /// Outer height in cells.
        height: u32,
    },
    /// Nvim language mapping state, independent of mode and redraw flushes.
    LanguageMap {
        /// True while language mappings are active.
        active: bool,
    },
    /// An attached server's screen size, read before Nina's UI attaches to it.
    ///
    /// The UI attaches at this size, so a refused attach leaves the server's screen as it was;
    /// Nina resizes to its own size only once the session is eligible.
    ServerSize {
        /// Server `&columns` before attaching.
        columns: u16,
        /// Server `&lines` before attaching.
        lines: u16,
    },
    /// A new transport is ready for UI attachment, including after an explicit retry.
    TransportReady,
    /// Nvim's own restart succeeded and its successor transport is ready for UI attachment.
    /// Old editor state and pending work no longer refer to this transport.
    RestartTransportReady,
    /// An attached socket closed after a restart announcement. Freeze the last frame
    /// until a successor is verified: the announcement may predate a refused quit.
    CheckingRestart,
    /// Nvim redirected this UI via `:connect` or a verified attached restart.
    ConnectRequested {
        /// New server address, also used for subsequent retry and disconnect reporting.
        endpoint: String,
    },
    /// Initial `nvim_ui_attach` succeeded.
    UiAttached,
    /// Session startup/connect failed before attach completed.
    StartupFailed {
        /// Structured launch or connection refusal reason.
        reason: RefusalReason,
    },
    /// Version and `ui2` eligibility probe finished.
    EligibilityChecked {
        /// Version reported by `nvim_get_api_info`.
        version: NvimVersion,
        /// Result of verifying `ui2` activation without enabling it.
        ui2: Ui2ProbeStatus,
    },
    /// Replace the complete ui2 registry, independently of grid redraws.
    Ui2Windows {
        /// Verified window handles for this session.
        windows: Ui2Windows,
    },
    /// Nvim reported terminal classification independently of grid redraws.
    Terminal {
        /// Nvim buffer handle.
        buffer: i64,
        /// Metadata from the current terminal instance.
        update: crate::terminal::TerminalUpdate,
    },
    /// Non-blocking metadata query finished (succeeded or failed).
    Metadata {
        /// Request ID originally emitted by [`CoreEffect::QueryMetadata`].
        request_id: u64,
        /// Resolved metadata or error string (failed reads never corrupt unrelated rows).
        result: Result<BufferMetadata, String>,
    },
    /// Read-only metadata for the non-ui2 windows in a published layout.
    SplitBuffers {
        /// Flush that invalidated the previous snapshot and prompted the query.
        epoch: usize,
        /// Observed `(window, buffer)` pairs, or `None` if the optional query failed.
        result: Option<Vec<(i64, SplitBuffer)>>,
    },
    /// Initial `guifont` default observed via `nvim_get_option_info2` with `was_set = false`.
    InheritedGuifont {
        /// The unchanged Nvim default value, to match against the reported option.
        value: String,
    },
    /// Resolved popup shadow highlight, recorded independently of redraws.
    PopupShadow {
        /// True for the two shadow tips (`PmenuShadowThrough`).
        through: bool,
        /// Observed background components, empty on lookup failure.
        fill: PopupShadow,
    },
    /// Non-blocking public API option read (`nvim_get_option_value`) completed.
    OptionValue {
        /// Option name (e.g., `"cmdheight"`).
        name: String,
        /// Observed option value.
        value: OptionValue,
    },
    /// Legacy host clipboard observation. Retained for old captures and callers.
    ClipboardRead {
        /// Request ID originally emitted by [`CoreEffect::ClipboardRead`].
        request_id: u64,
        /// Clipboard text or legacy error string; wording never affects paste decisions.
        result: Result<String, String>,
    },
    /// Typed host clipboard outcome for an explicit paste, consumed without OS access in replay.
    PasteClipboardRead {
        /// Request ID originally emitted by [`CoreEffect::ClipboardRead`].
        request_id: u64,
        /// Outcome supplied by the host; does not include raw platform error messages.
        outcome: PasteClipboardOutcome,
    },
    /// An owned editor exited successfully or answered a host quit request.
    QuitResult {
        /// `true` when Nvim accepted quit.
        ok: bool,
        /// Error string when Nvim refused quit (e.g., `"Vim(qall):E37: No write since last change"`).
        error: Option<String>,
    },
    /// Transport ended unexpectedly without recorded dispatch evidence.
    TransportLost {
        /// Known child exit or unknown server state.
        cause: DisconnectCause,
    },
    /// A failed send or an unexpected loss following unconfirmed editor actions.
    TransportInterrupted {
        /// Known child exit or unknown server state.
        cause: DisconnectCause,
        /// Dispatch evidence, not an editor acknowledgment.
        dispatch: InterruptedDispatch,
    },
}

/// Desktop color preference, independent of the current Nvim highlights.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SystemBackground {
    /// A light desktop color scheme.
    Light,
    /// A dark desktop color scheme.
    Dark,
}

/// Explicit external input fed into [`SessionCore::step`] in observed order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "input")]
pub enum CoreInput {
    /// Ordered batch of Nvim UI redraw notifications.
    RedrawBatch {
        /// Redraw events in exact wire order.
        events: Vec<RedrawEvent>,
    },
    /// User keyboard, pointer, clipboard, resize, close, or retry action.
    UserAction {
        /// Action payload.
        action: UserAction,
    },
    /// The host used the current flush for its scene. Pin its cells for pointer input
    /// until the next scene, even if several new redraws arrive in between.
    FramePainted,
    /// Main frame painted with scrolled floating grids.
    ScrolledFramePainted {
        /// First visible cell for each grid with a nonzero offset.
        origins: Vec<CursorPosition>,
    },
    /// An independent native surface painted the current flush.
    ExternalFramePainted {
        /// Grid owned by that surface.
        grid: u64,
    },
    /// The host laid out the current external completion menu for presentation.
    PopupmenuPainted {
        /// Number of candidate rows that fit in the displayed menu.
        rows: u16,
    },
    /// Host wheel displacement left after whole mouse actions, in fractions of a row.
    WheelOffset {
        /// Tiled grid under the pointer.
        grid: u64,
        /// Window identity at hit time.
        win: i64,
        /// Fraction of a line, positive toward the end of the buffer.
        rows: f32,
    },
    /// Deterministic virtual frame tick (never wall clock).
    FrameTick {
        /// Elapsed milliseconds since previous tick.
        delta_ms: u64,
    },
    /// Explicit host palette choice, effective at the next flush.
    HighContrast {
        /// False restores the original editor palette.
        enabled: bool,
    },
    /// Desktop color preference observed by the host.
    SystemBackground {
        /// `None` leaves Nvim's current value alone.
        background: Option<SystemBackground>,
    },
    /// Session-local presentation override tried from the development inspector.
    ///
    /// Recorded in development captures so replay reproduces the experiment.
    Tuning {
        /// Effective presentation values.
        value: crate::presentation::scene::Tuning,
    },
    /// Layout inputs the host measured (viewport, cell geometry, font size, sidebar scroll).
    ///
    /// Recorded so a replay lays every frame out as it was painted. Changes nothing Nvim owns.
    Presentation {
        /// Effective layout inputs.
        layout: crate::presentation::scene::LayoutParams,
    },
    /// Host font decisions for configured roles, independent of replay host fonts.
    Typography {
        /// Full replacement on native font or spacing changes.
        fonts: Arc<crate::typography::RoleFonts>,
    },
    /// Explicit host environment update.
    EnvironmentChange {
        /// Scale factor in thousandths (`1000` = 1.0x).
        scale_factor_milli: u32,
        /// Window focus state.
        focused: bool,
        /// Reduce-motion preference.
        reduce_motion: bool,
    },
    /// Recorded external resource resolution (such as font fallback resolution).
    ResourceResolution {
        /// Logical resource name.
        name: String,
        /// Resolved resource identifier or `None` if unavailable.
        resolved: Option<String>,
    },
    /// Completion of an asynchronous RPC, probe, clipboard, or transport event.
    AsyncCompletion {
        /// Completion payload.
        completion: AsyncCompletion,
    },
}

/// Result of reading the host clipboard for an explicit user paste.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PasteClipboardOutcome {
    /// Text available to paste. An empty string has the same effect as [`Self::Empty`].
    Text(String),
    /// No pasteable text available (including non-text clipboard contents).
    Empty,
    /// The user deliberately cancelled the read. No feedback or paste is needed.
    Cancelled,
    /// The host reported that the read failed. No clipboard contents were sent to Nvim.
    Failed,
}

/// Outbound side-effect request emitted by [`SessionCore::step`].
///
/// Live sessions execute these against Nvim/OS; replay records and asserts them without
/// touching Nvim, a window, GPU, or the live clipboard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "effect")]
pub enum CoreEffect {
    /// Call `nvim_ui_attach` with Nina's capabilities.
    AttachUi {
        /// Initial width in columns.
        width: u16,
        /// Initial height in lines.
        height: u16,
        /// Negotiated UI capabilities (never requests `ext_messages`).
        options: UiAttachOptions,
    },
    /// Read ui2 identities and effective command options without delaying presentation.
    /// Subscribing also installs sidebar entry points, tracks focus history and observes terminals.
    ObserveUi2 {
        /// Install session-scoped change notifications on the initial read only.
        subscribe: bool,
    },
    /// Verify Nvim version (`>= 0.13`) and read-only `ui2` activation without enabling `ui2`.
    CheckEligibility,
    /// Ask an owned Nvim to adopt a desktop preference if no other UI or explicit setting wins.
    SyncBackground {
        /// Requested Nvim background variant.
        background: SystemBackground,
    },
    /// Forward keystrokes via `nvim_input`.
    SendInput {
        /// Neovim key notation string.
        keys: String,
    },
    /// Deliver literal clipboard contents in one non-streaming `nvim_paste` call.
    Paste {
        /// Unescaped text, including any line breaks and literal angle brackets.
        text: String,
    },
    /// Report one failed explicit paste read (`nina::clipboard::read_failed`) in host UI.
    PasteClipboardReadFailed {
        /// Request whose read failed; a duplicate or retired request emits no report.
        request_id: u64,
    },
    /// Announce an editor focus transition to the attached Nvim via `nvim_ui_set_focus`.
    SetUiFocus {
        /// True on gain, false on loss.
        focused: bool,
    },
    /// Forward pointer click via `nvim_input_mouse` targeting a resolved grid cell.
    SendMouse {
        /// Button name.
        button: String,
        /// Mouse action.
        action: String,
        /// Modifier flags.
        modifier: String,
        /// Resolved target grid handle.
        grid: u64,
        /// Zero-based grid-local row.
        row: u32,
        /// Zero-based grid-local column.
        col: u32,
    },
    /// Explain a refused sidebar switch if Nvim still has an operator pending.
    ReportPendingOperator,
    /// Show in Nvim's message area why a sidebar focus request did nothing.
    ReportSidebarFocusRefused {
        /// Why the request was refused.
        reason: SidebarFocusRefusal,
    },
    /// Select a completion via `nvim_select_popupmenu_item`.
    SelectPopupmenuItem {
        /// Zero-based item index in the current menu.
        item: usize,
        /// Also insert the selected item and finish completion.
        #[serde(default)]
        accept: bool,
    },
    /// Request UI resize via `nvim_ui_try_resize`.
    ResizeUi {
        /// New width in columns.
        width: u16,
        /// New height in lines.
        height: u16,
    },
    /// Size one window grid to the cells its role's face fits into, via
    /// `nvim_ui_try_resize_grid`. Nvim keeps wrapping text and placing the cursor in
    /// the reported cells; a `(0, 0)` request hands the size back to Nvim.
    ResizeGrid {
        /// Grid handle, never the default grid.
        grid: u64,
        /// View columns, or `0` to let Nvim follow the window frame again.
        width: u32,
        /// View rows, or `0` to let Nvim follow the window frame again.
        height: u32,
    },
    /// Issue a non-blocking, direct-object metadata query to Nvim.
    QueryMetadata {
        /// Unique request ID used to correlate the reply and reject stale results.
        request_id: u64,
        /// Target object to inspect without switching buffers or windows.
        target: MetadataTarget,
        /// Tabline epoch when the request was issued.
        epoch: u64,
    },
    /// Read the buffers displayed in these non-ui2 windows via a single asynchronous API request.
    QuerySplitBuffers {
        /// Flush that invalidated the previous snapshot and prompted this query.
        epoch: usize,
        /// Visible non-ui2 window handles from that layout.
        windows: Vec<i64>,
    },
    /// Report displayed completion rows via `nvim_ui_pum_set_height` for page navigation.
    SetPopupmenuHeight {
        /// Positive number of rows visible after placement and clipping.
        rows: u16,
    },
    /// Read a global popup shadow highlight with `nvim_get_hl`.
    QueryPopupShadow {
        /// True for `PmenuShadowThrough`, false for `PmenuShadow`.
        through: bool,
    },
    /// Query a public Nvim option not included in `option_set` (such as `'cmdheight'`).
    QueryOption {
        /// Option name passed to `nvim_get_option_value`.
        name: String,
    },
    /// Request reading the host clipboard (must never touch live OS clipboard during replay).
    ClipboardRead {
        /// Unique request ID matched by [`AsyncCompletion::ClipboardRead`].
        request_id: u64,
    },
    /// Switch active tabpage by persistent handle (`nvim_set_current_tabpage`).
    SetCurrentTabpage {
        /// Persistent tabpage handle.
        tab: i64,
    },
    /// Activate a sidebar buffer by handle. Prefer an existing view, otherwise load it
    /// in the current window. Nvim resolves live views and reports the resulting redraw.
    SetCurrentBuf {
        /// Buffer handle.
        buffer: i64,
    },
    /// Request a guarded Normal-mode switch within the current tab only.
    FocusHoveredSplit {
        /// Candidate tiled window, not authority to change tabs or modes.
        win: i64,
    },
    /// Select the reactivated editor window (`nvim_set_current_win`).
    SetCurrentWindow {
        /// Window handle.
        win: i64,
    },
    /// Close an external window (`nvim_win_close(win, false)`), not the session.
    CloseWindow {
        /// Window handle.
        win: i64,
    },
    /// Detach the attached UI cleanly (`nvim_ui_detach`), leaving the server untouched.
    DetachUi,
    /// Ask an owned Nvim session to quit (`:qall`), respecting unsaved edits.
    RequestQuit,
    /// Refuse an ineligible session and close transport (detaching only in attach mode).
    RefuseAndClose {
        /// Refusal reason to present to the user.
        reason: RefusalReason,
        /// `true` in attach mode so the server is left untouched.
        detach_only: bool,
    },
    /// Start a fresh retry attempt after an unexpected disconnect.
    RetrySession {
        /// Configured server reconnect or fresh owned launch.
        offer: RetryOffer,
    },
}

#[derive(Debug, Clone)]
struct PendingMetadataRequest {
    buffer: i64,
    epoch: u64,
}

const MAX_POOLED_GRIDS: usize = 8;

/// Whole cells of size `to` that fit in `frame` cells of size `from`.
#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to exact non-negative finite f32 range below u32::MAX above"
)]
fn fitting_cells(frame: u32, from: f32, to: f32) -> u32 {
    if to <= 0.0 {
        return 0;
    }
    let whole = ((frame as f32) * from / to).floor();
    if !whole.is_finite() || whole < 0.0 {
        return 0;
    }
    // Float-to-integer casts saturate in Rust, so a huge frame yields `u32::MAX`.
    whole as u32
}

/// View cells inside a reported grid: winbar rows and border cells are not part of the view.
fn view_cells(reported: (u32, u32), margins: ViewportMargins) -> (u32, u32) {
    (
        reported
            .0
            .saturating_sub(margins.left)
            .saturating_sub(margins.right),
        reported
            .1
            .saturating_sub(margins.top)
            .saturating_sub(margins.bottom),
    )
}

/// View cells of a grid at its role's own `metrics` that fit where Nvim placed it.
///
/// A tiled window keeps Nvim's frame, measured in default-grid cells. A float keeps its
/// reported cells unless, at its own face, they would exceed the editor canvas (`canvas`,
/// in default-grid cells). Winbar rows and border cells stay in the grid, so they are
/// subtracted from the requested view size (`nvim_ui_try_resize_grid`).
fn desired_grid_size(
    placement: &GridPlacement,
    reported: (u32, u32),
    margins: ViewportMargins,
    canvas: (u32, u32),
    editor: crate::presentation::scene::CellMetrics,
    own: crate::presentation::scene::CellMetrics,
) -> (u32, u32) {
    let within = |cells: u32, bounds: u32, from: f32, to: f32| {
        if bounds == u32::MAX {
            cells
        } else {
            cells.min(fitting_cells(bounds, from, to).max(1))
        }
    };
    let (frame_width, frame_height) = if placement.floating {
        (
            within(reported.0, canvas.0, editor.cell_width, own.cell_width),
            within(reported.1, canvas.1, editor.line_height, own.line_height),
        )
    } else {
        (
            fitting_cells(placement.width, editor.cell_width, own.cell_width),
            fitting_cells(placement.height, editor.line_height, own.line_height),
        )
    };
    (
        frame_width
            .saturating_sub(margins.left)
            .saturating_sub(margins.right)
            .max(1),
        frame_height
            .saturating_sub(margins.top)
            .saturating_sub(margins.bottom)
            .max(1),
    )
}

#[derive(Debug, Clone, Default)]
struct RootResize {
    allocated: BTreeSet<u64>,
    cleared: bool,
}

#[derive(Debug, Clone)]
struct PendingWorkspace {
    grids: Arc<BTreeMap<u64, Arc<Grid>>>,
    placements: Arc<BTreeMap<u64, GridPlacement>>,
    root_resize: Option<RootResize>,
    dormant_tiles: BTreeMap<u64, GridPlacement>,
    cursor: Option<CursorPosition>,
    last_editor_cursor: Option<CursorPosition>,
    mode: SmolStr,
    mode_idx: u64,
    modes: Vec<ModeCursorInfo>,
    cursor_style_enabled: bool,
    tabline: Arc<TablineState>,
    tab_snapshots: Arc<BTreeMap<i64, Arc<TabSnapshot>>>,
    snapshot_dirty: bool,
    startup_ui2_requested: bool,
    popupmenu: Option<Arc<PopupmenuState>>,
    options: Arc<BTreeMap<String, OptionValue>>,
    inherited_guifont: bool,
    default_colors: Option<(u32, u32, u32)>,
    hl_attrs: Arc<BTreeMap<u64, HlAttr>>,
    sign_column_ids: BTreeSet<u64>,
    hl_groups: Arc<BTreeMap<String, u64>>,
    viewports: Arc<BTreeMap<u64, ViewportState>>,
    viewport_margins: Arc<BTreeMap<u64, ViewportMargins>>,
    external_windows: Arc<BTreeMap<u64, i64>>,
    title: SmolStr,
    mouse_enabled: bool,
    bell_count: u64,
    visual_bell_count: u64,
    scrolled_rows: BTreeSet<(u64, u32)>,
    /// Display rows moved per grid since the previous flush, including repeated updates.
    viewport_updates: BTreeMap<u64, Option<i64>>,
    changed_cells: Vec<(u64, u32, u32)>,
    ime: ImeState,
    sidebar_focus: SidebarFocus,
    busy: bool,
}

impl PendingWorkspace {
    fn new() -> Self {
        Self {
            grids: Arc::new(BTreeMap::new()),
            placements: Arc::new(BTreeMap::new()),
            root_resize: None,
            dormant_tiles: BTreeMap::new(),
            cursor: None,
            last_editor_cursor: None,
            mode: SmolStr::new_static("normal"),
            mode_idx: 0,
            modes: Vec::new(),
            cursor_style_enabled: false,
            tabline: Arc::new(TablineState::default()),
            tab_snapshots: Arc::new(BTreeMap::new()),
            snapshot_dirty: false,
            startup_ui2_requested: false,
            popupmenu: None,
            options: Arc::new(BTreeMap::new()),
            inherited_guifont: false,
            default_colors: None,
            hl_attrs: Arc::new(BTreeMap::new()),
            sign_column_ids: BTreeSet::new(),
            hl_groups: Arc::new(BTreeMap::new()),
            viewports: Arc::new(BTreeMap::new()),
            viewport_margins: Arc::new(BTreeMap::new()),
            external_windows: Arc::new(BTreeMap::new()),
            title: SmolStr::new_static(""),
            mouse_enabled: true,
            bell_count: 0,
            visual_bell_count: 0,
            scrolled_rows: BTreeSet::new(),
            viewport_updates: BTreeMap::new(),
            changed_cells: Vec::new(),
            ime: ImeState::default(),
            sidebar_focus: SidebarFocus::default(),
            busy: false,
        }
    }

    /// Obtains mutable access to `grid`, reusing a reclaimed `Grid` buffer from `pool`
    /// when `grid` is copy-on-write shared with the last published frame.
    fn grid_mut<'a>(&'a mut self, grid: u64, pool: &mut Vec<Grid>) -> Option<&'a mut Grid> {
        grid_mut_in(&mut self.grids, grid, pool)
    }
}

fn grid_mut_in<'a>(
    grids: &'a mut Arc<BTreeMap<u64, Arc<Grid>>>,
    grid: u64,
    pool: &mut Vec<Grid>,
) -> Option<&'a mut Grid> {
    let map = Arc::make_mut(grids);
    let entry = map.get_mut(&grid)?;
    if Arc::strong_count(entry) > 1
        && let Some(mut recycled) = pool.pop()
    {
        recycled.copy_from(entry);
        *entry = Arc::new(recycled);
    }
    Some(Arc::make_mut(entry))
}

impl PendingWorkspace {
    fn resolved_cursor_style(&self) -> CursorStyle {
        if self.cursor_style_enabled
            && let Ok(idx) = usize::try_from(self.mode_idx)
            && let Some(info) = self.modes.get(idx)
        {
            return info.style;
        }
        // Disabled styling means the same steady, inverted block in every mode.
        CursorStyle::default()
    }

    fn capture_tab_snapshot(&self, flush_index: usize) -> Option<TabSnapshot> {
        let (default_ink, default_canvas, _) =
            self.default_colors.unwrap_or((0x00d4_d4d4, 0x0016_181d, 0));
        let mut windows = Vec::new();
        let mut total_cols = 0u32;
        let mut total_rows = 0u32;

        for placement in self.placements.values().filter(|p| !p.floating) {
            let Some(grid) = self.grids.get(&placement.grid) else {
                continue;
            };
            total_cols = total_cols.max(placement.screen_col.saturating_add(placement.width));
            total_rows = total_rows.max(placement.screen_row.saturating_add(placement.height));

            let mut spans = Vec::new();
            let max_rows = (placement.height as usize).min(grid.height as usize);
            for (r_idx, row) in grid.rows_iter().take(max_rows).enumerate() {
                let row = &row[..row.len().min(placement.width as usize)];
                let row_u32 = u32::try_from(r_idx).unwrap_or(u32::MAX);
                // A span inherits only its first cell's ink, even across highlight changes.
                let gap = |cell: &GridCell| matches!(cell.text.as_str(), "" | " ");
                let mut cells = row.iter().enumerate();
                while let Some((start, first)) = cells.find(|(_, cell)| !gap(cell)) {
                    let end = cells
                        .find(|(_, cell)| gap(cell))
                        .map_or(row.len(), |(col, _)| col);
                    spans.push(SnapshotSpan {
                        row: row_u32,
                        col: u32::try_from(start).unwrap_or(u32::MAX),
                        len: u32::try_from(end - start).unwrap_or(u32::MAX),
                        fg_rgb: self
                            .hl_attrs
                            .get(&first.hl_id)
                            .and_then(|a| a.foreground)
                            .unwrap_or(default_ink),
                    });
                }
            }

            windows.push(SnapshotWindow {
                grid: placement.grid,
                screen_row: placement.screen_row,
                screen_col: placement.screen_col,
                width: placement.width,
                height: placement.height,
                spans,
            });
        }

        if windows.is_empty() {
            return None;
        }

        Some(TabSnapshot {
            captured_at_flush: flush_index,
            total_cols: total_cols.max(1),
            total_rows: total_rows.max(1),
            bg_rgb: default_canvas,
            fg_rgb: Some(default_ink),
            windows,
        })
    }
}

/// Deterministic core state machine shared between live Nina sessions and offline replay.
#[derive(Debug, Clone)]
pub struct SessionCore {
    launch_mode: LaunchMode,
    lifecycle: SessionLifecycle,
    system_background: Option<SystemBackground>,
    environment: EnvironmentState,
    editor_focused: bool,
    contrast_attrs: Option<Arc<BTreeMap<u64, HlAttr>>>,
    virtual_time_ms: u64,
    cursor_epoch_ms: u64,
    /// Virtual time at which the completion menu last opened, while it fades in.
    menu_shown_at_ms: Option<u64>,
    /// Whether a `popupmenu_show` arrived that no flush has published yet.
    menu_opened_pending: bool,
    reported_popupmenu_rows: Option<u16>,
    popupmenu_generation: u64,
    seen_floats: BTreeMap<u64, i64>,
    interrupted_geometry: BTreeSet<u64>,
    settle_next_geometry: bool,
    /// Grids whose cell count Nina controls because their role's face has its own metrics:
    /// the last requested `(columns, rows)`, `None` once Nvim reported exactly that size
    /// or after the size was handed back with `(0, 0)`.
    grid_requests: BTreeMap<u64, Option<(u32, u32)>>,
    /// Whether the host has measured a layout yet; until then no grid size is derived.
    layout_reported: bool,
    /// Painted cell and dispatched row of the last left press or drag.
    left_button: Option<(CursorPosition, u32)>,
    resources: BTreeMap<String, Option<String>>,
    pending: PendingWorkspace,
    presented: Arc<PresentedFrame>,
    painted: Option<Arc<PresentedFrame>>,
    external_paints: BTreeMap<u64, Arc<PresentedFrame>>,
    /// Signed viewport movement published by Nvim since each grid was painted.
    unpainted_scroll: BTreeMap<u64, Option<i64>>,
    grid_pool: Vec<Grid>,
    buffer_metadata: Arc<BTreeMap<i64, BufferMetadata>>,
    buffer_metadata_version: u64,
    in_flight_metadata: BTreeMap<u64, PendingMetadataRequest>,
    split_buffers_epoch: usize,
    in_flight_split_buffers: Option<usize>,
    split_query_edited_grids: BTreeSet<u64>,
    split_topology_dirty: bool,
    in_flight_clipboard: BTreeSet<u64>,
    pending_paste: Option<u64>,
    last_clipboard_read: Option<Result<String, String>>,
    last_quit_error: Option<String>,
    pointer_pos: Option<(u32, u32)>,
    last_hit_target: Option<HitTarget>,
    next_request_id: u64,
    nvim_version: Option<NvimVersion>,
    /// The disconnect being recovered from until the replacement becomes eligible.
    retrying: Option<Arc<PresentedFrame>>,
    retry_eligible: bool,
    /// Attached server's own size, used to attach until the session is eligible.
    attach_size: Option<(u16, u16)>,
}

impl SessionCore {
    /// Creates a new [`SessionCore`] in [`SessionLifecycle::Starting`].
    ///
    /// Call [`SessionCore::begin_launch`] to emit the initial [`CoreEffect::AttachUi`] effect.
    pub fn new(launch_mode: LaunchMode, initial_columns: u16, initial_lines: u16) -> Self {
        let environment = EnvironmentState {
            high_contrast: false,
            tuning: crate::presentation::scene::Tuning::default(),
            layout: crate::presentation::scene::LayoutParams::default(),
            scale_factor_milli: 1000,
            focused: true,
            reduce_motion: false,
            columns: initial_columns,
            lines: initial_lines,
        };
        let pending = PendingWorkspace::new();
        let buffer_metadata = Arc::new(BTreeMap::new());
        let presented = Arc::new(PresentedFrame {
            menu_alpha: 1.0,
            role_fonts: {
                static EMPTY: std::sync::LazyLock<Arc<crate::typography::RoleFonts>> =
                    std::sync::LazyLock::new(Arc::default);
                Arc::clone(&EMPTY)
            },
            source_palette: None,
            high_contrast: false,
            tuning: crate::presentation::scene::Tuning::default(),
            flush_index: 0,
            editor_flush_index: 0,
            grids: Arc::clone(&pending.grids),
            placements: Arc::clone(&pending.placements),
            cursor: None,
            last_editor_cursor: None,
            mode: SmolStr::new_static("normal"),
            mode_idx: 0,
            cursor_style: CursorStyle::default(),
            language_map: false,
            cursor_visible: true,
            tabline: Arc::clone(&pending.tabline),
            terminals: Arc::default(),
            buffer_metadata: Arc::clone(&buffer_metadata),
            buffer_metadata_version: 0,
            ui2_windows: Ui2Windows::default(),
            split_buffers: Arc::default(),
            tab_snapshots: Arc::clone(&pending.tab_snapshots),
            popupmenu: None,
            options: Arc::clone(&pending.options),
            inherited_guifont: false,
            default_colors: None,
            hl_attrs: Arc::clone(&pending.hl_attrs),
            hl_groups: Arc::clone(&pending.hl_groups),
            popup_shadows: Default::default(),
            feedback: FeedbackClock::default(),
            scroll: BTreeMap::new(),
            viewports: Arc::clone(&pending.viewports),
            viewport_margins: Arc::clone(&pending.viewport_margins),
            external_windows: Arc::clone(&pending.external_windows),
            title: SmolStr::new_static(""),
            mouse_enabled: true,
            bell_count: 0,
            visual_bell_count: 0,
            changed_cells: Vec::new(),
            ime: ImeState::default(),
            sidebar_focus: SidebarFocus::default(),
            last_sidebar_cancellation: None,
            busy: false,
            disconnected: None,
            editable: false,
        });
        Self {
            launch_mode,
            lifecycle: SessionLifecycle::Starting,
            system_background: None,
            environment,
            editor_focused: false,
            contrast_attrs: None,
            virtual_time_ms: 0,
            cursor_epoch_ms: 0,
            menu_shown_at_ms: None,
            menu_opened_pending: false,
            reported_popupmenu_rows: None,
            popupmenu_generation: 0,
            seen_floats: BTreeMap::new(),
            interrupted_geometry: BTreeSet::new(),
            settle_next_geometry: false,
            grid_requests: BTreeMap::new(),
            layout_reported: false,
            left_button: None,
            resources: BTreeMap::new(),
            pending,
            presented,
            painted: None,
            external_paints: BTreeMap::new(),
            unpainted_scroll: BTreeMap::new(),
            grid_pool: Vec::with_capacity(MAX_POOLED_GRIDS),
            buffer_metadata,
            buffer_metadata_version: 0,
            in_flight_metadata: BTreeMap::new(),
            split_buffers_epoch: 0,
            in_flight_split_buffers: None,
            split_query_edited_grids: BTreeSet::new(),
            split_topology_dirty: false,
            in_flight_clipboard: BTreeSet::new(),
            pending_paste: None,
            last_clipboard_read: None,
            last_quit_error: None,
            pointer_pos: None,
            last_hit_target: None,
            next_request_id: 1,
            nvim_version: None,
            retrying: None,
            retry_eligible: false,
            attach_size: None,
        }
    }

    /// Emits the initial attach effect for starting a session.
    pub fn begin_launch(&mut self) -> Vec<CoreEffect> {
        tracing::info!(
            columns = self.environment.columns,
            lines = self.environment.lines,
            "requesting initial Neovim UI attach"
        );
        let (width, height) = self
            .attach_size
            .unwrap_or((self.environment.columns, self.environment.lines));
        vec![CoreEffect::AttachUi {
            width,
            height,
            options: UiAttachOptions::default(),
        }]
    }

    /// Returns the configured [`LaunchMode`].
    pub fn launch_mode(&self) -> &LaunchMode {
        &self.launch_mode
    }

    /// Returns the current [`SessionLifecycle`].
    pub fn lifecycle(&self) -> &SessionLifecycle {
        &self.lifecycle
    }

    /// Returns a reference to the latest published [`PresentedFrame`].
    pub fn presented_frame(&self) -> &PresentedFrame {
        self.visible_frame()
    }

    /// Returns a zero-copy `Arc` handle to the latest published [`PresentedFrame`].
    pub fn presented_frame_arc(&self) -> Arc<PresentedFrame> {
        Arc::clone(self.visible_frame())
    }

    fn visible_frame(&self) -> &Arc<PresentedFrame> {
        if self.lifecycle == SessionLifecycle::StartupPrompting && self.has_fresh_cursor() {
            // A new owned process may show a prompt before becoming eligible.
            return &self.presented;
        }
        self.retrying.as_ref().unwrap_or(&self.presented)
    }

    fn has_fresh_cursor(&self) -> bool {
        self.presented.cursor.is_some_and(|cursor| {
            self.presented
                .grids
                .get(&cursor.grid)
                .is_some_and(|grid| cursor.row < grid.height && cursor.col < grid.width)
        })
    }

    /// Every sidebar item in visual order, keyed by handle, without consulting pixel layout.
    fn sidebar_items(&self) -> impl Iterator<Item = SidebarTarget> + '_ {
        self.presented
            .sidebar_tabs()
            .iter()
            .map(|t| SidebarTarget::Tab(t.tab))
            .chain(
                self.presented
                    .listed_buffers_in_sidebar_order()
                    .map(|b| SidebarTarget::Buffer(b.buffer)),
            )
    }

    /// Returns the deterministic virtual elapsed time in milliseconds.
    /// Duration of decorative transitions in milliseconds; zero is instant.
    ///
    /// Reduced motion, whether the host asked for it or the tuning selects it, makes every
    /// transition instant.
    fn motion_duration_ms(&self) -> u64 {
        use crate::presentation::scene::MotionMode;
        let tuning = self.environment.tuning;
        if (self.environment.reduce_motion && tuning.motion_mode == MotionMode::Auto)
            || matches!(tuning.motion_mode, MotionMode::Reduced | MotionMode::None)
        {
            return 0;
        }
        u64::from(tuning.motion_duration_ms)
    }

    /// Opacity of the completion menu: it fades in over the motion duration after it appears.
    ///
    /// Time is the virtual clock, so a capture with its frame ticks reproduces the fade.
    pub fn menu_alpha(&self) -> f32 {
        let duration = self.motion_duration_ms();
        let Some(shown_at) = self.menu_shown_at_ms else {
            return 1.0;
        };
        if duration == 0 {
            return 1.0;
        }
        let elapsed = self.virtual_time_ms.saturating_sub(shown_at).min(duration);
        let permille = u16::try_from(elapsed * 1000 / duration).unwrap_or(1000);
        f32::from(permille) / 1000.0
    }

    /// Whether a visual transition or cursor blink needs another frame tick.
    pub fn motion_active(&self) -> bool {
        let f = &self.presented;
        let motion = &f.feedback;
        let decorative = motion.decorative(f.tuning.motion_mode)
            && !f.high_contrast
            && motion.backlog < crate::presentation::scene::LOAD_SHED_BACKLOG_THRESHOLD;
        (f.busy && f.tuning.effects.busy_shimmer && decorative && self.lifecycle.accepts_input())
            || motion.geometry_active()
            || motion.jump.is_some_and(|jump| {
                (decorative && f.tuning.effects.cursor_trail && jump.remaining(144) > 0.0)
                    || (f.tuning.motion_mode != crate::presentation::scene::MotionMode::None
                        && jump.remaining(f.tuning.cursor_glide_ms) > 0.0)
            })
            || motion.bell.is_some()
            || !motion.cells.is_empty()
            || !self.presented.scroll.is_empty()
            || (self.menu_shown_at_ms.is_some() && self.menu_alpha() < 1.0)
            || self.cursor_blinks(f)
    }

    fn cursor_blinks(&self, frame: &PresentedFrame) -> bool {
        self.environment.focused
            && frame.editable
            && !frame.busy
            && frame.cursor.is_some()
            && frame.cursor_style.blinks()
    }

    fn cursor_visible(&self, frame: &PresentedFrame) -> bool {
        !self.cursor_blinks(frame)
            || frame
                .cursor_style
                .visible_at(self.virtual_time_ms - self.cursor_epoch_ms)
    }

    fn restart_cursor_blink(&mut self) {
        self.cursor_epoch_ms = self.virtual_time_ms;
        Arc::make_mut(&mut self.presented).cursor_visible = true;
    }

    fn set_focused(&mut self, focused: bool) {
        if self.environment.focused != focused {
            self.environment.focused = focused;
            self.restart_cursor_blink();
        }
    }

    /// Applies the current opacity to the retained frame and ends a finished transition.
    fn refresh_motion(&mut self) {
        if self.menu_alpha() >= 1.0 {
            self.menu_shown_at_ms = None;
        }
        let alpha = self.menu_alpha();
        let frame = Arc::make_mut(&mut self.presented);
        frame.menu_alpha = alpha;
        if !frame.feedback.decorative(frame.tuning.motion_mode) {
            let inspection = frame.feedback.inspection;
            frame.feedback.settle_geometry();
            frame.feedback.inspection =
                inspection.and_then(crate::presentation::interline::Inspection::settled);
            if frame.busy {
                frame.feedback.bell = None;
            } else if let Some(bell) = &mut frame.feedback.bell {
                bell.settle();
            }
            frame.feedback.cells.clear();
        }
        if frame.tuning.motion_mode == crate::presentation::scene::MotionMode::None {
            frame.feedback.jump = None;
        }
    }

    /// Whether this positive height is valid for the current menu and has not been reported yet.
    pub fn needs_popupmenu_height(&self, rows: u16) -> bool {
        self.lifecycle.accepts_input()
            && rows != 0
            && self.reported_popupmenu_rows != Some(rows)
            && self
                .presented
                .popupmenu
                .as_ref()
                .is_some_and(|pum| usize::from(rows) <= pum.items.len())
    }

    /// Returns the layout inputs the host last reported.
    pub fn layout(&self) -> crate::presentation::scene::LayoutParams {
        self.environment.layout
    }

    /// Returns the deterministic virtual elapsed time in milliseconds.
    pub fn virtual_time_ms(&self) -> u64 {
        self.virtual_time_ms
    }

    /// Returns the latest observed environment state.
    pub fn environment(&self) -> &EnvironmentState {
        &self.environment
    }

    /// Returns resolved external resources recorded by [`CoreInput::ResourceResolution`].
    pub fn resources(&self) -> &BTreeMap<String, Option<String>> {
        &self.resources
    }

    /// Returns the most recent pointer/click [`HitTarget`] computed during stepping.
    pub fn last_hit_target(&self) -> Option<&HitTarget> {
        self.last_hit_target.as_ref()
    }

    /// Returns the latest clipboard read result delivered via [`AsyncCompletion::ClipboardRead`].
    pub fn last_clipboard_read(&self) -> Option<&Result<String, String>> {
        self.last_clipboard_read.as_ref()
    }

    /// Returns the most recent refused-quit error message (e.g., E37), if any.
    pub fn last_quit_error(&self) -> Option<&str> {
        self.last_quit_error.as_deref()
    }

    /// Returns the observed Neovim version once eligibility has been checked.
    pub fn nvim_version(&self) -> Option<&NvimVersion> {
        self.nvim_version.as_ref()
    }

    /// Returns the latest observed `ext_messages` UI option from Nvim, if received.
    pub fn observed_ext_messages(&self) -> Option<bool> {
        self.pending
            .options
            .get("ext_messages")
            .and_then(OptionValue::as_bool)
    }

    fn eligible_system_background(&self) -> Option<SystemBackground> {
        if matches!(self.launch_mode, LaunchMode::Owned { .. })
            && self.lifecycle == SessionLifecycle::Active
            && !self.environment.high_contrast
        {
            self.system_background
        } else {
            None
        }
    }
    /// The current menu opening received from Nvim but not yet published by a flush.
    pub(crate) fn unpublished_popupmenu(&self) -> Option<&PopupmenuState> {
        self.pending
            .popupmenu
            .as_deref()
            .filter(|_| self.menu_opened_pending)
    }

    /// Advances the state machine by one observed [`CoreInput`] and returns all outbound
    /// [`CoreEffect`] requests in deterministic order.
    pub fn step(&mut self, input: CoreInput) -> Vec<CoreEffect> {
        let previous_background = self.eligible_system_background();
        let mut effects = Vec::new();
        self.last_hit_target = None;

        match input {
            CoreInput::RedrawBatch { events } => {
                for event in events {
                    self.apply_redraw_event(event, &mut effects);
                }
                // Redraw effects belong to flushes, not transport batch boundaries.
                return effects;
            }
            CoreInput::UserAction { action } => {
                self.apply_user_action(action, &mut effects);
            }
            CoreInput::FramePainted | CoreInput::ScrolledFramePainted { .. } => {
                if self.retrying.is_some() && self.presented_frame().disconnected.is_some() {
                    return effects;
                }
                let mut painted = Arc::clone(&self.presented);
                let origins = match input {
                    CoreInput::ScrolledFramePainted { origins } => origins,
                    _ => Vec::new(),
                };
                if painted.feedback.origins != origins {
                    Arc::make_mut(&mut painted).feedback.origins = origins;
                }
                self.unpainted_scroll
                    .retain(|grid, _| painted.external_windows.contains_key(grid));
                self.painted = Some(painted);
            }
            CoreInput::ExternalFramePainted { grid } => {
                if self.presented.external_windows.contains_key(&grid)
                    && self.presented_frame().disconnected.is_none()
                {
                    self.unpainted_scroll.remove(&grid);
                    self.external_paints
                        .insert(grid, Arc::clone(&self.presented));
                }
            }
            CoreInput::PopupmenuPainted { rows } => {
                if self.needs_popupmenu_height(rows) {
                    self.reported_popupmenu_rows = Some(rows);
                    effects.push(CoreEffect::SetPopupmenuHeight { rows });
                }
            }
            CoreInput::WheelOffset { grid, win, rows } => {
                // A whole notch has not displaced any pixels yet. Let the
                // viewport update glide unless it completes a fractional gesture.
                let fractional = self
                    .presented
                    .scroll
                    .get(&grid)
                    .is_some_and(|motion| motion.matches(win) && motion.outgoing().is_none());
                if (rows != 0.0 || fractional)
                    && self.lifecycle.accepts_input()
                    && self.presented.mouse_enabled
                    && rows.is_finite()
                    && self.presented.grids.contains_key(&grid)
                    && scroll_window(
                        &self.presented.placements,
                        &self.presented.external_windows,
                        grid,
                    ) == Some(win)
                {
                    let motion = ScrollMotion::wheel(win, rows);
                    if motion.active(self.presented.tuning) {
                        Arc::make_mut(&mut self.presented)
                            .scroll
                            .insert(grid, motion);
                    }
                }
            }
            CoreInput::FrameTick { delta_ms } => {
                let frame = Arc::make_mut(&mut self.presented);
                frame.feedback.tick(
                    delta_ms,
                    frame.busy,
                    frame.mode.starts_with("insert"),
                    frame.tuning.cursor_glide_ms,
                );
                frame
                    .scroll
                    .retain(|_, motion| motion.tick(delta_ms, frame.tuning));
                self.virtual_time_ms = self.virtual_time_ms.saturating_add(delta_ms);
                Arc::make_mut(&mut self.presented).cursor_visible =
                    self.cursor_visible(&self.presented);
                self.refresh_motion();
            }
            CoreInput::Presentation { layout } => {
                self.environment.layout = layout;
                self.layout_reported = true;
            }
            CoreInput::HighContrast { enabled } => {
                self.environment.high_contrast = enabled;
            }
            CoreInput::SystemBackground { background } => {
                self.system_background = background;
            }
            CoreInput::Tuning { value } => {
                self.environment.tuning = value;
                // Presentation overrides change nothing Nvim owns, so they take effect on the
                // retained frame at once instead of waiting for a redraw that may never come.
                let frame = Arc::make_mut(&mut self.presented);
                let sidebar_resized =
                    frame.tuning.sidebar_scale.to_bits() != value.sidebar_scale.to_bits();
                let interline_toggled = frame.tuning.effects.interline != value.effects.interline;
                let inspection = frame.feedback.inspection;
                if sidebar_resized {
                    frame.feedback.settle_geometry();
                    self.settle_next_geometry = true;
                }
                frame.tuning = value;
                if sidebar_resized || interline_toggled {
                    FeedbackClock::update_inspection(inspection, frame, false);
                }
                frame.scroll.retain(|_, motion| motion.active(value));
                if frame.feedback.cells.len() > usize::from(value.glow_cell_limit) {
                    frame.feedback.cells.clear();
                }
                self.refresh_motion();
            }
            CoreInput::EnvironmentChange {
                scale_factor_milli,
                focused,
                reduce_motion,
            } => {
                if self.environment.scale_factor_milli != scale_factor_milli {
                    let frame = Arc::make_mut(&mut self.presented);
                    let inspection = frame.feedback.inspection;
                    frame.feedback.settle_geometry();
                    FeedbackClock::update_inspection(inspection, frame, false);
                    self.settle_next_geometry = true;
                }
                self.environment.scale_factor_milli = scale_factor_milli;
                self.set_focused(focused);
                self.environment.reduce_motion = reduce_motion;
                Arc::make_mut(&mut self.presented).feedback.reduce_motion = reduce_motion;
                self.refresh_motion();
            }
            CoreInput::Typography { fonts } => {
                Arc::make_mut(&mut self.presented).role_fonts = fonts;
            }
            CoreInput::ResourceResolution { name, resolved } => {
                self.resources.insert(name, resolved);
            }
            CoreInput::AsyncCompletion { completion } => {
                self.apply_async_completion(completion, &mut effects);
            }
        }

        if let Some(background) = self.eligible_system_background()
            && Some(background) != previous_background
        {
            effects.push(CoreEffect::SyncBackground { background });
        }
        self.sync_grid_sizes(&mut effects);
        effects
    }

    /// Requests the cell count each role-sized grid fits into, so Nvim wraps text and places
    /// the cursor in the cells Nina paints (NINA-SPEC-QBPHA3YR L37, L39).
    ///
    /// Only grids whose role's measured face differs from the editor's take independent
    /// metrics: a tiled window keeps Nvim's frame and asks for the view cells that fit; a
    /// float keeps its reported cells unless they exceed the editor canvas. One request per
    /// change: Nvim's `grid_resize` confirms it, an outer resize or a reverted role asks
    /// again, and `(0, 0)` returns a grid to Nvim's own handling.
    fn sync_grid_sizes(&mut self, effects: &mut Vec<CoreEffect>) {
        if !self.layout_reported || !self.lifecycle.accepts_input() {
            return;
        }
        let editor = self.environment.layout.metrics;
        // Without a reported default grid nothing bounds a float.
        let canvas = self
            .presented
            .grids
            .get(&1)
            .map_or((u32::MAX, u32::MAX), |grid| (grid.width, grid.height));
        let mut changed = false;
        let grids: Vec<u64> = self.presented.placements.keys().copied().collect();
        for grid in grids {
            let (placement, cells, margins) = {
                let frame = &self.presented;
                let Some(placement) = frame.placements.get(&grid) else {
                    continue;
                };
                let Some(cells) = frame.grids.get(&grid) else {
                    continue;
                };
                let margins = frame
                    .viewport_margins
                    .get(&grid)
                    .copied()
                    .unwrap_or_default();
                (placement.clone(), (cells.width, cells.height), margins)
            };
            let own = self
                .presented
                .grid_metrics_for(self.presented.grid_role(grid), editor);
            let fit = (own != editor)
                .then(|| desired_grid_size(&placement, cells, margins, canvas, editor, own));
            // A tabline redraw drops split metadata until the re-read answers; an owned
            // grid keeps its requested cells rather than bouncing back and forth.
            if fit.is_none()
                && self.grid_requests.contains_key(&grid)
                && !placement.floating
                && !self.presented.split_buffers.contains_key(&placement.win)
            {
                continue;
            }
            match fit {
                None => {
                    // Back on the editor's cells: Nvim follows the window frame again.
                    if self.grid_requests.remove(&grid).is_some() {
                        effects.push(CoreEffect::ResizeGrid {
                            grid,
                            width: 0,
                            height: 0,
                        });
                        changed = true;
                    }
                }
                Some(desired) => {
                    if desired == view_cells(cells, margins) {
                        // A grid that already fits is never owned; a pending request is confirmed.
                        if let Some(request) = self.grid_requests.get_mut(&grid)
                            && request.take().is_some()
                        {
                            // Nvim 0.13 resizes a terminal's pty from `terminal_check_size` at
                            // the end of `win_set_inner_size`, but bails out of a recursive call
                            // before that when the request changed the current window's height
                            // under 'splitkeep'=cursor (`w_view_height != prev_height`). The
                            // unchanged repeat reaches the check; elsewhere it is a no-op.
                            effects.push(CoreEffect::ResizeGrid {
                                grid,
                                width: desired.0,
                                height: desired.1,
                            });
                        }
                    } else if self.grid_requests.get(&grid) != Some(&Some(desired)) {
                        self.grid_requests.insert(grid, Some(desired));
                        effects.push(CoreEffect::ResizeGrid {
                            grid,
                            width: desired.0,
                            height: desired.1,
                        });
                        changed = true;
                    }
                }
            }
        }
        self.grid_requests
            .retain(|grid, _| self.presented.grids.contains_key(grid));
        if changed {
            Arc::make_mut(&mut self.presented)
                .feedback
                .settle_geometry();
            self.settle_next_geometry = true;
        }
    }

    /// Whether a requested grid size has not been confirmed by a `grid_resize` yet.
    #[must_use]
    pub fn grid_resize_pending(&self) -> bool {
        self.grid_requests.values().any(Option::is_some)
    }

    /// Advances by one input while returning every [`PresentedFrame`] published by `Flush`
    /// events inside that step.
    pub fn step_collecting_flushes(
        &mut self,
        input: CoreInput,
    ) -> (Vec<CoreEffect>, Vec<PresentedFrame>) {
        self.step_with_boundaries(input, |_, _| {})
    }

    pub(crate) fn step_with_boundaries(
        &mut self,
        input: CoreInput,
        mut on_redraw: impl FnMut(usize, usize),
    ) -> (Vec<CoreEffect>, Vec<PresentedFrame>) {
        let mut effects = Vec::new();
        let mut flushed = Vec::new();
        self.last_hit_target = None;

        match input {
            CoreInput::RedrawBatch { events } => {
                for event in events {
                    let previous = self.presented.flush_index;
                    self.apply_redraw_event(event, &mut effects);
                    if self.presented.flush_index != previous {
                        flushed.push(self.presented_frame().clone());
                    }
                    on_redraw(self.presented.flush_index, effects.len());
                }
            }
            other => {
                effects = self.step(other);
            }
        }

        (effects, flushed)
    }

    fn alloc_request_id(&mut self) -> u64 {
        let id = self.next_request_id;
        self.next_request_id += 1;
        id
    }

    fn query_buffer_metadata(&mut self, buffer: i64, effects: &mut Vec<CoreEffect>) {
        let request_id = self.alloc_request_id();
        let epoch = self.pending.tabline.epoch;
        self.in_flight_metadata
            .insert(request_id, PendingMetadataRequest { buffer, epoch });
        effects.push(CoreEffect::QueryMetadata {
            request_id,
            target: MetadataTarget::Buffer { buffer },
            epoch,
        });
    }

    fn reconcile_resized_tiles(&mut self) {
        let Some(RootResize {
            allocated,
            cleared: true,
        }) = self.pending.root_resize.take()
        else {
            return;
        };
        // A screen clear without tile allocations also occurs on ordinary attach.
        // In single-grid mode Nvim frees tiles without grid_destroy or win_hide.
        // The cursor moves to grid 1 unless a float keeps focus: in that case
        // Nvim reallocates the float but none of the tiles beneath it.
        let mut tiles = self.pending.placements.values().filter(|p| !p.floating);
        let previously_tiled = tiles.clone().next().is_some();
        let tiled_repaint = tiles.any(|p| allocated.contains(&p.grid));
        let composed = self.pending.cursor.is_some_and(|c| {
            c.grid == 1
                || (allocated.contains(&c.grid)
                    && self
                        .pending
                        .placements
                        .get(&c.grid)
                        .is_some_and(|p| p.floating))
        });
        if previously_tiled && !tiled_repaint && composed {
            for (grid, placement) in std::mem::take(Arc::make_mut(&mut self.pending.placements)) {
                self.interrupted_geometry.insert(grid);
                if !placement.floating {
                    self.pending.dormant_tiles.insert(grid, placement);
                } else if self.pending.cursor.is_some_and(|c| c.grid == grid) {
                    // The focused float still receives edits on its own grid. Keep
                    // its last reported placement only while focus confirms it.
                    Arc::make_mut(&mut self.pending.placements).insert(grid, placement);
                }
            }
            self.split_topology_dirty = true;
            self.settle_next_geometry = true;
            self.pending.last_editor_cursor = None;
        }
        // On restoration Nvim can reallocate an unchanged tile without a fresh
        // win_pos. Move/replace/hide events above supersede the retained placement.
        let unchanged_tiles = !self.pending.dormant_tiles.is_empty()
            && self
                .pending
                .dormant_tiles
                .keys()
                .all(|grid| allocated.contains(grid));
        if tiled_repaint || unchanged_tiles {
            for (grid, placement) in std::mem::take(&mut self.pending.dormant_tiles) {
                if allocated.contains(&grid) {
                    Arc::make_mut(&mut self.pending.placements).insert(grid, placement);
                    self.split_topology_dirty = true;
                    self.settle_next_geometry = true;
                }
            }
            if let Some(cursor) = self.pending.cursor
                && self
                    .pending
                    .placements
                    .get(&cursor.grid)
                    .is_some_and(|p| !p.floating)
            {
                self.pending.last_editor_cursor = Some(cursor);
            }
        }
    }

    fn note_window_placement(&mut self, grid: u64, new_placement: Option<(i64, bool)>) {
        // win_gettype() can change when a window becomes tiled or floating in place.
        self.split_topology_dirty |= self
            .pending
            .placements
            .get(&grid)
            .filter(|p| !p.floating || self.presented.ui2_windows.role(p.win).is_none())
            .map(|p| (p.win, p.floating))
            != new_placement;
    }

    fn split_metadata_invalidated(&self) -> bool {
        // Tabline redraws can signal buffer changes even when the payload is
        // unchanged (e.g. replacing the buffer of an inactive window).
        self.split_topology_dirty
            || self.pending.external_windows != self.presented.external_windows
            || !Arc::ptr_eq(&self.pending.tabline, &self.presented.tabline)
    }

    fn retained_window_buffers(&self) -> Arc<BTreeMap<i64, SplitBuffer>> {
        // A tabline update can replace the buffer of an existing window. A float opening
        // or closing alone cannot. Keep verified names for unchanged placements.
        let mut buffers = if Arc::ptr_eq(&self.pending.tabline, &self.presented.tabline) {
            Arc::clone(&self.presented.split_buffers)
        } else if self.pending.tabline.current_tab == self.presented.tabline.current_tab {
            // Focusing a builtin preview emits tabline updates. Keep the separately
            // observed source through focus changes, but never across a tab switch.
            Arc::new(
                self.presented
                    .split_buffers
                    .iter()
                    .filter(|(win, entry)| {
                        entry.inspection.is_some()
                            && self.pending.placements.values().any(|p| {
                                p.win == **win
                                    && p.floating
                                    && !self.interrupted_geometry.contains(&p.grid)
                            })
                    })
                    .map(|(&win, entry)| (win, entry.clone()))
                    .collect(),
            )
        } else {
            Arc::default()
        };
        if self.split_topology_dirty {
            for (grid, old) in self.presented.placements.iter() {
                if buffers.contains_key(&old.win)
                    && self
                        .pending
                        .placements
                        .get(grid)
                        .is_none_or(|new| new.win != old.win || new.floating != old.floating)
                {
                    Arc::make_mut(&mut buffers).remove(&old.win);
                }
            }
        }
        for (grid, win) in self.presented.external_windows.iter() {
            if self.pending.external_windows.get(grid) != Some(win) && buffers.contains_key(win) {
                Arc::make_mut(&mut buffers).remove(win);
            }
        }
        buffers
    }

    fn query_split_buffers(&mut self, effects: &mut Vec<CoreEffect>) {
        if self.lifecycle != SessionLifecycle::Active
            || self.in_flight_split_buffers.is_some()
            || self.split_metadata_invalidated()
        {
            return;
        }
        let windows: Vec<_> = self
            .presented
            .placements
            .values()
            .filter(|p| {
                p.win > 0
                    && self
                        .presented
                        .split_buffers
                        .get(&p.win)
                        .is_none_or(|entry| {
                            entry.kind == Some(WindowKind::LspSignature)
                                && entry.inspection.is_some_and(|anchor| {
                                    self.presented.last_editor_cursor.is_some_and(|cursor| {
                                        self.presented
                                            .placements
                                            .get(&cursor.grid)
                                            .is_some_and(|source| source.win == anchor.window)
                                            && cursor.row == anchor.row
                                            && cursor.col != anchor.col
                                    })
                                })
                        })
                    && (!p.floating || self.presented.ui2_windows.role(p.win).is_none())
            })
            .map(|p| p.win)
            .chain(
                self.presented
                    .external_windows
                    .values()
                    .copied()
                    .filter(|win| *win > 0 && !self.presented.split_buffers.contains_key(win)),
            )
            .collect();
        if !windows.is_empty() {
            let epoch = self.split_buffers_epoch;
            self.in_flight_split_buffers = Some(epoch);
            effects.push(CoreEffect::QuerySplitBuffers { epoch, windows });
        }
    }

    fn apply_redraw_event(&mut self, event: RedrawEvent, effects: &mut Vec<CoreEffect>) {
        // Ignore stale redraws after an unexpected disconnect or refusal.
        if matches!(
            self.lifecycle,
            SessionLifecycle::Disconnected { .. } | SessionLifecycle::Refused { .. }
        ) {
            return;
        }

        match event {
            RedrawEvent::GridResize {
                grid,
                width,
                height,
            } => {
                if grid == 1 {
                    self.pending.root_resize = Some(RootResize::default());
                } else {
                    // A dormant tile is never resized by itself. A new allocation
                    // outside a screen resize can be a conversion to a raw float.
                    if self.pending.dormant_tiles.contains_key(&grid)
                        && (self.pending.root_resize.is_none()
                            || self
                                .pending
                                .grids
                                .get(&grid)
                                .is_none_or(|g| (g.width, g.height) != (width, height)))
                    {
                        self.pending.dormant_tiles.remove(&grid);
                    }
                    if let Some(resize) = &mut self.pending.root_resize {
                        resize.allocated.insert(grid);
                    }
                }
                self.pending.snapshot_dirty = true;
                if let Some(g) = self.pending.grid_mut(grid, &mut self.grid_pool) {
                    g.resize(width, height);
                } else {
                    let next = if let Some(mut recycled) = self.grid_pool.pop() {
                        recycled.width = 0;
                        recycled.height = 0;
                        recycled.cells.clear();
                        recycled.resize(width, height);
                        recycled
                    } else {
                        Grid::new(width, height)
                    };
                    Arc::make_mut(&mut self.pending.grids).insert(grid, Arc::new(next));
                }
                // Nvim reports a float's position before reallocating its grid,
                // so the size taken from win_float_pos can be stale.
                if self
                    .pending
                    .placements
                    .get(&grid)
                    .is_some_and(|p| p.floating && (p.width, p.height) != (width, height))
                    && let Some(p) = Arc::make_mut(&mut self.pending.placements).get_mut(&grid)
                {
                    p.width = width;
                    p.height = height;
                }
                // Nvim reports a float's position before reallocating its grid,
                // so the size taken from win_float_pos can be stale.
                if self
                    .pending
                    .placements
                    .get(&grid)
                    .is_some_and(|p| p.floating && (p.width, p.height) != (width, height))
                    && let Some(p) = Arc::make_mut(&mut self.pending.placements).get_mut(&grid)
                {
                    p.width = width;
                    p.height = height;
                }
            }
            RedrawEvent::GridClear { grid } => {
                if grid == 1
                    && let Some(resize) = &mut self.pending.root_resize
                {
                    resize.cleared = true;
                }
                self.pending.snapshot_dirty = true;
                if let Some(g) = self.pending.grid_mut(grid, &mut self.grid_pool) {
                    g.clear();
                }
            }
            RedrawEvent::GridDestroy { grid } => {
                self.pending.dormant_tiles.remove(&grid);
                self.seen_floats.remove(&grid);
                self.interrupted_geometry.insert(grid);
                self.note_window_placement(grid, None);
                self.pending.snapshot_dirty = true;
                if let Some(removed) = Arc::make_mut(&mut self.pending.grids).remove(&grid)
                    && self.grid_pool.len() < MAX_POOLED_GRIDS
                    && let Ok(owned) = Arc::try_unwrap(removed)
                {
                    self.grid_pool.push(owned);
                }
                Arc::make_mut(&mut self.pending.placements).remove(&grid);
                Arc::make_mut(&mut self.pending.viewports).remove(&grid);
                Arc::make_mut(&mut self.pending.viewport_margins).remove(&grid);
                Arc::make_mut(&mut self.pending.external_windows).remove(&grid);
            }
            RedrawEvent::GridLine {
                grid,
                row,
                col_start,
                cells,
                wrap: _,
            } => {
                let is_tiled = self
                    .pending
                    .placements
                    .get(&grid)
                    .is_some_and(|p| !p.floating);
                if is_tiled {
                    self.pending.snapshot_dirty = true;
                }
                // Keep the tab snapshot boundary, but retain shared cells on a no-op.
                if let Some(target) = self.pending.grids.get(&grid)
                    && (Arc::strong_count(&self.pending.grids) > 1 || Arc::strong_count(target) > 1)
                    && target.matches_line(row, col_start, &cells)
                {
                    return;
                }
                let track_change = is_tiled && !self.pending.scrolled_rows.contains(&(grid, row));
                if let Some(g) = grid_mut_in(&mut self.pending.grids, grid, &mut self.grid_pool)
                    && let Some(row_cells) = g.row_slice_mut(row)
                {
                    let mut col = col_start as usize;
                    let mut current_hl = 0u64;
                    for run in cells {
                        if let Some(hl) = run.hl_id {
                            current_hl = hl;
                        }
                        let smol_text = SmolStr::new(&run.text);
                        let track_run =
                            track_change && !self.pending.sign_column_ids.contains(&current_hl);
                        for _ in 0..run.repeat {
                            if col >= row_cells.len() {
                                break;
                            }
                            // Check both sides: a redraw can also remove the sign column.
                            if track_run
                                && row_cells[col].text != smol_text
                                && !self.pending.sign_column_ids.contains(&row_cells[col].hl_id)
                                && let Ok(col_u32) = u32::try_from(col)
                            {
                                self.pending.changed_cells.push((grid, row, col_u32));
                            }
                            row_cells[col] = GridCell {
                                text: smol_text.clone(),
                                hl_id: current_hl,
                            };
                            col += 1;
                        }
                    }
                }
            }
            RedrawEvent::GridScroll {
                grid,
                top,
                bot,
                left,
                right,
                rows,
                cols: _,
            } => {
                self.pending.snapshot_dirty = true;
                if rows > 0 {
                    let exposed_start = bot.saturating_sub(rows.unsigned_abs());
                    for r in exposed_start..bot {
                        self.pending.scrolled_rows.insert((grid, r));
                    }
                } else if rows < 0 {
                    let exposed_end = top.saturating_add(rows.unsigned_abs()).min(bot);
                    for r in top..exposed_end {
                        self.pending.scrolled_rows.insert((grid, r));
                    }
                }
                if let Some(g) = self.pending.grid_mut(grid, &mut self.grid_pool) {
                    g.scroll(top, bot, left, right, rows);
                }
            }
            RedrawEvent::GridCursorGoto { grid, row, col } => {
                let pos = CursorPosition { grid, row, col };
                self.pending.cursor = Some(pos);
                if self
                    .pending
                    .placements
                    .get(&grid)
                    .is_some_and(|p| !p.floating)
                {
                    self.pending.last_editor_cursor = Some(pos);
                }
            }
            RedrawEvent::WinPos {
                grid,
                win,
                start_row,
                start_col,
                width,
                height,
            } => {
                // On reattach Nvim 0.13 can reveal a previously hidden tab with
                // win_pos and grid_line but no grid_resize. Seed the missing grid
                // from its frame, never resize an existing grid with its own metrics.
                if !self.pending.grids.contains_key(&grid)
                    && self
                        .pending
                        .grids
                        .get(&1)
                        .is_some_and(|root| width <= root.width && height <= root.height)
                {
                    Arc::make_mut(&mut self.pending.grids)
                        .insert(grid, Arc::new(Grid::new(width, height)));
                }
                self.pending.dormant_tiles.remove(&grid);
                self.note_window_placement(grid, Some((win, false)));
                self.pending.snapshot_dirty = true;
                if self.pending.external_windows.contains_key(&grid) {
                    Arc::make_mut(&mut self.pending.external_windows).remove(&grid);
                }
                Arc::make_mut(&mut self.pending.placements).insert(
                    grid,
                    GridPlacement::tile(grid, win, start_row, start_col, width, height),
                );
            }
            RedrawEvent::WinFloatPos {
                grid,
                win,
                anchor,
                anchor_grid,
                anchor_row,
                anchor_col,
                focusable,
                zindex,
                compindex,
                screen_row,
                screen_col,
            } => {
                self.pending.dormant_tiles.remove(&grid);
                let unknown = self.presented.ui2_windows.role(win).is_none();
                self.note_window_placement(grid, unknown.then_some((win, true)));
                let (width, height) = self
                    .pending
                    .grids
                    .get(&grid)
                    .map_or((0, 0), |g| (g.width, g.height));
                if self.pending.external_windows.contains_key(&grid) {
                    Arc::make_mut(&mut self.pending.external_windows).remove(&grid);
                }
                // Before eligibility the normal metadata query is not running yet.
                if self.lifecycle == SessionLifecycle::StartupPrompting
                    && unknown
                    && !self.pending.placements.contains_key(&grid)
                    && !self.pending.startup_ui2_requested
                {
                    // All new floats share one observation per flush, independent of RPC chunks.
                    self.pending.startup_ui2_requested = true;
                    effects.push(CoreEffect::ObserveUi2 { subscribe: false });
                }
                let a_row = float_coord_to_u32(anchor_row);
                let a_col = float_coord_to_u32(anchor_col);
                let (resolved_row, resolved_col) =
                    if let (Some(r), Some(c)) = (screen_row, screen_col) {
                        (r, c)
                    } else {
                        let (base_row, base_col) = self
                            .pending
                            .placements
                            .get(&anchor_grid)
                            .map_or((0, 0), |p| (p.screen_row, p.screen_col));
                        (
                            base_row.saturating_add(a_row),
                            base_col.saturating_add(a_col),
                        )
                    };
                Arc::make_mut(&mut self.pending.placements).insert(
                    grid,
                    GridPlacement {
                        grid,
                        win,
                        screen_row: resolved_row,
                        screen_col: resolved_col,
                        width,
                        height,
                        floating: true,
                        zindex,
                        compindex: compindex.unwrap_or(0),
                        focusable,
                        anchor: Some(anchor),
                        anchor_grid: Some(anchor_grid),
                        anchor_row: Some(a_row),
                        anchor_col: Some(a_col),
                    },
                );
            }
            RedrawEvent::WinExternalPos { grid, win } => {
                self.pending.dormant_tiles.remove(&grid);
                self.note_window_placement(grid, None);
                Arc::make_mut(&mut self.pending.placements).remove(&grid);
                Arc::make_mut(&mut self.pending.external_windows).insert(grid, win);
            }
            RedrawEvent::WinHide { grid } | RedrawEvent::WinClose { grid } => {
                self.pending.dormant_tiles.remove(&grid);
                if matches!(event, RedrawEvent::WinClose { .. }) {
                    self.seen_floats.remove(&grid);
                }
                self.interrupted_geometry.insert(grid);
                self.note_window_placement(grid, None);
                if self.pending.placements.contains_key(&grid) {
                    Arc::make_mut(&mut self.pending.placements).remove(&grid);
                }
                if self.pending.external_windows.contains_key(&grid) {
                    Arc::make_mut(&mut self.pending.external_windows).remove(&grid);
                }
            }
            RedrawEvent::WinViewport {
                grid,
                win,
                topline,
                botline,
                curline,
                curcol,
                line_count,
                scroll_delta,
            } => {
                tracing::trace!(
                    grid,
                    win,
                    topline,
                    botline,
                    curline,
                    scroll_delta,
                    "viewport update"
                );
                let next = ViewportState {
                    win,
                    topline,
                    botline,
                    curline,
                    curcol,
                    line_count,
                    scroll_delta,
                };
                let previous = Arc::make_mut(&mut self.pending.viewports).insert(grid, next);
                let delta = next.pointer_delta(previous.as_ref());
                let moved = self.pending.viewport_updates.entry(grid).or_insert(Some(0));
                *moved = moved.zip(delta).and_then(|(a, b)| a.checked_add(b));
            }
            RedrawEvent::WinViewportMargins {
                grid,
                win: _,
                top,
                bottom,
                left,
                right,
            } => {
                Arc::make_mut(&mut self.pending.viewport_margins).insert(
                    grid,
                    ViewportMargins {
                        top,
                        bottom,
                        left,
                        right,
                    },
                );
            }
            RedrawEvent::HlAttrDefine {
                id,
                rgb_attr,
                sign_column,
            } => {
                if sign_column {
                    self.pending.sign_column_ids.insert(id);
                } else {
                    self.pending.sign_column_ids.remove(&id);
                }
                self.contrast_attrs = None;
                Arc::make_mut(&mut self.pending.hl_attrs)
                    .insert(id, HlAttr::from_rgb_map(&rgb_attr));
            }
            RedrawEvent::HlGroupSet { name, id } => {
                Arc::make_mut(&mut self.pending.hl_groups).insert(name, id);
            }
            RedrawEvent::ModeInfoSet {
                cursor_style_enabled,
                modes,
            } => {
                self.pending.cursor_style_enabled = cursor_style_enabled;
                self.pending.modes = modes;
            }
            RedrawEvent::SetTitle { title } => {
                self.pending.title = SmolStr::new(title);
            }
            RedrawEvent::MouseOn => {
                self.pending.mouse_enabled = true;
            }
            RedrawEvent::MouseOff => {
                self.pending.mouse_enabled = false;
            }
            RedrawEvent::Bell => {
                self.pending.bell_count = self.pending.bell_count.saturating_add(1);
            }
            RedrawEvent::VisualBell => {
                self.pending.visual_bell_count = self.pending.visual_bell_count.saturating_add(1);
            }
            RedrawEvent::Unknown { .. } => {}
            RedrawEvent::OptionSet { name, value } => {
                if matches!(
                    name.as_str(),
                    "ext_messages" | "guifont" | "linespace" | "showtabline"
                ) {
                    tracing::debug!(option = %name, "Neovim UI option updated");
                }
                if name == "guifont" {
                    self.pending.inherited_guifont = false;
                }
                if name == "ext_tabline" && value != OptionValue::Bool(true) {
                    // Nvim intersects UI capabilities across every attached UI and draws
                    // the tabline itself while `ext_tabline` is off, so no `tabline_update`
                    // follows and the last lists would only go stale.
                    let tabline = Arc::make_mut(&mut self.pending.tabline);
                    tabline.epoch = tabline.epoch.wrapping_add(1);
                    tabline.tabs.clear();
                    tabline.buffers.clear();
                }
                if name == "ext_popupmenu" && value != OptionValue::Bool(true) {
                    // Likewise Nvim draws the completion menu in the grid without a
                    // `popupmenu_hide` for the one it stopped externalizing.
                    self.pending.popupmenu = None;
                    self.menu_opened_pending = false;
                }
                Arc::make_mut(&mut self.pending.options).insert(name, value);
            }
            RedrawEvent::DefaultColorsSet { fg, bg, sp } => {
                if self.pending.default_colors != Some((fg, bg, sp)) {
                    tracing::debug!(fg, bg, sp, "received Neovim default colors");
                    self.pending.snapshot_dirty = true;
                }
                self.contrast_attrs = None;
                self.pending.default_colors = Some((fg, bg, sp));
            }
            RedrawEvent::ModeChange { mode, mode_idx } => {
                self.pending.mode = SmolStr::new(mode);
                self.pending.mode_idx = mode_idx;
            }
            RedrawEvent::TablineUpdate {
                current_tab,
                tabs,
                current_buffer,
                buffers,
            } => {
                let next_epoch = self.pending.tabline.epoch + 1;
                let mut listed_ids: BTreeSet<i64> = buffers.iter().map(|b| b.buffer).collect();
                let live_tabs: BTreeSet<i64> = tabs.iter().map(|t| t.tab).collect();

                // Prune cached metadata for removed/unlisted buffers and snapshots for closed tabs.
                if self
                    .buffer_metadata
                    .keys()
                    .any(|id| !listed_ids.contains(id))
                {
                    Arc::make_mut(&mut self.buffer_metadata)
                        .retain(|buf_id, _| listed_ids.contains(buf_id));
                    self.buffer_metadata_version = self.buffer_metadata_version.wrapping_add(1);
                }
                if self
                    .pending
                    .tab_snapshots
                    .keys()
                    .any(|id| !live_tabs.contains(id))
                {
                    Arc::make_mut(&mut self.pending.tab_snapshots)
                        .retain(|tab_id, _| live_tabs.contains(tab_id));
                }
                if self.pending.tabline.current_tab != current_tab {
                    self.pending.snapshot_dirty = true;
                }

                tracing::debug!(
                    epoch = next_epoch,
                    current_tab,
                    tab_count = tabs.len(),
                    current_buffer,
                    buffer_count = buffers.len(),
                    "tabline updated"
                );
                self.pending.tabline = Arc::new(TablineState {
                    epoch: next_epoch,
                    current_tab,
                    tabs,
                    current_buffer,
                    buffers,
                });

                // Keep one outstanding read per buffer. A stale completion refreshes it
                // against the newest epoch, regardless of how many redraws intervened.
                for request in self.in_flight_metadata.values() {
                    listed_ids.remove(&request.buffer);
                }
                let tabline = Arc::clone(&self.pending.tabline);
                for entry in &tabline.buffers {
                    if listed_ids.remove(&entry.buffer) {
                        self.query_buffer_metadata(entry.buffer, effects);
                    }
                }
            }
            RedrawEvent::PopupmenuShow {
                items,
                selected,
                row,
                col,
                grid,
            } => {
                // A revised candidate list invalidates old indices, but only a show after
                // absence opens a new entrance. Preserve hide/show order within a batch.
                self.menu_opened_pending |= self.pending.popupmenu.is_none();
                self.popupmenu_generation += 1;
                self.pending.popupmenu = Some(Arc::new(PopupmenuState {
                    generation: self.popupmenu_generation,
                    items,
                    selected,
                    row,
                    col,
                    grid,
                }));
            }
            RedrawEvent::PopupmenuSelect { selected } => {
                if let Some(pum) = &mut self.pending.popupmenu {
                    Arc::make_mut(pum).selected = selected;
                }
            }
            RedrawEvent::PopupmenuHide => {
                self.pending.popupmenu = None;
                self.menu_opened_pending = false;
            }
            RedrawEvent::BusyStart => {
                self.pending.busy = true;
            }
            RedrawEvent::BusyStop => {
                self.pending.busy = false;
            }
            RedrawEvent::Flush => {
                self.reconcile_resized_tiles();
                if !self.pending.dormant_tiles.is_empty()
                    && let Some(previous) = self.presented.cursor
                    && self.pending.cursor.is_none_or(|c| c.grid != previous.grid)
                    && self
                        .pending
                        .placements
                        .get(&previous.grid)
                        .is_some_and(|p| p.floating)
                {
                    Arc::make_mut(&mut self.pending.placements).remove(&previous.grid);
                }
                self.pending.startup_ui2_requested = false;
                let next_flush = self.presented.flush_index + 1;
                let mut splits_changed = self.split_metadata_invalidated();
                let split_buffers = self.retained_window_buffers();
                if splits_changed {
                    self.split_buffers_epoch = next_flush;
                    self.split_topology_dirty = false;
                }
                if self.pending.snapshot_dirty
                    && self.pending.tabline.current_tab != 0
                    && let Some(snap) = self.pending.capture_tab_snapshot(next_flush)
                {
                    Arc::make_mut(&mut self.pending.tab_snapshots)
                        .insert(self.pending.tabline.current_tab, Arc::new(snap));
                    self.pending.snapshot_dirty = false;
                }
                let changed_cells = std::mem::take(&mut self.pending.changed_cells);
                if self.in_flight_split_buffers.is_some() {
                    self.split_query_edited_grids
                        .extend(changed_cells.iter().map(|&(grid, _, _)| grid));
                }
                self.pending.scrolled_rows.clear();
                let changed_count = changed_cells.len();
                let high_contrast = self.environment.high_contrast;
                let (default_colors, hl_attrs) = if high_contrast {
                    let attrs = self.contrast_attrs.get_or_insert_with(|| {
                        let mut attrs = (*self.pending.hl_attrs).clone();
                        for attr in attrs.values_mut() {
                            attr.foreground = Some(
                                if attr.foreground.is_some()
                                    && attr.foreground != self.pending.default_colors.map(|c| c.0)
                                {
                                    0x0000_ffff
                                } else {
                                    0x00ff_ffff
                                },
                            );
                            attr.background = Some(
                                if attr.background.is_some()
                                    && attr.background != self.pending.default_colors.map(|c| c.1)
                                {
                                    0x0000_2050
                                } else {
                                    0
                                },
                            );
                            attr.special = Some(0x00ff_ff00);
                        }
                        Arc::new(attrs)
                    });
                    (Some((0x00ff_ffff, 0, 0x00ff_ff00)), Arc::clone(attrs))
                } else {
                    (
                        self.pending.default_colors,
                        Arc::clone(&self.pending.hl_attrs),
                    )
                };
                // A transition belongs to the frame that publishes it, so it starts here.
                let menu_opened = std::mem::take(&mut self.menu_opened_pending);
                if menu_opened || self.pending.popupmenu.is_none() {
                    self.reported_popupmenu_rows = None;
                }
                if menu_opened {
                    self.menu_shown_at_ms = Some(self.virtual_time_ms);
                    if self.pending.popupmenu.is_some() && self.lifecycle.accepts_input() {
                        // ext_popupmenu exposes items/anchor, not size limits or borders.
                        for name in [
                            "pumheight",
                            "pumwidth",
                            "pummaxwidth",
                            "pumborder",
                            "rightleft",
                            "fillchars",
                        ] {
                            effects.push(CoreEffect::QueryOption { name: name.into() });
                        }
                    }
                } else if self.pending.popupmenu.is_none() {
                    self.menu_shown_at_ms = None;
                } else if self.lifecycle.accepts_input()
                    && self
                        .pending
                        .options
                        .get("pumborder")
                        .and_then(OptionValue::as_str)
                        == Some("shadow")
                    && (!Arc::ptr_eq(&hl_attrs, &self.presented.hl_attrs)
                        || !Arc::ptr_eq(&self.pending.hl_groups, &self.presented.hl_groups)
                        || !Arc::ptr_eq(&self.pending.tabline, &self.presented.tabline))
                {
                    // PmenuShadow is not a UI highlight group. A :highlight edit can
                    // reuse an existing attribute, leaving only the chrome redraw.
                    for through in [false, true] {
                        effects.push(CoreEffect::QueryPopupShadow { through });
                    }
                }
                let mut scroll = self.presented.scroll.clone();
                for (&grid, &delta) in &self.pending.viewport_updates {
                    if delta != Some(0)
                        && self
                            .grid_paint(grid)
                            .is_some_and(|paint| paint.viewports.contains_key(&grid))
                    {
                        let moved = self.unpainted_scroll.entry(grid).or_insert(Some(0));
                        *moved = moved.zip(delta).and_then(|(a, b)| a.checked_add(b));
                    }
                    if self.environment.tuning.motion_mode
                        != crate::presentation::scene::MotionMode::None
                        && let Some(&next) = self.pending.viewports.get(&grid)
                        && let Some(motion) = ScrollMotion::viewport(&self.presented, grid, next)
                    {
                        scroll.insert(grid, motion);
                    }
                }
                self.pending.viewport_updates.clear();
                scroll.retain(|grid, motion| {
                    motion.active(self.environment.tuning)
                        && self.pending.grids.contains_key(grid)
                        && scroll_window(
                            &self.pending.placements,
                            &self.pending.external_windows,
                            *grid,
                        )
                        .is_some_and(|win| motion.matches(win))
                });
                // Before the first paint every earlier publication is outstanding.
                let backlog = self
                    .presented
                    .flush_index
                    .saturating_sub(self.painted.as_ref().map_or(0, |p| p.flush_index));
                if backlog >= crate::presentation::scene::LOAD_SHED_BACKLOG_THRESHOLD {
                    // End rather than pause the fade: recovery must not hide the menu again.
                    self.menu_shown_at_ms = None;
                }
                let mut feedback = FeedbackClock::default();
                feedback.reduce_motion = self.environment.reduce_motion;
                feedback.backlog = backlog;
                let mut next_frame = PresentedFrame {
                    feedback,
                    scroll,
                    menu_alpha: self.menu_alpha(),
                    tuning: self.environment.tuning,
                    role_fonts: Arc::clone(&self.presented.role_fonts),
                    source_palette: high_contrast.then(|| SourcePalette {
                        defaults: self.pending.default_colors,
                        attrs: Arc::clone(&self.pending.hl_attrs),
                    }),
                    high_contrast,
                    flush_index: next_flush,
                    editor_flush_index: self.presented.editor_flush_index + 1,
                    grids: Arc::clone(&self.pending.grids),
                    placements: Arc::clone(&self.pending.placements),
                    cursor: self.pending.cursor,
                    last_editor_cursor: self.pending.last_editor_cursor,
                    mode: self.pending.mode.clone(),
                    mode_idx: self.pending.mode_idx,
                    cursor_style: self.pending.resolved_cursor_style(),
                    language_map: self.presented.language_map,
                    cursor_visible: true,
                    tabline: Arc::clone(&self.pending.tabline),
                    terminals: Arc::clone(&self.presented.terminals),
                    buffer_metadata: Arc::clone(&self.buffer_metadata),
                    buffer_metadata_version: self.buffer_metadata_version,
                    ui2_windows: self.presented.ui2_windows,
                    split_buffers,
                    tab_snapshots: Arc::clone(&self.pending.tab_snapshots),
                    popupmenu: self.pending.popupmenu.clone(),
                    options: Arc::clone(&self.pending.options),
                    inherited_guifont: self.pending.inherited_guifont,
                    default_colors,
                    hl_attrs,
                    hl_groups: Arc::clone(&self.pending.hl_groups),
                    popup_shadows: self.presented.popup_shadows,
                    viewports: Arc::clone(&self.pending.viewports),
                    viewport_margins: Arc::clone(&self.pending.viewport_margins),
                    external_windows: Arc::clone(&self.pending.external_windows),
                    title: self.pending.title.clone(),
                    mouse_enabled: self.pending.mouse_enabled,
                    bell_count: self.pending.bell_count,
                    visual_bell_count: self.pending.visual_bell_count,
                    changed_cells,
                    ime: self.pending.ime.clone(),
                    sidebar_focus: self.pending.sidebar_focus.clone(),
                    last_sidebar_cancellation: self.presented.last_sidebar_cancellation,
                    busy: self.pending.busy,
                    disconnected: None,
                    editable: self.lifecycle.accepts_input(),
                };
                // A cancellation from Enter between redraw chunks belongs to this flush only.
                self.pending.sidebar_focus.cancelled = None;
                // Validate at flush: tab topology and visibility can change in either order.
                if let Some(target) = next_frame.sidebar_focus.focused {
                    let listed = next_frame.tabline.lists(target, &next_frame.options);
                    if !listed || next_frame.has_prompt() {
                        self.pending.sidebar_focus = SidebarFocus::default();
                        next_frame.sidebar_focus = SidebarFocus {
                            cancelled: (!listed).then_some(target),
                            ..SidebarFocus::default()
                        };
                    }
                }
                if let Some(target) = next_frame.sidebar_focus.cancelled {
                    next_frame.last_sidebar_cancellation = Some((next_flush, target));
                }
                self.unpainted_scroll
                    .retain(|grid, _| next_frame.viewports.contains_key(grid));
                self.external_paints.retain(|grid, old| {
                    old.external_windows.get(grid) == next_frame.external_windows.get(grid)
                });
                if next_frame.cursor != self.presented.cursor
                    || next_frame.mode_idx != self.presented.mode_idx
                    || next_frame.cursor_style != self.presented.cursor_style
                    || next_frame.busy != self.presented.busy
                {
                    self.cursor_epoch_ms = self.virtual_time_ms;
                }
                next_frame.cursor_visible = self.cursor_visible(&next_frame);
                // Redrawing highlights alone does not invalidate a signature's source.
                // Content edits and viewport replacement can change the available tail;
                // discard stale evidence and put that preview back in the lookup set.
                let invalid = |entry: &SplitBuffer| {
                    entry.inspection.is_some_and(|anchor| {
                        let source = next_frame
                            .placements
                            .values()
                            .find(|p| p.win == anchor.window);
                        source.is_none_or(|p| {
                            self.interrupted_geometry.contains(&p.grid)
                                || p.height != anchor.height
                                || next_frame
                                    .changed_cells
                                    .iter()
                                    .any(|&(grid, _, _)| grid == p.grid)
                                || next_frame
                                    .viewports
                                    .get(&p.grid)
                                    .is_none_or(|vp| vp.topline != anchor.topline)
                        })
                    })
                };
                if next_frame.split_buffers.values().any(invalid) {
                    Arc::make_mut(&mut next_frame.split_buffers).retain(|_, entry| !invalid(entry));
                    self.split_buffers_epoch = next_flush;
                    splits_changed = true;
                }
                let root_size =
                    |frame: &PresentedFrame| frame.grids.get(&1).map(|g| (g.width, g.height));
                let settle_geometry = std::mem::take(&mut self.settle_next_geometry)
                    || root_size(&self.presented) != root_size(&next_frame)
                    || self.presented.options.get("guifont") != next_frame.options.get("guifont")
                    // A grid reflow is never animated (NINA-SPEC-QBPHA3YR L39).
                    || self.grid_requests.values().any(Option::is_some);
                FeedbackClock::publish(
                    &self.presented,
                    self.painted.as_deref(),
                    &mut next_frame,
                    &mut self.seen_floats,
                    &self.interrupted_geometry,
                    settle_geometry,
                    self.left_button.is_some(),
                );
                if !settle_geometry {
                    FeedbackClock::publish_completion(
                        &self.presented,
                        &mut next_frame,
                        menu_opened,
                    );
                }
                self.interrupted_geometry.clear();
                let next_frame = Arc::new(next_frame);
                tracing::trace!(
                    flush = next_flush,
                    grids = next_frame.grids.len(),
                    placements = next_frame.placements.len(),
                    changed_cells = changed_count,
                    "published frame"
                );
                let old_frame = std::mem::replace(&mut self.presented, next_frame);
                if self.retry_eligible && self.has_fresh_cursor() {
                    self.activate_session(effects);
                } else if let Some(retained) = &mut self.retrying {
                    Arc::make_mut(retained).flush_index = next_flush;
                }
                if splits_changed
                    || (self.presented.feedback.inspection.is_some()
                        && self.presented.last_editor_cursor != old_frame.last_editor_cursor)
                {
                    self.query_split_buffers(effects);
                }
                self.sync_grid_sizes(effects);
                // Reclaim uniquely owned Grid buffers from the previous frame into `grid_pool`
                // so the next edit reuses existing cell capacity without OS malloc/free.
                if let Ok(owned_frame) = Arc::try_unwrap(old_frame)
                    && let Ok(old_grids) = Arc::try_unwrap(owned_frame.grids)
                {
                    for (_, grid_arc) in old_grids {
                        if self.grid_pool.len() >= MAX_POOLED_GRIDS {
                            break;
                        }
                        if let Ok(grid) = Arc::try_unwrap(grid_arc) {
                            self.grid_pool.push(grid);
                        }
                    }
                }
            }
        }
    }

    /// Whether metadata requested for the published frame is still outstanding:
    /// window buffers or optional buffer metadata. A view may briefly hold a
    /// paint for the reply, but must not wait for it indefinitely.
    #[must_use]
    pub fn awaiting_metadata(&self) -> bool {
        self.in_flight_split_buffers.is_some() || !self.in_flight_metadata.is_empty()
    }

    /// Last frame used by the native scene, absent before first paint or after retry.
    #[must_use]
    pub fn painted_frame(&self) -> Option<&PresentedFrame> {
        self.painted.as_deref()
    }

    /// Last paint on this grid's own surface, independent of covered windows.
    /// No snapshot exists before the surface's first paint.
    pub fn grid_paint(&self, grid: u64) -> Option<&PresentedFrame> {
        if self.presented.external_windows.contains_key(&grid) {
            self.external_paints.get(&grid).map(AsRef::as_ref)
        } else {
            self.painted_frame()
        }
    }

    fn pointer_frame(&self) -> &PresentedFrame {
        // Headless callers and older captures do not report native paint boundaries.
        self.painted_frame().unwrap_or(&self.presented)
    }

    // A hit stays in painted coordinates for inspection and replay. Only the RPC
    // uses the new viewport. Buffer line differences cannot account for folds or wraps.
    fn current_pointer_row(&self, grid: u64, row: u32) -> Option<u32> {
        let Some(&delta) = self.unpainted_scroll.get(&grid) else {
            return Some(row);
        };
        let rows = |frame: &PresentedFrame| {
            let margins = frame
                .viewport_margins
                .get(&grid)
                .copied()
                .unwrap_or_default();
            let height = frame.grids.get(&grid)?.height;
            Some(margins.top..height.saturating_sub(margins.bottom))
        };
        let painted = rows(self.grid_paint(grid)?)?;
        if !painted.contains(&row) {
            return Some(row);
        }
        let current = rows(&self.presented)?;
        let offset = i64::from(row - painted.start).checked_sub(delta?)?;
        let mapped = current.start.checked_add(u32::try_from(offset).ok()?)?;
        current.contains(&mapped).then_some(mapped)
    }

    fn forward_pointer(
        &mut self,
        hit: Option<HitTarget>,
        button: String,
        action: String,
        modifier: String,
        effects: &mut Vec<CoreEffect>,
    ) {
        self.last_hit_target = hit;
        let release = if button == "left" && action == "release" {
            self.left_button.take()
        } else {
            None
        };
        if release.is_some() {
            // A release can be processed before the redraw acknowledging the last drag.
            self.settle_next_geometry = true;
        }
        if !self.lifecycle.accepts_input() {
            if let SessionLifecycle::Disconnected { info } = &mut self.lifecycle {
                info.dropped_inputs += 1;
                Arc::make_mut(&mut self.presented).disconnected = Some(info.clone());
            }
            return;
        }
        let Some(target) = &self.last_hit_target else {
            return;
        };
        let HitTarget {
            grid,
            row,
            col,
            flush_index: flush,
            ..
        } = *target;
        // Never redirect a click to a different window reusing the grid, or clamp
        // an out-of-bounds click onto a newly resized grid. A click on a painted
        // single-grid editor also cannot be reused after tiling resumes.
        if self.presented.grid_window(grid) != target.win
            || (grid == 1
                && !self
                    .pointer_frame()
                    .placements
                    .values()
                    .any(|p| !p.floating)
                && self.presented.placements.values().any(|p| !p.floating))
            || self
                .presented
                .grids
                .get(&grid)
                .is_none_or(|g| g.cell(row, col).is_none())
        {
            tracing::debug!(
                flush,
                grid,
                row,
                col,
                "painted pointer target no longer addressable"
            );
            return;
        }
        let cell = CursorPosition { grid, row, col };
        let row = match action.as_str() {
            "press" | "drag" => {
                let Some(mapped) = self.current_pointer_row(grid, row) else {
                    tracing::debug!(flush, grid, row, "painted row scrolled out of view");
                    return;
                };
                mapped
            }
            // A stationary release must repeat the dispatched press/drag, not
            // synthesize movement when scrolloff shifts the viewport underneath it.
            "release" => release
                .filter(|(last, sent)| {
                    *last == cell && self.presented.grids[&grid].cell(*sent, col).is_some()
                })
                .map(|(_, sent)| sent)
                .or_else(|| self.current_pointer_row(grid, row))
                .unwrap_or(row),
            _ => row,
        };
        if button == "left" && matches!(action.as_str(), "press" | "drag") {
            self.left_button = Some((cell, row));
            Arc::make_mut(&mut self.presented).feedback.tiles = None;
        }
        tracing::debug!(flush, grid, row, col, "pointer click resolved");
        effects.push(CoreEffect::SendMouse {
            button,
            action,
            modifier,
            grid,
            row,
            col,
        });
    }

    fn completion_is_current(
        &self,
        item: usize,
        flush_index: usize,
        external_grid: Option<u64>,
        accept_generation: Option<u64>,
    ) -> bool {
        let painted = if let Some(grid) = external_grid {
            self.external_paints.get(&grid).map(AsRef::as_ref)
        } else {
            self.painted_frame()
        };
        let Some(painted) = painted.filter(|frame| frame.flush_index == flush_index) else {
            return false;
        };
        let Some(menu) = &painted.popupmenu else {
            return false;
        };
        Self::completion_surface(painted, menu) == external_grid
            && accept_generation.is_none_or(|generation| generation == menu.generation)
            && self.completion_target(
                item,
                menu.generation,
                external_grid,
                accept_generation.is_some(),
            )
    }

    fn completion_surface(frame: &PresentedFrame, menu: &PopupmenuState) -> Option<u64> {
        u64::try_from(menu.grid)
            .ok()
            .filter(|grid| frame.external_windows.contains_key(grid))
    }

    fn completion_target(
        &self,
        item: usize,
        generation: u64,
        external_grid: Option<u64>,
        accept: bool,
    ) -> bool {
        // Selection updates can scroll the same list. A new show or hide invalidates
        // its indices even before flush; accept must also still name the selected row.
        self.presented.popupmenu.as_ref().is_some_and(|menu| {
            let anchor = u64::try_from(menu.grid).ok();
            menu.generation == generation
                && Self::completion_surface(&self.presented, menu) == external_grid
                && anchor.is_none_or(|grid| {
                    self.presented.external_windows.get(&grid)
                        == self.pending.external_windows.get(&grid)
                })
        }) && self.pending.popupmenu.as_ref().is_some_and(|menu| {
            menu.generation == generation
                && item < menu.items.len()
                && (!accept || usize::try_from(menu.selected) == Ok(item))
        })
    }

    fn cancel_wheel(&mut self) {
        if !self.presented.scroll.is_empty() {
            Arc::make_mut(&mut self.presented)
                .scroll
                .retain(|_, motion| motion.outgoing().is_some());
        }
    }

    fn set_sidebar_focus(&mut self, target: Option<SidebarTarget>) {
        let frame = Arc::make_mut(&mut self.presented);
        self.pending.sidebar_focus = SidebarFocus {
            focused: target,
            ..SidebarFocus::default()
        };
        frame.sidebar_focus.clone_from(&self.pending.sidebar_focus);
        if target.is_some() {
            self.pending.ime.preedit = None;
            frame.ime.preedit = None;
        }
    }

    // Pending state may veto an activation, never supply a new target before flush.
    fn can_activate(&self, target: SidebarTarget) -> bool {
        self.presented
            .tabline
            .lists(target, &self.presented.options)
            && self.pending.tabline.lists(target, &self.pending.options)
    }

    fn picker_key(&mut self, key: SidebarKey, effects: &mut Vec<CoreEffect>) {
        let Some(current) = self.presented.sidebar_focus.focused else {
            return;
        };
        let prefix = self.pending.sidebar_focus.prefix.take();
        let count = match prefix {
            Some(SidebarPrefix::Count(n)) => n,
            _ => 0,
        };
        match key {
            SidebarKey::Digit(d @ 0..=9) => {
                let next = count.saturating_mul(10).saturating_add(u32::from(d));
                self.pending.sidebar_focus.prefix =
                    (next > 0).then_some(SidebarPrefix::Count(next));
            }
            SidebarKey::G if prefix != Some(SidebarPrefix::G) => {
                self.pending.sidebar_focus.prefix = Some(SidebarPrefix::G);
            }
            SidebarKey::Digit(_) | SidebarKey::Unbound => {}
            SidebarKey::Cancel | SidebarKey::Enter => {
                if key == SidebarKey::Enter {
                    self.apply_user_action(UserAction::SidebarActivate, effects);
                }
                if self.pending.sidebar_focus.focused.is_some() {
                    self.set_sidebar_focus(None);
                }
                return;
            }
            SidebarKey::First
            | SidebarKey::G
            | SidebarKey::Last
            | SidebarKey::Up
            | SidebarKey::Down => {
                let Some(index) = self.sidebar_items().position(|item| item == current) else {
                    self.set_sidebar_focus(None);
                    return;
                };
                let step = usize::try_from(count.max(1)).unwrap_or(usize::MAX);
                let last =
                    self.presented.sidebar_tabs().len() + self.presented.tabline.buffers.len() - 1;
                let next = match key {
                    SidebarKey::Down => index.saturating_add(step).min(last),
                    SidebarKey::Up => index.saturating_sub(step),
                    SidebarKey::Last => last,
                    _ => 0,
                };
                let target = self.sidebar_items().nth(next);
                self.set_sidebar_focus(target);
                return;
            }
        }
        Arc::make_mut(&mut self.presented).sidebar_focus.prefix = self.pending.sidebar_focus.prefix;
    }

    fn apply_user_action(&mut self, action: UserAction, effects: &mut Vec<CoreEffect>) {
        if self.retrying.is_some()
            && self.presented_frame().disconnected.is_some()
            && !matches!(action, UserAction::RequestClose)
        {
            return;
        }
        // Never redirect a pending command or operator to another buffer. Check
        // both sides of a flush; the RPC also guards changes not yet received.
        if matches!(
            action,
            UserAction::SelectBuffer { .. }
                | UserAction::SelectTab { .. }
                | UserAction::SidebarActivate
        ) {
            if self.presented.has_prompt() || self.pending.mode.starts_with("cmdline") {
                return;
            }
            if self.presented.mode == "operator" || self.pending.mode == "operator" {
                if self.lifecycle.accepts_input() {
                    effects.push(CoreEffect::ReportPendingOperator);
                }
                return;
            }
        }

        // A click or native action may refer to a card from an older paint.
        match action {
            UserAction::SelectTab { tab } if !self.can_activate(SidebarTarget::Tab(tab)) => return,
            UserAction::SelectBuffer { buffer }
                if !self.can_activate(SidebarTarget::Buffer(buffer)) =>
            {
                return;
            }
            _ => {}
        }

        // A slow clipboard read must not overtake input that can change its destination.
        if self.pending_paste.is_some()
            && !matches!(
                action,
                UserAction::RequestPaste
                    | UserAction::RequestClipboardRead
                    | UserAction::Resize { .. }
                    | UserAction::PointerMove { .. }
            )
        {
            self.pending_paste = None;
        }

        // Clicking an editor or opening a sidebar item directly returns key handling
        // to the editor. Merely focusing a sidebar item must not activate it.
        if self.pending.sidebar_focus.focused.is_some()
            && self.lifecycle.accepts_input()
            && match &action {
                UserAction::SelectBuffer { .. } | UserAction::SelectTab { .. } => true,
                UserAction::PointerClick { action, .. }
                | UserAction::PointerCellClick { action, .. } => {
                    action == "press" && self.presented.mouse_enabled
                }
                _ => false,
            }
        {
            self.set_sidebar_focus(None);
        }
        match action {
            // Motion reporting has its own option and does not require click handling.
            UserAction::PointerClick { ref button, .. }
            | UserAction::PointerCellClick { ref button, .. }
                if button == "move" && !self.presented.reports_mouse_move() => {}
            // Finish a gesture even if the press changed Nvim's mode and disabled the mouse.
            UserAction::PointerClick {
                ref action,
                ref button,
                ..
            }
            | UserAction::PointerCellClick {
                ref action,
                ref button,
                ..
            } if !self.presented.mouse_enabled && action != "release" && button != "move" => {}
            UserAction::KeyInput { keys } => {
                if self.lifecycle.accepts_input() {
                    self.restart_cursor_blink();
                    effects.push(CoreEffect::SendInput { keys });
                } else if let SessionLifecycle::Disconnected { info } = &mut self.lifecycle {
                    info.dropped_inputs += 1;
                    tracing::warn!(
                        session = %info.session_id,
                        dropped_inputs = info.dropped_inputs,
                        "dropped key input while disconnected"
                    );
                    Arc::make_mut(&mut self.presented).disconnected = Some(info.clone());
                }
            }
            UserAction::PointerMove {
                screen_col,
                screen_row,
            } => {
                self.pointer_pos = Some((screen_col, screen_row));
                self.last_hit_target = self.pointer_frame().hit_test(screen_col, screen_row);
            }
            UserAction::PointerClick {
                button,
                action,
                modifier,
                screen_col,
                screen_row,
            } => {
                self.pointer_pos = Some((screen_col, screen_row));
                let hit = self.pointer_frame().hit_test(screen_col, screen_row);
                self.forward_pointer(hit, button, action, modifier, effects);
            }
            UserAction::PointerCellClick {
                button,
                action,
                modifier,
                grid,
                row,
                col,
            } => {
                let hit = self
                    .grid_paint(grid)
                    .unwrap_or_else(|| self.pointer_frame())
                    .grid_cell_target(grid, row, col);
                self.forward_pointer(hit, button, action, modifier, effects);
            }
            UserAction::SelectCompletion {
                item,
                flush_index,
                external_grid,
            }
            | UserAction::AcceptCompletion {
                item,
                flush_index,
                external_grid,
                ..
            } => {
                let accept = match action {
                    UserAction::AcceptCompletion { generation, .. } => Some(generation),
                    _ => None,
                };
                if self.lifecycle.accepts_input()
                    && self.completion_is_current(item, flush_index, external_grid, accept)
                {
                    self.set_sidebar_focus(None);
                    effects.push(CoreEffect::SelectPopupmenuItem {
                        item,
                        accept: accept.is_some(),
                    });
                }
            }
            UserAction::AccessibleCompletion {
                item,
                generation,
                external_grid,
                accept,
            } => {
                if self.lifecycle.accepts_input()
                    && self.completion_target(item, generation, external_grid, accept)
                {
                    self.set_sidebar_focus(None);
                    effects.push(CoreEffect::SelectPopupmenuItem { item, accept });
                }
            }
            UserAction::Resize { columns, lines } => {
                Arc::make_mut(&mut self.presented)
                    .feedback
                    .settle_geometry();
                self.settle_next_geometry = true;
                self.environment.columns = columns;
                self.environment.lines = lines;
                if self.lifecycle.accepts_input() {
                    effects.push(CoreEffect::ResizeUi {
                        width: columns,
                        height: lines,
                    });
                }
            }
            UserAction::SelectTab { tab } => {
                if self.lifecycle.accepts_input() {
                    tracing::debug!(tab, "selecting tabpage by handle");
                    effects.push(CoreEffect::SetCurrentTabpage { tab });
                } else {
                    let lifecycle = self.lifecycle.kind();
                    tracing::warn!(tab, ?lifecycle, "dropped tab selection");
                }
            }
            UserAction::SelectBuffer { buffer } => {
                if self.lifecycle.accepts_input() {
                    tracing::debug!(buffer, "selecting buffer by handle");
                    effects.push(CoreEffect::SetCurrentBuf { buffer });
                } else {
                    let lifecycle = self.lifecycle.kind();
                    tracing::warn!(buffer, ?lifecycle, "dropped buffer selection");
                }
            }
            UserAction::HoverSplit { grid, win } => {
                let Some(painted) = self.painted_frame() else {
                    return;
                };
                let eligible = |frame: &PresentedFrame| {
                    frame.follows_pointer()
                        && frame
                            .placements
                            .get(&grid)
                            .is_some_and(|p| p.win == win && !p.floating && p.focusable)
                };
                if self.lifecycle.accepts_input()
                    && self.environment.focused
                    && self.left_button.is_none()
                    && painted.tabline.current_tab == self.presented.tabline.current_tab
                    && eligible(painted)
                    && eligible(&self.presented)
                {
                    effects.push(CoreEffect::FocusHoveredSplit { win });
                }
            }
            UserAction::FocusMainWindow { previous } => {
                if self.lifecycle.accepts_input()
                    && self.presented.active_external_window().is_some()
                    && let Some(tile) = self
                        .presented
                        .placements
                        .values()
                        .filter(|p| !p.floating && p.focusable)
                        .min_by_key(|p| (Some(p.win) != previous, p.screen_row, p.screen_col))
                {
                    effects.push(CoreEffect::SetCurrentWindow { win: tile.win });
                }
            }
            UserAction::FocusExternalWindow { grid, win } => {
                if self.lifecycle.accepts_input()
                    && self.presented.external_windows.get(&grid) == Some(&win)
                {
                    self.set_sidebar_focus(None);
                    if self.presented.active_external_window() != Some(win) {
                        effects.push(CoreEffect::SetCurrentWindow { win });
                    }
                }
            }
            UserAction::CloseExternalWindow { win } => {
                if self.lifecycle.accepts_input()
                    && self
                        .presented
                        .external_windows
                        .values()
                        .any(|&handle| handle == win)
                {
                    tracing::debug!(win, "closing external window");
                    effects.push(CoreEffect::CloseWindow { win });
                }
            }
            UserAction::ImePreedit { text } => {
                tracing::debug!(chars = text.chars().count(), "IME preedit updated");
                let next = if text.is_empty() { None } else { Some(text) };
                self.pending.ime.preedit.clone_from(&next);
                Arc::make_mut(&mut self.presented).ime.preedit = next;
            }
            UserAction::ImeCommit { text } => {
                tracing::debug!(chars = text.chars().count(), "IME composition committed");
                self.pending.ime.preedit = None;
                Arc::make_mut(&mut self.presented).ime.preedit = None;
                if self.lifecycle.accepts_input() && !text.is_empty() {
                    self.restart_cursor_blink();
                    // Escape `<` so literal committed text is never misparsed as key notation.
                    let escaped = text.replace('<', "<lt>");
                    effects.push(CoreEffect::SendInput { keys: escaped });
                }
            }
            UserAction::ImeCancel => {
                tracing::debug!("IME composition cancelled");
                // Cancelling composition clears preedit and inserts nothing into Nvim.
                self.pending.ime.preedit = None;
                Arc::make_mut(&mut self.presented).ime.preedit = None;
            }
            UserAction::CancelWheel => self.cancel_wheel(),
            UserAction::FocusChanged { focused } => {
                tracing::debug!(focused, "window focus changed");
                self.set_focused(focused);
                if !focused {
                    self.cancel_wheel();
                    // Loss of focus clears active IME composition so nothing leaks across focus.
                    self.pending.ime.preedit = None;
                    Arc::make_mut(&mut self.presented).ime.preedit = None;
                }
            }
            UserAction::EditorFocusChanged { focused } => {
                if !focused && self.left_button.take().is_some() {
                    self.settle_next_geometry = true;
                }
                if std::mem::replace(&mut self.editor_focused, focused) != focused
                    && matches!(
                        self.lifecycle,
                        SessionLifecycle::Active | SessionLifecycle::QuitPending
                    )
                {
                    effects.push(CoreEffect::SetUiFocus { focused });
                }
            }
            UserAction::RequestClipboardRead | UserAction::RequestPaste => {
                if self.lifecycle.accepts_input() {
                    let request_id = self.alloc_request_id();
                    tracing::debug!(request_id, "requesting clipboard read");
                    if matches!(action, UserAction::RequestPaste) {
                        // Request IDs remain monotonic across editor resets, even when
                        // reattaching to the same endpoint. Only the newest paste can land.
                        self.pending_paste = Some(request_id);
                    } else {
                        self.in_flight_clipboard.insert(request_id);
                    }
                    effects.push(CoreEffect::ClipboardRead { request_id });
                }
            }
            UserAction::SidebarFocusRequest => {
                tracing::debug!(
                    mode = %self.presented.mode,
                    pending_mode = %self.pending.mode,
                    prompt = self.presented.has_prompt(),
                    focused = self.presented.sidebar_focus.focused.is_some(),
                    "checking sidebar focus request"
                );
                // A request, never a toggle: already focused means nothing to do or report.
                if self.presented.sidebar_focus.focused.is_some() {
                    return;
                }
                match self.lifecycle {
                    SessionLifecycle::Active => {}
                    SessionLifecycle::QuitPending => {
                        effects.push(CoreEffect::ReportSidebarFocusRefused {
                            reason: SidebarFocusRefusal::QuitPending,
                        });
                        return;
                    }
                    _ => return,
                }
                // Never take the keyboard or the message area from a prompt (frozen spec L22).
                if self.presented.has_prompt() || self.pending.mode.starts_with("cmdline") {
                    return;
                }
                let line = &self.presented.tabline;
                let target = line
                    .buffers
                    .iter()
                    .find(|b| b.buffer == line.current_buffer)
                    .map(|b| SidebarTarget::Buffer(b.buffer))
                    .or_else(|| {
                        self.presented
                            .has_sidebar_tab(line.current_tab)
                            .then_some(SidebarTarget::Tab(line.current_tab))
                    });
                match target {
                    Some(target) => self.set_sidebar_focus(Some(target)),
                    None => effects.push(CoreEffect::ReportSidebarFocusRefused {
                        reason: SidebarFocusRefusal::NoTarget,
                    }),
                }
            }
            UserAction::SidebarKey { key } => {
                if self.lifecycle.accepts_input() {
                    self.picker_key(key, effects);
                }
            }
            UserAction::SidebarFocusToggle => {
                if !self.lifecycle.accepts_input() {
                    return;
                }
                let next = if self.presented.sidebar_focus.focused.is_some() {
                    tracing::debug!("sidebar keyboard focus released");
                    None
                } else {
                    let tabs = self.presented.sidebar_tabs();
                    let target = tabs
                        .iter()
                        .find(|tab| tab.tab == self.presented.tabline.current_tab)
                        .or_else(|| tabs.first())
                        .map(|tab| SidebarTarget::Tab(tab.tab))
                        .or_else(|| {
                            self.presented
                                .listed_buffers_in_sidebar_order()
                                .next()
                                .map(|buffer| SidebarTarget::Buffer(buffer.buffer))
                        });
                    tracing::debug!(focus = ?target, "sidebar keyboard focus entered");
                    target
                };
                self.set_sidebar_focus(next);
            }
            UserAction::SidebarFocusItem { target } => {
                if self.lifecycle.accepts_input()
                    && !self.presented.has_prompt()
                    && self.sidebar_items().any(|item| item == target)
                {
                    self.set_sidebar_focus(Some(target));
                }
            }
            UserAction::SidebarMove { delta } => {
                if !self.lifecycle.accepts_input() || delta == 0 {
                    return;
                }
                // Older captures encode wrapping movement rather than picker keys.
                let items: Vec<_> = self.sidebar_items().collect();
                if items.is_empty() {
                    return;
                }
                let current = self.pending.sidebar_focus.focused.unwrap_or(items[0]);
                let start = items.iter().position(|t| *t == current).unwrap_or(0);
                // Wrap around so the list is always fully reachable without a mouse. All
                // arithmetic is in `i128`, so no list length or delta can overflow on any target.
                let len = i128::try_from(items.len()).unwrap_or(i128::MAX);
                let start = i128::try_from(start).unwrap_or(0);
                let moved = (start + i128::from(delta)).rem_euclid(len);
                let Ok(moved) = usize::try_from(moved) else {
                    return;
                };
                let target = items[moved];
                tracing::debug!(focus = ?target, "sidebar keyboard focus moved");
                self.set_sidebar_focus(Some(target));
            }
            UserAction::SidebarJump { to_first } => {
                if !self.lifecycle.accepts_input() {
                    return;
                }
                let target = if to_first {
                    self.sidebar_items().next()
                } else {
                    self.sidebar_items().last()
                };
                let Some(target) = target else {
                    return;
                };
                tracing::debug!(focus = ?target, "sidebar keyboard focus jumped");
                self.set_sidebar_focus(Some(target));
            }
            UserAction::SidebarActivate => {
                if !self.lifecycle.accepts_input() {
                    return;
                }
                let Some(target) = self.pending.sidebar_focus.focused else {
                    return;
                };
                // Activate only if the handle is still listed; a stale focus (closed tab or
                // buffer) activates nothing instead of selecting a different object.
                if !self.can_activate(target) {
                    self.set_sidebar_focus(None);
                    self.pending.sidebar_focus.cancelled = Some(target);
                    tracing::debug!(focus = ?target, "sidebar focus target vanished");
                    return;
                }
                match target {
                    SidebarTarget::Tab(tab) => {
                        effects.push(CoreEffect::SetCurrentTabpage { tab });
                    }
                    SidebarTarget::Buffer(buffer) => {
                        effects.push(CoreEffect::SetCurrentBuf { buffer });
                    }
                }
            }
            UserAction::RequestClose => {
                if self.presented_frame().disconnected.is_some() && self.retrying.is_some() {
                    self.lifecycle = SessionLifecycle::Detached;
                    self.retrying = None;
                    effects.push(CoreEffect::DetachUi);
                    return;
                }
                if !self.lifecycle.accepts_input()
                    || self.lifecycle == SessionLifecycle::QuitPending
                {
                    return;
                }
                match &self.launch_mode {
                    LaunchMode::Attach { .. } => {
                        tracing::info!("detaching attached view from Neovim server");
                        self.lifecycle = SessionLifecycle::Detached;
                        Arc::make_mut(&mut self.presented).editable = false;
                        effects.push(CoreEffect::DetachUi);
                    }
                    LaunchMode::Owned { .. } => {
                        tracing::info!("requesting quit on owned Neovim session");
                        self.lifecycle = SessionLifecycle::QuitPending;
                        effects.push(CoreEffect::RequestQuit);
                    }
                }
            }
            UserAction::RequestRetry => {
                if let SessionLifecycle::Disconnected { info } = &self.lifecycle {
                    let mut info = info.clone();
                    tracing::info!(
                        session = %info.session_id,
                        dropped_inputs = info.dropped_inputs,
                        "retrying disconnected session cleanly"
                    );
                    let mut retained = self.presented_frame_arc();
                    self.reset_editor();
                    // Keep the old frame for display only. All target resolution sees fresh state.
                    info.retry_status = RetryStatus::Pending;
                    let offer = info.retry.clone();
                    Arc::make_mut(&mut retained).disconnected = Some(info);
                    self.retrying = Some(retained);
                    effects.push(CoreEffect::RetrySession { offer });
                }
            }
        }
    }

    fn reset_editor(&mut self) {
        // Only host observations and trace-wide counters survive replacement.
        let mut fresh = Self::new(
            self.launch_mode.clone(),
            self.environment.columns,
            self.environment.lines,
        );
        fresh.environment = self.environment.clone();
        fresh.layout_reported = self.layout_reported;
        fresh.system_background = self.system_background;
        fresh.editor_focused = self.editor_focused;
        fresh.virtual_time_ms = self.virtual_time_ms;
        fresh.resources = std::mem::take(&mut self.resources);
        fresh.next_request_id = self.next_request_id;
        fresh.popupmenu_generation = self.popupmenu_generation;
        fresh.last_clipboard_read = self.last_clipboard_read.take();
        fresh.buffer_metadata_version = self.buffer_metadata_version.wrapping_add(1);
        let frame = Arc::make_mut(&mut fresh.presented);
        frame.role_fonts = Arc::clone(&self.presented.role_fonts);
        frame.flush_index = self.presented.flush_index;
        frame.buffer_metadata_version = fresh.buffer_metadata_version;
        frame.tuning = self.environment.tuning;
        frame.high_contrast = self.environment.high_contrast;
        *self = fresh;
    }

    fn apply_async_completion(
        &mut self,
        completion: AsyncCompletion,
        effects: &mut Vec<CoreEffect>,
    ) {
        if matches!(
            self.lifecycle,
            SessionLifecycle::Disconnected { .. }
                | SessionLifecycle::Refused { .. }
                | SessionLifecycle::Detached
                | SessionLifecycle::ExitedCleanly
        ) {
            return;
        }
        match completion {
            AsyncCompletion::AttachedTile {
                win,
                row,
                col,
                width,
                height,
            } => {
                // A fresh frontend has no previous placement to reuse. Never
                // override a wire placement or publish an unfinished redraw.
                if !matches!(self.launch_mode, LaunchMode::Attach { .. })
                    || self.lifecycle != SessionLifecycle::Starting
                    || self.split_metadata_invalidated()
                    || !Arc::ptr_eq(&self.pending.placements, &self.presented.placements)
                {
                    return;
                }
                let Some((&grid, _)) = self.presented.viewports.iter().find(|&(grid, v)| {
                    *grid != 1
                        && v.win == win
                        && self.presented.grids.contains_key(grid)
                        && !self.presented.placements.contains_key(grid)
                        && !self.presented.external_windows.contains_key(grid)
                }) else {
                    return;
                };
                let tile = GridPlacement::tile(grid, win, row, col, width, height);
                Arc::make_mut(&mut self.pending.placements).insert(grid, tile);
                Arc::make_mut(&mut self.presented).placements =
                    Arc::clone(&self.pending.placements);
                self.pending.snapshot_dirty = true;
            }
            AsyncCompletion::ServerSize { columns, lines } => {
                if self.lifecycle == SessionLifecycle::Starting {
                    self.attach_size = Some((columns, lines));
                }
            }
            AsyncCompletion::TransportReady => {
                if self.lifecycle == SessionLifecycle::Starting {
                    effects.extend(self.begin_launch());
                }
            }
            AsyncCompletion::CheckingRestart => {
                self.pending_paste = None;
                self.lifecycle = SessionLifecycle::Starting;
                Arc::make_mut(&mut self.presented).editable = false;
            }
            AsyncCompletion::ConnectRequested { endpoint } => {
                self.launch_mode = LaunchMode::Attach { endpoint };
                self.reset_editor();
            }
            AsyncCompletion::RestartTransportReady => {
                if matches!(self.launch_mode, LaunchMode::Owned { .. }) {
                    self.reset_editor();
                    effects.extend(self.begin_launch());
                }
            }
            AsyncCompletion::UiAttached => {
                if matches!(self.lifecycle, SessionLifecycle::Starting) {
                    // For owned processes, startup prompts must be visible and answerable while
                    // eligibility is pending.
                    self.lifecycle = match self.launch_mode {
                        LaunchMode::Owned { .. } => SessionLifecycle::StartupPrompting,
                        LaunchMode::Attach { .. } => SessionLifecycle::Starting,
                    };
                    tracing::info!(
                        lifecycle = ?self.lifecycle.kind(),
                        "Neovim UI attached; starting eligibility check"
                    );
                    // The replacement draws now; startup prompts must not sit under a banner.
                    let presented = Arc::make_mut(&mut self.presented);
                    presented.disconnected = None;
                    presented.editable = self.lifecycle.accepts_input();
                    effects.push(CoreEffect::CheckEligibility);
                }
            }
            AsyncCompletion::StartupFailed { reason } => self.refuse(reason, effects),
            AsyncCompletion::EligibilityChecked { version, ui2 } => {
                self.nvim_version = Some(version.clone());
                if !version.is_supported() {
                    let reason = RefusalReason::UnsupportedVersion {
                        session: self.session_id(),
                        observed: version,
                        minimum: "0.13.0".to_string(),
                    };
                    self.refuse(reason, effects);
                    return;
                }
                match ui2 {
                    Ui2ProbeStatus::Active => {
                        tracing::info!(version = %version, "session eligible with ui2 active");
                        if self.retrying.is_some() && !self.has_fresh_cursor() {
                            self.retry_eligible = true;
                        } else {
                            self.activate_session(effects);
                        }
                    }
                    Ui2ProbeStatus::Inactive {
                        module_loaded,
                        reason,
                    } => {
                        self.refuse(
                            RefusalReason::Ui2Inactive {
                                session: self.session_id(),
                                module_loaded,
                                detail: reason,
                            },
                            effects,
                        );
                    }
                    Ui2ProbeStatus::Unverifiable { reason } => {
                        self.refuse(
                            RefusalReason::Ui2Unverifiable {
                                session: self.session_id(),
                                detail: reason,
                            },
                            effects,
                        );
                    }
                }
            }
            AsyncCompletion::Metadata { request_id, result } => {
                let Some(PendingMetadataRequest { buffer, epoch }) =
                    self.in_flight_metadata.remove(&request_id)
                else {
                    return;
                };
                let current_epoch = self.pending.tabline.epoch;
                let still_listed = self
                    .pending
                    .tabline
                    .buffers
                    .iter()
                    .any(|b| b.buffer == buffer);
                if !still_listed || epoch != current_epoch {
                    tracing::debug!(
                        request_id,
                        buffer,
                        request_epoch = epoch,
                        current_epoch,
                        still_listed,
                        succeeded = result.is_ok(),
                        "discarded stale optional buffer metadata reply"
                    );
                    if still_listed {
                        self.query_buffer_metadata(buffer, effects);
                    }
                    return;
                }
                let Ok(metadata) = result else {
                    // Optional data remains unchanged; do not loop on a failed current read.
                    tracing::debug!(
                        request_id,
                        buffer,
                        epoch,
                        "optional buffer metadata read failed"
                    );
                    return;
                };
                if self.buffer_metadata.get(&buffer) == Some(&metadata) {
                    return;
                }
                tracing::debug!(
                    request_id,
                    buffer,
                    epoch,
                    modified = metadata.modified,
                    "applied optional buffer metadata"
                );
                Arc::make_mut(&mut self.buffer_metadata).insert(buffer, metadata);
                self.buffer_metadata_version = self.buffer_metadata_version.wrapping_add(1);
                // A tabline_update can precede its flush by several RPC deliveries. Publish
                // early replies with that tabline, never against the previous row identities.
                if self.presented.tabline.epoch == epoch {
                    let presented = Arc::make_mut(&mut self.presented);
                    presented.buffer_metadata = Arc::clone(&self.buffer_metadata);
                    presented.buffer_metadata_version = self.buffer_metadata_version;
                }
            }
            AsyncCompletion::LanguageMap { active } => {
                if self.lifecycle.accepts_input() && self.presented.language_map != active {
                    let previous = self.presented.cursor_attr_id();
                    Arc::make_mut(&mut self.presented).language_map = active;
                    if self.presented.cursor_attr_id() != previous {
                        self.restart_cursor_blink();
                    }
                }
            }
            AsyncCompletion::Ui2Windows { windows } => {
                if self.lifecycle.accepts_input() && self.presented.ui2_windows != windows {
                    Arc::make_mut(&mut self.presented).ui2_windows = windows;
                }
            }
            AsyncCompletion::Terminal { buffer, update } => {
                use crate::terminal::{TerminalState, TerminalUpdate};
                if !self.lifecycle.accepts_input() {
                    return;
                }
                let mut terminal = match update {
                    TerminalUpdate::Opened(_) => TerminalState::default(),
                    TerminalUpdate::Removed => {
                        if self.presented.terminals.contains_key(&buffer) {
                            Arc::make_mut(&mut Arc::make_mut(&mut self.presented).terminals)
                                .remove(&buffer);
                        }
                        return;
                    }
                    _ => {
                        let Some(terminal) = self.presented.terminals.get(&buffer) else {
                            return;
                        };
                        terminal.clone()
                    }
                };
                terminal.apply(update);
                if self.presented.terminals.get(&buffer) != Some(&terminal) {
                    Arc::make_mut(&mut Arc::make_mut(&mut self.presented).terminals)
                        .insert(buffer, terminal);
                }
            }
            AsyncCompletion::SplitBuffers { epoch, result } => {
                if self.in_flight_split_buffers != Some(epoch) {
                    return;
                }
                self.in_flight_split_buffers = None;
                let edited_grids = std::mem::take(&mut self.split_query_edited_grids);
                if self.split_metadata_invalidated() {
                    // The next flush will publish the changed workspace and request fresh metadata.
                    return;
                }
                if self.split_buffers_epoch != epoch {
                    self.query_split_buffers(effects);
                } else if let Some(mut buffers) = result {
                    // A first reply can contain a source we didn't know to invalidate at flush.
                    // Keep unrelated metadata, but resample an inspection before lending its rows.
                    let count = buffers.len();
                    buffers.retain(|(_, entry)| {
                        entry.inspection.is_none_or(|anchor| {
                            !self
                                .presented
                                .placements
                                .values()
                                .any(|p| p.win == anchor.window && edited_grids.contains(&p.grid))
                        })
                    });
                    let resample = buffers.len() != count;
                    let listed_names: BTreeMap<_, _> = self
                        .presented
                        .tabline
                        .buffers
                        .iter()
                        .map(|b| (b.buffer, &b.name))
                        .collect();
                    for (_, entry) in &mut buffers {
                        if let Some(name) = listed_names.get(&entry.buffer) {
                            entry.name.clone_from(name);
                        }
                    }
                    let frame = Arc::make_mut(&mut self.presented);
                    let inspection = frame.feedback.inspection;
                    Arc::make_mut(&mut frame.split_buffers).extend(buffers);
                    FeedbackClock::update_inspection(inspection, frame, true);
                    if resample {
                        self.split_buffers_epoch = frame.flush_index;
                        self.query_split_buffers(effects);
                    }
                }
            }
            AsyncCompletion::InheritedGuifont { value } => {
                let unchanged = |options: &BTreeMap<String, OptionValue>| {
                    options.get("guifont").and_then(OptionValue::as_str) == Some(value.as_str())
                };
                self.pending.inherited_guifont = unchanged(&self.pending.options);
                Arc::make_mut(&mut self.presented).inherited_guifont =
                    self.pending.inherited_guifont && unchanged(&self.presented.options);
            }
            AsyncCompletion::PopupShadow { through, fill } => {
                Arc::make_mut(&mut self.presented).popup_shadows[usize::from(through)] = fill;
            }
            AsyncCompletion::OptionValue { name, value } => {
                if name == "pumborder"
                    && value.as_str() == Some("shadow")
                    && self.lifecycle.accepts_input()
                {
                    for through in [false, true] {
                        effects.push(CoreEffect::QueryPopupShadow { through });
                    }
                }
                tracing::debug!(option = %name, "applied public API option value");
                Arc::make_mut(&mut self.pending.options).insert(name.clone(), value.clone());
                // The reply is an independent observation, not a flush of pending redraw options.
                Arc::make_mut(&mut Arc::make_mut(&mut self.presented).options).insert(name, value);
            }
            AsyncCompletion::ClipboardRead { request_id, result } => {
                if self.in_flight_clipboard.remove(&request_id) {
                    self.last_clipboard_read = Some(result);
                } else {
                    // Old hosts used Err for both missing text and failures, so neither
                    // old captures nor callers can justify an alert from that string.
                    let outcome =
                        result.map_or(PasteClipboardOutcome::Empty, PasteClipboardOutcome::Text);
                    self.finish_paste_read(request_id, outcome, effects);
                }
            }
            AsyncCompletion::PasteClipboardRead {
                request_id,
                outcome,
            } => {
                self.finish_paste_read(request_id, outcome, effects);
            }
            AsyncCompletion::QuitResult { ok, error } => {
                if !matches!(self.launch_mode, LaunchMode::Owned { .. })
                    || !self.lifecycle.accepts_input()
                    || (!ok && self.lifecycle != SessionLifecycle::QuitPending)
                {
                    return;
                }
                if ok {
                    tracing::info!("owned Neovim session exited cleanly");
                    self.last_quit_error = None;
                    self.lifecycle = SessionLifecycle::ExitedCleanly;
                    Arc::make_mut(&mut self.presented).editable = false;
                } else {
                    tracing::info!(
                        refused = error.is_some(),
                        "owned quit declined by Neovim; continuing active session"
                    );
                    self.last_quit_error = error;
                    self.lifecycle = SessionLifecycle::Active;
                    Arc::make_mut(&mut self.presented).editable = true;
                }
            }
            AsyncCompletion::TransportLost { cause } => self.disconnect(cause, None),
            AsyncCompletion::TransportInterrupted { cause, dispatch } => {
                self.disconnect(cause, Some(dispatch));
            }
        }
    }

    fn finish_paste_read(
        &mut self,
        request_id: u64,
        outcome: PasteClipboardOutcome,
        effects: &mut Vec<CoreEffect>,
    ) {
        if self.pending_paste != Some(request_id) || !self.lifecycle.accepts_input() {
            return;
        }
        self.pending_paste = None;
        match outcome {
            PasteClipboardOutcome::Text(text) if !text.is_empty() => {
                effects.push(CoreEffect::Paste { text });
            }
            PasteClipboardOutcome::Failed => {
                effects.push(CoreEffect::PasteClipboardReadFailed { request_id });
            }
            _ => {}
        }
    }

    fn activate_session(&mut self, effects: &mut Vec<CoreEffect>) {
        if self.retrying.take().is_some() {
            self.painted = None;
            self.external_paints.clear();
        }
        self.retry_eligible = false;
        self.lifecycle = SessionLifecycle::Active;
        let own = (self.environment.columns, self.environment.lines);
        if self.attach_size.take().is_some_and(|size| size != own) {
            effects.push(CoreEffect::ResizeUi {
                width: own.0,
                height: own.1,
            });
        }
        Arc::make_mut(&mut self.presented).editable = true;
        effects.push(CoreEffect::ObserveUi2 { subscribe: true });
        self.query_split_buffers(effects);
        if self.editor_focused {
            effects.push(CoreEffect::SetUiFocus { focused: true });
        }
    }

    fn disconnect(&mut self, cause: DisconnectCause, dispatch: Option<InterruptedDispatch>) {
        // Clean exit or deliberate detach is NOT an unexpected disconnect.
        if matches!(
            self.lifecycle,
            SessionLifecycle::Detached
                | SessionLifecycle::ExitedCleanly
                | SessionLifecycle::Refused { .. }
        ) {
            return;
        }
        let session_id = self.session_id();
        let retry = match &self.launch_mode {
            LaunchMode::Attach { endpoint } => RetryOffer::RetryServer {
                endpoint: endpoint.clone(),
            },
            LaunchMode::Owned { executable, args } => RetryOffer::NewOwnedLaunch {
                executable: executable.clone(),
                args: args.clone(),
            },
        };
        // A replacement lost before eligibility is a failed retry of the original loss.
        let info = match self.fail_retry(cause.to_string()) {
            Some(info) => info,
            None => DisconnectInfo {
                session_id,
                cause,
                dispatch,
                retry,
                dropped_inputs: 0,
                retry_status: RetryStatus::Offered,
            },
        };
        // Cancel in-flight async work so late completions cannot leak across disconnects.
        self.in_flight_metadata.clear();
        self.in_flight_clipboard.clear();
        self.pending_paste = None;
        tracing::debug!("session disconnected unexpectedly");
        self.lifecycle = SessionLifecycle::Disconnected { info: info.clone() };
        let presented = Arc::make_mut(&mut self.presented);
        presented.disconnected = Some(info);
        presented.editable = false;
        // busy_start hid the cursor of a process that no longer exists. Leaving it
        // set would also mute the disconnect announcement indefinitely.
        presented.busy = false;
        presented.feedback.settle_geometry();
        // The picker's handles died with the process. Left in place, the ring kept
        // swallowing every key except the retry chord for a session that cannot act.
        self.set_sidebar_focus(None);
    }

    /// The selected executable (`nvim` for a `PATH` lookup) or server endpoint.
    fn session_id(&self) -> String {
        match &self.launch_mode {
            LaunchMode::Attach { endpoint } => endpoint.clone(),
            LaunchMode::Owned { executable, .. } => {
                executable.clone().unwrap_or_else(|| "nvim".to_string())
            }
        }
    }

    fn fail_retry(&mut self, detail: String) -> Option<DisconnectInfo> {
        let mut retained = self.retrying.take()?;
        self.retry_eligible = false;
        let frame = Arc::make_mut(&mut retained);
        frame.flush_index = self.presented.flush_index;
        let info = frame.disconnected.as_mut()?;
        info.retry_status = RetryStatus::Failed { detail };
        let info = info.clone();
        self.presented = retained;
        Some(info)
    }

    /// Refuses the session, or reports a failed retry while still offering recovery.
    fn refuse(&mut self, reason: RefusalReason, effects: &mut Vec<CoreEffect>) {
        if let Some(info) = self.fail_retry(reason.to_string()) {
            tracing::debug!("retry failed");
            self.lifecycle = SessionLifecycle::Disconnected { info };
        } else {
            let presented = Arc::make_mut(&mut self.presented);
            presented.editable = false;
            // Nina stops presenting this Nvim; its cursor-hide state must not mute the reason.
            presented.busy = false;
            self.lifecycle = SessionLifecycle::Refused {
                reason: reason.clone(),
            };
        }
        effects.push(CoreEffect::RefuseAndClose {
            reason,
            detach_only: matches!(self.launch_mode, LaunchMode::Attach { .. }),
        });
    }
}

fn float_coord_to_u32(coord: f64) -> u32 {
    if !coord.is_finite() || coord <= 0.0 {
        return 0;
    }
    if coord >= f64::from(u32::MAX) {
        return u32::MAX;
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to finite range [0.0, u32::MAX] above"
    )]
    let rounded = coord as u32;
    rounded
}
