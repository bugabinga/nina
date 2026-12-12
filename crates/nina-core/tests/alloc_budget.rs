//! Allocation regression guards verifying mechanical-sympathy budgets in `nina-core`.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use nina_core::config::LaunchMode;
use nina_core::presentation::scene::{
    CellMetrics, EffectsConfig, MotionMode, PresentationMemory, PresentationScene, SceneParams,
};
use nina_core::protocol::{
    BufferEntry, GridLineCell, NvimVersion, RedrawEvent, TabEntry, Ui2ProbeStatus,
};
use nina_core::state::{AsyncCompletion, CoreInput, SessionCore};

struct CountingAlloc;

static ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);

// SAFETY: Delegates directly to `std::alloc::System` while incrementing an atomic counter.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        // SAFETY: Forwarding identical layout to the standard system allocator.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: Forwarding pointer previously allocated by `System::alloc` with same layout.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

fn count_allocs<R>(f: impl FnOnce() -> R) -> (R, usize) {
    let before = ALLOC_COUNT.load(Ordering::Relaxed);
    let result = f();
    let after = ALLOC_COUNT.load(Ordering::Relaxed);
    (result, after.saturating_sub(before))
}

#[test]
fn steady_state_scene_and_single_line_flush_stay_within_mechanical_sympathy_budget() {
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

    core.step(CoreInput::RedrawBatch {
        events: vec![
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
            RedrawEvent::Flush,
        ],
    });

    // 1. Steady-state PresentationScene::build with 14 tabs & 60 buffers (warm cache + bump arena)
    // previously allocated ~6,531 times per frame. With sidebar epoch cache + bump arena it must
    // stay under 16 allocations!
    let frame = core.presented_frame().clone();
    let params = SceneParams {
        viewport_width_px: 1920.0,
        viewport_height_px: 1080.0,
        metrics: CellMetrics::default(),
        sidebar_scroll_px: 0.0,
        motion_mode: MotionMode::Auto,
        os_reduce_motion: false,
        effects: EffectsConfig::default(),
        pending_redraw_backlog: 0,
        font_resizing: false,
    };
    let mut memory = PresentationMemory::new();
    let _warm = PresentationScene::build(&frame, &mut memory, params);

    let (_scene, steady_allocs) =
        count_allocs(|| PresentationScene::build(&frame, &mut memory, params));
    assert!(
        steady_allocs <= 16,
        "steady-state PresentationScene::build allocated {steady_allocs} times (expected <= 16)"
    );

    // 2. Single-line edit + Flush on a 200x60 split previously allocated ~23,751 times.
    // With flat Grid + inline SmolStr + Arc CoW it must stay well under 250 allocations!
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
    let (_, flush_allocs) = count_allocs(|| core.step(edit_batch));
    assert!(
        flush_allocs <= 250,
        "single-line 200x60 flush allocated {flush_allocs} times (expected <= 250)"
    );
}
