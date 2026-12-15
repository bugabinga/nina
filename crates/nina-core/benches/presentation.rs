//! Release benchmarks with allocation profiling (`divan::AllocProfiler`) for `nina-core`.

#![expect(
    clippy::unwrap_used,
    reason = "benchmark fixture setup may panic on invalid static fixture"
)]

use nina_core::config::LaunchMode;
use nina_core::presentation::scene::{
    CellMetrics, PresentationMemory, PresentationScene, SceneParams,
};
use nina_core::protocol::{
    BufferEntry, GridLineCell, NvimVersion, RedrawEvent, TabEntry, Ui2ProbeStatus,
};
use nina_core::replay::{capture_from_research_redraw_json, replay_capture};
use nina_core::state::{AsyncCompletion, CoreInput, SessionCore};

#[global_allocator]
static ALLOC: divan::AllocProfiler = divan::AllocProfiler::system();

fn main() {
    divan::main();
}

fn setup_200x60_core() -> SessionCore {
    let mut core = SessionCore::new(
        LaunchMode::Owned {
            executable: None,
            args: vec![],
        },
        200,
        60,
    );
    core.step(CoreInput::AsyncCompletion {
        completion: AsyncCompletion::UiAttached,
    });
    core.step(CoreInput::AsyncCompletion {
        completion: AsyncCompletion::EligibilityChecked {
            version: NvimVersion::new(0, 13, 0, false),
            ui2: Ui2ProbeStatus::Active,
        },
    });

    let tabs: Vec<TabEntry> = (1..=14)
        .map(|i| TabEntry {
            tab: i * 10,
            name: format!("src/module_{i}/nested/init.lua"),
        })
        .collect();
    let buffers: Vec<BufferEntry> = (1..=60)
        .map(|i| BufferEntry {
            buffer: i,
            name: format!("crates/pkg_{i}/src/lib.rs"),
        })
        .collect();

    let mut events = vec![
        RedrawEvent::GridResize {
            grid: 1,
            width: 200,
            height: 60,
        },
        RedrawEvent::GridResize {
            grid: 2,
            width: 100,
            height: 58,
        },
        RedrawEvent::GridResize {
            grid: 4,
            width: 99,
            height: 58,
        },
        RedrawEvent::WinPos {
            grid: 2,
            win: 1000,
            start_row: 0,
            start_col: 0,
            width: 100,
            height: 58,
        },
        RedrawEvent::WinPos {
            grid: 4,
            win: 1001,
            start_row: 0,
            start_col: 101,
            width: 99,
            height: 58,
        },
        RedrawEvent::TablineUpdate {
            current_tab: 10,
            tabs,
            current_buffer: 1,
            buffers,
        },
    ];
    for row in 0..58u32 {
        events.push(RedrawEvent::GridLine {
            grid: 4,
            row,
            col_start: 0,
            cells: vec![
                GridLineCell {
                    text: "n".into(),
                    hl_id: Some(0),
                    repeat: 1,
                },
                GridLineCell {
                    text: "i".into(),
                    hl_id: None,
                    repeat: 1,
                },
                GridLineCell {
                    text: "n".into(),
                    hl_id: None,
                    repeat: 1,
                },
                GridLineCell {
                    text: "a".into(),
                    hl_id: None,
                    repeat: 1,
                },
                GridLineCell {
                    text: "界".into(),
                    hl_id: None,
                    repeat: 1,
                },
                GridLineCell {
                    text: String::new(),
                    hl_id: None,
                    repeat: 1,
                },
                GridLineCell {
                    text: "Z".into(),
                    hl_id: None,
                    repeat: 1,
                },
            ],
            wrap: false,
        });
    }
    events.push(RedrawEvent::Flush);
    core.step(CoreInput::RedrawBatch { events });
    core
}

#[divan::bench]
fn flush_single_line_edit_on_200x60_split(bencher: divan::Bencher<'_, '_>) {
    let mut core = setup_200x60_core();
    let edit_batch = CoreInput::RedrawBatch {
        events: vec![
            RedrawEvent::GridLine {
                grid: 4,
                row: 0,
                col_start: 0,
                cells: vec![GridLineCell {
                    text: "X".into(),
                    hl_id: Some(0),
                    repeat: 1,
                }],
                wrap: false,
            },
            RedrawEvent::Flush,
        ],
    };

    bencher.bench_local(|| {
        divan::black_box(core.step(edit_batch.clone()));
    });
}

/// Alternate real edits with both splits populated and a nontrivial highlight table.
#[divan::bench]
fn flush_highlighted_split_edit(bencher: divan::Bencher<'_, '_>) {
    use nina_core::protocol::OptionValue;

    let mut core = setup_200x60_core();
    let mut events = Vec::new();
    for id in 1..=128 {
        events.push(RedrawEvent::HlAttrDefine {
            id,
            sign_column: false,
            rgb_attr: [("foreground".into(), OptionValue::Int(0x00ab_cdef))].into(),
        });
    }
    for grid in [2, 4] {
        for row in 0..58 {
            let cells = "    let total = items.iter().map(|item| item.value).sum::<usize>();"
                .chars()
                .zip(0_u64..)
                .map(|(c, col)| GridLineCell {
                    text: c.to_string(),
                    hl_id: Some(1 + (u64::from(row) + col) % 128),
                    repeat: 1,
                })
                .collect();
            events.push(RedrawEvent::GridLine {
                grid,
                row,
                col_start: 0,
                cells,
                wrap: false,
            });
        }
    }
    events.push(RedrawEvent::Flush);
    core.step(CoreInput::RedrawBatch { events });

    let mut letters = ["s", "t"].into_iter().cycle();
    bencher.bench_local(|| {
        divan::black_box(core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::GridLine {
                    grid: 4,
                    row: 25,
                    col_start: 8,
                    cells: vec![GridLineCell {
                        text: letters.next().unwrap().into(),
                        hl_id: Some(34),
                        repeat: 1,
                    }],
                    wrap: false,
                },
                RedrawEvent::Flush,
            ],
        }));
    });
}

#[divan::bench]
fn scene_build_and_hit_test_14tabs_60bufs(bencher: divan::Bencher<'_, '_>) {
    let core = setup_200x60_core();
    let frame = core.presented_frame();
    let params = SceneParams::baseline(1920.0, 1080.0, CellMetrics::default());
    let mut memory = PresentationMemory::new();
    let mut scene = PresentationScene::build(frame, &mut memory, params);

    bencher.bench_local(|| {
        PresentationScene::build_into(frame, &mut memory, params, &mut scene);
        divan::black_box(scene.hit_test_px(frame, 1200.0, 12.0));
    });
}

#[divan::bench]
fn replay_canonical_split_wide_fixture(bencher: divan::Bencher<'_, '_>) {
    let fixture_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.system/research")
        .join("NINA-RESEARCH-JAUAO_7S-deterministic-testing-and-agent-tooling")
        .join("assets/split-wide-grid.json");
    let raw = std::fs::read_to_string(&fixture_path).unwrap();
    let capture = capture_from_research_redraw_json(&raw, "bench").unwrap();

    bencher.bench_local(|| {
        divan::black_box(replay_capture(&capture));
    });
}
