use super::tests::active_owned_prefix;
use super::*;
use crate::presentation::scene::{
    CellMetrics, LayoutParams, MotionMode, PresentationScene, Rect, SceneHit, Tuning,
};
use crate::state::{AsyncCompletion, InspectionAnchor, SplitBuffer, UserAction, WindowKind};

const SOURCE: u64 = 2;
const PREVIEW: u64 = 3;
const SOURCE_WIN: i64 = 41;
const PREVIEW_WIN: i64 = 42;

fn redraw(events: Vec<RedrawEvent>) -> CoreInput {
    CoreInput::RedrawBatch { events }
}

fn line(grid: u64, row: u32, text: &str) -> RedrawEvent {
    cells(grid, row, text, 1, false)
}

fn cells(grid: u64, row: u32, text: &str, repeat: u32, wrap: bool) -> RedrawEvent {
    RedrawEvent::GridLine {
        grid,
        row,
        col_start: 0,
        cells: vec![GridLineCell {
            text: text.into(),
            hl_id: Some(0),
            repeat,
        }],
        wrap,
    }
}

fn source_position(win: i64, start_col: u32) -> RedrawEvent {
    RedrawEvent::WinPos {
        grid: SOURCE,
        win,
        start_row: 0,
        start_col,
        width: 10,
        height: 6,
    }
}

fn viewport(win: i64, topline: u64, scroll_delta: i64) -> RedrawEvent {
    RedrawEvent::WinViewport {
        grid: SOURCE,
        win,
        topline,
        botline: 4,
        curline: 1 + topline,
        curcol: 2,
        line_count: Some(3),
        scroll_delta: Some(scroll_delta),
    }
}

fn preview_position(win: i64, start_col: u32) -> RedrawEvent {
    RedrawEvent::WinFloatPos {
        grid: PREVIEW,
        win,
        anchor: "SW".into(),
        anchor_grid: SOURCE,
        anchor_row: 1.0,
        anchor_col: 2.0,
        focusable: true,
        zindex: 50,
        compindex: Some(1),
        screen_row: Some(0),
        screen_col: Some(start_col + 2),
    }
}

fn fixture() -> Recorder {
    let mut recorder = Recorder::new(
        LaunchMode::Owned {
            executable: None,
            args: vec![],
        },
        20,
        8,
        "clean+ui2",
        "unit:interline-inspection",
    );
    for input in active_owned_prefix().into_iter().chain([
        CoreInput::Tuning {
            value: Tuning {
                motion_mode: MotionMode::Full,
                ..Tuning::default()
            },
        },
        CoreInput::Presentation {
            layout: LayoutParams::default(),
        },
        redraw(vec![
            RedrawEvent::GridResize {
                grid: SOURCE,
                width: 10,
                height: 6,
            },
            source_position(SOURCE_WIN, 0),
            RedrawEvent::GridCursorGoto {
                grid: SOURCE,
                row: 1,
                col: 2,
            },
            line(SOURCE, 0, "A"),
            cells(SOURCE, 1, "B", 3, false),
            line(SOURCE, 2, "C"),
            viewport(SOURCE_WIN, 0, 0),
            RedrawEvent::GridResize {
                grid: PREVIEW,
                width: 4,
                height: 2,
            },
            preview_position(PREVIEW_WIN, 0),
            line(PREVIEW, 0, "?"),
            RedrawEvent::MouseOn,
            RedrawEvent::Flush,
        ]),
    ]) {
        recorder.record(input);
    }
    recorder
}

fn source_metadata() -> SplitBuffer {
    SplitBuffer {
        buffer: 11,
        name: "source.rs".into(),
        kind: None,
        inspection: None,
    }
}

