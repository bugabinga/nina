//! Desktop entry points. No GPUI application is created for headless commands.

use std::cell::Cell;
use std::future::Future;
use std::path::PathBuf;
use std::process::ExitCode;
use std::rc::Rc;

use gpui::{
    App, AppContext as _, Application, Bounds, FocusHandle, QuitMode, Render, TitlebarOptions,
    Window, WindowBounds, WindowOptions, px, size,
};
use nina::session::{LiveSession, SpawnEnv};
use nina_core::replay::{Capture, Recorder};
use nina_core::state::SessionLifecycleKind;
use nina_gpui::failure::{FailureReport, WindowFailure};
use nina_gpui::workspace_view::NinaWorkspaceView;

use super::AppError;

/// Linux GPUI panics on initial display connection failure. Its explicit display
/// transition is fallible, so connect before opening any windows or starting Nvim.
fn run_window<T>(open: impl FnOnce(&mut App, &dyn gpui::Platform) -> T + 'static) -> bool
where
    T: Future<Output = gpui::Result<()>> + 'static,
{
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    let environment = gpui::GraphicalEnvironment {
        activation_token: std::env::var("XDG_ACTIVATION_TOKEN").ok(),
        ..gpui::GraphicalEnvironment::detect()
    };
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    if environment.guess_compositor() == "headless" {
        return false;
    }
    let platform = gpui_platform::current_platform(false);
    let app = Application::with_platform(platform.clone());
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    let app = app.with_windowing(gpui::WindowingRequest::Headless);

    let opened = Rc::new(Cell::new(false));
    let outcome = opened.clone();
    app.with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx| {
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            let connecting = cx.request_windowing(gpui::WindowingRequest::Windowed(environment));
            cx.spawn(async move |cx| {
                #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                if connecting.await.is_err() {
                    cx.update(|cx| cx.quit());
                    return;
                }
                let opening = cx.update(|cx| open(cx, platform.as_ref()));
                if opening.await.is_ok() {
                    outcome.set(true);
                } else {
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
        });
    opened.get()
}

pub(super) fn inspect(capture: Capture) -> Result<(), AppError> {
    if run_window(move |cx, _| {
        nina_gpui::cell_painter::install_fonts(cx.text_system());
        nina_gpui::inspector::open_replay_window(&capture, cx)
    }) {
        Ok(())
    } else {
        Err(WindowFailure::FrameLab.into())
    }
}

struct LaunchFailure {
    report: FailureReport,
    focus: FocusHandle,
}

impl Render for LaunchFailure {
    fn render(
        &mut self,
        _: &mut Window,
        _: &mut gpui::Context<'_, Self>,
    ) -> impl gpui::IntoElement {
        self.report.refusal_view(&self.focus, |cx| cx.quit())
    }
}

/// Shows the original error without starting Nvim. If the GUI is unavailable,
/// the caller can still report the same error on stderr with its original status.
pub(super) fn show_failure(report: FailureReport) -> bool {
    run_window(move |cx, _| {
        let bounds = Bounds::centered(None, size(px(620.), px(260.)), cx);
        let opening = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Nina · Launch refused".into()),
                    ..Default::default()
                }),
                app_id: Some("nina".into()),
                ..Default::default()
            },
            move |window, cx| {
                cx.new(move |cx| {
                    let focus = cx.focus_handle();
                    window.focus(&focus, cx);
                    LaunchFailure { report, focus }
                })
            },
        );
        async move { opening.await.map(|_| ()) }
    })
}

pub(super) fn launch(
    resolved: nina_core::config::ResolvedConfig,
    capture_path: Option<PathBuf>,
    dev: bool,
) -> Result<ExitCode, AppError> {
    let failed_session = Rc::new(Cell::new(false));
    let final_session_failed = failed_session.clone();
    let interrupted = Rc::new(Cell::new(false));
    let final_interrupted = interrupted.clone();
    let opened = run_window(move |cx, platform| {
        cx.set_global(nina_gpui::cell_painter::GridRasterizer(
            platform.text_system(),
        ));
        nina_gpui::cell_painter::install_fonts(cx.text_system());
        let bounds = Bounds::centered(None, size(px(1280.0), px(800.0)), cx);
        let opening = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Nina".into()),
                    ..Default::default()
                }),
                app_id: Some("nina".into()),
                ..Default::default()
            },
            move |window, cx| {
                // Opening a platform window can fail. Don't start a session until it succeeds.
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
                let failed_capture = failed_session.clone();
                let workspace = cx.new(move |cx| {
                    let mut view = NinaWorkspaceView::new(session, capture_path, window, cx);
                    view.follow_desktop_appearance(window, cx);
                    cx.on_app_quit(move |view, _| {
                        if view.session_active() {
                            interrupted.set(true);
                        }
                        if view.capture_failed() {
                            failed_capture.set(true);
                        }
                        std::future::ready(())
                    })
                    .detach();
                    if dev && view.lifecycle_kind() != SessionLifecycleKind::Refused {
                        view.open_inspector(cx);
                    }
                    view
                });
                let update_status = move |view: &NinaWorkspaceView| {
                    failed_session.set(matches!(
                        view.lifecycle_kind(),
                        SessionLifecycleKind::Refused | SessionLifecycleKind::Disconnected
                    ));
                };
                update_status(workspace.read(cx));
                cx.observe(&workspace, move |workspace, cx| {
                    update_status(workspace.read(cx));
                })
                .detach();
                workspace
            },
        );
        async move { opening.await.map(|_| ()) }
    });
    if !opened {
        Err(WindowFailure::Workspace.into())
    } else if final_interrupted.get() {
        Err(AppError::DesktopStopped)
    } else if final_session_failed.get() {
        // The live window already presented the reason. Don't repeat it on stderr.
        Ok(ExitCode::FAILURE)
    } else {
        Ok(ExitCode::SUCCESS)
    }
}
