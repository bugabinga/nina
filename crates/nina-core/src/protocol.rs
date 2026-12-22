//! Typed Neovim UI protocol events, version checks, and eligibility records.
//!
//! Event semantics follow the pinned Neovim v0.13.0 protocol documentation
//! (`runtime/doc/api-ui-events.txt` and `src/nvim/ui.c`).

use std::collections::BTreeMap;
use std::fmt;

use miette::Diagnostic;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Minimum Neovim version required by Nina (`0.13.0`).
pub const MIN_NVIM_MAJOR: u64 = 0;
/// Minimum Neovim minor version when major is 0 (`0.13.0`).
pub const MIN_NVIM_MINOR: u64 = 13;

/// Parsed Neovim version reported by `nvim_get_api_info`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NvimVersion {
    /// Major version component.
    pub major: u64,
    /// Minor version component.
    pub minor: u64,
    /// Patch version component.
    pub patch: u64,
    /// Whether Nvim reported this build as a prerelease.
    #[serde(default)]
    pub prerelease: bool,
}

impl NvimVersion {
    /// Creates a new [`NvimVersion`].
    pub const fn new(major: u64, minor: u64, patch: u64, prerelease: bool) -> Self {
        Self {
            major,
            minor,
            patch,
            prerelease,
        }
    }

    /// Returns `true` when this version meets Nina's minimum requirement (`>= 0.13.0`).
    pub const fn is_supported(&self) -> bool {
        self.major > MIN_NVIM_MAJOR
            || (self.major == MIN_NVIM_MAJOR && self.minor >= MIN_NVIM_MINOR)
    }
}

impl fmt::Display for NvimVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.prerelease {
            write!(f, "{}.{}.{}-dev", self.major, self.minor, self.patch)
        } else {
            write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
        }
    }
}

/// Result of inspecting whether Nvim's built-in `ui2` layer is actively handling messages/cmdline.
///
/// A loaded `vim._core.ui2` module is not proof of activation; callers must distinguish
/// [`Ui2ProbeStatus::Inactive`] from [`Ui2ProbeStatus::Unverifiable`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Ui2ProbeStatus {
    /// Confirmed active via protocol `ext_messages` and read-only `vim._core.ui2` inspection.
    Active,
    /// Confirmed inactive (module not loaded, disabled, or loaded without active UI attachment).
    Inactive {
        /// Whether `package.loaded['vim._core.ui2']` was present.
        module_loaded: bool,
        /// Human-readable reason explaining why ui2 is inactive.
        reason: String,
    },
    /// Activation could not be verified (e.g., restricted/failed probe or unexpected schema).
    Unverifiable {
        /// Human-readable reason explaining why verification failed.
        reason: String,
    },
}

/// Live worker whose failure can prevent opening a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Error)]
pub enum SessionWorker {
    /// Demultiplexes Neovim RPC input.
    #[error("RPC reader")]
    RpcReader,
    /// Connects to and verifies the selected Neovim server.
    #[error("attach worker")]
    Attach,
}

/// How a critical live worker failed, distinct from transport closure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Error)]
pub enum WorkerFailure {
    /// The OS did not create the worker.
    #[error("could not start")]
    Unavailable,
    /// The worker stopped unexpectedly after creation.
    #[error("stopped unexpectedly")]
    Stopped,
}

