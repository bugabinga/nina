//! Pickable objects of one presented frame, for the development inspector.
//!
//! The model is pure so live inspection and replay build identical evidence from the same
//! [`PresentedFrame`] and [`PresentationScene`]. Every object names its provenance: what Nvim
//! reported, what Nina laid out, and what Nina only inferred. Nothing here sends input.

use serde::{Deserialize, Serialize};

use crate::presentation::scene::{FloatRole, PresentationScene, Rect};
use crate::presentation::sidebar::SidebarTarget;
use crate::state::PresentedFrame;

/// Identity across frames of one session. Grid reuse must not retarget a selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum ObjectId {
    /// Tiled editor window by grid and window handles.
    Window {
        /// Grid handle.
        grid: u64,
        /// Window owning this grid.
        win: i64,
    },
    /// Floating or `ui2` surface by grid and window handles.
    Float {
        /// Grid handle.
        grid: u64,
        /// Window owning this grid.
        win: i64,
    },
    /// One external completion popupmenu opening.
    Popupmenu {
        /// Session-local opening number, stable across selection updates.
        occurrence: u64,
    },
    /// Editor cursor.
    Cursor,
    /// Sidebar tab card by tabpage handle.
    Tab {
        /// Tabpage handle.
        tab: i64,
    },
    /// Sidebar buffer row by buffer handle.
    Buffer {
        /// Buffer handle.
        buffer: i64,
    },
}

/// Where a piece of evidence came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Provenance {
    /// Nvim reported it through ui2 metadata or a flushed batch (`grid_resize`, `win_pos`, `win_float_pos`,
    /// `popupmenu_show`, `cursor_goto`, `tabline_update`).
    ///
    /// Nvim reports cells and handles, never pixels. A pixel rectangle is therefore never
    /// `Reported`: it is laid out by Nina from reported cells and the current tuning.
    Reported,
    /// Nina computed it from reported geometry and the current tuning.
    Layout,
    /// Nina classified it by heuristic; Nvim did not name it.
    Inferred,
}

/// One pickable object with its resolved geometry and the evidence behind it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Object {
    /// Stable identity.
    pub id: ObjectId,
    /// Human-facing role, e.g. `"Completion menu"` or `"Plugin float"`.
    pub role: String,
    /// Resolved rectangle in viewport logical pixels, if the object has geometry here.
    pub rect: Option<Rect>,
    /// During tiled motion, only these painted pieces inside the bounding box are pickable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub motion_clips: Option<[Option<Rect>; 3]>,
    /// A painted panel that belongs to this object but is not its main rectangle, such as the
    /// completion information panel. It is pickable; geometry comparisons use `rect` alone.
    pub panel_rect: Option<Rect>,
    /// Grid handle if the object shows grid cells.
    pub grid: Option<u64>,
    /// Neovim window handle when reported.
    pub win: Option<i64>,
    /// Anchor or cursor `(row, col)` when known. Popupmenu anchors use composite cells.
    pub anchor_cell: Option<(u32, u32)>,
    /// Pixel point the object is anchored to, when Nvim or Nina placed it relative to a cell.
    pub anchor_point: Option<(f32, f32)>,
    /// How the pixel rectangle was obtained. Always [`Provenance::Layout`]: Nvim reports
    /// cells, and Nina turns them into pixels using the editor origin and cell metrics.
    pub rect_source: Provenance,
    /// How the cell evidence (`grid`, `win`, `anchor_cell`) was obtained, or `None` when the
    /// object has no resolved cell evidence, e.g. a popup on an unplaced grid.
    pub cells_source: Option<Provenance>,
    /// How the role was obtained.
    pub role_source: Provenance,
    /// One line of reasoning for placement, naming the event or heuristic.
    pub reason: String,
}

/// All pickable objects of one presented frame in paint order (back to front).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Inspection {
    /// Flush index of the inspected frame.
    pub flush_index: usize,
    /// Viewport rectangle in logical pixels; nothing outside it is painted.
    pub viewport: Rect,
    /// Objects in paint order.
    pub objects: Vec<Object>,
}

