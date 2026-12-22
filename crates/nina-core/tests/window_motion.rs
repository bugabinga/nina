//! Scene-level checks for shared motion paint geometry, hit targets and caret placement.

use nina_core::config::LaunchMode;
use nina_core::presentation::scene::{
    CellMetrics, MotionMode, PresentationMemory, PresentationScene, SceneHit, SceneParams, Tuning,
};
use nina_core::protocol::{GridLineCell, NvimVersion, PopupmenuItem, RedrawEvent, Ui2ProbeStatus};
use nina_core::state::{AsyncCompletion, CoreEffect, CoreInput, SessionCore, UserAction};

#[derive(Clone, Copy)]
enum Axis {
    Across,
    Down,
}

impl Axis {
    fn pos(self, along: u32, cross: u32) -> (u32, u32) {
        match self {
            Self::Across => (cross, along),
            Self::Down => (along, cross),
        }
    }

    fn point(self, scene: &PresentationScene, along: f32, cross: f32) -> (f32, f32) {
        let (col, row) = match self {
            Self::Across => (along, cross),
            Self::Down => (cross, along),
        };
        (
            scene.editor_rect.x + col * 10.0,
            scene.editor_rect.y + row * 10.0,
        )
    }

    fn rect(self, grid: u64, along: u32, extent: u32, text: &str) -> Vec<RedrawEvent> {
        let (row, col) = self.pos(along, 0);
        let (height, width) = self.pos(extent, 4);
        let mut events = vec![
            RedrawEvent::GridResize {
                grid,
                width,
                height,
            },
            RedrawEvent::WinPos {
                grid,
                win: if grid == 2 { 1000 } else { 1001 },
                start_row: row,
                start_col: col,
                width,
                height,
            },
        ];
        events.extend((0..height).map(|row| RedrawEvent::GridLine {
            grid,
            row,
            col_start: 0,
            cells: vec![GridLineCell {
                text: text.into(),
                hl_id: Some(0),
                repeat: width,
            }],
            wrap: false,
        }));
        events
    }
}

fn publish(core: &mut SessionCore, mut events: Vec<RedrawEvent>) {
    events.push(RedrawEvent::Flush);
    core.step(CoreInput::RedrawBatch { events });
    core.step(CoreInput::FramePainted);
}

fn workspace(axis: Axis, single: bool) -> SessionCore {
    let mut core = SessionCore::new(
        LaunchMode::Owned {
            executable: None,
            args: vec![],
        },
        80,
        24,
    );
    for completion in [
        AsyncCompletion::UiAttached,
        AsyncCompletion::EligibilityChecked {
            version: NvimVersion::new(0, 13, 0, false),
            ui2: Ui2ProbeStatus::Active,
        },
    ] {
        core.step(CoreInput::AsyncCompletion { completion });
    }
    let mut events = vec![RedrawEvent::GridResize {
        grid: 1,
        width: 80,
        height: 24,
    }];
    events.extend(axis.rect(2, 0, if single { 9 } else { 4 }, "L"));
    if !single {
        events.extend(axis.rect(3, 5, 4, "R"));
    }
    events.push(RedrawEvent::GridCursorGoto {
        grid: 2,
        row: 1,
        col: 1,
    });
    publish(&mut core, events);
    core
}

fn scene(core: &SessionCore) -> PresentationScene {
    PresentationScene::build(
        core.presented_frame(),
        &mut PresentationMemory::new(),
        SceneParams::baseline(
            900.0,
            360.0,
            CellMetrics {
                cell_width: 10.0,
                line_height: 10.0,
            },
        ),
    )
}

fn hit(
    core: &SessionCore,
    scene: &PresentationScene,
    (x, y): (f32, f32),
) -> Option<(u64, u32, u32, String)> {
    match scene.hit_test_px(core.presented_frame(), x, y) {
        Some(SceneHit::EditorCell(t)) => Some((t.grid, t.row, t.col, t.cell_text)),
        _ => None,
    }
}

