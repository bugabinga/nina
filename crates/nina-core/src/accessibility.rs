//! Platform-independent accessibility projection of published workspace scenes.

use crate::presentation::scene::{FloatRole, PresentationScene, Rect};
use crate::presentation::sidebar::Rgb;
use crate::presentation::sidebar::SidebarTarget;
use crate::state::PresentedFrame;
use serde::{Deserialize, Serialize};

/// Stable node keys. Window and sidebar identities never depend on display text.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum Id {
    /// Workspace root.
    Application,
    /// Tab list.
    Tabs,
    /// Tabpage handle.
    Tab(i64),
    /// Listed buffers.
    Buffers,
    /// Buffer handle.
    Buffer(i64),
    /// The composed editor when Nvim publishes no separate tiled windows.
    DefaultGrid,
    /// Cell position on the composed editor, with no known window handle.
    DefaultCursor,
    /// Tiled or floating window handle.
    Window(i64),
    /// Cell position child of this window handle.
    Cursor(i64),
    /// Completion list.
    Completion,
    /// Absolute completion index, independent of scrolling.
    Item(usize),
    /// Command accepting the completion item at this absolute index.
    Accept(usize),
    /// Session status.
    Banner,
}

/// Semantic role, independent of platform vocabulary.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Role {
    /// Workspace.
    Application,
    /// Tab strip.
    TabList,
    /// Selectable page.
    Tab,
    /// Buffer or completion list.
    ListBox,
    /// Selectable list entry.
    Option,
    /// Read-only grid.
    MultilineText,
    /// Grid position, not a byte offset.
    Cursor,
    /// Command or modal prompt.
    Dialog,
    /// Message or lifecycle error.
    Alert,
    /// Pager.
    Log,
    /// Nina-owned command.
    Button,
}

/// A contiguous highlight range in the node's UTF-8 value.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Style {
    /// Half-open byte offsets, excluding continuation cells.
    pub bytes: std::ops::Range<usize>,
    /// Highlight ID resolved against the same published frame.
    pub highlight: u64,
    /// Resolved text attributes with reverse already applied.
    pub attributes: crate::protocol::HlAttr,
}

/// One accessible object. Unknown metadata stays absent.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Node {
    /// Stable identity.
    pub id: Id,
    /// Semantic role.
    pub role: Role,
    /// Accessible name.
    pub name: String,
    /// Supplemental status that does not change the object's accessible name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Visible rows separated by newlines.
    pub value: String,
    /// Highlight ranges in value order.
    pub styles: Vec<Style>,
    /// Count of clipped cells through the last non-padding cell of each grid row.
    #[serde(default)]
    pub omitted_cells: u64,
    /// Selection state for selectable entries.
    pub selected: Option<bool>,
    /// Verified buffer modification state.
    pub modified: Option<bool>,
    /// Total lines or items, including those outside the viewport.
    pub count: Option<u64>,
    /// Focused child, if present.
    pub active: Option<Id>,
    /// Children in presentation order.
    pub children: Vec<Node>,
}

impl Node {
    fn new(id: Id, role: Role, name: impl Into<String>) -> Self {
        Self {
            id,
            role,
            name: name.into(),
            description: None,
            value: String::new(),
            styles: Vec::new(),
            omitted_cells: 0,
            selected: None,
            modified: None,
            count: None,
            active: None,
            children: Vec::new(),
        }
    }

