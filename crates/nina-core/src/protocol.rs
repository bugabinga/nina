//! Typed Neovim UI protocol events, version checks, and eligibility records.
//!
//! Event semantics follow the pinned Neovim v0.13.0 protocol documentation
//! (`runtime/doc/api-ui-events.txt` and `src/nvim/ui.c`).

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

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

/// Reason Nina refused a session or failed to start/connect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RefusalReason {
    /// Configured or `PATH`-resolved Nvim executable could not be launched.
    MissingExecutable {
        /// Selected executable path or `"nvim"` (when resolved on `PATH`).
        executable: String,
        /// OS error or launch diagnostic.
        reason: String,
    },
    /// Configured attach endpoint could not be reached.
    UnreachableEndpoint {
        /// Selected server endpoint.
        endpoint: String,
        /// Transport connection diagnostic.
        reason: String,
    },
    /// Connected Nvim is older than `0.13.0`.
    UnsupportedVersion {
        /// Version reported by Nvim.
        observed: NvimVersion,
        /// Minimum required version string.
        minimum: String,
    },
    /// Connected Nvim does not have `ui2` active; Nina never enables it automatically.
    Ui2Inactive {
        /// Whether `vim._core.ui2` was loaded in `package.loaded`.
        module_loaded: bool,
        /// Explanation of the inactive state.
        detail: String,
    },
    /// Nina could not verify whether `ui2` is active; refuses rather than guessing or enabling.
    Ui2Unverifiable {
        /// Explanation of why verification failed.
        detail: String,
    },
}

impl fmt::Display for RefusalReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingExecutable { executable, reason } => {
                write!(f, "failed to start Nvim executable `{executable}`: {reason}")
            }
            Self::UnreachableEndpoint { endpoint, reason } => {
                write!(f, "failed to connect to Nvim server `{endpoint}`: {reason}")
            }
            Self::UnsupportedVersion { observed, minimum } => {
                write!(
                    f,
                    "unsupported Nvim version {observed}: Nina requires Nvim >= {minimum}"
                )
            }
            Self::Ui2Inactive {
                module_loaded,
                detail,
            } => {
                let loaded_note = if *module_loaded {
                    "module loaded but not active"
                } else {
                    "module not loaded"
                };
                write!(
                    f,
                    "Nvim ui2 is inactive ({loaded_note}): {detail}. Nina verifies ui2 and never enables it automatically."
                )
            }
            Self::Ui2Unverifiable { detail } => {
                write!(
                    f,
                    "Nvim ui2 activation is unverifiable: {detail}. Refusing session rather than enabling ui2."
                )
            }
        }
    }
}

impl std::error::Error for RefusalReason {}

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
        /// Whether pointer/focus can enter the float.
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
    },
    /// Map a built-in highlight group name to an attribute ID.
    HlGroupSet {
        /// Built-in group name.
        name: String,
        /// Highlight attribute ID.
        id: u64,
    },
    /// Update mode cursor info capability flag.
    ModeInfoSet {
        /// Whether cursor style info is enabled.
        cursor_style_enabled: bool,
    },
    /// Switch active editor mode.
    ModeChange {
        /// Mode name (e.g., `normal`, `insert`, `cmdline_normal`).
        mode: String,
        /// Mode table index.
        mode_idx: u64,
    },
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