fn preview_metadata(text_rows: u32) -> (i64, SplitBuffer) {
    (
        PREVIEW_WIN,
        SplitBuffer {
            buffer: 12,
            name: String::new(),
            kind: Some(WindowKind::LspHover),
            inspection: Some(InspectionAnchor {
                window: SOURCE_WIN,
                buffer: 11,
                row: 1,
                col: 2,
                topline: 0,
                text_rows,
                height: 6,
                leading_fill: 0,
                fixed_col: None,
            }),
        },
    )
}

fn metadata_reply(epoch: usize, windows: Vec<(i64, SplitBuffer)>) -> CoreInput {
    CoreInput::AsyncCompletion {
        completion: AsyncCompletion::SplitBuffers {
            epoch,
            result: Some(windows),
        },
    }
}

fn initial_metadata() -> CoreInput {
    metadata_reply(
        1,
        vec![(SOURCE_WIN, source_metadata()), preview_metadata(3)],
    )
}

fn tail_edit(extra_wrap: bool) -> CoreInput {
    let mut events = vec![cells(SOURCE, 2, "C", 10, true)];
    if extra_wrap {
        events.extend([cells(SOURCE, 3, "D", 10, true), line(SOURCE, 4, "E")]);
    } else {
        events.push(line(SOURCE, 3, "D"));
    }
    // Same cursor, topline, buffer line count and EOF sentinel: the last line wrapped.
    events.extend([viewport(SOURCE_WIN, 0, 0), RedrawEvent::Flush]);
    redraw(events)
}

fn advance(recorder: &mut Recorder, delta_ms: u64) -> usize {
    recorder.record(CoreInput::FrameTick { delta_ms });
    recorder.capture().inputs.len()
}

fn settle(recorder: &mut Recorder) -> usize {
    advance(recorder, 180)
}

fn close_preview() -> CoreInput {
    redraw(vec![
        RedrawEvent::WinClose { grid: PREVIEW },
        RedrawEvent::GridDestroy { grid: PREVIEW },
        RedrawEvent::Flush,
    ])
}

fn replay_fixture(recorder: Recorder) -> ReplayRun {
    let capture = serde_json::from_slice(&serde_json::to_vec(&recorder.finish()).unwrap()).unwrap();
    verify_determinism_and_rebatch_invariance(&capture).unwrap()
}

fn assert_source_hit(
    frame: &PresentedFrame,
    scene: &PresentationScene,
    row: u32,
    visual_row: u32,
    text: &str,
) {
    let x = scene.editor_rect.x + 1.0;
    let y = scene.editor_rect.y + 22.0 * f32::from(u16::try_from(visual_row).unwrap()) + 1.0;
    assert!(
        matches!(scene.hit_test_px(frame, x, y), Some(SceneHit::EditorCell(hit))
        if (hit.grid, hit.win, hit.row, hit.col, hit.cell_text.as_str())
            == (SOURCE, Some(SOURCE_WIN), row, 0, text))
    );
}

fn assert_open_preview(frame: &PresentedFrame, scene: &PresentationScene) {
    let x = scene.editor_rect.x;
    assert_eq!(scene.inspection_gap, Some(Rect::new(x, 44.0, 90.0, 44.0)));
    assert!(
        matches!(scene.hit_test_px(frame, x + 19.0, 45.0), Some(SceneHit::EditorCell(hit))
        if (hit.grid, hit.win, hit.row, hit.col, hit.cell_text.as_str())
            == (PREVIEW, Some(PREVIEW_WIN), 0, 0, "?"))
    );
    assert!(scene.hit_test_px(frame, x + 1.0, 45.0).is_none());
}

