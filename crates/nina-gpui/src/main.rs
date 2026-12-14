//! GPUI desktop prototype binary using `jemalloc` on non-MSVC targets.

#[cfg(feature = "dhat-heap")]
#[global_allocator]
static GLOBAL: dhat::Alloc = dhat::Alloc;

#[cfg(all(not(feature = "dhat-heap"), not(target_env = "msvc")))]
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

use std::collections::BTreeMap;
use std::process::ExitCode;

use gpui::{
    AppContext as _, Bounds, QuitMode, TitlebarOptions, WindowBounds, WindowOptions, px, size,
};
use miette::Report;
use nina::cli::{Command, parse_args, usage_text};
use nina::logging::init_logging;
use nina::session::{LiveSession, SpawnEnv};
use nina_core::config::{default_user_config_path, resolve_launch_config};
use nina_core::replay::Recorder;
use nina_gpui::workspace_view::NinaWorkspaceView;

fn main() -> ExitCode {
    #[cfg(feature = "dhat-heap")]
    let _dhat = dhat::Profiler::new_heap();

    if std::env::args_os().skip(1).eq(["--font-licenses"]) {
        println!(
            "{}\n{}",
            include_str!("../fonts/JetBrainsMono-LICENSE"),
            include_str!("../fonts/SymbolsNerdFontMono-LICENSE")
        );
        return ExitCode::SUCCESS;
    }

    // Development-only: scrub a recorded capture in the Frame lab without Nvim or a session.
    let mut args = std::env::args().skip(1);
    if let Some(flag) = args.next()
        && flag == "--inspect"
    {
        let Some(path) = args.next() else {
            eprintln!("--inspect requires a capture path");
            return ExitCode::from(2);
        };
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) => {
                eprintln!(
                    "cannot read {}: {err}",
                    std::path::Path::new(&path).display()
                );
                return ExitCode::from(2);
            }
        };
        let capture: nina_core::replay::Capture = match serde_json::from_str(&text) {
            Ok(capture) => capture,
            Err(err) => {
                eprintln!(
                    "invalid capture {}: {err}",
                    std::path::Path::new(&path).display()
                );
                return ExitCode::from(2);
            }
        };
        gpui_platform::application()
            .with_quit_mode(QuitMode::LastWindowClosed)
            .run(move |cx| {
                nina_gpui::cell_painter::install_fonts(cx.text_system());
                if let Err(err) = nina_gpui::inspector::open_replay(&capture, cx) {
                    eprintln!("{err}");
                    cx.quit();
                }
            });
        return ExitCode::SUCCESS;
    }

    let command = match parse_args(std::env::args().skip(1)) {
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
        Command::Manual => match nina::cli::open_manual() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("Nina Help: {error}");
                ExitCode::from(2)
            }
        },
        Command::Help => {
            print!("{}", usage_text());
            println!("  --font-licenses    Show bundled font licenses");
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
            capture_path,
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

            let _log_guard = match init_logging(&resolved) {
                Ok(guard) => guard,
                Err(err) => {
                    eprintln!("{:?}", Report::new(err));
                    return ExitCode::from(2);
                }
            };
            let recorder = capture_path.as_ref().map(|_| {
                Recorder::new(
                    resolved.launch_mode(),
                    resolved.columns.value,
                    resolved.lines.value,
                    "live-gpui",
                    "nina-gpui --capture",
                )
            });
            tracing::info!(
                version = nina_core::VERSION,
                columns = resolved.columns.value,
                lines = resolved.lines.value,
                capture_enabled = capture_path.is_some(),
                "starting nina-gpui"
            );
            let session = LiveSession::start(resolved, SpawnEnv::default(), recorder);

            let dev = env_map.get("NINA_DEV").is_some_and(|s| s == "1");
            // GPUI's event loop can return without reporting a Wayland connection error.
            let status = std::rc::Rc::new(std::cell::Cell::new(ExitCode::SUCCESS));
            let shutdown = status.clone();
            gpui_platform::application()
                .with_quit_mode(QuitMode::LastWindowClosed)
                .run(move |cx| {
                    nina_gpui::cell_painter::install_fonts(cx.text_system());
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
                            cx.new(move |cx| {
                                let mut view =
                                    NinaWorkspaceView::new(session, capture_path, window, cx);
                                cx.on_app_quit(move |view, _| {
                                    if view.session_active() {
                                        tracing::error!("GUI stopped with a live editor session");
                                        shutdown.set(ExitCode::FAILURE);
                                    }
                                    std::future::ready(())
                                })
                                .detach();
                                if dev {
                                    view.open_inspector(cx);
                                }
                                view
                            })
                        },
                    );
                    cx.spawn(async move |cx| {
                        if let Err(err) = opening.await {
                            tracing::error!(error = %err, "failed to open Nina GPUI window");
                            eprintln!("failed to open Nina GPUI window: {err:#}");
                            cx.update(|cx| cx.quit());
                        }
                    })
                    .detach();
                });
            status.get()
        }
    }
}