#[expect(
    clippy::unwrap_used,
    reason = "missing expected scene geometry fails the test"
)]
fn assert_cell(
    core: &SessionCore,
    scene: &PresentationScene,
    axis: Axis,
    along: f32,
    source: u32,
    grid: u64,
    text: &str,
) {
    let (row, col) = axis.pos(source, 1);
    let (x, y) = axis.point(scene, along, 1.5);
    let tile = scene.windows.iter().find(|p| p.grid == grid).unwrap();
    let piece = tile
        .motion_pieces()
        .unwrap()
        .iter()
        .flatten()
        .find(|p| p.clip.contains(x, y))
        .unwrap();
    let [dx, dy] = piece.offset;
    assert!(tile.rect.contains(x - dx, y - dy));
    assert_eq!(
        hit(core, scene, (x, y)),
        Some((grid, row, col, text.into()))
    );
}

#[test]
fn both_joins_carry_the_retiring_boundary_without_invisible_grid_one_targets() {
    for axis in [Axis::Across, Axis::Down] {
        for (survivor, retired, text) in [(2, 3, "L"), (3, 2, "R")] {
            let mut core = workspace(axis, false);
            let mut events = axis.rect(survivor, 0, 9, text);
            events.extend([
                RedrawEvent::WinClose { grid: retired },
                RedrawEvent::GridDestroy { grid: retired },
                RedrawEvent::GridCursorGoto {
                    grid: survivor,
                    row: 1,
                    col: 1,
                },
            ]);
            publish(&mut core, events);
            core.step(CoreInput::FrameTick { delta_ms: 72 });
            let mid = scene(&core);
            let along = if survivor == 3 { 0.625 } else { 0.0 };
            assert_cell(&core, &mid, axis, along + 1.5, 1, survivor, text);
            let caret = mid.cursor_rect.unwrap();
            assert_eq!((caret.x, caret.y), axis.point(&mid, along + 1.0, 1.0));
            let masked = if survivor == 3 { 0.25 } else { 8.75 };
            assert_eq!(hit(&core, &mid, axis.point(&mid, masked, 1.5)), None);
            assert_eq!(hit(&core, &mid, axis.point(&mid, 9.5, 1.5)).unwrap().0, 1);
            let seam = mid.windows[0].motion_seam().unwrap().0[0].unwrap();
            let edge = if survivor == 3 { 0.625 } else { 8.275 };
            let (x, y) = axis.point(&mid, edge, 0.0);
            assert!((seam.x - x).abs() < 0.001 && (seam.y - y).abs() < 0.001);
        }
    }
}

#[test]
fn exchange_has_one_caret_no_overlap_and_the_same_endpoint_as_motion_off() {
    for axis in [Axis::Across, Axis::Down] {
        let mut core = workspace(axis, false);
        let mut events = axis.rect(2, 5, 4, "L");
        events.extend(axis.rect(3, 0, 4, "R"));
        publish(&mut core, events);
        let mut skipped = core.clone();
        core.step(CoreInput::FrameTick { delta_ms: 24 });
        let _ = scene(&core);
        core.step(CoreInput::FramePainted);
        core.step(CoreInput::FrameTick { delta_ms: 48 });
        skipped.step(CoreInput::FrameTick { delta_ms: 72 });
        let mid = scene(&core);
        assert_eq!(mid, scene(&skipped));
        // Both pieces of the wrapping strip remain readable, including the
        // parts crossing their final window bounds. Each row is four ASCII cells.
        let mut cells = nina_core::accessibility::TextCells::new();
        nina_core::accessibility::tree_with_cells(
            core.presented_frame(),
            &mid,
            None,
            Some(&mut cells),
        );
        for along in 0..9_u8 {
            let (x, y) = axis.point(&mid, f32::from(along) + 0.5, 1.5);
            let Some((grid, row, col, _)) = hit(&core, &mid, (x, y)) else {
                continue;
            };
            let win = if grid == 2 { 1000 } else { 1001 };
            let byte = (row * 5 + col) as usize;
            assert!(
                cells[&win]
                    .iter()
                    .any(|cell| cell.bytes.start == byte && cell.bounds.contains(x, y)),
                "missing accessible cell at {x},{y} in window {win}"
            );
        }
        assert_cell(&core, &mid, axis, 1.5, 2, 3, "R");
        assert_cell(&core, &mid, axis, 5.5, 1, 2, "L");
        let caret = mid.cursor_rect.unwrap();
        assert_eq!((caret.x, caret.y), axis.point(&mid, 5.0, 1.0));
        assert_eq!(hit(&core, &mid, axis.point(&mid, 3.5, 1.5)), None);
        assert_eq!(hit(&core, &mid, axis.point(&mid, 8.5, 1.5)), None);
        assert_eq!(hit(&core, &mid, axis.point(&mid, 9.5, 1.5)).unwrap().0, 1);

        let mut disabled = core.clone();
        disabled.step(CoreInput::Tuning {
            value: Tuning {
                motion_mode: MotionMode::None,
                ..Tuning::default()
            },
        });
        core.step(CoreInput::FrameTick { delta_ms: 72 });
        let end = scene(&core);
        let off = scene(&disabled);
        assert_eq!(end.windows, off.windows);
        assert_eq!(end.cursor_rect, off.cursor_rect);
        assert_eq!(
            hit(&core, &end, axis.point(&end, 5.5, 1.5)),
            hit(&disabled, &off, axis.point(&off, 5.5, 1.5))
        );
        assert!(end.tile_motion_rect.is_none());
        assert!(!core.motion_active());
    }
}