    fn grid(
        &mut self,
        frame: &PresentedFrame,
        scene: &PresentationScene,
        grid: u64,
        win: i64,
        clip: GridClip,
        mut geometry: Option<&mut Vec<TextCell>>,
    ) {
        let Some(cells) = frame.grids.get(&grid) else {
            return;
        };
        self.count = frame.viewports.get(&grid).and_then(|v| v.line_count);
        let metrics = scene.grid_metrics(frame, grid);
        let cols = visible_cells(clip.rect.width, metrics.cell_width)
            .min(cells.width.saturating_sub(clip.start));
        let float = scene.floats.iter().find(|f| f.grid == grid);
        let role = crate::typography::Role::window(
            frame.split_buffers.get(&win).and_then(|buffer| buffer.kind),
            float.map(|surface| surface.role),
        );
        let base_face = frame
            .role_fonts
            .get(&role)
            .filter(|font| !font.families.is_empty())
            .map_or(scene.grid_face, |font| font.face);
        let tile = scene.windows.iter().find(|tile| tile.grid == grid);
        let viewport = if let Some(tile) = tile {
            tile.visible_bounds()
        } else {
            float.map_or(
                clip.rect,
                crate::presentation::scene::FloatingSurface::visible_rect,
            )
        };
        let rows = visible_cells(clip.rect.height, metrics.line_height)
            .min(cells.height.saturating_sub(clip.row));
        // Backing grids include unused trailing spaces, especially on ui2 surfaces.
        // Count through each row's last content cell, including wide continuations.
        self.omitted_cells = cells.rows_iter().map(|row| content_cols(row) as u64).sum();
        let word = scene.completion_word(grid);
        for row in 0..rows {
            let (source, start, len) = (clip.row + row, clip.start, cols);
            let source_cells = cells.row_slice(source).unwrap_or_default();
            let first_column = start;
            let content = content_cols(source_cells);
            let visible = content.saturating_sub(start as usize).min(len as usize);
            self.omitted_cells = self.omitted_cells.saturating_sub(visible as u64);
            let span = word.filter(|w| w.row == source);
            let mut previous_background = None;
            if row != 0 {
                self.value.push('\n');
            }
            for (col, cell) in source_cells
                .iter()
                .enumerate()
                .skip(start as usize)
                .take(len as usize)
            {
                if cell.text.is_empty() {
                    continue;
                }
                let background = span
                    .filter(|w| (w.start as usize..w.end as usize).contains(&col))
                    .map(|w| w.background);
                let start = self.value.len();
                self.value.push_str(&cell.text);
                if let Some(output) = geometry.as_mut() {
                    let column = u32::try_from(col).unwrap_or(u32::MAX);
                    let bounds = if let Some(tile) = tile {
                        tile.painted_cell_rect(source, column, metrics)
                    } else {
                        let x = clip.rect.x
                            + crate::presentation::scene::row_px(
                                column.saturating_sub(first_column),
                                metrics.cell_width,
                            );
                        let y = clip.rect.y
                            + crate::presentation::scene::row_px(row, metrics.line_height);
                        Some(Rect::new(x, y, metrics.cell_width, metrics.line_height))
                    };
                    if let Some(mut bounds) = bounds {
                        if source_cells.get(col + 1).is_some_and(|c| c.text.is_empty()) {
                            bounds.width *= 2.0;
                        }
                        let right = (bounds.x + bounds.width).min(viewport.x + viewport.width);
                        let bottom = (bounds.y + bounds.height).min(viewport.y + viewport.height);
                        bounds.x = bounds.x.max(viewport.x);
                        bounds.y = bounds.y.max(viewport.y);
                        bounds.width = right - bounds.x;
                        bounds.height = bottom - bounds.y;
                        if bounds.width > 0.0 && bounds.height > 0.0 {
                            output.push(TextCell {
                                bytes: start..self.value.len(),
                                bounds,
                            });
                        }
                    }
                }
                let mergeable = previous_background.replace(background) == Some(background);
                self.style(
                    frame,
                    scene,
                    (base_face, cell.hl_id, start, mergeable),
                    |attributes| {
                        attributes.background.get_or_insert(clip.background.0);
                        if attributes.reverse {
                            std::mem::swap(&mut attributes.foreground, &mut attributes.background);
                            attributes.reverse = false;
                        } else if let Some(bg) = background {
                            attributes.background = Some(bg.0);
                        }
                        if clip.dimmed {
                            let dim = |rgb| Rgb(rgb).inactive(scene.default_bg).0;
                            attributes.foreground = attributes.foreground.map(dim);
                            attributes.background = attributes.background.map(dim);
                            attributes.special = attributes.special.map(dim);
                        }
                    },
                );
            }
        }
        if let Some(c) = frame.cursor.filter(|c| c.grid == grid) {
            let id = if self.id == Id::DefaultGrid {
                Id::DefaultCursor
            } else {
                Id::Cursor(win)
            };
            self.active = Some(id);
            self.children.push(Self::new(
                id,
                Role::Cursor,
                format!(
                    "Row {}, column {}",
                    u64::from(c.row) + 1,
                    u64::from(c.col) + 1
                ),
            ));
        }
    }

    /// Extends the last style over `start..` when `mergeable` and contiguous with the same
    /// highlight, else resolves the highlight against `face` and the default foreground.
    fn style(
        &mut self,
        frame: &PresentedFrame,
        scene: &PresentationScene,
        (face, highlight, start, mergeable): (crate::font::GridFace, u64, usize, bool),
        adjust: impl FnOnce(&mut crate::protocol::HlAttr),
    ) {
        if let Some(last) = self.styles.last_mut()
            && mergeable
            && last.highlight == highlight
            && last.bytes.end == start
        {
            last.bytes.end = self.value.len();
            return;
        }
        let mut attributes = frame.hl_attrs.get(&highlight).cloned().unwrap_or_default();
        let face = face.highlighted(Some(&attributes));
        attributes.bold = face.bold;
        attributes.italic = face.italic;
        attributes.foreground.get_or_insert(scene.default_fg.0);
        adjust(&mut attributes);
        self.styles.push(Style {
            attributes,
            bytes: start..self.value.len(),
            highlight,
        });
    }

