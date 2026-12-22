//! Grid sizes Nina requests from Nvim for roles whose face has its own cell metrics.

use std::ops::Not as _;
use std::sync::Arc;

use nina_core::config::LaunchMode;
use nina_core::font::GridFace;
use nina_core::presentation::scene::{CellMetrics, LayoutParams};
use nina_core::protocol::{NvimVersion, RedrawEvent, TabEntry, Ui2ProbeStatus};
use nina_core::replay::{Capture, Recorder, replay_capture, scenes_at_step};
use nina_core::state::{
    AsyncCompletion, CoreEffect, CoreInput, SessionCore, SplitBuffer, Ui2Windows, WindowKind,
};
use nina_core::typography::{Ink, Role, RoleFont, RoleFonts};

const EDITOR: CellMetrics = CellMetrics {
    cell_width: 10.0,
    line_height: 22.0,
};
const TERMINAL: CellMetrics = CellMetrics {
    cell_width: 7.5,
    line_height: 17.6,
};
const READING: CellMetrics = CellMetrics {
    cell_width: 15.0,
    line_height: 33.0,
};
const INSPECT: CellMetrics = CellMetrics {
    cell_width: 9.0,
    line_height: 20.0,
};
const TERMINAL_WIN: i64 = 100;
const DIALOG_WIN: i64 = 3000;
const HOVER_WIN: i64 = 4000;

fn role_font(family: &str, size_px: f32, metrics: CellMetrics) -> RoleFont {
    RoleFont {
        ink: Arc::new(Ink {
            requested_families: vec![family.into()],
            ..Ink::default()
        }),
        families: vec![family.into()],
        size_px,
        explicit_size: true,
        completion_metrics: None,
        grid_metrics: Some(metrics),
        linespace_px: 0.0,
        face: GridFace::default(),
    }
}

/// Terminal, dialog and inspection faces, each present only when it carries measured metrics.
fn fonts(
    terminal: Option<CellMetrics>,
    dialog: Option<CellMetrics>,
    hover: Option<CellMetrics>,
) -> Arc<RoleFonts> {
    let faces = [
        (Role::Terminal, "Nugu Mono", 12.0_f32),
        (Role::Dialog, "Nugu Serif", 22.5),
        (Role::Hover, "Nugu Sans Condensed", 13.5),
    ];
    Arc::new(
        faces
            .into_iter()
            .zip([terminal, dialog, hover])
            .filter_map(|((role, family, size), metrics)| {
                metrics.map(|metrics| (role, role_font(family, size, metrics)))
            })
            .collect(),
    )
}

fn eligible_core() -> SessionCore {
    core_with(Some(LayoutParams {
        viewport_width_px: 1460.0,
        viewport_height_px: 704.0,
        metrics: EDITOR,
        ..LayoutParams::default()
    }))
}

/// An eligible ui2 session; `layout` is the host measurement, when it has reported one.
fn core_with(layout: Option<LayoutParams>) -> SessionCore {
    let mut core = SessionCore::new(
        LaunchMode::Owned {
            executable: None,
            args: vec![],
        },
        120,
        32,
    );
    for completion in [
        AsyncCompletion::UiAttached,
        AsyncCompletion::EligibilityChecked {
            version: NvimVersion::new(0, 13, 0, false),
            ui2: Ui2ProbeStatus::Active,
        },
        AsyncCompletion::Ui2Windows {
            windows: Ui2Windows {
                dialog: Some(DIALOG_WIN),
                ..Default::default()
            },
        },
    ] {
        core.step(CoreInput::AsyncCompletion { completion });
    }
    if let Some(layout) = layout {
        core.step(CoreInput::Presentation { layout });
    }
    core
}

fn layout_events(terminal_cells: (u32, u32)) -> Vec<RedrawEvent> {
    vec![
        RedrawEvent::GridResize {
            grid: 1,
            width: 120,
            height: 32,
        },
        RedrawEvent::WinPos {
            grid: 5,
            win: TERMINAL_WIN,
            start_row: 0,
            start_col: 0,
            width: 80,
            height: 20,
        },
        RedrawEvent::GridResize {
            grid: 5,
            width: terminal_cells.0,
            height: terminal_cells.1,
        },
        RedrawEvent::GridResize {
            grid: 30,
            width: 40,
            height: 10,
        },
        RedrawEvent::WinFloatPos {
            grid: 30,
            win: DIALOG_WIN,
            anchor: "NW".into(),
            anchor_grid: 1,
            anchor_row: 5.0,
            anchor_col: 20.0,
            focusable: true,
            zindex: 200,
            compindex: Some(1),
            screen_row: Some(5),
            screen_col: Some(20),
        },
        RedrawEvent::Flush,
    ]
}

