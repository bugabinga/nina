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
    /// Tiled or floating window handle.
    Window(i64),
    /// Cell position child of this window handle.
    Cursor(i64),
    /// Completion list.
    Completion,
    /// Absolute completion index, independent of scrolling.
    Item(usize),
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
    /// Visible rows separated by newlines.
    pub value: String,
    /// Highlight ranges in value order.
    pub styles: Vec<Style>,
    /// Count of grid cells clipped by presentation geometry.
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
    ) {
        let Some(cells) = frame.grids.get(&grid) else {
            return;
        };
        self.count = frame.viewports.get(&grid).and_then(|v| v.line_count);
        let cols = visible_cells(clip.rect.width, scene.metrics.cell_width)
            .min(cells.width.saturating_sub(clip.start));
        let wrapped = scene
            .floats
            .iter()
            .find(|f| f.grid == grid && !f.wrapped_rows.is_empty());
        let height = wrapped.map_or(cells.height, |f| {
            u32::try_from(f.wrapped_rows.len()).unwrap_or(u32::MAX)
        });
        let rows = visible_cells(clip.rect.height, scene.metrics.line_height)
            .min(height.saturating_sub(clip.row));
        self.omitted_cells = u64::from(cells.width) * u64::from(cells.height);
        let word = scene.completion_word(grid);
        for row in 0..rows {
            let (source, start, len) = wrapped.map_or((clip.row + row, clip.start, cols), |f| {
                f.wrapped_rows[(clip.row + row) as usize]
            });
            self.omitted_cells = self.omitted_cells.saturating_sub(u64::from(len));
            let span = word.filter(|w| w.row == source);
            let mut previous_background = None;
            if row != 0 && start == clip.start {
                self.value.push('\n');
            }
            for (col, cell) in cells
                .row_slice(source)
                .unwrap_or_default()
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
                if let Some(last) = self.styles.last_mut()
                    && previous_background == Some(background)
                    && last.highlight == cell.hl_id
                    && last.bytes.end == start
                {
                    last.bytes.end = self.value.len();
                } else {
                    let mut attributes =
                        frame.hl_attrs.get(&cell.hl_id).cloned().unwrap_or_default();
                    let face = scene.grid_face.highlighted(Some(&attributes));
                    attributes.bold = face.bold;
                    attributes.italic = face.italic;
                    attributes.foreground.get_or_insert(scene.default_fg.0);
                    previous_background = Some(background);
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
                    self.styles.push(Style {
                        attributes,
                        bytes: start..self.value.len(),
                        highlight: cell.hl_id,
                    });
                }
            }
        }
        if let Some(c) = frame.cursor.filter(|c| c.grid == grid) {
            self.active = Some(Id::Cursor(win));
            self.children.push(Self::new(
                Id::Cursor(win),
                Role::Cursor,
                format!(
                    "Row {}, column {}",
                    u64::from(c.row) + 1,
                    u64::from(c.col) + 1
                ),
            ));
        }
    }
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

/// Native text for a separately framed grid. It must not also appear in the main window.
/// Returns nothing once Nvim hides the grid or changes its placement.
pub fn external_window(
    frame: &PresentedFrame,
    scene: &PresentationScene,
    grid: u64,
    rect: Rect,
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
    );
    Some(node)
}

/// Derives the visible and spoken recovery offer without exposing launch arguments.
pub fn disconnect_banner(info: &crate::state::DisconnectInfo) -> String {
    use crate::state::DisconnectCause;
    let cause = match &info.cause {
        DisconnectCause::ChildExited {
            exit_code, signal, ..
        } => format!(
            "child exited (code {exit_code:?}, signal {signal:?}); Ctrl+Shift+R: new session"
        ),
        DisconnectCause::ServerStateUnknown { detail, .. } => {
            format!("server state unknown: {detail}; Ctrl+Shift+R: reconnect")
        }
    };
    format!("DISCONNECTED ({}): read-only; {cause}", info.session_id)
}