impl Inspection {
    /// Builds the inspection for `frame` laid out as `scene`.
    pub fn build(frame: &PresentedFrame, scene: &PresentationScene) -> Self {
        let mut objects = Vec::new();
        // Sidebar rows are laid out in content space; painting subtracts the scroll offset,
        // so the pickable rectangle does too. A row scrolled out of the sidebar viewport then
        // has no point in common with the visible area and cannot be picked.
        let scroll = scene.sidebar.scroll_offset_px;
        for tab in &scene.sidebar.tabs {
            objects.push(Object {
                id: ObjectId::Tab { tab: tab.tab },
                role: "Tab card".into(),
                rect: Some(Rect::new(
                    scene.sidebar.padding_px(),
                    tab.y - scroll,
                    scene.sidebar.width_px - 2.0 * scene.sidebar.padding_px(),
                    tab.height,
                )),
                motion_clips: None,
                grid: None,
                win: None,
                anchor_cell: None,
                anchor_point: None,
                panel_rect: None,
                rect_source: Provenance::Layout,
                cells_source: None,
                role_source: Provenance::Layout,
                reason: format!(
                    "tabline_update epoch {} · tab {} · {}",
                    frame.tabline.epoch, tab.tab, tab.label.full_name
                ),
            });
        }
        for buffer in &scene.sidebar.buffers {
            objects.push(Object {
                id: ObjectId::Buffer {
                    buffer: buffer.buffer,
                },
                role: "Buffer row".into(),
                rect: Some(Rect::new(
                    scene.sidebar.padding_px(),
                    buffer.y - scroll,
                    scene.sidebar.width_px - 2.0 * scene.sidebar.padding_px(),
                    buffer.height,
                )),
                motion_clips: None,
                grid: None,
                win: None,
                anchor_cell: None,
                anchor_point: None,
                panel_rect: None,
                rect_source: Provenance::Layout,
                cells_source: None,
                role_source: Provenance::Layout,
                reason: format!(
                    "tabline_update epoch {} · buffer {} · {}",
                    frame.tabline.epoch, buffer.buffer, buffer.label.full_name
                ),
            });
        }
        for window in &scene.windows {
            let Some(placement) = frame.placements.get(&window.grid) else {
                continue;
            };
            let label = frame.window_label(window.win).unwrap_or("Editor window");
            objects.push(Object {
                id: ObjectId::Window {
                    grid: window.grid,
                    win: window.win,
                },
                role: if window.focused {
                    format!("{label} · focused")
                } else {
                    label.into()
                },
                rect: Some(window.visible_bounds()),
                motion_clips: window
                    .motion_pieces()
                    .map(|pieces| pieces.map(|piece| piece.map(|p| p.clip))),
                grid: Some(window.grid),
                win: Some(window.win),
                anchor_cell: Some((placement.screen_row, placement.screen_col)),
                anchor_point: None,
                panel_rect: None,
                rect_source: Provenance::Layout,
                cells_source: Some(Provenance::Reported),
                role_source: Provenance::Reported,
                reason: format!(
                    "win_pos · grid {} · win {} · {}×{} at ({}, {})",
                    window.grid,
                    window.win,
                    placement.width,
                    placement.height,
                    placement.screen_col,
                    placement.screen_row
                ),
            });
        }
        for float in &scene.floats {
            let Some(placement) = frame.placements.get(&float.grid) else {
                continue;
            };
            let (role, source) = match float.role {
                FloatRole::Command => ("Command surface", Some("ui2.wins")),
                FloatRole::Dialog => ("Dialog", Some("ui2.wins")),
                FloatRole::Message => ("Message", Some("ui2.wins")),
                FloatRole::Pager => ("Pager", Some("ui2.wins")),
                FloatRole::PluginFloat | FloatRole::UnknownFloat => {
                    match frame.window_label(float.win) {
                        Some(label) => (label, Some("window metadata")),
                        None if float.role == FloatRole::PluginFloat => ("Plugin float", None),
                        None => ("Unknown float", None),
                    }
                }
            };
            let anchor_cell = placement
                .anchor_grid
                .and(placement.anchor_row.zip(placement.anchor_col));
            objects.push(Object {
                id: ObjectId::Float {
                    grid: float.grid,
                    win: float.win,
                },
                role: role.into(),
                rect: Some(float.visible_rect()),
                motion_clips: None,
                grid: Some(float.grid),
                win: Some(float.win),
                anchor_cell,
                anchor_point: None,
                panel_rect: None,
                rect_source: Provenance::Layout,
                cells_source: Some(Provenance::Reported),
                role_source: if source.is_some() {
                    Provenance::Reported
                } else {
                    Provenance::Inferred
                },
                reason: if let Some(source) = source {
                    format!(
                        "{source} · grid {} · win {} · zindex {}",
                        float.grid, float.win, placement.zindex
                    )
                } else if let (Some(grid), Some((row, col))) = (placement.anchor_grid, anchor_cell)
                {
                    format!(
                        "win_float_pos · grid {} · win {} · anchor {} ({}, {}) · zindex {}",
                        float.grid, float.win, grid, row, col, placement.zindex
                    )
                } else {
                    format!(
                        "win_float_pos · grid {} · win {} · zindex {}",
                        float.grid, float.win, placement.zindex
                    )
                },
            });
        }
        if let (Some(menu), Some(data)) = (&scene.popupmenu, &frame.popupmenu) {
            // Only grid 1 has an implicit origin. External cmdline (-1) reports a
            // byte offset, not a cell. Never present layout fallbacks as evidence.
            // The origin is a default-grid cell; the anchor offset counts the anchor
            // grid's own cells when that grid has its own face.
            let origin = match data.grid {
                1 => Some((0, 0, scene.metrics)),
                grid => u64::try_from(grid).ok().and_then(|grid| {
                    let placement = frame.placements.get(&grid)?;
                    Some((
                        placement.screen_row,
                        placement.screen_col,
                        scene.grid_metrics(frame, grid),
                    ))
                }),
            };
            let anchor = origin.and_then(|(screen_row, screen_col, _)| {
                Some((
                    screen_row.checked_add(u32::try_from(data.row).ok()?)?,
                    screen_col.checked_add(u32::try_from(data.col).ok()?)?,
                ))
            });
            objects.push(Object {
                id: ObjectId::Popupmenu {
                    occurrence: data.generation,
                },
                role: "Completion menu".into(),
                rect: Some(menu.rect),
                motion_clips: None,
                // The panel is painted only for a selected item that has information.
                panel_rect: menu.info_rect.filter(|_| {
                    usize::try_from(data.selected)
                        .ok()
                        .and_then(|index| data.items.get(index))
                        .is_some_and(|item| !item.info.trim().is_empty())
                }),
                grid: None,
                win: None,
                anchor_cell: anchor,
                anchor_point: origin.and_then(|(screen_row, screen_col, own)| {
                    #[expect(
                        clippy::cast_precision_loss,
                        reason = "grid coordinates fit exactly in f32"
                    )]
                    let (screen_row, screen_col) = (screen_row as f32, screen_col as f32);
                    let (row, col) = anchor?;
                    #[expect(
                        clippy::cast_precision_loss,
                        reason = "grid coordinates fit exactly in f32"
                    )]
                    let (row, col) = (row as f32, col as f32);
                    Some((
                        scene.editor_rect.x
                            + screen_col * scene.metrics.cell_width
                            + col * own.cell_width,
                        screen_row * scene.metrics.line_height + row * own.line_height,
                    ))
                }),
                rect_source: Provenance::Layout,
                cells_source: anchor.map(|_| Provenance::Reported),
                role_source: Provenance::Reported,
                reason: if menu.flipped_above {
                    format!(
                        "popupmenu_show · grid {} ({}, {}) · {} items · flipped above to fit",
                        data.grid,
                        data.row,
                        data.col,
                        data.items.len()
                    )
                } else if menu.joined_to_command {
                    format!(
                        "popupmenu_show · grid {} ({}, {}) · {} items · joined to command",
                        data.grid,
                        data.row,
                        data.col,
                        data.items.len()
                    )
                } else {
                    format!(
                        "popupmenu_show · grid {} ({}, {}) · {} items",
                        data.grid,
                        data.row,
                        data.col,
                        data.items.len()
                    )
                },
            });
        }
        if let Some(cursor) = frame.cursor {
            objects.push(Object {
                id: ObjectId::Cursor,
                role: "Cursor".into(),
                rect: scene.cursor_rect,
                motion_clips: None,
                grid: Some(cursor.grid),
                win: frame.external_windows.get(&cursor.grid).copied(),
                anchor_cell: Some((cursor.row, cursor.col)),
                anchor_point: None,
                panel_rect: None,
                rect_source: Provenance::Layout,
                cells_source: Some(Provenance::Reported),
                role_source: Provenance::Reported,
                reason: format!(
                    "cursor_goto · grid {} ({}, {}) · {:?}",
                    cursor.grid, cursor.row, cursor.col, frame.cursor_style.cursor_shape
                ),
            });
        }
        Self {
            flush_index: frame.flush_index,
            viewport: scene.viewport,
            objects,
        }
    }

    /// Object under viewport pixel `(x, y)`, front to back, without sending any input.
    ///
    /// Nothing outside the viewport is painted, so a point there picks nothing. Inside it,
    /// every rectangle is where the object is painted: scrolled sidebar rows carry their
    /// scroll offset, and a row that has left the visible band has no point in common with it.
    pub fn pick(&self, x: f32, y: f32) -> Option<&Object> {
        if !self.viewport.contains(x, y) {
            return None;
        }
        self.objects.iter().rev().find(|object| {
            object.motion_clips.as_ref().map_or_else(
                || object.rect.is_some_and(|rect| rect.contains(x, y)),
                |clips| clips.iter().flatten().any(|clip| clip.contains(x, y)),
            ) || object.panel_rect.is_some_and(|rect| rect.contains(x, y))
        })
    }

    /// Object whose rect contains the sidebar target's hit area.
    pub fn sidebar_object(&self, target: SidebarTarget) -> Option<&Object> {
        let wanted = match target {
            SidebarTarget::Tab(tab) => ObjectId::Tab { tab },
            SidebarTarget::Buffer(buffer) => ObjectId::Buffer { buffer },
        };
        self.objects.iter().find(|object| object.id == wanted)
    }

    /// Object by identity.
    pub fn get(&self, id: ObjectId) -> Option<&Object> {
        self.objects.iter().find(|object| object.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::scene::{CellMetrics, PresentationMemory, SceneParams};
    use crate::state::{CoreInput, SessionCore};

    fn active_core() -> SessionCore {
        let mut core = SessionCore::new(
            crate::config::LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
        );
        core.step(CoreInput::AsyncCompletion {
            completion: crate::state::AsyncCompletion::UiAttached,
        });
        core.step(CoreInput::RedrawBatch {
            events: vec![crate::protocol::RedrawEvent::GridResize {
                grid: 1,
                width: 80,
                height: 24,
            }],
        });
        core.step(CoreInput::RedrawBatch {
            events: vec![crate::protocol::RedrawEvent::Flush],
        });
        core.step(CoreInput::AsyncCompletion {
            completion: crate::state::AsyncCompletion::EligibilityChecked {
                version: crate::protocol::NvimVersion::new(0, 13, 0, false),
                ui2: crate::protocol::Ui2ProbeStatus::Active,
            },
        });
        core
    }

    /// Before the anchor event, after it, and after its flush, the same pick must report
    /// "not present", "received evidence only", then a pickable object.
    /// Replay distinguishes a received event from a published object: the step that carries
    /// `popupmenu_show` without a `flush` reports the event and publishes nothing, and the
    /// object becomes pickable only at the step that flushes.
    #[test]
    fn replay_separates_received_evidence_from_published_objects() {
        use crate::config::LaunchMode;
        use crate::protocol::{PopupmenuItem, RedrawEvent};
        use crate::replay::{Recorder, replay_capture};

        let mut recorder = Recorder::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
            "inspection-test",
            "unit",
        );
        recorder.record(CoreInput::AsyncCompletion {
            completion: crate::state::AsyncCompletion::EligibilityChecked {
                version: crate::protocol::NvimVersion::new(0, 13, 0, false),
                ui2: crate::protocol::Ui2ProbeStatus::Active,
            },
        });
        recorder.record(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::GridResize {
                    grid: 1,
                    width: 80,
                    height: 24,
                },
                RedrawEvent::Flush,
            ],
        });
        recorder.record(CoreInput::RedrawBatch {
            events: vec![RedrawEvent::PopupmenuShow {
                items: vec![PopupmenuItem {
                    word: "read".into(),
                    kind: "f".into(),
                    menu: String::new(),
                    info: String::new(),
                }],
                selected: 0,
                row: 2,
                col: 4,
                grid: 1,
            }],
        });
        recorder.record(CoreInput::RedrawBatch {
            events: vec![RedrawEvent::Flush],
        });

        recorder.record(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::Unknown {
                    name: "chdir".into(),
                },
                RedrawEvent::SetTitle {
                    title: "private title".into(),
                },
                RedrawEvent::Unknown {
                    name: "set_icon".into(),
                },
            ],
        });
        let run = replay_capture(&recorder.finish());
        assert_eq!(run.steps[4].received, ["chdir", "set_title", "set_icon"]);
        let show = &run.steps[2];
        assert_eq!(
            show.received,
            ["popupmenu_show"],
            "evidence is named as Nvim spells it"
        );
        assert!(
            !show.flushed,
            "a received event without a flush publishes nothing"
        );
        assert_eq!(run.steps[3].received, Vec::<String>::new());
        assert!(run.steps[3].flushed, "the following flush publishes");
        assert_eq!(run.published_frames.len(), 2);

        let scene = |frame: &PresentedFrame| {
            PresentationScene::build(
                frame,
                &mut PresentationMemory::new(),
                SceneParams::baseline(1200.0, 700.0, CellMetrics::default()),
            )
        };
        let before = Inspection::build(&run.published_frames[0], &scene(&run.published_frames[0]));
        let after = Inspection::build(&run.published_frames[1], &scene(&run.published_frames[1]));
        assert!(
            before.get(ObjectId::Popupmenu { occurrence: 1 }).is_none(),
            "not present before the flush"
        );
        assert!(
            after.get(ObjectId::Popupmenu { occurrence: 1 }).is_some(),
            "pickable after the flush"
        );
    }

    /// Nvim reports cells and handles, never pixels. A window's rectangle is Nina's layout of
    /// reported cells, so a presentation override moves it while the cell evidence stays put.
    /// Sidebar rows are painted at `y - scroll_offset_px`; the pickable rectangle has to be
    /// where the row is painted, or a click lands on a different row than the lab reports.
    /// The information panel is painted beside the menu and belongs to it, so a click there
    /// must select the completion surface and not the editor window underneath.
    #[test]
    fn the_completion_info_panel_is_pickable() {
        use crate::protocol::{PopupmenuItem, RedrawEvent};

        let mut core = active_core();
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::PopupmenuShow {
                    items: vec![PopupmenuItem {
                        word: "read".into(),
                        kind: "f".into(),
                        menu: String::new(),
                        info: "read({file})".into(),
                    }],
                    selected: 0,
                    row: 2,
                    col: 4,
                    grid: 1,
                },
                RedrawEvent::Flush,
            ],
        });
        let frame = core.presented_frame().clone();
        let scene = PresentationScene::build(
            &frame,
            &mut PresentationMemory::new(),
            SceneParams::baseline(1200.0, 700.0, CellMetrics::default()),
        );
        let inspection = Inspection::build(&frame, &scene);
        let menu = inspection
            .get(ObjectId::Popupmenu { occurrence: 1 })
            .expect("completion menu");
        let panel = menu.panel_rect.expect("information panel");
        assert!(
            !menu
                .rect
                .expect("menu rect")
                .contains(panel.x + panel.width * 0.5, panel.y + panel.height * 0.5),
            "the panel is painted outside the menu rectangle"
        );
        assert_eq!(
            inspection
                .pick(panel.x + panel.width * 0.5, panel.y + panel.height * 0.5)
                .map(|object| object.id),
            Some(ObjectId::Popupmenu { occurrence: 1 })
        );

        // Selecting an item without information leaves the panel area unpainted, and a click
        // there must fall through to whatever is underneath.
        let mut core = active_core();
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::PopupmenuShow {
                    items: vec![
                        PopupmenuItem {
                            word: "read".into(),
                            kind: "f".into(),
                            menu: String::new(),
                            info: "read({file})".into(),
                        },
                        PopupmenuItem {
                            word: "readonly".into(),
                            kind: "f".into(),
                            menu: String::new(),
                            info: String::new(),
                        },
                    ],
                    selected: 1,
                    row: 2,
                    col: 4,
                    grid: 1,
                },
                RedrawEvent::Flush,
            ],
        });
        let frame = core.presented_frame().clone();
        let scene = PresentationScene::build(
            &frame,
            &mut PresentationMemory::new(),
            SceneParams::baseline(1200.0, 700.0, CellMetrics::default()),
        );
        assert!(
            scene.popupmenu.as_ref().expect("menu").info_rect.is_some(),
            "the layout still reserves the panel"
        );
        let inspection = Inspection::build(&frame, &scene);
        assert_eq!(
            inspection
                .get(ObjectId::Popupmenu { occurrence: 1 })
                .expect("completion menu")
                .panel_rect,
            None,
            "an unpainted panel is not a pick region"
        );
        assert_ne!(
            inspection
                .pick(panel.x + panel.width * 0.5, panel.y + panel.height * 0.5)
                .map(|object| object.id),
            Some(ObjectId::Popupmenu { occurrence: 1 })
        );
    }

    #[test]
    fn sidebar_rectangles_follow_the_scroll_offset() {
        use crate::protocol::{BufferEntry, RedrawEvent, TabEntry};

        let mut core = active_core();
        let tabs: Vec<TabEntry> = (1..=6)
            .map(|i| TabEntry {
                tab: i * 10,
                name: format!("dir{i}/init.lua"),
            })
            .collect();
        let buffers: Vec<BufferEntry> = (1..=20)
            .map(|i| BufferEntry {
                buffer: i,
                name: format!("pkg{i}/mod.rs"),
            })
            .collect();
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::TablineUpdate {
                    current_tab: 10,
                    tabs,
                    current_buffer: 1,
                    buffers,
                },
                RedrawEvent::Flush,
            ],
        });
        let frame = core.presented_frame().clone();
        let scene_of = |scroll: f32| {
            PresentationScene::build(
                &frame,
                &mut PresentationMemory::new(),
                SceneParams {
                    sidebar_scroll_px: scroll,
                    ..SceneParams::baseline(1200.0, 700.0, CellMetrics::default())
                },
            )
        };
        let unscrolled = Inspection::build(&frame, &scene_of(0.0));
        assert!(scene_of(0.0).sidebar.overflows(), "the fixture must scroll");
        let first = ObjectId::Tab { tab: 10 };
        let second = ObjectId::Tab { tab: 20 };
        let second_top = unscrolled
            .get(second)
            .expect("second tab card")
            .rect
            .expect("rectangle")
            .y;
        // Far enough to push the first card out of sight and cut the second one.
        let scroll = second_top + 10.0;
        let scrolled = Inspection::build(&frame, &scene_of(scroll));

        for object in &scrolled.objects {
            let before = unscrolled
                .get(object.id)
                .expect("same object without scroll")
                .rect;
            assert_eq!(
                object.rect,
                before.map(|rect| Rect::new(rect.x, rect.y - scroll, rect.width, rect.height)),
                "{:?} moves with the painted row",
                object.id
            );
        }
        // A point where a row is painted picks that row, not its neighbour.
        let visible = scrolled
            .objects
            .iter()
            .find(|object| {
                object
                    .rect
                    .is_some_and(|rect| rect.y >= 0.0 && rect.y + rect.height <= 700.0)
            })
            .expect("a fully visible row");
        let rect = visible.rect.expect("rectangle");
        assert_eq!(
            scrolled
                .pick(rect.x + rect.width * 0.5, rect.y + rect.height * 0.5)
                .map(|object| object.id),
            Some(visible.id)
        );
        // A row scrolled above the sidebar viewport is no longer under any visible point.
        let gone = scrolled.get(first).expect("first tab card").rect;
        let gone = gone.expect("rectangle");
        assert!(gone.y + gone.height < 0.0, "{gone:?}");
        assert!(
            scrolled
                .pick(gone.x + gone.width * 0.5, gone.y + gone.height * 0.5)
                .is_none(),
            "a row outside the visible area cannot be picked"
        );
        // The next card is cut by the top edge; its painted part still picks it.
        let cut = scrolled.get(second).expect("second tab card").rect;
        let cut = cut.expect("rectangle");
        assert!(cut.y < 0.0 && cut.y + cut.height > 0.0, "{cut:?}");
        assert_eq!(
            scrolled
                .pick(cut.x + cut.width * 0.5, 1.0)
                .map(|object| object.id),
            Some(second),
            "the painted part of a cut card is pickable"
        );
    }

    #[test]
    fn a_pixel_rectangle_is_never_reported_by_nvim() {
        use crate::presentation::scene::Tuning;
        use crate::protocol::RedrawEvent;

        let mut core = active_core();
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::WinPos {
                    grid: 2,
                    win: 1000,
                    start_row: 1,
                    start_col: 3,
                    width: 40,
                    height: 10,
                },
                RedrawEvent::Flush,
            ],
        });
        let frame = core.presented_frame().clone();
        let scene_of = |tuning: Tuning| {
            PresentationScene::build(
                &frame,
                &mut PresentationMemory::new(),
                SceneParams::baseline(1200.0, 700.0, CellMetrics::default()).with_tuning(tuning),
            )
        };
        let id = ObjectId::Window { grid: 2, win: 1000 };
        let baseline = Inspection::build(&frame, &scene_of(Tuning::default()));
        let tuned = Inspection::build(&frame, &scene_of(Tuning::default().with_sidebar_scale(1.5)));
        let (before, after) = (
            baseline.get(id).expect("window under default tuning"),
            tuned.get(id).expect("window under the override"),
        );
        assert_eq!(before.rect_source, Provenance::Layout);
        assert_eq!(after.rect_source, Provenance::Layout);
        assert_eq!(before.cells_source, Some(Provenance::Reported));
        assert_eq!(after.cells_source, Some(Provenance::Reported));
        assert_ne!(
            before.rect, after.rect,
            "a sidebar override moves the pixel rectangle"
        );
        assert_eq!(
            (before.grid, before.win, before.anchor_cell),
            (after.grid, after.win, after.anchor_cell),
            "the reported cell evidence is identical"
        );
        assert!(
            baseline
                .get(ObjectId::Tab { tab: 1 })
                .is_none_or(|tab| tab.cells_source.is_none()),
            "an object Nvim never placed in a grid has no cell evidence"
        );
    }

    #[test]
    fn moving_window_picks_only_painted_pieces_inside_its_displayed_bounds() {
        use crate::presentation::scene::TilePiece;
        use crate::protocol::RedrawEvent;

        let mut core = active_core();
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::WinPos {
                    grid: 2,
                    win: 1000,
                    start_row: 0,
                    start_col: 0,
                    width: 40,
                    height: 10,
                },
                RedrawEvent::Flush,
            ],
        });
        let frame = core.presented_frame();
        let mut scene = PresentationScene::build(
            frame,
            &mut PresentationMemory::new(),
            SceneParams::baseline(1200.0, 700.0, CellMetrics::default()),
        );
        let tile = &mut scene.windows[0];
        let x = tile.rect.x;
        let piece = |dx| {
            Some(TilePiece {
                clip: Rect::new(x + dx, 20.0, 40.0, 60.0),
                offset: [dx, 20.0],
            })
        };
        tile.set_motion([piece(10.0), None, piece(70.0)], [None; 3], 0.0);
        let inspection = Inspection::build(frame, &scene);
        let id = ObjectId::Window { grid: 2, win: 1000 };
        assert_eq!(
            inspection.get(id).unwrap().rect,
            Some(Rect::new(x + 10.0, 20.0, 100.0, 60.0))
        );
        for dx in [15.0, 80.0] {
            assert_eq!(inspection.pick(x + dx, 30.0).unwrap().id, id);
        }
        assert!(inspection.pick(x + 60.0, 30.0).is_none());
    }

    #[test]
    fn completion_menu_provenance_follows_the_anchor_event_then_the_flush() {
        use crate::protocol::{PopupmenuItem, RedrawEvent};

        fn menu(inspection: &Inspection) -> Option<&Object> {
            inspection.get(ObjectId::Popupmenu { occurrence: 1 })
        }

        fn inspect(frame: &PresentedFrame) -> Inspection {
            let scene = PresentationScene::build(
                frame,
                &mut PresentationMemory::new(),
                SceneParams::baseline(1200.0, 700.0, CellMetrics::default()),
            );
            Inspection::build(frame, &scene)
        }
        let mut core = active_core();
        let before = core.presented_frame().clone();
        let show = vec![RedrawEvent::PopupmenuShow {
            items: vec![PopupmenuItem {
                word: "read".into(),
                kind: "f".into(),
                menu: String::new(),
                info: String::new(),
            }],
            selected: 0,
            row: 2,
            col: 4,
            grid: 1,
        }];
        core.step(CoreInput::RedrawBatch {
            events: show.clone(),
        });
        // Nvim batched the event but has not flushed: the retained frame is still the old one.
        let pending = core.presented_frame().clone();
        core.step(CoreInput::RedrawBatch {
            events: vec![RedrawEvent::Flush],
        });
        let flushed = core.presented_frame().clone();

        assert!(menu(&inspect(&before)).is_none(), "no anchor yet");
        assert!(
            menu(&inspect(&pending)).is_none(),
            "a received event is not a presented object until flush"
        );
        let flushed_inspection = inspect(&flushed);
        let presented = menu(&flushed_inspection).expect("published at flush");
        assert_eq!(presented.role_source, Provenance::Reported);
        assert_eq!(presented.rect_source, Provenance::Layout);
        assert_eq!(presented.anchor_cell, Some((2, 4)));
        assert_eq!(presented.cells_source, Some(Provenance::Reported));
        assert!(
            presented
                .reason
                .starts_with("popupmenu_show · grid 1 (2, 4)")
        );
    }

    /// A recorded tuning change reproduces the tuned geometry at every later flush, and
    /// replaying the same capture twice yields identical evidence.
    #[test]
    fn replay_reproduces_a_recorded_tuning_change_at_every_later_flush() {
        use crate::presentation::scene::Tuning;
        use crate::protocol::RedrawEvent;
        use crate::replay::{Recorder, replay_capture};
        let mut core = active_core();
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::GridCursorGoto {
                    grid: 1,
                    row: 1,
                    col: 1,
                },
                RedrawEvent::Flush,
            ],
        });
        let mut recorder = Recorder::new(
            crate::config::LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
            "inspection-test",
            "unit",
        );
        // The capture replays `begin_launch` itself, so only the post-attach inputs follow.
        let mut replayed = SessionCore::new(
            crate::config::LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
        );
        replayed.begin_launch();
        for input in [
            CoreInput::AsyncCompletion {
                completion: crate::state::AsyncCompletion::EligibilityChecked {
                    version: crate::protocol::NvimVersion::new(0, 13, 0, false),
                    ui2: crate::protocol::Ui2ProbeStatus::Active,
                },
            },
            CoreInput::RedrawBatch {
                events: vec![RedrawEvent::GridResize {
                    grid: 1,
                    width: 80,
                    height: 24,
                }],
            },
            CoreInput::RedrawBatch {
                events: vec![RedrawEvent::GridCursorGoto {
                    grid: 1,
                    row: 1,
                    col: 1,
                }],
            },
            CoreInput::RedrawBatch {
                events: vec![RedrawEvent::Flush],
            },
        ] {
            recorder.record(input.clone());
            replayed.step(input);
        }
        let scene_of = |frame: &PresentedFrame| {
            PresentationScene::build(
                frame,
                &mut PresentationMemory::new(),
                SceneParams::baseline(1200.0, 700.0, CellMetrics::default()),
            )
        };
        let baseline = scene_of(replayed.presented_frame());
        let tuned_input = CoreInput::Tuning {
            value: Tuning::default().with_sidebar_scale(1.5),
        };
        recorder.record(tuned_input.clone());
        replayed.step(tuned_input);
        let after_tuning = scene_of(replayed.presented_frame());
        assert!(
            after_tuning.sidebar.width_px > baseline.sidebar.width_px,
            "the override widens the sidebar"
        );
        // A later flush must still carry the override.
        let later = CoreInput::RedrawBatch {
            events: vec![RedrawEvent::Flush],
        };
        recorder.record(later.clone());
        replayed.step(later);
        assert_eq!(
            replayed.presented_frame().tuning.sidebar_scale,
            1.5,
            "the next flush publishes the effective tuning"
        );

        let capture = recorder.finish();
        let first = replay_capture(&capture);
        let second = replay_capture(&capture);
        assert_eq!(first.published_frames, second.published_frames);
        let last = first.published_frames.last().expect("published frame");
        assert_eq!(last.tuning.sidebar_scale, 1.5);
        let scene = scene_of(last);
        let inspection = Inspection::build(last, &scene);
        let tab = inspection
            .objects
            .iter()
            .find(|object| matches!(object.id, ObjectId::Cursor))
            .expect("cursor object");
        assert_eq!(tab.role_source, Provenance::Reported);
    }

    #[test]
    fn pick_returns_the_frontmost_object_and_cursor_without_input() {
        let mut core = active_core();
        core.step(CoreInput::RedrawBatch {
            events: vec![
                crate::protocol::RedrawEvent::GridCursorGoto {
                    grid: 1,
                    row: 3,
                    col: 5,
                },
                crate::protocol::RedrawEvent::Flush,
            ],
        });
        let frame = core.presented_frame();
        let scene = PresentationScene::build(
            frame,
            &mut PresentationMemory::new(),
            SceneParams::baseline(1200.0, 700.0, CellMetrics::default()),
        );
        let inspection = Inspection::build(frame, &scene);
        let cursor = inspection.get(ObjectId::Cursor).expect("cursor");
        let rect = cursor.rect.expect("cursor rect");
        let picked = inspection
            .pick(rect.x + 1.0, rect.y + 1.0)
            .expect("frontmost");
        assert_eq!(picked.id, ObjectId::Cursor);
        let position = frame.cursor.expect("cursor position");
        assert_eq!(cursor.anchor_cell, Some((position.row, position.col)));
        assert!(
            inspection
                .pick(1199.0, 699.0)
                .is_none_or(|o| o.rect.is_some())
        );
    }
}