/// A terminal split at the editor's cells and a ui2 dialog, both at Nvim's own sizes.
fn layout(core: &mut SessionCore, terminal_cells: (u32, u32)) -> Vec<CoreEffect> {
    core.step(CoreInput::RedrawBatch {
        events: layout_events(terminal_cells),
    })
}

/// Nvim confirms a request: `grid_resize` reports the requested view plus the margins.
/// Nina answers a confirmed request by repeating it once (see `sync_grid_sizes`).
fn confirm(core: &mut SessionCore, grid: u64, cells: (u32, u32)) -> Vec<CoreEffect> {
    core.step(CoreInput::RedrawBatch {
        events: vec![
            RedrawEvent::GridResize {
                grid,
                width: cells.0,
                height: cells.1,
            },
            RedrawEvent::Flush,
        ],
    })
}

/// The effects of a confirming flush: exactly one repeat of the confirmed request.
fn confirmed(effects: &[CoreEffect], grid: u64, cells: (u32, u32)) -> bool {
    resizes(effects)
        == vec![CoreEffect::ResizeGrid {
            grid,
            width: cells.0,
            height: cells.1,
        }]
}

/// The metadata reply for the terminal split, answering the query its layout raised.
fn terminal_kind(core: &mut SessionCore, kind: Option<WindowKind>) -> Vec<CoreEffect> {
    core.step(CoreInput::AsyncCompletion {
        completion: AsyncCompletion::SplitBuffers {
            epoch: core.presented_frame().flush_index,
            result: Some(vec![(
                TERMINAL_WIN,
                SplitBuffer {
                    buffer: if kind.is_some() { 7 } else { 8 },
                    kind,
                    inspection: None,
                    name: if kind.is_some() { "bash" } else { "main.rs" }.into(),
                },
            )]),
        },
    })
}

/// Nvim's tabline redraw after the terminal buffer was replaced by a source file. Its
/// flush drops the stale split metadata, so the grid is handed back before the reply.
fn buffer_replaced(core: &mut SessionCore, buffer: i64) -> Vec<CoreEffect> {
    core.step(CoreInput::RedrawBatch {
        events: vec![
            RedrawEvent::TablineUpdate {
                current_tab: 1,
                tabs: vec![TabEntry {
                    tab: 1,
                    name: "main.rs".into(),
                }],
                current_buffer: buffer,
                buffers: vec![],
            },
            RedrawEvent::Flush,
        ],
    })
}

fn no_resizes(effects: &[CoreEffect]) {
    assert_eq!(resizes(effects), Vec::new());
}

fn resizes(effects: &[CoreEffect]) -> Vec<CoreEffect> {
    effects
        .iter()
        .filter(|effect| matches!(effect, CoreEffect::ResizeGrid { .. }))
        .cloned()
        .collect()
}