    /// Appends the default-grid cells Nvim drew for this window as one more row.
    fn status_row(
        &mut self,
        frame: &PresentedFrame,
        scene: &PresentationScene,
        (row, columns): (u32, std::ops::Range<u32>),
        mut geometry: Option<&mut Vec<TextCell>>,
    ) {
        let Some(cells) = frame.grids.get(&1).and_then(|grid| grid.row_slice(row)) else {
            return;
        };
        let mut separated = self.value.is_empty();
        let metrics = scene.metrics;
        let columns = columns.start as usize..(columns.end as usize).min(cells.len());
        for col in columns {
            let cell = &cells[col];
            if cell.text.is_empty() {
                continue;
            }
            if !std::mem::replace(&mut separated, true) {
                self.value.push('\n');
            }
            let start = self.value.len();
            self.value.push_str(&cell.text);
            if let Some(output) = geometry.as_mut() {
                let column = u32::try_from(col).unwrap_or(u32::MAX);
                let mut bounds = Rect::new(
                    scene.editor_rect.x
                        + crate::presentation::scene::row_px(column, metrics.cell_width),
                    scene.editor_rect.y
                        + crate::presentation::scene::row_px(row, metrics.line_height),
                    metrics.cell_width,
                    metrics.line_height,
                );
                if cells.get(col + 1).is_some_and(|c| c.text.is_empty()) {
                    bounds.width *= 2.0;
                }
                output.push(TextCell {
                    bytes: start..self.value.len(),
                    bounds,
                });
            }
            // Grid 1 is painted undimmed in the grid face over the default background.
            self.style(
                frame,
                scene,
                (scene.grid_face, cell.hl_id, start, true),
                |attributes| {
                    attributes.background.get_or_insert(scene.default_bg.0);
                    if attributes.reverse {
                        std::mem::swap(&mut attributes.foreground, &mut attributes.background);
                        attributes.reverse = false;
                    }
                },
            );
        }
    }
}

/// Default-grid rows Nvim draws as a window's status line, as `(window, row, columns)`.
///
/// Nvim reports no status placement, so this applies v0.13 layout rules to Nvim's own
/// `win_pos` placements, `'laststatus'` and `'cmdheight'`: a status line sits at
/// `W_ENDROW` unless the window reaches the command line (statusline.c, window.c
/// `last_status_rec`), and a global one belongs to the current window. Vertical and
/// horizontal separators only repeat `'fillchars'` and are not attributed. Returns nothing
/// while `'laststatus'` is unknown. Both options arrive through `OptionSet`, so a change
/// made with `:noautocmd` or `'eventignore'` leaves them stale until the next report, and a
/// stale low `'cmdheight'` can attribute a command-line row to a bottom window.
fn status_rows(frame: &PresentedFrame, cmdheight: u32) -> Vec<(i64, u32, std::ops::Range<u32>)> {
    use crate::protocol::OptionValue;
    let (Some(OptionValue::Int(laststatus)), Some(grid)) =
        (frame.options.get("laststatus"), frame.grids.get(&1))
    else {
        return Vec::new();
    };
    let Some(command_row) = grid.height.checked_sub(cmdheight) else {
        return Vec::new();
    };
    let window = |grid: u64| {
        frame
            .placements
            .get(&grid)
            .map(|p| p.win)
            .filter(|&win| frame.ui2_windows.role(win).is_none())
    };
    if *laststatus == 3 {
        // statusline.c draws the global status line for curwin, which the command line
        // does not change.
        let current = frame
            .cursor
            .and_then(|c| window(c.grid))
            .or_else(|| frame.last_editor_cursor.and_then(|c| window(c.grid)));
        return current
            .zip(command_row.checked_sub(1))
            .map(|(win, row)| (win, row, 0..grid.width))
            .into_iter()
            .collect();
    }
    frame
        .placements
        .values()
        .filter(|p| !p.floating && !frame.external_windows.contains_key(&p.grid))
        .filter_map(|p| {
            let row = p.screen_row + p.height;
            (row < command_row).then(|| (p.win, row, p.screen_col..p.screen_col + p.width))
        })
        .collect()
}

fn content_cols(row: &[crate::state::GridCell]) -> usize {
    row.iter()
        .rposition(|cell| cell.text != " ")
        .map_or(0, |i| i + 1)
}

#[derive(Clone, Copy)]
struct GridClip {
    dimmed: bool,
    rect: Rect,
    row: u32,
    start: u32,
    background: Rgb,
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "nonnegative layout extents rounded up to include partially painted cells"
)]
fn visible_cells(extent: f32, step: f32) -> u32 {
    (extent / step).ceil() as u32
}