#[test]
fn active_interline_yields_to_scroll_and_dismissal_keeps_the_new_viewport() {
    let mut recorder = fixture();
    recorder.record(initial_metadata());
    let opened = settle(&mut recorder);
    recorder.record(CoreInput::FramePainted);
    recorder.record(CoreInput::WheelOffset {
        grid: SOURCE,
        win: SOURCE_WIN,
        rows: -0.5,
    });
    let wheel = recorder.capture().inputs.len();
    recorder.record(redraw(vec![
        RedrawEvent::GridScroll {
            grid: SOURCE,
            top: 0,
            bot: 6,
            left: 0,
            right: 10,
            rows: 1,
            cols: 0,
        },
        line(SOURCE, 5, " "),
        viewport(SOURCE_WIN, 1, 1),
        RedrawEvent::Flush,
    ]));
    // Skip painting the scrolled frame until after dismissing the inspection.
    recorder.record(close_preview());
    let closed = settle(&mut recorder);
    let run = replay_fixture(recorder);

    let (frame, scene, _) = scenes_at_step(&run, opened).unwrap();
    assert!(scene.inspection_gap.is_some());
    let mut cells = crate::accessibility::TextCells::new();
    let tree = crate::accessibility::tree_with_cells(frame, &scene, None, Some(&mut cells));
    let source = tree
        .children
        .iter()
        .find(|n| n.id == crate::accessibility::Id::Window(SOURCE_WIN))
        .unwrap();
    let x = scene.editor_rect.x;
    for (text, y) in [("B", 22.0), ("C", 88.0)] {
        let byte = source.value.find(text).unwrap();
        let cell = cells[&SOURCE_WIN]
            .iter()
            .find(|c| c.bytes.start == byte)
            .unwrap();
        assert_eq!(cell.bounds, Rect::new(x, y, 9.0, 22.0));
    }
    assert_eq!(
        cells[&PREVIEW_WIN][0].bounds,
        Rect::new(x + 18.0, 44.0, 9.0, 22.0)
    );
    let (frame, scene, _) = scenes_at_step(&run, wheel).unwrap();
    assert_eq!(frame.viewports[&SOURCE].topline, 0);
    assert_eq!(
        scene.inspection_gap, None,
        "a cut must not mask fractional scroll"
    );
    assert!(scene.windows[0].scroll_frac_px < 0.0);
    assert_eq!(scene.floats[0].rect.y, 0.0);

    let (frame, scene, _) = scenes_at_step(&run, closed).unwrap();
    assert_eq!(frame.viewports[&SOURCE].topline, 1);
    assert_eq!(scene.inspection_gap, None);
    assert_eq!(scene.floats, []);
    assert_source_hit(frame, &scene, 0, 0, "B");
    assert_source_hit(frame, &scene, 1, 1, "C");
}

#[test]
fn moving_source_reanchors_and_reused_preview_grid_does_not_inherit_the_cut() {
    let mut recorder = fixture();
    recorder.record(initial_metadata());
    let opened = settle(&mut recorder);
    recorder.record(CoreInput::FramePainted);
    recorder.record(redraw(vec![
        source_position(SOURCE_WIN, 4),
        preview_position(PREVIEW_WIN, 4),
        RedrawEvent::Flush,
    ]));
    let moved = settle(&mut recorder);
    recorder.record(CoreInput::FramePainted);
    recorder.record(close_preview());
    let dismissing = advance(&mut recorder, 36);
    recorder.record(redraw(vec![
        RedrawEvent::GridResize {
            grid: PREVIEW,
            width: 4,
            height: 2,
        },
        preview_position(43, 4),
        line(PREVIEW, 0, "!"),
        RedrawEvent::Flush,
    ]));
    let reused = settle(&mut recorder);
    let run = replay_fixture(recorder);

    let (_, scene, _) = scenes_at_step(&run, opened).unwrap();
    let x = scene.editor_rect.x;
    assert_eq!(scene.inspection_gap, Some(Rect::new(x, 44.0, 90.0, 44.0)));
    let (_, scene, _) = scenes_at_step(&run, moved).unwrap();
    assert_eq!(
        scene.inspection_gap,
        Some(Rect::new(x + 36.0, 44.0, 90.0, 44.0))
    );
    assert_eq!(scene.floats[0].rect.x, x + 54.0);
    let (frame, scene, _) = scenes_at_step(&run, dismissing).unwrap();
    let gap = scene.inspection_gap.unwrap();
    assert!(gap.height > 0.0 && gap.height < 44.0);
    assert_eq!(scene.floats, []);
    assert!(scene.hit_test_px(frame, x + 55.0, gap.y + 1.0).is_none());
    let (frame, scene, _) = scenes_at_step(&run, reused).unwrap();
    assert_eq!(scene.inspection_gap, None);
    assert!(
        matches!(scene.hit_test_px(frame, x + 55.0, 1.0), Some(SceneHit::EditorCell(hit))
        if (hit.grid, hit.win, hit.cell_text.as_str()) == (PREVIEW, Some(43), "!"))
    );
}

