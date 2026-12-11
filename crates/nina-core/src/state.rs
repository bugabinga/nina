//! Deterministic session lifecycle, workspace presentation, hit testing,
//! and non-blocking metadata correlation.
//!
//! [`SessionCore`] is the single logical state machine shared by live sessions and offline
//! replay. It performs no I/O, never reads a wall clock, and never accesses OS resources:
//! every external observation enters via [`CoreInput`], and every requested side effect
//! leaves as a [`CoreEffect`].

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::config::LaunchMode;
use crate::protocol::{
    BufferEntry, NvimVersion, OptionValue, PopupmenuItem, RedrawEvent, RefusalReason, TabEntry,
    Ui2ProbeStatus, UiAttachOptions,
};

/// Cause of an unexpected session disconnect.
///
/// Explicitly distinguishes a known owned child exit from an unknown remote server state.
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

/// Disconnect metadata attached to a visibly disconnected, non-editable retained frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisconnectInfo {
    /// Human-readable session identifier (executable or server endpoint).
    pub session_id: String,
    /// Known child exit versus unknown server state.
    pub cause: DisconnectCause,
    /// Explicit recovery action offered to the user.
    pub retry: RetryOffer,
    /// Number of input events dropped after disconnection began.
    pub dropped_inputs: u64,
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
    /// Owned session requested `:quit` and is waiting for Nvim to accept or refuse (e.g. E37).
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridCell {
    /// UTF-8 cell text (`""` for wide-character continuation cells).
    pub text: String,
    /// Highlight attribute ID.
    pub hl_id: u64,
}

impl Default for GridCell {
    fn default() -> Self {
        Self {
            text: " ".to_string(),
            hl_id: 0,
        }
    }
}

/// Two-dimensional cell grid managed by linegrid events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grid {
    /// Width in cells.
    pub width: u32,
    /// Height in cells.
    pub height: u32,
    /// Row-major cells (`rows[row][col]`).
    pub rows: Vec<Vec<GridCell>>,
}

impl Grid {
    /// Creates a new grid filled with space cells.
    pub fn new(width: u32, height: u32) -> Self {
        let rows = (0..height)
            .map(|_| vec![GridCell::default(); width as usize])
            .collect();
        Self {
            width,
            height,
            rows,
        }
    }

    /// Resizes the grid, preserving existing cells within the overlapping rectangle.
    pub fn resize(&mut self, width: u32, height: u32) {
        let mut next = Vec::with_capacity(height as usize);
        for y in 0..height as usize {
            let mut row = Vec::with_capacity(width as usize);
            for x in 0..width as usize {
                let cell = self
                    .rows
                    .get(y)
                    .and_then(|r| r.get(x))
                    .cloned()
                    .unwrap_or_default();
                row.push(cell);
            }
            next.push(row);
        }
        self.width = width;
        self.height = height;
        self.rows = next;
    }

    /// Clears every cell to a space with default highlight ID `0`.
    pub fn clear(&mut self) {
        for row in &mut self.rows {
            for cell in row {
                cell.text.clear();
                cell.text.push(' ');
                cell.hl_id = 0;
            }
        }
    }

    /// Scrolls `[top, bot) x [left, right)` vertically by `rows` (positive moves content up).
    pub fn scroll(&mut self, top: u32, bot: u32, left: u32, right: u32, delta_rows: i32) {
        let top = (top as usize).min(self.height as usize);
        let bot = (bot as usize).min(self.height as usize);
        let left = (left as usize).min(self.width as usize);
        let right = (right as usize).min(self.width as usize);
        if top >= bot || left >= right || delta_rows == 0 {
            return;
        }
        if delta_rows > 0 {
            let shift = delta_rows.unsigned_abs() as usize;
            for dst in top..bot {
                let src = dst + shift;
                for col in left..right {
                    if src < bot {
                        let moved = self.rows[src][col].clone();
                        self.rows[dst][col] = moved;
                    } else {
                        self.rows[dst][col] = GridCell::default();
                    }
                }
            }
        } else {
            let shift = delta_rows.unsigned_abs() as usize;
            for dst in (top..bot).rev() {
                for col in left..right {
                    if dst >= top + shift {
                        let moved = self.rows[dst - shift][col].clone();
                        self.rows[dst][col] = moved;
                    } else {
                        self.rows[dst][col] = GridCell::default();
                    }
                }
            }
        }
    }