/// Visible completion options for the surface that owns the supplied layout.
pub fn completion(
    frame: &PresentedFrame,
    layout: Option<&crate::presentation::scene::PopupmenuSurface>,
) -> Option<Node> {
    if let (Some(menu), Some(layout)) = (&frame.popupmenu, layout) {
        let mut list = Node::new(
            Id::Completion,
            Role::ListBox,
            format!("Completion, {} items", menu.items.len()),
        );
        list.count = Some(menu.items.len() as u64);
        for (i, item) in menu
            .items
            .iter()
            .enumerate()
            .skip(layout.scroll_top)
            .take(layout.visible_rows)
        {
            let name = [&item.word, &item.kind, &item.menu]
                .into_iter()
                .map(String::as_str)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(", ");
            let mut option = Node::new(Id::Item(i), Role::Option, name);
            option.selected = Some(usize::try_from(menu.selected) == Ok(i));
            if option.selected == Some(true) {
                list.active = Some(option.id);
            }
            list.children.push(option);
        }
        return Some(list);
    }
    None
}

/// Command accepting the selected visible option of `list`, kept out of the list so
/// platform selection never commits. Absent unless the frame accepts editing.
pub fn completion_accept(frame: &PresentedFrame, list: &Node) -> Option<Node> {
    let option = list
        .children
        .iter()
        .find(|option| Some(option.id) == list.active && frame.editable)?;
    let Id::Item(index) = option.id else {
        return None;
    };
    Some(Node::new(
        Id::Accept(index),
        Role::Button,
        format!("Accept {}", option.name),
    ))
}

/// Native text for a separately framed grid. It must not also appear in the main window.
/// Returns nothing once Nvim hides the grid or changes its placement.
pub fn external_window(
    frame: &PresentedFrame,
    scene: &PresentationScene,
    grid: u64,
    rect: Rect,
) -> Option<Node> {
    external_window_with_cells(frame, scene, grid, rect, None)
}

/// Like [`external_window`], reporting each exposed cell's UTF-8 start and logical bounds.
pub fn external_window_with_cells(
    frame: &PresentedFrame,
    scene: &PresentationScene,
    grid: u64,
    rect: Rect,
    geometry: Option<&mut Vec<TextCell>>,
) -> Option<Node> {
    let win = *frame.external_windows.get(&grid)?;
    let mut node = Node::new(Id::Window(win), Role::MultilineText, "External editor");
    node.grid(
        frame,
        scene,
        grid,
        win,
        GridClip {
            dimmed: false,
            rect,
            start: 0,
            row: 0,
            background: scene.default_bg,
        },
        geometry,
    );
    Some(node)
}

/// Shared wording for the visible recovery panel and its native accessible report.
#[derive(Debug)]
pub struct RecoveryReport {
    /// Read-only status and failure or recovery progress.
    pub heading: &'static str,
    /// Concise summary of the effect on work, kept visible when details are collapsed.
    pub consequence: &'static str,
    /// Optional correction after a replacement session fails to start.
    pub guidance: Option<&'static str>,
    /// Available action; absent while a replacement is already connecting.
    pub retry: Option<&'static str>,
    /// Endpoint/process identity and original technical diagnostic, including stable code.
    pub detail: String,
}

/// Describes what Nina knows without treating a notification as a request awaiting a reply.
/// Launch arguments are not exposed.
pub fn recovery_report(info: &crate::state::DisconnectInfo) -> RecoveryReport {
    use crate::state::{DisconnectCause, DispatchOutcome, RetryOffer, RetryStatus};
    let attached = matches!(info.retry, RetryOffer::RetryServer { .. });
    let (heading, guidance, retry) = match &info.retry_status {
        RetryStatus::Pending if attached => ("Read-only · Reconnecting…", None, None),
        RetryStatus::Pending => ("Read-only · Starting new session…", None, None),
        RetryStatus::Failed { .. } if attached => (
            "Read-only · Could not reconnect",
            Some("Check the address and whether Neovim is listening."),
            Some("Retry connection"),
        ),
        RetryStatus::Failed { .. } => (
            "Read-only · Could not start new session",
            Some("Check the launch failure in Details."),
            Some("Start new session"),
        ),
        RetryStatus::Offered => {
            let heading = if matches!(info.cause, DisconnectCause::ChildExited { .. }) {
                "Read-only · Owned process exited"
            } else {
                "Read-only · Connection lost"
            };
            (
                heading,
                None,
                Some(if attached {
                    "Reconnect"
                } else {
                    "Start new session"
                }),
            )
        }
    };
    let outcome = info.dispatch.and_then(|dispatch| dispatch.outcome);
    let earlier = info
        .dispatch
        .is_some_and(|dispatch| dispatch.earlier_action_unconfirmed);
    let consequence = match (outcome, earlier) {
        (Some(DispatchOutcome::NotSent), true) => {
            "Latest batch wasn’t sent. Earlier input may have reached Neovim. \
             Nina won’t resend it."
        }
        (Some(DispatchOutcome::NotSent), false) => {
            "Latest batch wasn’t sent. Nina won’t resend it."
        }
        (_, true) => "Nina can’t confirm whether recent input took effect. It won’t resend it.",
        (Some(DispatchOutcome::PossiblyApplied), false) => {
            "Nina can’t confirm whether the last send took effect. It won’t resend it."
        }
        (None, false) => "Showing the last received frame. Nina won’t resend input.",
    };
    let code = if outcome.is_some() {
        "nina::session::send_failed"
    } else {
        "nina::session::connection_lost"
    };
    let mut detail = format!("{}: {}. {code}", info.session_id, info.cause);
    if let RetryStatus::Failed { detail: failure } = &info.retry_status {
        detail.push_str("\nRetry failed: ");
        detail.push_str(failure);
    }
    if !attached {
        detail.push_str(
            "\nA new session starts a different process; it does not recover the old one.",
        );
    }
    RecoveryReport {
        heading,
        consequence,
        guidance,
        retry,
        detail,
    }
}