#[test]
fn terminal_tile_asks_nvim_for_the_cells_its_face_fits() {
    let mut core = eligible_core();
    // Nvim's own sizes first: nothing is owned, nothing is requested.
    no_resizes(&layout(&mut core, (80, 20)));
    terminal_kind(&mut core, Some(WindowKind::Terminal));
    no_resizes(&layout(&mut core, (80, 20)));

    // The host measures the terminal's face: 80 × 20 editor cells of frame fit
    // 106 × 25 terminal cells (800 px / 7.5, 440 px / 17.6).
    let effects = core.step(CoreInput::Typography {
        fonts: fonts(Some(TERMINAL), None, None),
    });
    assert_eq!(
        resizes(&effects),
        vec![CoreEffect::ResizeGrid {
            grid: 5,
            width: 106,
            height: 25
        }]
    );
    assert!(core.grid_resize_pending());

    // Asking again changes nothing until Nvim answers; unrelated flushes neither.
    no_resizes(
        &(core.step(CoreInput::Typography {
            fonts: fonts(Some(TERMINAL), None, None),
        })),
    );
    no_resizes(&layout(&mut core, (80, 20)));

    // Nvim confirms with grid_resize: Nina repeats the settled size once for Nvim's
    // terminal check, then nothing more.
    assert!(confirmed(&confirm(&mut core, 5, (106, 25)), 5, (106, 25)));
    assert!(!core.grid_resize_pending());
    no_resizes(&confirm(&mut core, 5, (106, 25)));

    // Once a UI sets a grid size, Nvim keeps it through outer resizes, so Nina asks again.
    let effects = core.step(CoreInput::RedrawBatch {
        events: vec![
            RedrawEvent::WinPos {
                grid: 5,
                win: TERMINAL_WIN,
                start_row: 0,
                start_col: 0,
                width: 100,
                height: 20,
            },
            RedrawEvent::Flush,
        ],
    });
    assert_eq!(
        resizes(&effects),
        vec![CoreEffect::ResizeGrid {
            grid: 5,
            width: 133,
            height: 25
        }]
    );
    assert!(confirmed(&confirm(&mut core, 5, (133, 25)), 5, (133, 25)));

    // A winbar appears: Nvim keeps the 25-row view and adds its row, which no longer
    // fits the frame. Nina asks for the view that does; the grid then totals 25 rows.
    let effects = core.step(CoreInput::RedrawBatch {
        events: vec![
            RedrawEvent::WinViewportMargins {
                grid: 5,
                win: TERMINAL_WIN,
                top: 1,
                bottom: 0,
                left: 0,
                right: 0,
            },
            RedrawEvent::GridResize {
                grid: 5,
                width: 133,
                height: 26,
            },
            RedrawEvent::Flush,
        ],
    });
    assert_eq!(
        resizes(&effects),
        vec![CoreEffect::ResizeGrid {
            grid: 5,
            width: 133,
            height: 24
        }]
    );
    assert!(confirmed(&confirm(&mut core, 5, (133, 25)), 5, (133, 24)));
    assert!(!core.grid_resize_pending());

    // Replacing the terminal with source restores inheritance: Nvim follows the frame
    // again. The tabline redraw alone drops the split metadata; the requested cells stay
    // put until the re-read answers, so the grid never bounces through the frame size.
    no_resizes(&buffer_replaced(&mut core, 8));
    assert_eq!(core.presented_frame().grid_role(5), Role::Editor);
    let effects = terminal_kind(&mut core, None);
    assert_eq!(
        resizes(&effects),
        vec![CoreEffect::ResizeGrid {
            grid: 5,
            width: 0,
            height: 0
        }]
    );
    assert!(!core.grid_resize_pending());
    no_resizes(&confirm(&mut core, 5, (100, 20)));
    no_resizes(&confirm(&mut core, 5, (100, 19)));
    // Removing the rule while the grid is unowned changes nothing either.
    no_resizes(
        &(core.step(CoreInput::Typography {
            fonts: fonts(None, None, None),
        })),
    );

    // The same window becoming a terminal again takes its own cells back.
    core.step(CoreInput::Typography {
        fonts: fonts(Some(TERMINAL), None, None),
    });
    no_resizes(&buffer_replaced(&mut core, 7));
    let effects = terminal_kind(&mut core, Some(WindowKind::Terminal));
    assert_eq!(
        resizes(&effects),
        vec![CoreEffect::ResizeGrid {
            grid: 5,
            width: 133,
            height: 24
        }]
    );
}

#[test]
fn live_and_replay_resize_at_each_flush_even_in_one_redraw_batch() {
    for replay in [false, true] {
        let mut core = eligible_core();
        layout(&mut core, (80, 20));
        terminal_kind(&mut core, Some(WindowKind::Terminal));
        core.step(CoreInput::Typography {
            fonts: fonts(Some(TERMINAL), None, None),
        });
        let input = CoreInput::RedrawBatch {
            events: vec![
                // Confirm the initial 800 px tile, then grow it to 1000 px.
                RedrawEvent::GridResize {
                    grid: 5,
                    width: 106,
                    height: 25,
                },
                RedrawEvent::Flush,
                RedrawEvent::WinPos {
                    grid: 5,
                    win: TERMINAL_WIN,
                    start_row: 0,
                    start_col: 0,
                    width: 100,
                    height: 20,
                },
                RedrawEvent::Flush,
            ],
        };
        let effects = if replay {
            core.step_collecting_flushes(input).0
        } else {
            core.step(input)
        };
        assert_eq!(
            resizes(&effects),
            [106, 133].map(|width| CoreEffect::ResizeGrid {
                grid: 5,
                width,
                height: 25
            }),
            "replay={replay}"
        );
        assert!(core.grid_resize_pending());
        assert!(confirmed(&confirm(&mut core, 5, (133, 25)), 5, (133, 25)));
        assert!(!core.grid_resize_pending());
    }
}

