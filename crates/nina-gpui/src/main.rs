//! GPUI desktop prototype binary and repeatable presentation performance baseline runner.

use std::collections::BTreeMap;
use std::process::ExitCode;
use std::time::Instant;

use gpui::{
    AppContext as _, Bounds, QuitMode, TitlebarOptions, WindowBounds, WindowOptions, px, size,
};
use miette::Report;
use nina::cli::{Command, parse_args, usage_text};
use nina::session::{LiveSession, SpawnEnv};
use nina_core::config::{LaunchMode, default_user_config_path, resolve_launch_config};
use nina_core::presentation::scene::{
    CellMetrics, EffectsConfig, MotionMode, PresentationMemory, PresentationScene, SceneParams,
};
use nina_core::protocol::{
    BufferEntry, GridLineCell, NvimVersion, RedrawEvent, TabEntry, Ui2ProbeStatus,
};
use nina_core::state::{AsyncCompletion, CoreInput, SessionCore};
use nina_gpui::workspace_view::NinaWorkspaceView;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--bench") {
        run_presentation_baseline();
        return ExitCode::SUCCESS;
    }

    let command = match parse_args(args) {
        Ok(cmd) => cmd,
        Err(err) => {
            eprintln!("{:?}", Report::new(err));
            return ExitCode::from(2);
        }
    };

    match command {
        Command::Version => {
            println!("nina-gpui {}", nina_core::VERSION);
            ExitCode::SUCCESS
        }
        Command::Help => {
            print!("{}", usage_text());
            println!("      --bench            Run repeatable presentation layout baseline");
            ExitCode::SUCCESS
        }
        Command::PrintConfig { overrides } => {
            let env_map: BTreeMap<String, String> = std::env::vars().collect();
            let default_path = default_user_config_path(&env_map);
            match resolve_launch_config(&overrides, &env_map, default_path.as_deref()) {
                Ok(resolved) => {
                    print!("{}", resolved.format_report());
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("{:?}", Report::new(err));
                    ExitCode::from(2)
                }
            }
        }
        Command::Replay { .. } => {
            eprintln!("use `nina replay` for offline trace replay");
            ExitCode::from(2)
        }
        Command::RunSession {
            overrides,
            capture_path: _,
        } => {
            let env_map: BTreeMap<String, String> = std::env::vars().collect();
            let default_path = default_user_config_path(&env_map);
            let resolved =
                match resolve_launch_config(&overrides, &env_map, default_path.as_deref()) {
                    Ok(r) => r,
                    Err(err) => {
                        eprintln!("{:?}", Report::new(err));
                        return ExitCode::from(2);
                    }
                };

            let session = LiveSession::start(resolved, SpawnEnv::default(), None);

            gpui_platform::application()
                .with_quit_mode(QuitMode::LastWindowClosed)
                .run(move |cx| {
                    let bounds = Bounds::centered(None, size(px(1280.0), px(800.0)), cx);
                    let opening = cx.open_window(
                        WindowOptions {
                            window_bounds: Some(WindowBounds::Windowed(bounds)),
                            titlebar: Some(TitlebarOptions {
                                title: Some("Nina".into()),
                                ..Default::default()
                            }),
                            app_id: Some("nina".to_string()),
                            ..Default::default()
                        },
                        move |window, cx| {
                            cx.new(move |cx| NinaWorkspaceView::new(session, window, cx))
                        },
                    );
                    cx.spawn(async move |cx| {
                        if let Err(err) = opening.await {
                            eprintln!("failed to open Nina GPUI window: {err:#}");
                            cx.update(|cx| cx.quit());
                        }
                    })
                    .detach();
                });
            ExitCode::SUCCESS
        }
    }
}

fn run_presentation_baseline() {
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

    let frame = core.presented_frame();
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
    let iterations = 500u32;
    let t0 = Instant::now();
    let mut hits = 0usize;
    for _ in 0..iterations {
        let scene = PresentationScene::build(frame, &mut memory, params);
        if scene.hit_test_px(frame, 1200.0, 12.0).is_some() {
            hits += 1;
        }
    }
    let elapsed = t0.elapsed();
    let per_frame_us = elapsed.as_secs_f64() * 1_000_000.0 / f64::from(iterations);

    println!(
        "PresentationScene baseline (200x60 split, 14 tabs, 60 buffers, {iterations} frames): \
         total={elapsed:?}, per_frame={per_frame_us:.1} us, hits={hits}/{iterations}"
    );
    println!(
        "Unverified platform assumptions: GPU rasterization throughput, macOS CoreText, \
         Windows DirectWrite, compositor IME, and native frame pacing \
         are not measured by this headless baseline."
    );
}