/// Derives the banner's short recovery line and full diagnostic, in reading order.
/// Launch arguments are not exposed.
pub fn disconnect_banner(info: &crate::state::DisconnectInfo) -> (&'static str, String) {
    let report = recovery_report(info);
    (
        report.heading,
        format!("{} {}", report.consequence, report.detail),
    )
}

/// Tracks changes across presented frames, never pending redraw events.
#[derive(Default)]
pub struct Announcements {
    surfaces: Vec<(Id, Role)>,
    known: Vec<Id>,
    metadata_version: u64,
    busy: bool,
    eligible: bool,
    banner: Option<String>,
    flush: Option<usize>,
    vanished: Option<SidebarTarget>,
    bell: u64,
    visual_bell: u64,
}

impl Announcements {
    /// Returns at most one utterance per newly visible surface or newly known buffer.
    /// Busy frames are silent and keep the baseline, so changes still present when busy
    /// ends are announced then; cursor motion alone is always silent.
    /// Each bell received since the last announcement is spoken by name, whatever the
    /// presentation: without decorative motion, under high contrast or under load shedding
    /// the cursor ripple is the one piece of bell feedback that is missing.
    pub fn update(&mut self, frame: &PresentedFrame, root: &Node, eligible: bool) -> Vec<String> {
        let Some(ready) = self.leave_busy(frame) else {
            return Vec::new();
        };
        let mut messages = Vec::new();
        let banner = root
            .children
            .iter()
            .find(|n| n.id == Id::Banner)
            .map(|n| n.name.clone());
        if banner != self.banner
            && let Some(message) = &banner
        {
            messages.push(message.clone());
        }
        self.banner = banner;
        if eligible && !self.eligible {
            messages.push("Editor ready".into());
        }
        self.eligible = eligible;
        if frame.bell_count > self.bell {
            messages.push("Bell".into());
        }
        if frame.visual_bell_count > self.visual_bell {
            messages.push("Visual bell".into());
        }
        self.bell = frame.bell_count;
        self.visual_bell = frame.visual_bell_count;
        let new_flush = self.flush != Some(frame.flush_index);
        if new_flush {
            // Do not lose a cancellation to a second flush in the same RPC drain,
            // or replay old history to a newly attached accessibility client.
            let cancelled = frame.sidebar_focus.cancelled.or_else(|| {
                let (at, target) = frame.last_sidebar_cancellation?;
                (self.flush? < at).then_some(target)
            });
            self.flush = Some(frame.flush_index);
            let vanished = frame
                .sidebar_focus
                .focused
                .filter(|_| !matches!(root.active, Some(Id::Tabs | Id::Buffers)));
            if let Some(SidebarTarget::Tab(tab)) = cancelled
                && frame.tabline.tabs.iter().any(|entry| entry.tab == tab)
            {
                messages.push("Focused tab hidden. Nothing activated.".into());
            } else if cancelled.is_some() || vanished.is_some() && self.vanished != vanished {
                messages.push("Focused item closed. Nothing activated.".into());
            }
            self.vanished = vanished;
        }
        // Metadata replies can repaint the retained frame without publishing a redraw.
        if new_flush || self.metadata_version != frame.buffer_metadata_version {
            self.metadata_version = frame.buffer_metadata_version;
            let mut known = Vec::new();
            if let Some(list) = root.children.iter().find(|node| node.id == Id::Buffers) {
                for buffer in &list.children {
                    if let Some(modified) = buffer.modified {
                        if !self.known.contains(&buffer.id) {
                            messages.push(format!(
                                "{}: {}",
                                buffer.name,
                                if modified { "modified" } else { "unmodified" }
                            ));
                        }
                        known.push(buffer.id);
                    }
                }
            }
            self.known = known;
        }
        self.update_surfaces(root.children.iter(), new_flush, &mut messages);
        if ready {
            messages.push("Ready".into());
        }
        messages
    }