#[test]
fn oversized_float_is_asked_to_fit_the_workspace_once() {
    let mut core = eligible_core();
    layout(&mut core, (80, 20));
    // 100 × 30 dialog cells at 15 × 33 px exceed the 1200 × 704 px canvas:
    // 80 columns and 21 rows fit. The 40 × 10 dialog from the fixture would fit as is.
    core.step(CoreInput::RedrawBatch {
        events: vec![
            RedrawEvent::GridResize {
                grid: 30,
                width: 100,
                height: 30,
            },
            RedrawEvent::Flush,
        ],
    });
    let effects = core.step(CoreInput::Typography {
        fonts: fonts(None, Some(READING), None),
    });
    assert_eq!(
        resizes(&effects),
        vec![CoreEffect::ResizeGrid {
            grid: 30,
            width: 80,
            height: 21
        }]
    );
    // A bordered float keeps its border cells in the grid; the request counts the view.
    let effects = core.step(CoreInput::RedrawBatch {
        events: vec![
            RedrawEvent::WinViewportMargins {
                grid: 30,
                win: DIALOG_WIN,
                top: 1,
                bottom: 1,
                left: 1,
                right: 1,
            },
            RedrawEvent::Flush,
        ],
    });
    assert_eq!(
        resizes(&effects),
        vec![CoreEffect::ResizeGrid {
            grid: 30,
            width: 78,
            height: 19
        }]
    );
    // The grid then totals 80 × 21 cells: the view plus its border.
    assert!(confirmed(&confirm(&mut core, 30, (80, 21)), 30, (78, 19)));
    assert!(!core.grid_resize_pending());
    no_resizes(&layout(&mut core, (80, 20)));

    // Without a reported default grid nothing bounds a float: no request, never 1 × 1.
    let mut unbounded = eligible_core();
    unbounded.step(CoreInput::RedrawBatch {
        events: vec![
            RedrawEvent::GridResize {
                grid: 30,
                width: 100,
                height: 30,
            },
            RedrawEvent::WinFloatPos {
                grid: 30,
                win: DIALOG_WIN,
                anchor: "NW".into(),
                anchor_grid: 1,
                anchor_row: 0.0,
                anchor_col: 0.0,
                focusable: true,
                zindex: 200,
                compindex: Some(1),
                screen_row: Some(0),
                screen_col: Some(0),
            },
            RedrawEvent::Flush,
        ],
    });
    no_resizes(&unbounded.step(CoreInput::Typography {
        fonts: fonts(None, Some(READING), None),
    }));

    // An editor-sized role owns nothing: floats keep Nvim's sizes.
    let mut plain = eligible_core();
    layout(&mut plain, (80, 20));
    plain.step(CoreInput::RedrawBatch {
        events: vec![
            RedrawEvent::GridResize {
                grid: 30,
                width: 100,
                height: 30,
            },
            RedrawEvent::Flush,
        ],
    });
    no_resizes(
        &(plain.step(CoreInput::Typography {
            fonts: fonts(None, Some(EDITOR), None),
        })),
    );
}

#[test]
fn grid_sizes_are_derived_only_from_a_reported_layout_and_an_active_session() {
    // Before the host measures a layout, default metrics must not reach Nvim.
    let mut core = core_with(None);
    layout(&mut core, (80, 20));
    terminal_kind(&mut core, Some(WindowKind::Terminal));
    no_resizes(
        &(core.step(CoreInput::Typography {
            fonts: fonts(Some(TERMINAL), None, None),
        })),
    );
    let effects = core.step(CoreInput::Presentation {
        layout: LayoutParams {
            metrics: EDITOR,
            ..LayoutParams::default()
        },
    });
    assert_eq!(
        resizes(&effects),
        vec![CoreEffect::ResizeGrid {
            grid: 5,
            width: 106,
            height: 25
        }]
    );

    // Still starting: Nvim has not attached this UI, so nothing is sent even with a layout.
    let mut starting = SessionCore::new(
        LaunchMode::Owned {
            executable: None,
            args: vec![],
        },
        120,
        32,
    );
    starting.step(CoreInput::Presentation {
        layout: LayoutParams {
            metrics: EDITOR,
            ..LayoutParams::default()
        },
    });
    starting.step(CoreInput::RedrawBatch {
        events: layout_events((80, 20)),
    });
    no_resizes(
        &(starting.step(CoreInput::Typography {
            fonts: fonts(Some(TERMINAL), Some(READING), None),
        })),
    );
}