#[test]
fn split_reveal_contains_the_new_caret_and_close_during_entry_removes_its_grid() {
    for axis in [Axis::Across, Axis::Down] {
        let mut core = workspace(axis, true);
        let mut events = axis.rect(2, 0, 4, "L");
        events.extend(axis.rect(3, 5, 4, "R"));
        events.push(RedrawEvent::GridCursorGoto {
            grid: 3,
            row: 1,
            col: 1,
        });
        publish(&mut core, events);
        let before = scene(&core);
        assert!(before.tile_motion_rect.is_some());
        let caret = before.cursor_rect.unwrap();
        assert_eq!(
            hit(&core, &before, (caret.x + 5.0, caret.y + 5.0)),
            Some((3, 1, 1, "R".into()))
        );
        assert_eq!(hit(&core, &before, axis.point(&before, 8.5, 3.5)), None);
        core.step(CoreInput::FrameTick { delta_ms: 18 });
        let mut events = axis.rect(2, 0, 9, "L");
        events.extend([
            RedrawEvent::WinClose { grid: 3 },
            RedrawEvent::GridDestroy { grid: 3 },
            RedrawEvent::GridCursorGoto {
                grid: 2,
                row: 1,
                col: 1,
            },
        ]);
        publish(&mut core, events);
        let after = scene(&core);
        assert_eq!(after.windows.len(), 1);
        assert_eq!(hit(&core, &after, axis.point(&after, 6.5, 1.5)), None);
    }
}