#[test]
fn source_edit_interrupts_an_opening_without_displacing_the_new_text() {
    let mut recorder = fixture();
    recorder.record(initial_metadata());
    let opening = advance(&mut recorder, 36);
    recorder.record(CoreInput::FramePainted);
    recorder.record(tail_edit(true));
    let edited = advance(&mut recorder, 0);
    let run = replay_fixture(recorder);

    let (frame, scene, _) = scenes_at_step(&run, opening).unwrap();
    let gap = scene.inspection_gap.unwrap();
    assert!(gap.height > 0.0 && gap.height < 44.0);
    assert_source_hit(frame, &scene, 1, 1, "B");
    let (frame, scene, _) = scenes_at_step(&run, edited).unwrap();
    assert_eq!(scene.inspection_gap, None);
    assert_eq!(scene.floats[0].rect.y, 0.0);
    assert_source_hit(frame, &scene, 4, 4, "E");
}

#[test]
fn first_interline_lookup_cannot_lend_tail_rows_occupied_by_an_intervening_edit() {
    for (text_rows, paint_before_reply) in [(3, true), (4, false), (5, true), (5, false)] {
        let mut recorder = fixture();
        let edited = text_rows > 3;
        if edited {
            recorder.record(CoreInput::UserAction {
                action: UserAction::KeyInput { keys: "x".into() },
            });
            recorder.record(tail_edit(text_rows == 5));
        } else {
            recorder.record(redraw(vec![RedrawEvent::Flush]));
        }
        if paint_before_reply {
            recorder.record(CoreInput::FramePainted);
        }
        let reply = recorder.capture().inputs.len();
        recorder.record(initial_metadata());
        let shown = settle(&mut recorder);
        if edited {
            recorder.record(metadata_reply(2, vec![preview_metadata(text_rows)]));
            settle(&mut recorder);
        }
        let run = replay_fixture(recorder);
        let lookups: Vec<_> = run.steps[..reply]
            .iter()
            .flat_map(|step| {
                step.effects
                    .iter()
                    .map(move |effect| (step.flush_index, effect))
            })
            .filter(|(_, effect)| matches!(effect, CoreEffect::QuerySplitBuffers { .. }))
            .collect();
        assert_eq!(
            lookups,
            [(
                1,
                &CoreEffect::QuerySplitBuffers {
                    epoch: 1,
                    windows: vec![SOURCE_WIN, PREVIEW_WIN]
                }
            )]
        );
        let (frame, scene, _) = scenes_at_step(&run, shown).unwrap();
        assert_eq!(frame.flush_index, 2);
        assert_eq!(frame.viewports[&SOURCE].topline, 0);
        assert_eq!(frame.cursor.unwrap().row, 1);
        assert_source_hit(frame, &scene, 1, 1, "B");
        if edited {
            let (last_row, text) = if text_rows == 5 { (4, "E") } else { (3, "D") };
            assert_eq!(
                frame.split_buffers.get(&SOURCE_WIN),
                Some(&source_metadata())
            );
            assert_eq!(frame.split_buffers.get(&PREVIEW_WIN), None);
            assert_eq!(
                scene.inspection_gap, None,
                "stale reply opened a gap after an edit (paint={paint_before_reply})"
            );
            assert_source_hit(frame, &scene, last_row, last_row, text);
            assert!(
                run.steps[reply]
                    .effects
                    .contains(&CoreEffect::QuerySplitBuffers {
                        epoch: 2,
                        windows: vec![PREVIEW_WIN],
                    })
            );
            let (fresh, scene, _) = scenes_at_step(&run, run.steps.len()).unwrap();
            assert_eq!(
                fresh.split_buffers.get(&SOURCE_WIN),
                Some(&source_metadata())
            );
            assert_eq!(
                fresh.split_buffers.get(&PREVIEW_WIN),
                Some(&preview_metadata(text_rows).1)
            );
            if text_rows == 4 {
                assert_open_preview(fresh, &scene);
                assert_source_hit(fresh, &scene, 1, 1, "B");
                assert_source_hit(fresh, &scene, 3, 5, "D");
            } else {
                assert_eq!(scene.inspection_gap, None);
                assert_source_hit(fresh, &scene, 4, 4, "E");
            }
            assert_eq!(
                run.all_effects
                    .iter()
                    .filter(|effect| matches!(effect, CoreEffect::SendInput { .. }))
                    .collect::<Vec<_>>(),
                [&CoreEffect::SendInput { keys: "x".into() }]
            );
        } else {
            assert_open_preview(frame, &scene);
            assert_source_hit(frame, &scene, 2, 4, "C");
        }
    }
}

