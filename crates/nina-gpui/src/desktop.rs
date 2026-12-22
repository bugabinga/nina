//! Desktop entry points. No GPUI application is created for headless commands.

use std::path::PathBuf;
use std::process::ExitCode;

use gpui::{
    AppContext as _, Bounds, QuitMode, TitlebarOptions, WindowBounds, WindowOptions, px, size,
};
use nina::session::{LiveSession, SpawnEnv};
use nina_core::replay::{Capture, Recorder};
use nina_gpui::workspace_view::NinaWorkspaceView;

pub(super) fn inspect(capture: Capture) {
    gpui_platform::application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx| {
            nina_gpui::cell_painter::install_fonts(cx.text_system());
            if let Err(err) = nina_gpui::inspector::open_replay(&capture, cx) {
                eprintln!("{err}");
                cx.quit();
            }
        });
}

pub(super) fn launch(
    resolved: nina_core::config::ResolvedConfig,
    capture_path: Option<PathBuf>,
    dev: bool,
) -> ExitCode {
    let recorder = capture_path.as_ref().map(|_| {
        Recorder::new(
            resolved.launch_mode(),
            resolved.columns.value,
            resolved.lines.value,
            "live-gpui",
            "nina --capture",
        )
    });
    tracing::info!(
        version = nina_core::VERSION,
        columns = resolved.columns.value,
        lines = resolved.lines.value,
        capture_enabled = capture_path.is_some(),
        "starting nina"
    );
    let session = LiveSession::start(resolved, SpawnEnv::default(), recorder);

    // GPUI's event loop can return without reporting a Wayland connection error.
    let status = std::rc::Rc::new(std::cell::Cell::new(ExitCode::SUCCESS));
    let shutdown = status.clone();
    let opening_status = status.clone();
    let platform = gpui_platform::current_platform(false);
    let rasterizer = nina_gpui::cell_painter::GridRasterizer(platform.text_system());
    gpui::Application::with_platform(platform)
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx| {
            cx.set_global(rasterizer);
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
                        let mut view = NinaWorkspaceView::new(session, capture_path, window, cx);
                        view.follow_desktop_appearance(window, cx);
                        cx.on_app_quit(move |view, _| {
                            if view.session_active() {
                                tracing::error!("GUI stopped with a live editor session");
                                shutdown.set(ExitCode::FAILURE);
                            }
                            if view.capture_failed() {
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
                    opening_status.set(ExitCode::FAILURE);
                    tracing::error!(error = %err, "failed to open Nina window");
                    eprintln!("failed to open Nina window: {err:#}");
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
        });
    status.get()
}
