//! Platform-independent accessibility projection of published workspace scenes.

use crate::presentation::scene::{FloatRole, PresentationScene};
use crate::presentation::sidebar::{DisambiguatedLabel, SidebarTarget};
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
            selected: None,
            modified: None,
            count: None,
            active: None,
            children: Vec::new(),
        }
    }

    fn grid(&mut self, frame: &PresentedFrame, grid: u64, win: i64) {
        let Some(cells) = frame.grids.get(&grid) else {
            return;
        };
        self.count = frame.viewports.get(&grid).and_then(|v| v.line_count);
        for row in 0..cells.height {
            if row != 0 {
                self.value.push('\n');
            }
            for cell in cells.row_slice(row).unwrap_or_default() {
                if cell.text.is_empty() {
                    continue;
                }
                let start = self.value.len();
                self.value.push_str(&cell.text);
                if let Some(last) = self.styles.last_mut()
                    && last.highlight == cell.hl_id
                    && last.bytes.end == start
                {
                    last.bytes.end = self.value.len();
                } else {
                    self.styles.push(Style {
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

fn label(l: &DisambiguatedLabel) -> String {
    let mut name: String = l.segments.iter().map(|s| s.text.as_str()).collect();
    name.push_str(&l.basename);
    name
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
        let mut tab = Node::new(Id::Tab(t.tab), Role::Tab, label(&t.label));
        tab.selected = Some(t.active);
        if frame.sidebar_focus.focused == Some(SidebarTarget::Tab(t.tab)) {
            tabs.active = Some(tab.id);
        }
        tabs.children.push(tab);
    }
    for b in &scene.sidebar.buffers {
        let mut buffer = Node::new(Id::Buffer(b.buffer), Role::Option, label(&b.label));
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
            .cursor
            .filter(|c| c.grid == w.grid)
            .and_then(|_| scene.sidebar.buffers.iter().find(|b| b.active))
            .map_or("", |b| b.label.full_name.as_str());
        let mut split = Node::new(Id::Window(w.win), Role::MultilineText, name);
        split.grid(frame, w.grid, w.win);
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
        node.grid(frame, f.grid, f.win);
        root.children.push(node);
    }
    if let (Some(menu), Some(layout)) = (&frame.popupmenu, &scene.popupmenu) {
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
                .find(|s| !s.is_empty())
                .map_or("", String::as_str);
            let mut option = Node::new(Id::Item(i), Role::Option, name);
            option.selected = Some(usize::try_from(menu.selected) == Ok(i));
            if option.selected == Some(true) {
                list.active = Some(option.id);
            }
            list.children.push(option);
        }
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