/// Reason Nina refused a session or failed to start/connect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Error, Diagnostic)]
pub enum RefusalReason {
    /// Nina could not establish a working transport for the selected session.
    #[error("Nina's {worker} {failure} for `{session}`")]
    #[diagnostic(
        code(nina::session::worker_failed),
        help("try opening the same session again; if this persists, report it as a Nina failure")
    )]
    WorkerFailed {
        /// Selected executable or server endpoint, without launch arguments.
        session: String,
        /// Worker that could not open the transport.
        worker: SessionWorker,
        /// Worker outcome, independent of OS diagnostic wording.
        failure: WorkerFailure,
    },
    /// Configured or `PATH`-resolved Nvim executable could not be launched.
    #[error("Could not start Nvim executable {executable:?}: {reason}")]
    #[diagnostic(
        code(nina::session::missing_executable),
        help("Check that the selected Nvim is executable, or that `nvim` is on PATH.")
    )]
    MissingExecutable {
        /// Selected executable path or `"nvim"` (when resolved on `PATH`).
        executable: String,
        /// OS error or launch diagnostic.
        reason: String,
    },
    /// Configured attach endpoint could not be reached.
    #[error("Could not connect to Nvim server {endpoint:?}: {reason}")]
    #[diagnostic(
        code(nina::session::unreachable_endpoint),
        help(
            "Check that Nvim is listening at the selected address and that you have access. \
             Nina did not start a replacement."
        )
    )]
    UnreachableEndpoint {
        /// Selected server endpoint.
        endpoint: String,
        /// Transport connection diagnostic.
        reason: String,
    },
    /// A process or endpoint answered, but the initial Nvim API handshake failed.
    #[error("Could not complete the Nvim API handshake with {session:?}")]
    #[diagnostic(
        code(nina::session::handshake_failed),
        help("Check that this is a responsive Nvim instance, then launch Nina again.")
    )]
    HandshakeFailed {
        /// Selected executable or endpoint.
        session: String,
    },
    /// Nvim answered the API handshake but did not accept Nina's UI attach request.
    #[error("Could not attach the Nina UI to Nvim at {session:?}")]
    #[diagnostic(
        code(nina::session::ui_attach_failed),
        help("Check the selected Nvim instance's UI setup and version, then launch Nina again.")
    )]
    UiAttachFailed {
        /// Selected executable or endpoint.
        session: String,
    },
    /// Connected Nvim is older than `0.13.0`.
    #[error("Nvim {observed} at {session:?} is too old for Nina")]
    #[diagnostic(
        code(nina::session::unsupported_version),
        help("install or point Nina at Neovim {minimum} or newer")
    )]
    UnsupportedVersion {
        /// Checked executable or server endpoint.
        #[serde(default)]
        session: String,
        /// Version reported by Nvim.
        observed: NvimVersion,
        /// Minimum required version string.
        minimum: String,
    },
    /// Connected Nvim does not have `ui2` active; Nina never enables it automatically.
    #[error("Nvim ui2 is inactive at {session:?}")]
    #[diagnostic(
        code(nina::session::ui2_inactive),
        help("enable ui2 in your Neovim config via `require('vim._core.ui2').enable({{}})`")
    )]
    Ui2Inactive {
        /// Checked executable or server endpoint.
        #[serde(default)]
        session: String,
        /// Whether `vim._core.ui2` was loaded in `package.loaded`.
        module_loaded: bool,
        /// Explanation of the inactive state.
        detail: String,
    },
    /// Nina could not verify whether `ui2` is active; refuses rather than guessing or enabling.
    #[error("Could not verify Nvim ui2 activation at {session:?}")]
    #[diagnostic(
        code(nina::session::ui2_unverifiable),
        help("ensure Neovim exposes `vim._core.ui2` and `option_set(ext_messages)` cleanly")
    )]
    Ui2Unverifiable {
        /// Checked executable or server endpoint.
        #[serde(default)]
        session: String,
        /// Explanation of why verification failed.
        detail: String,
    },
}

/// UI capabilities Nina requests in `nvim_ui_attach`.
///
/// Notice `ext_messages` is intentionally excluded: `ui2` subscribes to messages/cmdline inside
/// Nvim via `vim.ui_attach`, so Nina observes `ext_messages` via `option_set` rather than
/// requesting it itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiAttachOptions {
    /// Request 24-bit RGB attributes.
    pub rgb: bool,
    /// Request modern linegrid events.
    pub ext_linegrid: bool,
    /// Request per-window grids.
    pub ext_multigrid: bool,
    /// Request highlight provenance so UI cells can be distinguished from buffer text.
    #[serde(default)]
    pub ext_hlstate: bool,
    /// Request external tabline events.
    pub ext_tabline: bool,
    /// Request external completion popupmenu events.
    pub ext_popupmenu: bool,
}

impl Default for UiAttachOptions {
    fn default() -> Self {
        Self {
            rgb: true,
            ext_linegrid: true,
            ext_multigrid: true,
            ext_hlstate: true,
            ext_tabline: true,
            ext_popupmenu: true,
        }
    }
}

/// Typed scalar value used in `option_set` and highlight attribute payloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value")]
pub enum OptionValue {
    /// Boolean value.
    Bool(bool),
    /// Signed 64-bit integer value.
    Int(i64),
    /// UTF-8 string value.
    String(String),
    /// Fallback stringified representation for non-scalar values.
    Other(String),
}

impl OptionValue {
    /// Extracts a boolean value if this variant is [`OptionValue::Bool`].
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// Extracts a string value if this variant is [`OptionValue::String`].
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// Extracts an integer value if this variant is [`OptionValue::Int`].
    pub fn as_int(&self) -> Option<i64> {
        match self {
            Self::Int(i) => Some(*i),
            _ => None,
        }
    }
}