    /// Returns the cell at `(row, col)` if in bounds.
    pub fn cell(&self, row: u32, col: u32) -> Option<&GridCell> {
        self.rows.get(row as usize)?.get(col as usize)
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvironmentState {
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

/// Atomic presented frame published on `RedrawEvent::Flush` (and disconnect/refusal transitions).
///
/// Unflushed redraw updates remain in pending workspace state and never leak here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresentedFrame {
    /// Sequential flush number (`0` before the first flush).
    pub flush_index: usize,
    /// Deterministic map of live grids by handle.
    pub grids: BTreeMap<u64, Grid>,
    /// Deterministic map of visible window placements by grid handle.
    pub placements: BTreeMap<u64, GridPlacement>,
    /// Active cursor position if reported.
    pub cursor: Option<CursorPosition>,
    /// Active editor mode name.
    pub mode: String,
    /// Latest external tabline state.
    pub tabline: TablineState,
    /// Verified optional metadata keyed by listed buffer handle.
    pub buffer_metadata: BTreeMap<i64, BufferMetadata>,
    /// External completion popupmenu if visible.
    pub popupmenu: Option<PopupmenuState>,
    /// Observed UI options from `option_set`.
    pub options: BTreeMap<String, OptionValue>,
    /// Default RGB colors `(fg, bg, sp)` if received.
    pub default_colors: Option<(u32, u32, u32)>,
    /// Whether Nvim is currently busy.
    pub busy: bool,
    /// Non-`None` when the retained frame is visibly disconnected and read-only.
    pub disconnected: Option<DisconnectInfo>,
    /// Whether this frame currently accepts editing input.
    pub editable: bool,
}

impl PresentedFrame {
    /// Looks up a cell's text in `grid` at `(row, col)`.
    pub fn cell_text(&self, grid: u64, row: u32, col: u32) -> Option<&str> {
        self.grids
            .get(&grid)?
            .cell(row, col)
            .map(|c| c.text.as_str())
    }

    /// Resolves a screen-cell coordinate `(screen_col, screen_row)` to the frontmost hit target.
    ///
    /// Floating windows are checked highest `(zindex, compindex, grid)` first, followed by
    /// tiled `win_pos` grids, falling back to default grid `1`.
    pub fn hit_test(&self, screen_col: u32, screen_row: u32) -> Option<HitTarget> {
        let mut floats: Vec<&GridPlacement> =
            self.placements.values().filter(|p| p.floating).collect();
        floats.sort_by_key(|a| std::cmp::Reverse((a.zindex, a.compindex, a.grid)));

        for placement in floats {
            if let Some(hit) = self.hit_in_placement(placement, screen_col, screen_row) {
                return Some(hit);
            }
        }

        let mut tiled: Vec<&GridPlacement> =
            self.placements.values().filter(|p| !p.floating).collect();
        tiled.sort_by_key(|a| std::cmp::Reverse(a.grid));

        for placement in tiled {
            if let Some(hit) = self.hit_in_placement(placement, screen_col, screen_row) {
                return Some(hit);
            }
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
            cell_text: cell.text.clone(),
            is_wide_continuation,
            flush_index: self.flush_index,
        })
    }

    fn hit_in_placement(
        &self,
        placement: &GridPlacement,
        screen_col: u32,
        screen_row: u32,
    ) -> Option<HitTarget> {
        if screen_col < placement.screen_col || screen_row < placement.screen_row {
            return None;
        }
        let local_col = screen_col - placement.screen_col;
        let local_row = screen_row - placement.screen_row;
        if local_col >= placement.width || local_row >= placement.height {
            return None;
        }
        let grid = self.grids.get(&placement.grid)?;
        let cell = grid.cell(local_row, local_col)?;
        let is_wide_continuation = cell.text.is_empty()
            && local_col > 0
            && grid
                .cell(local_row, local_col - 1)
                .is_some_and(|prev| !prev.text.is_empty());
        Some(HitTarget {
            grid: placement.grid,
            win: Some(placement.win),
            row: local_row,
            col: local_col,
            cell_text: cell.text.clone(),
            is_wide_continuation,
            flush_index: self.flush_index,
        })
    }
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
    /// User resized the host window.
    Resize {
        /// New width in columns.
        columns: u16,
        /// New height in lines.
        lines: u16,
    },
    /// User requested reading the host clipboard (effect-based so replay never touches live OS clipboard).
    RequestClipboardRead,
    /// User requested closing the Nina window/view.
    RequestClose,
    /// User explicitly requested retrying after an unexpected disconnect.
    RequestRetry,
}

/// Asynchronous external observation entering [`SessionCore::step`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "completion")]
pub enum AsyncCompletion {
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
    /// Non-blocking metadata query finished (succeeded or failed).
    Metadata {
        /// Request ID originally emitted by [`CoreEffect::QueryMetadata`].
        request_id: u64,
        /// Resolved metadata or error string (failed reads never corrupt unrelated rows).
        result: Result<BufferMetadata, String>,
    },
    /// Host clipboard read completed (in replay, consumed directly from trace without OS access).
    ClipboardRead {
        /// Request ID originally emitted by [`CoreEffect::ClipboardRead`].
        request_id: u64,
        /// Clipboard text or error string.
        result: Result<String, String>,
    },
    /// Owned `:quit` request completed (either exited or refused, e.g., E37).
    QuitResult {
        /// `true` when Nvim accepted quit.
        ok: bool,
        /// Error string when Nvim refused quit (e.g., `"Vim(quit):E37: No write since last change"`).
        error: Option<String>,
    },
    /// Transport ended unexpectedly.
    TransportLost {
        /// Known child exit or unknown server state.
        cause: DisconnectCause,
    },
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
    /// Deterministic virtual frame tick (never wall clock).
    FrameTick {
        /// Elapsed milliseconds since previous tick.
        delta_ms: u64,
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
    /// Verify Nvim version (`>= 0.13`) and read-only `ui2` activation without enabling `ui2`.
    CheckEligibility,
    /// Forward keystrokes via `nvim_input`.
    SendInput {
        /// Neovim key notation string.
        keys: String,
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
    /// Request UI resize via `nvim_ui_try_resize`.
    ResizeUi {
        /// New width in columns.
        width: u16,
        /// New height in lines.
        height: u16,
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
    /// Request reading the host clipboard (must never touch live OS clipboard during replay).
    ClipboardRead {
        /// Unique request ID matched by [`AsyncCompletion::ClipboardRead`].
        request_id: u64,
    },
    /// Detach the attached UI cleanly (`nvim_ui_detach`), leaving the server untouched.
    DetachUi,
    /// Ask an owned Nvim session to quit (`:quit`), respecting unsaved edits.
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
    target: MetadataTarget,
    epoch: u64,
}

#[derive(Debug, Clone)]
struct PendingWorkspace {
    grids: BTreeMap<u64, Grid>,
    placements: BTreeMap<u64, GridPlacement>,
    cursor: Option<CursorPosition>,
    mode: String,
    tabline: TablineState,
    popupmenu: Option<PopupmenuState>,
    options: BTreeMap<String, OptionValue>,
    default_colors: Option<(u32, u32, u32)>,
    busy: bool,
}

impl PendingWorkspace {
    fn new() -> Self {
        Self {
            grids: BTreeMap::new(),
            placements: BTreeMap::new(),
            cursor: None,
            mode: "normal".to_string(),
            tabline: TablineState::default(),
            popupmenu: None,
            options: BTreeMap::new(),
            default_colors: None,
            busy: false,
        }
    }
}

/// Deterministic core state machine shared between live Nina sessions and offline replay.
#[derive(Debug, Clone)]
pub struct SessionCore {
    launch_mode: LaunchMode,
    lifecycle: SessionLifecycle,
    environment: EnvironmentState,
    virtual_time_ms: u64,
    resources: BTreeMap<String, Option<String>>,
    pending: PendingWorkspace,
    presented: PresentedFrame,
    buffer_metadata: BTreeMap<i64, BufferMetadata>,
    in_flight_metadata: BTreeMap<u64, PendingMetadataRequest>,
    in_flight_clipboard: BTreeSet<u64>,
    last_clipboard_read: Option<Result<String, String>>,
    last_quit_error: Option<String>,
    pointer_pos: Option<(u32, u32)>,
    last_hit_target: Option<HitTarget>,
    next_request_id: u64,
    nvim_version: Option<NvimVersion>,
}

impl SessionCore {
    /// Creates a new [`SessionCore`] in [`SessionLifecycle::Starting`].
    ///
    /// Call [`SessionCore::begin_launch`] to emit the initial [`CoreEffect::AttachUi`] effect.
    pub fn new(launch_mode: LaunchMode, initial_columns: u16, initial_lines: u16) -> Self {
        let environment = EnvironmentState {
            scale_factor_milli: 1000,
            focused: true,
            reduce_motion: false,
            columns: initial_columns,
            lines: initial_lines,
        };
        let presented = PresentedFrame {
            flush_index: 0,
            grids: BTreeMap::new(),
            placements: BTreeMap::new(),
            cursor: None,
            mode: "normal".to_string(),
            tabline: TablineState::default(),
            buffer_metadata: BTreeMap::new(),
            popupmenu: None,
            options: BTreeMap::new(),
            default_colors: None,
            busy: false,
            disconnected: None,
            editable: false,
        };
        Self {
            launch_mode,
            lifecycle: SessionLifecycle::Starting,
            environment,
            virtual_time_ms: 0,
            resources: BTreeMap::new(),
            pending: PendingWorkspace::new(),
            presented,
            buffer_metadata: BTreeMap::new(),
            in_flight_metadata: BTreeMap::new(),
            in_flight_clipboard: BTreeSet::new(),
            last_clipboard_read: None,
            last_quit_error: None,
            pointer_pos: None,
            last_hit_target: None,
            next_request_id: 1,
            nvim_version: None,
        }
    }

    /// Emits the initial attach effect for starting a session.
    pub fn begin_launch(&mut self) -> Vec<CoreEffect> {
        vec![CoreEffect::AttachUi {
            width: self.environment.columns,
            height: self.environment.lines,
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

    /// Returns the latest published [`PresentedFrame`].
    pub fn presented_frame(&self) -> &PresentedFrame {
        &self.presented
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

    /// Advances the state machine by one observed [`CoreInput`] and returns all outbound
    /// [`CoreEffect`] requests in deterministic order.
    pub fn step(&mut self, input: CoreInput) -> Vec<CoreEffect> {
        let mut effects = Vec::new();
        self.last_hit_target = None;

        match input {
            CoreInput::RedrawBatch { events } => {
                for event in events {
                    self.apply_redraw_event(event, &mut effects);
                }
            }
            CoreInput::UserAction { action } => {
                self.apply_user_action(action, &mut effects);
            }
            CoreInput::FrameTick { delta_ms } => {
                self.virtual_time_ms = self.virtual_time_ms.saturating_add(delta_ms);
            }
            CoreInput::EnvironmentChange {
                scale_factor_milli,
                focused,
                reduce_motion,
            } => {
                self.environment.scale_factor_milli = scale_factor_milli;
                self.environment.focused = focused;
                self.environment.reduce_motion = reduce_motion;
            }
            CoreInput::ResourceResolution { name, resolved } => {
                self.resources.insert(name, resolved);
            }
            CoreInput::AsyncCompletion { completion } => {
                self.apply_async_completion(completion, &mut effects);
            }
        }

        effects
    }

    /// Advances by one input while returning every [`PresentedFrame`] published by `Flush`
    /// events inside that step.
    pub fn step_collecting_flushes(
        &mut self,
        input: CoreInput,
    ) -> (Vec<CoreEffect>, Vec<PresentedFrame>) {
        let mut effects = Vec::new();
        let mut flushed = Vec::new();
        self.last_hit_target = None;

        match input {
            CoreInput::RedrawBatch { events } => {
                for event in events {
                    let is_flush = matches!(event, RedrawEvent::Flush);
                    self.apply_redraw_event(event, &mut effects);
                    if is_flush {
                        flushed.push(self.presented.clone());
                    }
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
                self.pending
                    .grids
                    .entry(grid)
                    .and_modify(|g| g.resize(width, height))
                    .or_insert_with(|| Grid::new(width, height));
            }
            RedrawEvent::GridClear { grid } => {
                if let Some(g) = self.pending.grids.get_mut(&grid) {
                    g.clear();
                }
            }
            RedrawEvent::GridDestroy { grid } => {
                self.pending.grids.remove(&grid);
                self.pending.placements.remove(&grid);
            }
            RedrawEvent::GridLine {
                grid,
                row,
                col_start,
                cells,
                wrap: _,
            } => {
                if let Some(g) = self.pending.grids.get_mut(&grid) {
                    let row_idx = row as usize;
                    if row_idx < g.rows.len() {
                        let mut col = col_start as usize;
                        let mut current_hl = 0u64;
                        for run in cells {
                            if let Some(hl) = run.hl_id {
                                current_hl = hl;
                            }
                            for _ in 0..run.repeat {
                                if col >= g.rows[row_idx].len() {
                                    break;
                                }
                                g.rows[row_idx][col] = GridCell {
                                    text: run.text.clone(),
                                    hl_id: current_hl,
                                };
                                col += 1;
                            }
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
                if let Some(g) = self.pending.grids.get_mut(&grid) {
                    g.scroll(top, bot, left, right, rows);
                }
            }
            RedrawEvent::GridCursorGoto { grid, row, col } => {
                self.pending.cursor = Some(CursorPosition { grid, row, col });
            }
            RedrawEvent::WinPos {
                grid,
                win,
                start_row,
                start_col,
                width,
                height,
            } => {
                self.pending.placements.insert(
                    grid,
                    GridPlacement {
                        grid,
                        win,
                        screen_row: start_row,
                        screen_col: start_col,
                        width,
                        height,
                        floating: false,
                        zindex: 0,
                        compindex: 0,
                        focusable: true,
                    },
                );
            }
            RedrawEvent::WinFloatPos {
                grid,
                win,
                anchor: _,
                anchor_grid,
                anchor_row,
                anchor_col,
                focusable,
                zindex,
                compindex,
                screen_row,
                screen_col,
            } => {
                let (width, height) = self
                    .pending
                    .grids
                    .get(&grid)
                    .map_or((0, 0), |g| (g.width, g.height));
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
                            base_row.saturating_add(float_coord_to_u32(anchor_row)),
                            base_col.saturating_add(float_coord_to_u32(anchor_col)),
                        )
                    };
                self.pending.placements.insert(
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
                    },
                );
            }
            RedrawEvent::WinHide { grid } | RedrawEvent::WinClose { grid } => {
                self.pending.placements.remove(&grid);
            }
            RedrawEvent::WinViewport { .. }
            | RedrawEvent::WinViewportMargins { .. }
            | RedrawEvent::HlAttrDefine { .. }
            | RedrawEvent::HlGroupSet { .. }
            | RedrawEvent::ModeInfoSet { .. }
            | RedrawEvent::Unknown { .. } => {}
            RedrawEvent::OptionSet { name, value } => {
                self.pending.options.insert(name, value);
            }
            RedrawEvent::DefaultColorsSet { fg, bg, sp } => {
                self.pending.default_colors = Some((fg, bg, sp));
            }
            RedrawEvent::ModeChange { mode, mode_idx: _ } => {
                self.pending.mode = mode;
            }
            RedrawEvent::TablineUpdate {
                current_tab,
                tabs,
                current_buffer,
                buffers,
            } => {
                let next_epoch = self.pending.tabline.epoch + 1;
                let listed_ids: BTreeSet<i64> = buffers.iter().map(|b| b.buffer).collect();

                // Prune cached metadata for removed/unlisted buffers so stale replies cannot linger.
                self.buffer_metadata
                    .retain(|buf_id, _| listed_ids.contains(buf_id));

                self.pending.tabline = TablineState {
                    epoch: next_epoch,
                    current_tab,
                    tabs,
                    current_buffer,
                    buffers: buffers.clone(),
                };

                // Issue non-blocking metadata reads for every listed buffer.
                for entry in buffers {
                    let request_id = self.alloc_request_id();
                    let target = MetadataTarget::Buffer {
                        buffer: entry.buffer,
                    };
                    self.in_flight_metadata.insert(
                        request_id,
                        PendingMetadataRequest {
                            target: target.clone(),
                            epoch: next_epoch,
                        },
                    );
                    effects.push(CoreEffect::QueryMetadata {
                        request_id,
                        target,
                        epoch: next_epoch,
                    });
                }
            }
            RedrawEvent::PopupmenuShow {
                items,
                selected,
                row,
                col,
                grid,
            } => {
                self.pending.popupmenu = Some(PopupmenuState {
                    items,
                    selected,
                    row,
                    col,
                    grid,
                });
            }
            RedrawEvent::PopupmenuSelect { selected } => {
                if let Some(pum) = &mut self.pending.popupmenu {
                    pum.selected = selected;
                }
            }
            RedrawEvent::PopupmenuHide => {
                self.pending.popupmenu = None;
            }
            RedrawEvent::BusyStart => {
                self.pending.busy = true;
            }
            RedrawEvent::BusyStop => {
                self.pending.busy = false;
            }
            RedrawEvent::Flush => {
                let next_flush = self.presented.flush_index + 1;
                self.presented = PresentedFrame {
                    flush_index: next_flush,
                    grids: self.pending.grids.clone(),
                    placements: self.pending.placements.clone(),
                    cursor: self.pending.cursor,
                    mode: self.pending.mode.clone(),
                    tabline: self.pending.tabline.clone(),
                    buffer_metadata: self.buffer_metadata.clone(),
                    popupmenu: self.pending.popupmenu.clone(),
                    options: self.pending.options.clone(),
                    default_colors: self.pending.default_colors,
                    busy: self.pending.busy,
                    disconnected: None,
                    editable: self.lifecycle.accepts_input(),
                };
            }
        }
    }

    fn apply_user_action(&mut self, action: UserAction, effects: &mut Vec<CoreEffect>) {
        match action {
            UserAction::KeyInput { keys } => {
                if self.lifecycle.accepts_input() {
                    effects.push(CoreEffect::SendInput { keys });
                } else if let SessionLifecycle::Disconnected { info } = &mut self.lifecycle {
                    info.dropped_inputs += 1;
                    self.presented.disconnected = Some(info.clone());
                }
            }
            UserAction::PointerMove {
                screen_col,
                screen_row,
            } => {
                self.pointer_pos = Some((screen_col, screen_row));
                self.last_hit_target = self.presented.hit_test(screen_col, screen_row);
            }
            UserAction::PointerClick {
                button,
                action,
                modifier,
                screen_col,
                screen_row,
            } => {
                self.pointer_pos = Some((screen_col, screen_row));
                let hit = self.presented.hit_test(screen_col, screen_row);
                self.last_hit_target.clone_from(&hit);
                if self.lifecycle.accepts_input() {
                    if let Some(target) = hit {
                        effects.push(CoreEffect::SendMouse {
                            button,
                            action,
                            modifier,
                            grid: target.grid,
                            row: target.row,
                            col: target.col,
                        });
                    }
                } else if let SessionLifecycle::Disconnected { info } = &mut self.lifecycle {
                    info.dropped_inputs += 1;
                    self.presented.disconnected = Some(info.clone());
                }
            }
            UserAction::Resize { columns, lines } => {
                self.environment.columns = columns;
                self.environment.lines = lines;
                if self.lifecycle.accepts_input() {
                    effects.push(CoreEffect::ResizeUi {
                        width: columns,
                        height: lines,
                    });
                }
            }
            UserAction::RequestClipboardRead => {
                if self.lifecycle.accepts_input() {
                    let request_id = self.alloc_request_id();
                    self.in_flight_clipboard.insert(request_id);
                    effects.push(CoreEffect::ClipboardRead { request_id });
                }
            }
            UserAction::RequestClose => {
                if !self.lifecycle.accepts_input() {
                    return;
                }
                match &self.launch_mode {
                    LaunchMode::Attach { .. } => {
                        self.lifecycle = SessionLifecycle::Detached;
                        self.presented.editable = false;
                        effects.push(CoreEffect::DetachUi);
                    }
                    LaunchMode::Owned { .. } => {
                        self.lifecycle = SessionLifecycle::QuitPending;
                        effects.push(CoreEffect::RequestQuit);
                    }
                }
            }
            UserAction::RequestRetry => {
                if let SessionLifecycle::Disconnected { info } = &self.lifecycle {
                    let offer = info.retry.clone();
                    // Reset pending/presented state cleanly; never replay stale input or claim saved edits.
                    self.pending = PendingWorkspace::new();
                    self.buffer_metadata.clear();
                    self.in_flight_metadata.clear();
                    self.in_flight_clipboard.clear();
                    self.last_quit_error = None;
                    self.lifecycle = SessionLifecycle::Starting;
                    self.presented.disconnected = None;
                    self.presented.editable = false;
                    effects.push(CoreEffect::RetrySession { offer });
                }
            }
        }
    }

    fn apply_async_completion(
        &mut self,
        completion: AsyncCompletion,
        effects: &mut Vec<CoreEffect>,
    ) {
        match completion {
            AsyncCompletion::UiAttached => {
                if matches!(self.lifecycle, SessionLifecycle::Starting) {
                    // For owned processes, startup prompts must be visible and answerable while
                    // eligibility is pending.
                    self.lifecycle = match self.launch_mode {
                        LaunchMode::Owned { .. } => SessionLifecycle::StartupPrompting,
                        LaunchMode::Attach { .. } => SessionLifecycle::Starting,
                    };
                    self.presented.editable = self.lifecycle.accepts_input();
                    effects.push(CoreEffect::CheckEligibility);
                }
            }
            AsyncCompletion::StartupFailed { reason } => {
                self.lifecycle = SessionLifecycle::Refused {
                    reason: reason.clone(),
                };
                self.presented.editable = false;
                effects.push(CoreEffect::RefuseAndClose {
                    reason,
                    detach_only: matches!(self.launch_mode, LaunchMode::Attach { .. }),
                });
            }
            AsyncCompletion::EligibilityChecked { version, ui2 } => {
                self.nvim_version = Some(version.clone());
                if !version.is_supported() {
                    let reason = RefusalReason::UnsupportedVersion {
                        observed: version,
                        minimum: "0.13.0".to_string(),
                    };
                    self.refuse(reason, effects);
                    return;
                }
                match ui2 {
                    Ui2ProbeStatus::Active => {
                        self.lifecycle = SessionLifecycle::Active;
                        self.presented.editable = true;
                    }
                    Ui2ProbeStatus::Inactive {
                        module_loaded,
                        reason,
                    } => {
                        self.refuse(
                            RefusalReason::Ui2Inactive {
                                module_loaded,
                                detail: reason,
                            },
                            effects,
                        );
                    }
                    Ui2ProbeStatus::Unverifiable { reason } => {
                        self.refuse(RefusalReason::Ui2Unverifiable { detail: reason }, effects);
                    }
                }
            }
            AsyncCompletion::Metadata { request_id, result } => {
                let Some(pending) = self.in_flight_metadata.remove(&request_id) else {
                    return;
                };
                let Ok(metadata) = result else {
                    // Failed read must not corrupt any buffer row.
                    return;
                };
                match pending.target {
                    MetadataTarget::Buffer { buffer } => {
                        // Accept the reply ONLY if this buffer handle is still present in the
                        // current listed tabline state and matches the request epoch.
                        let still_listed = self
                            .pending
                            .tabline
                            .buffers
                            .iter()
                            .any(|b| b.buffer == buffer);
                        if still_listed && pending.epoch == self.pending.tabline.epoch {
                            self.buffer_metadata.insert(buffer, metadata);
                            self.presented
                                .buffer_metadata
                                .clone_from(&self.buffer_metadata);
                        }
                    }
                }
            }
            AsyncCompletion::ClipboardRead { request_id, result } => {
                if self.in_flight_clipboard.remove(&request_id) {
                    self.last_clipboard_read = Some(result);
                }
            }
            AsyncCompletion::QuitResult { ok, error } => {
                if !matches!(self.lifecycle, SessionLifecycle::QuitPending) {
                    return;
                }
                if ok {
                    self.last_quit_error = None;
                    self.lifecycle = SessionLifecycle::ExitedCleanly;
                    self.presented.editable = false;
                } else {
                    self.last_quit_error = error;
                    self.lifecycle = SessionLifecycle::Active;
                    self.presented.editable = true;
                }
            }
            AsyncCompletion::TransportLost { cause } => {
                // Clean exit or deliberate detach is NOT an unexpected disconnect.
                if matches!(
                    self.lifecycle,
                    SessionLifecycle::Detached
                        | SessionLifecycle::ExitedCleanly
                        | SessionLifecycle::Refused { .. }
                ) {
                    return;
                }
                let (session_id, retry) = match &self.launch_mode {
                    LaunchMode::Attach { endpoint } => (
                        endpoint.clone(),
                        RetryOffer::RetryServer {
                            endpoint: endpoint.clone(),
                        },
                    ),
                    LaunchMode::Owned { executable, args } => (
                        executable.clone().unwrap_or_else(|| "nvim".to_string()),
                        RetryOffer::NewOwnedLaunch {
                            executable: executable.clone(),
                            args: args.clone(),
                        },
                    ),
                };
                let info = DisconnectInfo {
                    session_id,
                    cause,
                    retry,
                    dropped_inputs: 0,
                };
                // Cancel in-flight async work so late completions cannot leak across disconnects.
                self.in_flight_metadata.clear();
                self.in_flight_clipboard.clear();
                self.lifecycle = SessionLifecycle::Disconnected { info: info.clone() };
                self.presented.disconnected = Some(info);
                self.presented.editable = false;
            }
        }
    }

    fn refuse(&mut self, reason: RefusalReason, effects: &mut Vec<CoreEffect>) {
        self.lifecycle = SessionLifecycle::Refused {
            reason: reason.clone(),
        };
        self.presented.editable = false;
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