#[test]
fn restart_reuses_the_host_measurement_without_another_layout_event() {
    let mut core = eligible_core();
    core.step(CoreInput::Typography {
        fonts: fonts(Some(TERMINAL), None, None),
    });
    for completion in [
        AsyncCompletion::RestartTransportReady,
        AsyncCompletion::UiAttached,
        AsyncCompletion::EligibilityChecked {
            version: NvimVersion::new(0, 13, 0, false),
            ui2: Ui2ProbeStatus::Active,
        },
    ] {
        core.step(CoreInput::AsyncCompletion { completion });
    }
    layout(&mut core, (80, 20));
    let effects = terminal_kind(&mut core, Some(WindowKind::Terminal));
    assert!(confirmed(&effects, 5, (106, 25)));
}

#[test]
fn external_window_metadata_follows_the_window_not_the_grid() {
    let mut core = eligible_core();
    let external = |win| CoreInput::RedrawBatch {
        events: vec![
            RedrawEvent::WinExternalPos { grid: 5, win },
            RedrawEvent::Flush,
        ],
    };
    let effects = core.step(external(TERMINAL_WIN));
    assert!(effects.iter().any(|effect| matches!(effect,
        CoreEffect::QuerySplitBuffers { windows, .. } if windows == &[TERMINAL_WIN]
    )));
    terminal_kind(&mut core, Some(WindowKind::Terminal));
    core.step(external(TERMINAL_WIN));
    assert_eq!(core.presented_frame().grid_role(5), Role::Terminal);
    let effects = core.step(external(101));
    assert_eq!(core.presented_frame().grid_role(5), Role::Editor);
    assert!(
        !core
            .presented_frame()
            .split_buffers
            .contains_key(&TERMINAL_WIN)
    );
    assert!(effects.iter().any(|effect| matches!(effect,
        CoreEffect::QuerySplitBuffers { windows, .. } if windows == &[101]
    )));
}

#[test]
fn a_pending_grid_resize_settles_motion_like_a_font_change() {
    let hover = |row: u32| {
        vec![
            RedrawEvent::GridResize {
                grid: 1,
                width: 120,
                height: 32,
            },
            RedrawEvent::GridResize {
                grid: 40,
                width: 130,
                height: 40,
            },
            RedrawEvent::WinFloatPos {
                grid: 40,
                win: HOVER_WIN,
                anchor: "NW".into(),
                anchor_grid: 1,
                anchor_row: f64::from(row),
                anchor_col: 10.0,
                focusable: true,
                zindex: 50,
                compindex: Some(1),
                screen_row: Some(row),
                screen_col: Some(10),
            },
            RedrawEvent::Flush,
        ]
    };
    let hover_kind = |core: &mut SessionCore| {
        core.step(CoreInput::AsyncCompletion {
            completion: AsyncCompletion::SplitBuffers {
                epoch: core.presented_frame().flush_index,
                result: Some(vec![(
                    HOVER_WIN,
                    SplitBuffer {
                        buffer: 9,
                        kind: Some(WindowKind::LspHover),
                        inspection: None,
                        name: String::new(),
                    },
                )]),
            },
        })
    };
    // Control: an ordinary move of a hover glides.
    let mut control = eligible_core();
    control.step(CoreInput::RedrawBatch { events: hover(4) });
    hover_kind(&mut control);
    control.step(CoreInput::RedrawBatch { events: hover(5) });
    assert!(
        control
            .presented_frame()
            .feedback
            .float_moves
            .contains_key(&40)
    );

    // With the hover's own cells requested but not yet confirmed, the same move snaps.
    let mut core = eligible_core();
    core.step(CoreInput::RedrawBatch { events: hover(4) });
    hover_kind(&mut core);
    core.step(CoreInput::Typography {
        fonts: fonts(None, None, Some(INSPECT)),
    });
    assert!(core.grid_resize_pending());
    core.step(CoreInput::RedrawBatch { events: hover(5) });
    assert!(
        core.presented_frame()
            .feedback
            .float_moves
            .contains_key(&40)
            .not(),
        "a grid awaiting its new cells does not animate"
    );
    // The confirming resize is settled too; only later moves glide again.
    core.step(CoreInput::RedrawBatch {
        events: vec![
            // At 9 × 20 px only 35 rows fit the canvas; Nvim confirms the smaller grid.
            RedrawEvent::GridResize {
                grid: 40,
                width: 130,
                height: 35,
            },
            RedrawEvent::Flush,
        ],
    });
    assert!(!core.grid_resize_pending());
    assert!(
        core.presented_frame()
            .feedback
            .float_moves
            .contains_key(&40)
            .not()
    );
    core.step(CoreInput::RedrawBatch {
        events: hover(6)
            .into_iter()
            .filter(|event| !matches!(event, RedrawEvent::GridResize { grid: 40, .. }))
            .collect(),
    });
    assert!(
        core.presented_frame()
            .feedback
            .float_moves
            .contains_key(&40)
    );
}