    /// Announce only the completion menu belonging to this native window.
    /// Use one tracker per window and pass `None` on paints without a menu.
    pub fn external(&mut self, frame: &PresentedFrame, menu: Option<&Node>) -> Vec<String> {
        let Some(ready) = self.leave_busy(frame) else {
            return Vec::new();
        };
        let mut messages = Vec::new();
        let new_flush = self.flush.replace(frame.flush_index) != Some(frame.flush_index);
        self.update_surfaces(menu.into_iter(), new_flush, &mut messages);
        if ready {
            messages.push("Ready".into());
        }
        messages
    }

    /// `None` while busy: `busy_start` only hides the cursor, so every baseline is held and
    /// what changed meanwhile is deferred, never dropped. Otherwise whether busy just ended
    /// on a frame that still accepts editing.
    fn leave_busy(&mut self, frame: &PresentedFrame) -> Option<bool> {
        let was_busy = std::mem::replace(&mut self.busy, frame.busy);
        (!frame.busy).then_some(was_busy && frame.editable)
    }

    fn update_surfaces<'a>(
        &mut self,
        nodes: impl Iterator<Item = &'a Node> + Clone,
        new_flush: bool,
        messages: &mut Vec<String>,
    ) {
        // A late ui2 observation can identify a dialog after its first paint.
        // Retain already spoken identities through the flush, even across a
        // transient reclassification, but forget closed surfaces on the next one.
        if new_flush {
            self.surfaces
                .retain(|key| nodes.clone().any(|n| (n.id, n.role) == *key));
        }
        for node in nodes {
            if node.id == Id::Completion
                || matches!(node.id, Id::Window(_))
                    && matches!(node.role, Role::Dialog | Role::Alert)
            {
                let key = (node.id, node.role);
                if !self.surfaces.contains(&key) {
                    self.surfaces.push(key);
                    messages.push(
                        format!("{} {}", node.name, node.value.trim())
                            .trim_end()
                            .to_owned(),
                    );
                }
            }
        }
    }
}

/// Projects the exact frame used to build `scene`. Pass the painted session banner, if any.
///
/// # Panics
/// Panics if scene and frame refer to different flushes.
pub fn tree(frame: &PresentedFrame, scene: &PresentationScene, banner: Option<&str>) -> Node {
    tree_with_cells(frame, scene, banner, None)
}

/// One visible grid cell, including its continuation and combining characters.
#[derive(Debug, Clone, PartialEq)]
pub struct TextCell {
    /// Half-open UTF-8 range within the window node's value.
    pub bytes: std::ops::Range<usize>,
    /// Clipped bounds in logical window pixels.
    pub bounds: Rect,
}

/// Geometry key for the composed grid. Nvim only publishes positive window handles.
pub const DEFAULT_GRID_KEY: i64 = 0;

/// Text geometry by window handle or [`DEFAULT_GRID_KEY`], ordered by UTF-8 offset.
pub type TextCells = std::collections::BTreeMap<i64, Vec<TextCell>>;

