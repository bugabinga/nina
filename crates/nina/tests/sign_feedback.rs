//! Checks that decoded sign-column updates do not become edit feedback in replay.

use nina::msgpack::Value::{self, Array, Bool, Map, Uint};
use nina::rpc::decode_redraw_batch;
use nina_core::config::LaunchMode;
use nina_core::protocol::{NvimVersion, Ui2ProbeStatus};
use nina_core::replay::{Recorder, verify_determinism_and_rebatch_invariance};
use nina_core::state::{AsyncCompletion, CoreInput, CursorPosition, PresentedFrame};

fn text(value: &str) -> Value {
    Value::Str(value.into())
}

fn event(name: &str, args: Vec<Value>) -> Value {
    Array(vec![text(name), Array(args)])
}

fn grid_line(row: u64, col: u64, cells: &[(&str, u64)]) -> Value {
    event(
        "grid_line",
        vec![
            Uint(2),
            Uint(row),
            Uint(col),
            Array(
                cells
                    .iter()
                    .map(|(s, id)| Array(vec![text(s), Uint(*id)]))
                    .collect(),
            ),
            Bool(false),
        ],
    )
}

#[test]
fn moving_signs_preserves_edit_glow_and_typing_ghost_in_replay() {
    // Same RGB background throughout; occupied cells combine a UI highlight with a custom one.
    let bg = 0x0012_1212;
    let hl = |id, ui_name, occupied| {
        let mut info = vec![Map(vec![
            (text("kind"), text("ui")),
            (text("ui_name"), text(ui_name)),
        ])];
        if occupied {
            info.push(Map(vec![
                (text("kind"), text("syntax")),
                (text("hi_name"), text("DemoSign")),
            ]));
        }
        event(
            "hl_attr_define",
            vec![
                Uint(id),
                Map(vec![(text("background"), Uint(bg))]),
                Map(vec![]),
                Array(info),
            ],
        )
    };
    let cursor = |col| event("grid_cursor_goto", vec![Uint(2), Uint(2), Uint(col)]);
    let mut recorder = Recorder::new(
        LaunchMode::Owned {
            executable: None,
            args: vec![],
        },
        50,
        14,
        "clean",
        "Based on a Neovim 0.13 ext_hlstate sign move with a concurrent edit",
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
    let mut publish = |mut wire: Vec<Value>| {
        wire.push(event("flush", vec![]));
        recorder.record(CoreInput::RedrawBatch {
            events: decode_redraw_batch(&wire),
        });
    };
    publish(vec![
        event(
            "default_colors_set",
            vec![Uint(0xff_ffff), Uint(bg), Uint(0)],
        ),
        event("grid_resize", vec![Uint(2), Uint(50), Uint(14)]),
        hl(177, "CursorLineSign", false),
        hl(182, "SignColumn", false),
        hl(185, "CursorLineSign", true),
        grid_line(0, 0, &[("o", 185), (" ", 185)]),
        grid_line(1, 0, &[(" ", 182), (" ", 182)]),
        grid_line(2, 2, &[("a", 0), ("b", 0), ("c", 0)]),
        event(
            "win_pos",
            vec![Uint(2), Uint(1000), Uint(0), Uint(0), Uint(50), Uint(14)],
        ),
        cursor(5),
    ]);
    publish(vec![
        hl(186, "SignColumn", true),
        grid_line(0, 0, &[(" ", 177), (" ", 177)]),
        grid_line(1, 0, &[("o", 186), (" ", 186)]),
        grid_line(2, 3, &[("Z", 0)]),
    ]);
    publish(vec![
        event("mode_change", vec![text("insert"), Uint(0)]),
        grid_line(1, 0, &[(" ", 182), (" ", 182)]),
        grid_line(2, 5, &[("x", 0)]),
        cursor(6),
    ]);

    let run = verify_determinism_and_rebatch_invariance(&recorder.finish()).unwrap();
    let [before, moved, removed] = run.published_frames.as_slice() else {
        panic!("expected one frame per flush");
    };
    let cell = |frame: &PresentedFrame, row, col, expected: (&str, u64)| {
        let cell = frame.grids[&2].cell(row, col).unwrap();
        assert_eq!((cell.text.as_str(), cell.hl_id), expected);
    };
    cell(before, 0, 0, ("o", 185));
    cell(moved, 0, 0, (" ", 177));
    cell(moved, 1, 0, ("o", 186));
    cell(moved, 2, 3, ("Z", 0));
    cell(removed, 1, 0, (" ", 182));
    cell(removed, 2, 5, ("x", 0));
    for (frame, col) in [(moved, 3), (removed, 5)] {
        assert_eq!(frame.changed_cells, [(2, 2, col)]);
        assert_eq!(frame.feedback.cells.len(), 1);
        assert_eq!(
            frame.feedback.cells[0].origin,
            CursorPosition {
                grid: 2,
                row: 2,
                col
            }
        );
    }
}