/// One cell entry in a `grid_line` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridLineCell {
    /// UTF-8 cell text (`""` for the right-hand continuation cell of a double-width glyph).
    pub text: String,
    /// Highlight attribute ID; when `None`, inherits the previous cell's `hl_id` in the same call.
    #[serde(default)]
    pub hl_id: Option<u64>,
    /// Repeat count including the first copy (`1` when omitted; `0` writes nothing).
    #[serde(default = "default_repeat")]
    pub repeat: u32,
}

fn default_repeat() -> u32 {
    1
}

/// Tab entry sent by `tabline_update`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabEntry {
    /// Persistent Neovim tabpage handle.
    pub tab: i64,
    /// Display name sent by Nvim (display string, not a key).
    pub name: String,
}

/// Listed buffer entry sent by `tabline_update`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BufferEntry {
    /// Neovim buffer handle (number).
    pub buffer: i64,
    /// Display name sent by Nvim (display string, not a key).
    pub name: String,
}

/// Completion item sent by `popupmenu_show`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PopupmenuItem {
    /// Inserted word.
    pub word: String,
    /// Single-letter or short kind label.
    pub kind: String,
    /// Extra menu text.
    pub menu: String,
    /// Detailed info text.
    pub info: String,
}

/// Cursor geometry reported by `mode_info_set`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CursorShape {
    /// Full-cell block cursor (e.g., normal/visual mode).
    #[default]
    Block,
    /// Vertical bar cursor (e.g., insert/cmdline mode).
    Vertical,
    /// Horizontal underline cursor (e.g., replace/operator-pending mode).
    Horizontal,
}

/// Per-mode cursor descriptor from `mode_info_set`.
///
/// Uses `attr_id` rather than deprecated `hl_id` per Neovim v0.13 protocol docs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeCursorInfo {
    /// Mode short name or display name.
    #[serde(default)]
    pub name: String,
    /// Style to apply while this mode is active.
    #[serde(flatten)]
    pub style: CursorStyle,
}

/// Cursor appearance and timing from `mode_info_set`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CursorStyle {
    /// Cursor shape for this mode.
    #[serde(default)]
    pub cursor_shape: CursorShape,
    /// Cell percentage width/height (`1..=100`, default `0` = unspecified).
    #[serde(default)]
    pub cell_percentage: u8,
    /// Highlight attribute ID for the cursor (`attr_id`).
    #[serde(default)]
    pub attr_id: u64,
    /// Language-map attribute. Explicit zero inverts the cell; absent uses the primary ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attr_id_lm: Option<u64>,
    /// Initial visible interval in milliseconds.
    #[serde(default)]
    pub blinkwait: u32,
    /// Visible interval in milliseconds after the initial wait.
    #[serde(default)]
    pub blinkon: u32,
    /// Hidden interval in milliseconds after the initial wait.
    #[serde(default)]
    pub blinkoff: u32,
}

impl CursorStyle {
    /// Whether all three blink intervals are nonzero, as required by `guicursor`.
    pub fn blinks(self) -> bool {
        self.blinkwait != 0 && self.blinkon != 0 && self.blinkoff != 0
    }

    /// Whether the cursor is visible this many milliseconds after a restart.
    pub fn visible_at(self, elapsed_ms: u64) -> bool {
        let wait = u64::from(self.blinkwait);
        let on = u64::from(self.blinkon);
        let off = u64::from(self.blinkoff);
        !self.blinks() || elapsed_ms < wait || (elapsed_ms - wait) % (off + on) >= off
    }
}

/// Resolved RGB highlight attributes from `hl_attr_define`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HlAttr {
    /// Optional 24-bit foreground RGB (`0xRRGGBB`).
    #[serde(default)]
    pub foreground: Option<u32>,
    /// Optional 24-bit background RGB (`0xRRGGBB`).
    #[serde(default)]
    pub background: Option<u32>,
    /// Optional 24-bit special/underline RGB (`0xRRGGBB`).
    #[serde(default)]
    pub special: Option<u32>,
    /// Bold text style.
    #[serde(default)]
    pub bold: bool,
    /// Italic text style.
    #[serde(default)]
    pub italic: bool,
    /// Single underline style.
    #[serde(default)]
    pub underline: bool,
    /// Curly underline style.
    #[serde(default)]
    pub undercurl: bool,
    /// Strikethrough text style.
    #[serde(default)]
    pub strikethrough: bool,
    /// Swap foreground and background colors.
    #[serde(default)]
    pub reverse: bool,
    /// Transparency percentage (`0..=100`); `None` inherits the surface setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blend: Option<u8>,
    /// Optional per-highlight GUI font family name.
    #[serde(default)]
    pub font: Option<String>,
}