/// Like [`tree`], appending window handle, UTF-8 start in its value and logical bounds
/// for each visible cell. Wide continuations belong to their leading cell.
///
/// # Panics
/// Panics if scene and frame refer to different flushes.
pub fn tree_with_cells(
    frame: &PresentedFrame,
    scene: &PresentationScene,
    banner: Option<&str>,
    mut geometry: Option<&mut TextCells>,
) -> Node {
    assert_eq!(frame.flush_index, scene.flush_index);
    let mut root = Node::new(
        Id::Application,
        Role::Application,
        if frame.title.is_empty() {
            "Nina"
        } else {
            frame.title.as_str()
        },
    );
    let mut tabs = Node::new(Id::Tabs, Role::TabList, "Tabs");
    let mut buffers = Node::new(Id::Buffers, Role::ListBox, "Buffers");
    for t in &scene.sidebar.tabs {
        // Name what the card paints; keep an elided path reachable as a description.
        let mut tab = Node::new(Id::Tab(t.tab), Role::Tab, t.label.visible_text());
        tab.selected = Some(t.active);
        let description = [t.label.elided_name(), t.preview_status()];
        let description: Vec<_> = description.into_iter().flatten().collect();
        tab.description = (!description.is_empty()).then(|| description.join(", "));
        if frame.sidebar_focus.focused == Some(SidebarTarget::Tab(t.tab)) {
            tabs.active = Some(tab.id);
        }
        tabs.children.push(tab);
    }
    for b in &scene.sidebar.buffers {
        let name = if let Some(terminal) = &b.terminal {
            let mut name = format!("Terminal {} · {}", b.buffer, b.label.full_name);
            if !terminal.accessible_status.is_empty() {
                name.push_str(" · ");
                name.push_str(&terminal.accessible_status);
            }
            name
        } else {
            b.label.full_name.clone()
        };
        let mut buffer = Node::new(Id::Buffer(b.buffer), Role::Option, name);
        buffer.selected = Some(b.active);
        buffer.modified = b.modified;
        if frame.sidebar_focus.focused == Some(SidebarTarget::Buffer(b.buffer)) {
            buffers.active = Some(buffer.id);
        }
        buffers.children.push(buffer);
    }
    if !tabs.children.is_empty() {
        root.children.push(tabs);
    }
    root.children.push(buffers);
    // In single-grid mode the only known identity is the composed grid itself.
    // Do not infer split boundaries or buffer names from the editor's cells.
    if scene.windows.is_empty()
        && frame.cursor.is_some_and(|c| c.grid == 1)
        && frame.grids.contains_key(&1)
    {
        let mut editor = Node::new(Id::DefaultGrid, Role::MultilineText, "Editor");
        editor.grid(
            frame,
            scene,
            1,
            DEFAULT_GRID_KEY,
            GridClip {
                dimmed: false,
                rect: scene.editor_rect,
                start: 0,
                row: 0,
                background: scene.default_bg,
            },
            geometry
                .as_mut()
                .map(|map| map.entry(DEFAULT_GRID_KEY).or_default()),
        );
        root.children.push(editor);
    }
    for w in &scene.windows {
        let name = frame
            .split_buffers
            .get(&w.win)
            .map(|buffer| buffer.name.as_str())
            // The focused split already has independent tabline evidence, even
            // while a new lookup is pending or when replaying an older capture.
            .or_else(|| {
                frame.cursor.filter(|c| c.grid == w.grid)?;
                scene.sidebar.buffers.iter().find(|b| b.active)
                    .map(|b| b.label.full_name.as_str())
            })
            .unwrap_or_default();
        let name = match frame.window_label(w.win) {
            Some(label) if name.is_empty() => label.into(),
            Some(label) => format!("{label} · {name}"),
            None => name.to_owned(),
        };
        let mut split = Node::new(Id::Window(w.win), Role::MultilineText, name);
        split.grid(
            frame,
            scene,
            w.grid,
            w.win,
            GridClip {
                dimmed: w.dimmed,
                rect: w.rect,
                start: 0,
                row: 0,
                background: scene.default_bg,
            },
            geometry.as_mut().map(|map| map.entry(w.win).or_default()),
        );
        root.children.push(split);
    }
    for f in &scene.floats {
        // A live preview has an identity from its first publication, even while
        // the reveal exposes no cells. Closing removes the whole node at once.
        let (role, name) = match f.role {
            FloatRole::Command => (Role::Dialog, "Command"),
            FloatRole::Dialog => (Role::Dialog, "Dialog"),
            FloatRole::Message => (Role::Alert, "Message"),
            FloatRole::Pager => (Role::Log, "Pager"),
            FloatRole::PluginFloat | FloatRole::UnknownFloat => (
                Role::MultilineText,
                frame.window_label(f.win).unwrap_or_default(),
            ),
        };
        let mut node = Node::new(Id::Window(f.win), role, name);
        let metrics = f.metrics;
        let mut content = f.rect;
        let mut row = f.scroll_row_start;
        if let Some(clip) = f.inspection_clip {
            let skipped =
                crate::presentation::scene::px_to_index(clip.y - content.y, metrics.line_height);
            row += skipped;
            content.y += crate::presentation::scene::row_px(skipped, metrics.line_height);
            content.height = clip.y + clip.height - content.y;
        }
        node.grid(
            frame,
            scene,
            f.grid,
            f.win,
            GridClip {
                dimmed: false,
                rect: content,
                start: f.scroll_col_start,
                row,
                background: f.background,
            },
            geometry.as_mut().map(|map| map.entry(f.win).or_default()),
        );
        root.children.push(node);
    }
    for (win, row, columns) in status_rows(frame, scene.command_area.cmdheight) {
        if let Some(node) = root.children.iter_mut().find(|n| n.id == Id::Window(win)) {
            let cells = geometry.as_mut().map(|map| map.entry(win).or_default());
            node.status_row(frame, scene, (row, columns), cells);
        }
    }
    if let Some(list) = completion(frame, scene.popupmenu.as_ref()) {
        let accept = completion_accept(frame, &list);
        root.children.push(list);
        root.children.extend(accept);
    }
    let disconnected = frame.disconnected.as_ref().map(|info| {
        let report = recovery_report(info);
        match report.guidance {
            Some(guidance) => format!("{}. {} {guidance}", report.heading, report.consequence),
            None => format!("{}. {}", report.heading, report.consequence),
        }
    });
    if let Some(msg) = banner.or(disconnected.as_deref()) {
        root.children.push(Node::new(Id::Banner, Role::Alert, msg));
    }
    root.active = root
        .children
        .iter()
        .find(|n| n.active.is_some())
        .map(|n| n.id);
    root
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::LaunchMode;
    use crate::presentation::scene::{
        CellMetrics, FloatingSurface, PresentationMemory, SceneParams,
    };
    use crate::state::{Grid, SessionCore};

    #[test]
    fn external_text_tracks_role_emphasis_and_cell_highlights_across_buffer_changes() {
        use crate::state::{SplitBuffer, WindowKind};
        use std::sync::Arc;

        let core = SessionCore::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
        );
        let mut frame = core.presented_frame().clone();
        let mut grid = Grid::new(2, 1);
        grid.row_slice_mut(0).unwrap()[1].hl_id = 1;
        Arc::make_mut(&mut frame.grids).insert(42, grid.into());
        Arc::make_mut(&mut frame.external_windows).insert(42, 1002);
        Arc::make_mut(&mut frame.hl_attrs)
            .entry(1)
            .or_default()
            .bold = true;
        frame.role_fonts =
            crate::typography::Typography::parse(r#"[{"role":"terminal","italic":true}]"#)
                .unwrap()
                .resolve(&crate::font::EffectiveFont::default_with_scale(1.0), &[])
                .into();
        let metrics = CellMetrics {
            cell_width: 10.0,
            line_height: 20.0,
        };
        let scene = PresentationScene::build(
            &frame,
            &mut PresentationMemory::new(),
            SceneParams::baseline(1200.0, 700.0, metrics),
        );
        for (buffer, kind, italic) in [(7, Some(WindowKind::Terminal), true), (8, None, false)] {
            Arc::make_mut(&mut frame.split_buffers).insert(
                1002,
                SplitBuffer {
                    buffer,
                    kind,
                    name: String::new(),
                    inspection: None,
                },
            );
            let node =
                external_window(&frame, &scene, 42, Rect::new(0.0, 0.0, 20.0, 20.0)).unwrap();
            let styles: Vec<_> = node
                .styles
                .iter()
                .map(|s| (s.attributes.bold, s.attributes.italic))
                .collect();
            assert_eq!(styles, [(false, italic), (true, italic)]);
        }
    }

    #[test]
    fn omitted_cells_exclude_padding_but_count_clipped_content() {
        let core = SessionCore::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
        );
        let mut frame = core.presented_frame().clone();
        std::sync::Arc::make_mut(&mut frame.grids).insert(42, Grid::new(100, 100).into());
        let metrics = CellMetrics {
            cell_width: 10.0,
            line_height: 10.0,
        };
        let mut scene = PresentationScene::build(
            &frame,
            &mut PresentationMemory::new(),
            SceneParams::baseline(1200.0, 700.0, metrics),
        );
        let clip = GridClip {
            dimmed: false,
            rect: Rect {
                x: 0.0,
                y: 0.0,
                width: 30.0,
                height: 10.0,
            },
            row: 0,
            start: 0,
            background: scene.default_bg,
        };
        let project = |frame: &PresentedFrame, scene: &PresentationScene, clip| {
            let mut node = Node::new(Id::Window(42), Role::Dialog, "Command");
            node.grid(frame, scene, 42, 42, clip, None);
            node
        };
        assert_eq!(project(&frame, &scene, clip).omitted_cells, 0);
        let grid = std::sync::Arc::make_mut(
            std::sync::Arc::make_mut(&mut frame.grids)
                .get_mut(&42)
                .unwrap(),
        );
        for (col, text) in ["a", " ", "b", "界", "", "c"].into_iter().enumerate() {
            grid.row_slice_mut(0).unwrap()[col].text = text.into();
        }
        grid.row_slice_mut(1).unwrap()[1].text = "z".into();
        assert_eq!(project(&frame, &scene, clip).omitted_cells, 5);
        let scrolled = GridClip {
            start: 2,
            row: 1,
            ..clip
        };
        assert_eq!(project(&frame, &scene, scrolled).omitted_cells, 8);
        // Cells keep their reported columns; a wide glyph covers both of its cells.
        let all = GridClip {
            rect: Rect {
                width: 60.0,
                height: 20.0,
                ..clip.rect
            },
            ..clip
        };
        assert_eq!(project(&frame, &scene, all).omitted_cells, 0);
        scene.floats.push(FloatingSurface {
            grid: 42,
            win: 42,
            role: FloatRole::Pager,
            rect: all.rect,
            scroll_row_start: 0,
            scroll_col_start: 0,
            edge_emphasis: 0.0,
            inspection_clip: None,
            dim_workspace: false,
            focused: false,
            background: scene.default_bg,
            zindex: 0,
            metrics: scene.metrics,
        });
        let mut node = Node::new(Id::Window(42), Role::Log, "Pager");
        let mut cells = Vec::new();
        node.grid(&frame, &scene, 42, 42, all, Some(&mut cells));
        assert_eq!(&node.value[cells[3].bytes.clone()], "界");
        assert_eq!(cells[3].bounds, Rect::new(30.0, 0.0, 20.0, 10.0));
        assert_eq!(&node.value[cells[4].bytes.clone()], "c");
        assert_eq!(cells[4].bounds, Rect::new(50.0, 0.0, 10.0, 10.0));
    }
}