#[test]
fn a_join_keeps_the_surviving_split_panes_in_flight_clip() {
    for axis in [Axis::Across, Axis::Down] {
        for new_on_far_side in [false, true] {
            let mut core = workspace(axis, true);
            let (original, entering) = if new_on_far_side { (0, 5) } else { (5, 0) };
            let mut split = axis.rect(2, original, 4, "L");
            split.extend(axis.rect(3, entering, 4, "R"));
            split.push(RedrawEvent::GridCursorGoto {
                grid: 3,
                row: 1,
                col: 1,
            });
            publish(&mut core, split);
            core.step(CoreInput::FrameTick { delta_ms: 18 });
            let before = scene(&core);
            let masked = if new_on_far_side { 8.5 } else { 0.5 };
            let stepped = if new_on_far_side { 7.5 } else { 1.5 };
            let retired = if new_on_far_side { 1.5 } else { 7.5 };
            let caret = before.cursor_rect.unwrap();
            let before_target = hit(&core, &before, (caret.x + 5.0, caret.y + 5.0));
            assert_eq!(before_target, Some((3, 1, 1, "R".into())));
            assert_eq!(hit(&core, &before, axis.point(&before, masked, 1.5)), None);
            assert_eq!(
                hit(&core, &before, axis.point(&before, stepped, 0.15)),
                None
            );
            assert_eq!(
                hit(&core, &before, axis.point(&before, stepped, 1.5))
                    .unwrap()
                    .0,
                3
            );
            assert_eq!(
                hit(&core, &before, axis.point(&before, retired, 1.5))
                    .unwrap()
                    .0,
                2
            );

            let mut join = axis.rect(3, 0, 9, "R");
            join.extend([
                RedrawEvent::WinClose { grid: 2 },
                RedrawEvent::GridDestroy { grid: 2 },
                RedrawEvent::GridCursorGoto {
                    grid: 3,
                    row: 1,
                    col: 1,
                },
            ]);
            publish(&mut core, join);
            let after = scene(&core);
            assert_eq!(after.windows.len(), 1);
            assert_eq!(after.windows[0].grid, 3);
            assert_eq!(hit(&core, &after, axis.point(&after, masked, 1.5)), None);
            assert_eq!(hit(&core, &after, axis.point(&after, stepped, 0.15)), None);
            assert_eq!(
                hit(&core, &after, axis.point(&after, stepped, 1.5))
                    .unwrap()
                    .0,
                3
            );
            assert_eq!(hit(&core, &after, axis.point(&after, retired, 1.5)), None);
            assert_eq!(after.cursor_rect, Some(caret));
            assert_eq!(
                hit(&core, &after, (caret.x + 5.0, caret.y + 5.0)),
                before_target
            );

            let mut disabled = core.clone();
            disabled.step(CoreInput::Tuning {
                value: Tuning {
                    motion_mode: MotionMode::None,
                    ..Tuning::default()
                },
            });
            core.step(CoreInput::FrameTick { delta_ms: 72 });
            let mid = scene(&core);
            assert_eq!(
                hit(&core, &mid, axis.point(&mid, masked, 1.5)).unwrap().0,
                3
            );
            core.step(CoreInput::FrameTick { delta_ms: 128 });
            let end = scene(&core);
            let off = scene(&disabled);
            assert!(end.tile_motion_rect.is_none());
            assert_eq!(end.windows, off.windows);
            assert_eq!(end.cursor_rect, off.cursor_rect);
        }
    }
}

#[test]
fn a_direct_drag_never_replays_the_acknowledged_resize() {
    let axis = Axis::Across;
    let mut core = workspace(axis, false);
    let mut settled = core.clone();
    let resize = || {
        let mut events = axis.rect(2, 0, 6, "L");
        events.extend(axis.rect(3, 7, 2, "R"));
        events
    };
    publish(&mut core, resize());
    let first = scene(&core);
    assert_cell(&core, &first, axis, 5.5, 0, 3, "R");
    core.step(CoreInput::FrameTick { delta_ms: 72 });
    let mid = scene(&core);
    assert_cell(&core, &mid, axis, 7.25, 0, 3, "R");

    let mouse = |action: &str| CoreInput::UserAction {
        action: UserAction::PointerCellClick {
            button: "left".into(),
            action: action.into(),
            modifier: String::new(),
            grid: 1,
            row: 1,
            col: 4,
        },
    };
    for action in ["press", "drag", "release"] {
        assert!(
            settled
                .step(mouse(action))
                .iter()
                .any(|e| matches!(e, CoreEffect::SendMouse { .. }))
        );
    }
    // The last redraw may arrive after the host has delivered release.
    publish(&mut settled, resize());
    let dragged = scene(&settled);
    assert!(dragged.tile_motion_rect.is_none());
    assert_eq!(
        hit(&settled, &dragged, axis.point(&dragged, 7.5, 1.5))
            .unwrap()
            .0,
        3
    );
}

#[test]
fn focus_reversal_keeps_both_windows_still_and_respects_host_preferences() {
    let axis = Axis::Across;
    let mut core = workspace(axis, false);
    let before = scene(&core);
    let switch = |core: &mut SessionCore, grid| {
        publish(
            core,
            vec![RedrawEvent::GridCursorGoto {
                grid,
                row: 1,
                col: 1,
            }],
        );
    };
    switch(&mut core, 3);
    core.step(CoreInput::FrameTick { delta_ms: 42 });
    let mid = scene(&core);
    assert_eq!(mid.windows[0].rect, before.windows[0].rect);
    assert_eq!(mid.windows[1].rect, before.windows[1].rect);
    assert!(mid.windows[1].focused && !mid.windows[0].focused);
    let weights = [2, 3].map(|grid| core.presented_frame().feedback.focus_emphasis(grid));
    assert!(weights[1] > weights[0]);
    switch(&mut core, 2);
    assert!(scene(&core).windows[0].focused);
    assert_eq!(
        [2, 3].map(|grid| core.presented_frame().feedback.focus_emphasis(grid)),
        weights
    );
    core.step(CoreInput::EnvironmentChange {
        scale_factor_milli: 1000,
        focused: true,
        reduce_motion: true,
    });
    assert_eq!(core.presented_frame().feedback.focus_emphasis(2), 0.0);
    assert!(!core.motion_active());
    switch(&mut core, 3);
    assert!(scene(&core).windows[1].focused);
    assert!(!core.motion_active());
}