/// Tracks changes across presented frames, never pending redraw events.
#[derive(Default)]
pub struct Announcements {
    surfaces: Vec<(Id, Role)>,
    known: Vec<Id>,
    busy: bool,
    eligible: bool,
    banner: Option<String>,
    flush: Option<usize>,
    vanished: Option<SidebarTarget>,
}

impl Announcements {
    /// Returns at most one utterance per newly visible surface or newly known buffer.
    /// Busy frames advance the baseline silently; cursor motion alone is always silent.
    pub fn update(&mut self, frame: &PresentedFrame, root: &Node, eligible: bool) -> Vec<String> {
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
        if self.flush != Some(frame.flush_index) {
            self.flush = Some(frame.flush_index);
            let vanished = frame
                .sidebar_focus
                .focused
                .filter(|_| !matches!(root.active, Some(Id::Tabs | Id::Buffers)));
            if vanished.is_some() && self.vanished != vanished {
                messages.push("Focused item closed. Nothing activated.".into());
            }
            self.vanished = vanished;
            let mut surfaces = Vec::new();
            let mut known = Vec::new();
            for node in &root.children {
                if node.id == Id::Buffers {
                    for buffer in &node.children {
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
                if node.id == Id::Completion
                    || matches!(node.id, Id::Window(_))
                        && matches!(node.role, Role::Dialog | Role::Alert)
                {
                    let key = (node.id, node.role);
                    if !self.surfaces.contains(&key) {
                        messages.push(
                            format!("{} {}", node.name, node.value.trim())
                                .trim_end()
                                .to_owned(),
                        );
                    }
                    surfaces.push(key);
                }
            }
            self.surfaces = surfaces;
            self.known = known;
        }
        if frame.busy {
            messages.clear();
        } else if self.busy {
            messages.push("Ready".into());
        }
        self.busy = frame.busy;
        messages
    }
}

/// Projects the exact frame used to build `scene`. Pass the painted session banner, if any.
///
/// # Panics
/// Panics if scene and frame refer to different flushes.
pub fn tree(frame: &PresentedFrame, scene: &PresentationScene, banner: Option<&str>) -> Node {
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
        let mut tab = Node::new(Id::Tab(t.tab), Role::Tab, &t.label.full_name);
        tab.selected = Some(t.active);
        if frame.sidebar_focus.focused == Some(SidebarTarget::Tab(t.tab)) {
            tabs.active = Some(tab.id);
        }
        tabs.children.push(tab);
    }
    for b in &scene.sidebar.buffers {
        let mut buffer = Node::new(Id::Buffer(b.buffer), Role::Option, &b.label.full_name);
        buffer.selected = Some(b.active);
        buffer.modified = b.modified;
        if frame.sidebar_focus.focused == Some(SidebarTarget::Buffer(b.buffer)) {
            buffers.active = Some(buffer.id);
        }
        buffers.children.push(buffer);
    }
    root.children.extend([tabs, buffers]);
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
        );
        root.children.push(split);
    }
    for f in &scene.floats {
        let (role, name) = match f.role {
            FloatRole::Command => (Role::Dialog, "Command"),
            FloatRole::Dialog => (Role::Dialog, "Dialog"),
            FloatRole::Message => (Role::Alert, "Message"),
            FloatRole::Pager => (Role::Log, "Pager"),
            FloatRole::PluginFloat | FloatRole::UnknownFloat => (Role::MultilineText, ""),
        };
        let mut node = Node::new(Id::Window(f.win), role, name);
        node.grid(
            frame,
            scene,
            f.grid,
            f.win,
            GridClip {
                dimmed: false,
                rect: f.content_rect(scene.command_area.cmdheight, scene.metrics),
                start: f.scroll_col_start,
                row: f.scroll_row_start,
                background: f.background,
            },
        );
        root.children.push(node);
    }
    if let Some(list) = completion(frame, scene.popupmenu.as_ref()) {
        root.children.push(list);
    }
    let disconnected = frame.disconnected.as_ref().map(disconnect_banner);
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