impl HlAttr {
    /// Extracts typed highlight attributes from a raw `hl_attr_define` map.
    pub fn from_rgb_map(map: &BTreeMap<String, OptionValue>) -> Self {
        let color = |key: &str| -> Option<u32> {
            match map.get(key) {
                Some(OptionValue::Int(v)) => u32::try_from(*v).ok(),
                _ => None,
            }
        };
        let flag =
            |key: &str| -> bool { map.get(key).and_then(OptionValue::as_bool) == Some(true) };
        let font = match map.get("font") {
            Some(OptionValue::String(s)) if !s.is_empty() => Some(s.clone()),
            _ => None,
        };
        Self {
            foreground: color("foreground"),
            background: color("background"),
            special: color("special"),
            bold: flag("bold"),
            italic: flag("italic"),
            underline: flag("underline"),
            undercurl: flag("undercurl"),
            strikethrough: flag("strikethrough"),
            reverse: flag("reverse"),
            blend: color("blend").and_then(|value| u8::try_from(value.min(100)).ok()),
            font,
        }
    }
}

/// Ordered Neovim UI redraw event consumed by [`crate::state::SessionCore`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event")]
pub enum RedrawEvent {
    /// Resize or create a grid.
    GridResize {
        /// Grid handle (`1` is the default grid).
        grid: u64,
        /// Width in cells.
        width: u32,
        /// Height in cells.
        height: u32,
    },
    /// Clear all cells in a grid to spaces with default highlight (`0`).
    GridClear {
        /// Grid handle.
        grid: u64,
    },
    /// Destroy a grid.
    GridDestroy {
        /// Grid handle.
        grid: u64,
    },
    /// Write a contiguous run of cells on one grid row.
    GridLine {
        /// Grid handle.
        grid: u64,
        /// Zero-based row index.
        row: u32,
        /// Zero-based starting column.
        col_start: u32,
        /// Cell runs in left-to-right order.
        cells: Vec<GridLineCell>,
        /// Whether this row wraps onto the next row.
        #[serde(default)]
        wrap: bool,
    },
    /// Scroll a rectangular region inside a grid.
    ///
    /// Positive `rows` moves content upward inside `[top, bot)`.
    GridScroll {
        /// Grid handle.
        grid: u64,
        /// Top row (inclusive).
        top: u32,
        /// Bottom row (exclusive).
        bot: u32,
        /// Left column (inclusive).
        left: u32,
        /// Right column (exclusive).
        right: u32,
        /// Vertical scroll delta (positive moves region up).
        rows: i32,
        /// Horizontal scroll delta (always 0 in linegrid v0.13).
        #[serde(default)]
        cols: i32,
    },
    /// Set active cursor grid and position.
    GridCursorGoto {
        /// Grid handle containing the cursor.
        grid: u64,
        /// Zero-based cursor row.
        row: u32,
        /// Zero-based cursor column.
        col: u32,
    },
    /// Position a tiled window grid on the default grid.
    WinPos {
        /// Window grid handle.
        grid: u64,
        /// Neovim window handle.
        win: i64,
        /// Zero-based screen row on the default grid.
        start_row: u32,
        /// Zero-based screen column on the default grid.
        start_col: u32,
        /// Window width in cells.
        width: u32,
        /// Window height in cells.
        height: u32,
    },
    /// Position a floating window grid.
    WinFloatPos {
        /// Floating grid handle.
        grid: u64,
        /// Neovim window handle.
        win: i64,
        /// Anchor corner (`NW`, `NE`, `SW`, `SE`).
        anchor: String,
        /// Anchor grid handle.
        anchor_grid: u64,
        /// Anchor row in `anchor_grid`.
        anchor_row: f64,
        /// Anchor column in `anchor_grid`.
        anchor_col: f64,
        /// Nvim’s `mouse_enabled` flag, not keyboard focusability.
        focusable: bool,
        /// Layering z-index.
        zindex: u32,
        /// Composition index breaking z-index ties.
        #[serde(default)]
        compindex: Option<u32>,
        /// Final resolved screen row (v0.13+ compositor position).
        #[serde(default)]
        screen_row: Option<u32>,
        /// Final resolved screen column (v0.13+ compositor position).
        #[serde(default)]
        screen_col: Option<u32>,
    },
    /// Hide a window grid without destroying it (e.g., non-current tab).
    WinHide {
        /// Grid handle.
        grid: u64,
    },
    /// Close a window grid.
    WinClose {
        /// Grid handle.
        grid: u64,
    },
    /// Report visible buffer line range for a window grid.
    WinViewport {
        /// Grid handle.
        grid: u64,
        /// Neovim window handle.
        win: i64,
        /// First visible line (0-based).
        topline: u64,
        /// Line past last visible line.
        botline: u64,
        /// Current cursor line.
        curline: u64,
        /// Current cursor column.
        curcol: u64,
        /// Total buffer line count.
        #[serde(default)]
        line_count: Option<u64>,
        /// Approximate displayed-line scroll delta.
        #[serde(default)]
        scroll_delta: Option<i64>,
    },
    /// Report non-viewport margin cell counts (e.g., winbar).
    WinViewportMargins {
        /// Grid handle.
        grid: u64,
        /// Neovim window handle.
        win: i64,
        /// Top margin rows.
        top: u32,
        /// Bottom margin rows.
        bottom: u32,
        /// Left margin columns.
        left: u32,
        /// Right margin columns.
        right: u32,
    },
    /// UI option update (e.g., `ext_messages`, `guifont`, `linespace`).
    OptionSet {
        /// Option name.
        name: String,
        /// Option value.
        value: OptionValue,
    },
    /// Default RGB foreground, background, and special colors.
    DefaultColorsSet {
        /// Default foreground RGB (`0xRRGGBB`).
        fg: u32,
        /// Default background RGB (`0xRRGGBB`).
        bg: u32,
        /// Default special color RGB (`0xRRGGBB`).
        sp: u32,
    },
    /// Define or redefine a highlight attribute ID.
    HlAttrDefine {
        /// Highlight attribute ID.
        id: u64,
        /// RGB attribute map.
        rgb_attr: BTreeMap<String, OptionValue>,
        /// Whether detailed highlight state identifies the dedicated sign column.
        #[serde(default)]
        sign_column: bool,
    },
    /// Map a built-in highlight group name to an attribute ID.
    HlGroupSet {
        /// Built-in group name.
        name: String,
        /// Highlight attribute ID.
        id: u64,
    },
    /// Update mode cursor info capability flag and per-mode cursor table.
    ModeInfoSet {
        /// Whether cursor style info is enabled.
        cursor_style_enabled: bool,
        /// Mode cursor descriptors indexed by `mode_idx` from `mode_change`.
        #[serde(default)]
        modes: Vec<ModeCursorInfo>,
    },
    /// Switch active editor mode.
    ModeChange {
        /// Mode name (e.g., `normal`, `insert`, `cmdline_normal`).
        mode: String,
        /// Mode table index.
        mode_idx: u64,
    },
    /// Designate a grid as an external window.
    WinExternalPos {
        /// Grid handle.
        grid: u64,
        /// Neovim window handle.
        win: i64,
    },
    /// Update window/workspace title.
    SetTitle {
        /// Title string reported by Nvim.
        title: String,
    },
    /// Enable mouse forwarding.
    MouseOn,
    /// Disable mouse forwarding.
    MouseOff,
    /// Audible bell notification.
    Bell,
    /// Visual bell notification.
    VisualBell,
    /// External tabline payload with tabs and listed buffers.
    TablineUpdate {
        /// Current tabpage handle.
        current_tab: i64,
        /// Ordered tabpage list.
        tabs: Vec<TabEntry>,
        /// Current buffer handle (may be unlisted).
        current_buffer: i64,
        /// Listed buffers.
        buffers: Vec<BufferEntry>,
    },
    /// Show external completion popupmenu.
    PopupmenuShow {
        /// Completion items.
        items: Vec<PopupmenuItem>,
        /// Selected item index (`-1` when none).
        selected: i64,
        /// Anchor row.
        row: i64,
        /// Anchor column.
        col: i64,
        /// Anchor grid (`-1` for external cmdline).
        grid: i64,
    },
    /// Change selected item in external popupmenu.
    PopupmenuSelect {
        /// Selected item index (`-1` when none).
        selected: i64,
    },
    /// Hide external popupmenu.
    PopupmenuHide,
    /// Editor entered a busy state.
    BusyStart,
    /// Editor exited a busy state.
    BusyStop,
    /// Atomic presentation boundary: publish accumulated workspace changes.
    Flush,
    /// Unmodeled UI event preserved without crashing.
    Unknown {
        /// Event name sent by Nvim.
        name: String,
    },
}