fn reattached(core: &mut SessionCore, restart: bool) {
    if restart {
        core.step(CoreInput::AsyncCompletion {
            completion: AsyncCompletion::RestartTransportReady,
        });
    } else {
        core.step(CoreInput::AsyncCompletion {
            completion: AsyncCompletion::TransportLost {
                cause: nina_core::state::DisconnectCause::ChildStatusUnknown {
                    executable: "nvim".into(),
                    detail: "eof".into(),
                },
            },
        });
        assert!(matches!(
            core.step(CoreInput::UserAction {
                action: UserAction::RequestRetry,
            })
            .as_slice(),
            [CoreEffect::RetrySession { .. }]
        ));
    }
    assert!(matches!(
        core.step(CoreInput::AsyncCompletion {
            completion: AsyncCompletion::UiAttached,
        })
        .as_slice(),
        [CoreEffect::CheckEligibility]
    ));
    core.step(CoreInput::AsyncCompletion {
        completion: AsyncCompletion::EligibilityChecked {
            version: NvimVersion::new(0, 13, 0, false),
            ui2: Ui2ProbeStatus::Active,
        },
    });
    core.step(CoreInput::FramePainted);
}

/// After a retry or `:restart` the first frame is an initial display, which settles without
/// travel (frozen spec: "Initial display, reattach ... settle without travel").
#[test]
fn first_frame_after_retry_or_restart_settles_without_focus_entry() {
    // Nvim always resizes the root grid first, but nothing orders a plugin's
    // win-pos or the cursor after it within the same flush. Model a first batch that
    // carries only the tiled windows, tabline and caret as well.
    for restart in [false, true] {
        for root_resized in [true, false] {
            let mut core = workspace(Axis::Across, false);
            assert!(core.presented_frame().flush_index > 0);
            reattached(&mut core, restart);
            let mut events = root_resized
                .then_some(RedrawEvent::GridResize {
                    grid: 1,
                    width: 80,
                    height: 24,
                })
                .into_iter()
                .collect::<Vec<_>>();
            events.extend(Axis::Across.rect(2, 0, 4, "L"));
            events.extend(Axis::Across.rect(3, 5, 4, "R"));
            events.extend([
                RedrawEvent::TablineUpdate {
                    current_tab: 1,
                    tabs: vec![],
                    current_buffer: 1,
                    buffers: vec![],
                },
                RedrawEvent::GridCursorGoto {
                    grid: 2,
                    row: 1,
                    col: 1,
                },
            ]);
            publish(&mut core, events);
            let case = format!("restart={restart} root_resized={root_resized}");
            // A pulse starts at opacity 0 on its first frame, so look one tick ahead.
            for _ in 0..2 {
                core.step(CoreInput::FrameTick { delta_ms: 16 });
            }
            let frame = core.presented_frame();
            assert_eq!(
                [2, 3].map(|grid| frame.feedback.focus_emphasis(grid)),
                [0.0; 2],
                "{case}: a new session's first frame must not start a focus pulse"
            );
            assert!(
                frame.feedback.float_edges.is_empty() && frame.feedback.float_moves.is_empty(),
                "{case}: no float entry; edges={:?} moves={:?}",
                frame.feedback.float_edges,
                frame.feedback.float_moves
            );
            assert!(
                !core.motion_active(),
                "{case}: nothing to animate once attached"
            );
        }
    }
}