#[test]
fn a_preview_at_smaller_cell_size_fits_the_rows_it_was_lent() {
    use crate::typography::{Role, Typography};

    // The workshop's inspection style (90% in docs/workshop.kdl; 80% here for a round
    // number) measures a smaller face. The loan stays in verified blank source rows;
    // the gap and the closing retraction follow the preview's own cell size.
    let mut recorder = fixture();
    recorder.record(initial_metadata());
    let native = crate::font::EffectiveFont::default_with_scale(1.0);
    let mut fonts = Typography::parse(r#"[{"role":"hover","scale":80}]"#)
        .unwrap()
        .resolve(&native, &[]);
    let inspect = CellMetrics {
        cell_width: 7.2,
        line_height: 17.6,
    };
    fonts.get_mut(&Role::Hover).unwrap().grid_metrics = Some(inspect);
    recorder.record(CoreInput::Typography {
        fonts: fonts.into(),
    });
    let opened = settle(&mut recorder);
    recorder.record(close_preview());
    let closing = advance(&mut recorder, 60);
    let closed = settle(&mut recorder);
    let run = replay_fixture(recorder);

    let (frame, scene, _) = scenes_at_step(&run, opened).unwrap();
    let x = scene.editor_rect.x;
    assert_eq!(scene.inspection_gap, Some(Rect::new(x, 44.0, 90.0, 35.2)));
    let preview = &scene.floats[0];
    assert_eq!(preview.metrics, inspect);
    assert_eq!(preview.rect, Rect::new(x + 18.0, 44.0, 28.8, 35.2));
    assert!(
        matches!(scene.hit_test_px(frame, x + 19.0, 45.0), Some(SceneHit::EditorCell(hit))
            if (hit.grid, hit.win, hit.row, hit.col) == (PREVIEW, Some(PREVIEW_WIN), 0, 0))
    );
    assert!(
        matches!(scene.hit_test_px(frame, x + 1.0, 80.2), Some(SceneHit::EditorCell(hit))
            if (hit.grid, hit.row, hit.cell_text.as_str()) == (SOURCE, 2, "C")),
        "source row 2 follows the smaller loan"
    );

    let (_, scene, _) = scenes_at_step(&run, closing).unwrap();
    let gap = scene.inspection_gap.expect("the retraction is in progress");
    assert!(gap.height > 0.0 && gap.height < 35.2, "{gap:?}");
    assert_eq!((gap.x, gap.y, gap.width), (x, 44.0, 90.0));

    let (_, scene, _) = scenes_at_step(&run, closed).unwrap();
    assert_eq!(scene.inspection_gap, None);
}