#[test]
fn replay_reproduces_grid_resizes_from_recorded_role_metrics() {
    let mut recorder = Recorder::new(
        LaunchMode::Owned {
            executable: None,
            args: vec![],
        },
        120,
        32,
        "clean",
        "grid metrics",
    );
    for completion in [
        AsyncCompletion::UiAttached,
        AsyncCompletion::EligibilityChecked {
            version: NvimVersion::new(0, 13, 0, false),
            ui2: Ui2ProbeStatus::Active,
        },
    ] {
        recorder.record(CoreInput::AsyncCompletion { completion });
    }
    recorder.record(CoreInput::Presentation {
        layout: LayoutParams {
            metrics: EDITOR,
            ..LayoutParams::default()
        },
    });
    // The live core the capture records: its queries are answered in the recording.
    let mut core = eligible_core();
    let events = layout_events((80, 20));
    recorder.record(CoreInput::RedrawBatch {
        events: events.clone(),
    });
    let epoch = core
        .step(CoreInput::RedrawBatch { events })
        .into_iter()
        .find_map(|effect| match effect {
            CoreEffect::QuerySplitBuffers { epoch, .. } => Some(epoch),
            _ => None,
        })
        .expect("the terminal split is queried");
    drop(core);
    // Host observation for a spacing-only rule: the same face and advance,
    // with eight extra logical pixels per terminal row.
    let spaced = CellMetrics {
        line_height: 30.0,
        ..EDITOR
    };
    let mut terminal = role_font("Nugu Code", 15.0, spaced);
    terminal.explicit_size = false;
    terminal.linespace_px = 8.0;
    for input in [
        CoreInput::Typography {
            fonts: Arc::new(RoleFonts::from([(Role::Terminal, terminal)])),
        },
        CoreInput::AsyncCompletion {
            completion: AsyncCompletion::SplitBuffers {
                epoch,
                result: Some(vec![(
                    TERMINAL_WIN,
                    SplitBuffer {
                        buffer: 7,
                        kind: Some(WindowKind::Terminal),
                        inspection: None,
                        name: "bash".into(),
                    },
                )]),
            },
        },
        CoreInput::Typography {
            fonts: fonts(Some(TERMINAL), None, None),
        },
    ] {
        recorder.record(input);
    }
    // Through JSON, as a recorded capture would be: the measured metrics travel with the fonts.
    let capture: Capture =
        serde_json::from_slice(&serde_json::to_vec(&recorder.finish()).unwrap()).unwrap();
    let run = replay_capture(&capture);
    assert_eq!(
        run.all_effects
            .iter()
            .filter(|effect| matches!(effect, CoreEffect::ResizeGrid { .. }))
            .collect::<Vec<_>>(),
        vec![
            // Spacing alone: 440 px split frame / 30 px per row, rounded down.
            &CoreEffect::ResizeGrid {
                grid: 5,
                width: 80,
                height: 14,
            },
            &CoreEffect::ResizeGrid {
                grid: 5,
                width: 106,
                height: 25,
            },
        ]
    );
    let (frame, scene, _) = scenes_at_step(&run, capture.inputs.len() - 1).unwrap();
    let (_, before, _) = scenes_at_step(&run, capture.inputs.len() - 3).unwrap();
    assert_eq!(frame.role_fonts[&Role::Terminal].linespace_px, 8.0);
    assert_eq!(scene.grid_metrics(frame, 1), EDITOR);
    assert_eq!(scene.grid_metrics(frame, 5), spaced);
    assert_eq!(scene.windows[0].rect, before.windows[0].rect);
}