#[test]
fn completion_edge_acknowledges_entry_without_revealing_or_resetting_the_items() {
    let mut core = workspace(Axis::Across, true);
    let list = |words: &[&str]| RedrawEvent::PopupmenuShow {
        items: words
            .iter()
            .map(|word| PopupmenuItem {
                word: (*word).into(),
                kind: String::new(),
                menu: String::new(),
                info: String::new(),
            })
            .collect(),
        selected: 0,
        row: 1,
        col: 1,
        grid: 2,
    };
    publish(&mut core, vec![list(&["alpha", "alpine"])]);
    let first = scene(&core);
    let menu = first.popupmenu.unwrap();
    let x = menu.rect.x + 2.0;
    let y = menu.first_row_y() + menu.row_height_px * 0.5;
    assert_eq!(core.presented_frame().menu_alpha, 1.0);
    assert_eq!(
        menu.hit_test_px(core.presented_frame(), x, y),
        Some(SceneHit::Completion { item: Some(0) })
    );
    assert_eq!(core.presented_frame().feedback.completion_emphasis(), 1.0);
    core.step(CoreInput::FrameTick { delta_ms: 60 });
    let midway = core.presented_frame().feedback.completion_emphasis();
    assert!(midway > 0.0 && midway < 1.0);
    let generation = core
        .presented_frame()
        .popupmenu
        .as_ref()
        .unwrap()
        .generation;
    publish(&mut core, vec![list(&["alpha"])]);
    assert_ne!(
        core.presented_frame()
            .popupmenu
            .as_ref()
            .unwrap()
            .generation,
        generation
    );
    assert_eq!(
        core.presented_frame().feedback.completion_emphasis(),
        midway
    );
    assert_eq!(core.presented_frame().menu_alpha, 1.0);
    core.step(CoreInput::Tuning {
        value: Tuning {
            motion_mode: MotionMode::Reduced,
            ..Tuning::default()
        },
    });
    assert_eq!(core.presented_frame().feedback.completion_emphasis(), 0.0);
    assert!(scene(&core).popupmenu.is_some());
}

#[test]
fn replacing_the_buffer_in_the_same_window_never_glides_from_its_old_caret() {
    let mut core = workspace(Axis::Across, true);
    let select = |current_buffer, col| {
        vec![
            RedrawEvent::TablineUpdate {
                current_tab: 1,
                tabs: vec![],
                current_buffer,
                buffers: vec![],
            },
            RedrawEvent::GridCursorGoto {
                grid: 2,
                row: 1,
                col,
            },
        ]
    };
    publish(&mut core, select(1, 7));
    core.step(CoreInput::FrameTick { delta_ms: 200 });
    publish(&mut core, select(2, 1));
    let result = scene(&core);
    assert!(result.tile_motion_rect.is_none());
    assert_eq!(
        result.cursor_rect,
        Some(result.windows[0].cell_rect(1, 1, result.metrics))
    );
    assert!(!core.motion_active());
}

#[test]
fn buffer_replacement_drops_pending_cell_glow_without_treating_new_text_as_an_edit() {
    let mut core = workspace(Axis::Across, true);
    let buffer = |current_buffer| RedrawEvent::TablineUpdate {
        current_tab: 1,
        tabs: vec![],
        current_buffer,
        buffers: vec![],
    };
    let edit = |col_start, text: &str| RedrawEvent::GridLine {
        grid: 2,
        row: 1,
        col_start,
        cells: vec![GridLineCell {
            text: text.into(),
            hl_id: Some(0),
            repeat: 1,
        }],
        wrap: false,
    };
    let accented_columns = |core: &SessionCore| {
        core.presented_frame()
            .feedback
            .cells
            .iter()
            .filter(|pulse| pulse.origin.grid == 2 && pulse.origin.row == 1)
            .map(|pulse| pulse.origin.col)
            .collect::<Vec<_>>()
    };
    publish(&mut core, vec![buffer(1)]);
    publish(&mut core, vec![edit(2, "X")]);
    core.step(CoreInput::FrameTick { delta_ms: 24 });
    assert_eq!(accented_columns(&core), [2]);

    let mut edited = core.clone();
    publish(&mut edited, vec![edit(4, "Y")]);
    assert_eq!(
        accented_columns(&edited),
        [2, 4],
        "both accents coexist in the same buffer"
    );

    publish(&mut core, vec![buffer(2), edit(4, "Y")]);
    assert_eq!(core.presented_frame().cell_text(2, 1, 4), Some("Y"));
    assert!(
        accented_columns(&core).is_empty(),
        "neither buffer should leave a cell accent"
    );
}
