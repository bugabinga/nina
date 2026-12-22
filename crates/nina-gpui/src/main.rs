//! Single entry point for the desktop editor and offline tools.

mod desktop;

#[cfg(feature = "dhat-heap")]
#[global_allocator]
static GLOBAL: dhat::Alloc = dhat::Alloc;

#[cfg(all(not(feature = "dhat-heap"), not(target_env = "msvc")))]
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

use std::collections::BTreeMap;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use miette::Diagnostic;
use nina::cli::{Command, parse_args, usage_text};
use nina::logging::{LoggingError, init_logging};
use nina::session::{LiveSession, SpawnEnv};
use nina_core::config::{
    CliConfigOverrides, ConfigError, ConfigSource, LaunchMode, ResolvedConfig,
    default_user_config_path, resolve_launch_config,
};
use nina_core::protocol::RefusalReason;
use nina_core::replay::{
    Capture, CaptureError, Expectation, FirstDivergence, Recorder,
    capture_from_research_redraw_json, replay_capture, verify_determinism_and_rebatch_invariance,
    verify_expectations,
};
use nina_core::state::{
    DisconnectCause, DisconnectInfo, SessionLifecycle, SessionLifecycleKind, UserAction,
};
use nina_gpui::failure::{FailureReport, WindowFailure};
use thiserror::Error;

/// Top-level failure with a stable diagnostic and process status.
#[derive(Debug, Error, Diagnostic)]
enum AppError {
    #[error("Nina Help: {0}")]
    #[diagnostic(code(nina::manual::open))]
    Manual(io::Error),
    #[error("Could not write the command result to stdout: {0}")]
    #[diagnostic(code(nina::output::stdout))]
    Stdout(#[from] io::Error),
    #[error(transparent)]
    #[diagnostic(transparent)]
    Window(#[from] WindowFailure),
    #[error("Nina's graphical session stopped while the editor was still open")]
    #[diagnostic(code(nina::desktop::stopped))]
    DesktopStopped,
    /// Invalid CLI flag, environment variable, or KDL v2 configuration.
    #[error(transparent)]
    #[diagnostic(transparent)]
    Config(#[from] ConfigError),
    /// Frame lab was requested outside development mode.
    #[error(
        "Frame lab requires development mode (NINA_DEV=1). Use `nina replay` for headless replay."
    )]
    #[diagnostic(code(nina::desktop::dev_mode_required))]
    DevModeRequired,
    /// Invalid log filter directive or unreadable/unwritable opt-in log file.
    #[error(transparent)]
    #[diagnostic(transparent)]
    Logging(#[from] LoggingError),
    /// Live session was refused before entering active editing.
    #[error("{reason}")]
    Refused {
        reason: RefusalReason,
        origin: ConfigSource,
        attached: bool,
    },
    /// Live session disconnected unexpectedly before reaching eligibility.
    #[error("{}", describe_disconnect(info))]
    #[diagnostic(
        code(nina::session::disconnected),
        help("Check the selected Nvim instance before trying again.")
    )]
    Disconnected {
        /// Disconnect details.
        info: Box<DisconnectInfo>,
    },
    /// Live session did not reach eligibility before timeout.
    #[error("Timed out waiting for the session to {operation} (state: {state:?})")]
    #[diagnostic(code(nina::session::timeout))]
    SessionTimeout {
        operation: &'static str,
        state: SessionLifecycleKind,
    },
    /// Replay diverged from determinism, rebatch invariance, or independent expectations.
    #[error("FAIL: {0}")]
    #[diagnostic(transparent)]
    ReplayDivergence(#[from] FirstDivergence),
    /// Failed to read a requested trace or expectation from disk.
    #[error("I/O error for `{}`: {source}", path.display())]
    #[diagnostic(code(nina::input::read))]
    ReadInput { path: PathBuf, source: io::Error },
    /// Failed to write a file on disk.
    #[error("I/O error for `{}`: {source}", path.display())]
    #[diagnostic(code(nina::io::error))]
    Io {
        /// File path involved.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: io::Error,
    },
    /// Failed to parse a trace as either a Nina `Capture` or a research redraw fixture.
    #[error(
        "Could not parse `{}` as a Nina capture ({}) or redraw fixture ({})",
        path.display(), describe_json_error(capture_err), describe_fixture_error(fixture_err)
    )]
    #[diagnostic(code(nina::replay::parse_trace))]
    ParseTrace {
        /// Trace path.
        path: PathBuf,
        /// JSON error decoding `Capture`.
        capture_err: serde_json::Error,
        /// Error decoding research redraw JSON.
        fixture_err: CaptureError,
    },
    /// Failed to serialize or deserialize JSON data.
    #[error("JSON error ({context}): {}", describe_json_error(source))]
    #[diagnostic(code(nina::json::error))]
    Json {
        /// Short description of what was being parsed/serialized.
        context: String,
        /// Underlying JSON error.
        #[source]
        source: serde_json::Error,
    },
}

fn describe_json_error(error: &serde_json::Error) -> String {
    // Serde's Display can quote the offending input, including a recorded cell or command.
    format!(
        "{:?} at line {}, column {}",
        error.classify(),
        error.line(),
        error.column()
    )
}

fn describe_fixture_error(error: &CaptureError) -> String {
    match error {
        CaptureError::InvalidJson(error) => describe_json_error(error),
        CaptureError::MalformedFixture(_) => "invalid redraw structure".into(),
    }
}

fn describe_disconnect(info: &DisconnectInfo) -> String {
    let target = &info.session_id;
    match info.cause {
        DisconnectCause::ChildExited {
            exit_code, signal, ..
        } => match (exit_code, signal) {
            (Some(status), _) => format!("Nvim {target:?} exited with status {status}"),
            (_, Some(signal)) => format!("Nvim {target:?} was terminated by signal {signal}"),
            _ => format!("Nvim {target:?} exited unexpectedly"),
        },
        DisconnectCause::ChildStatusUnknown { .. } => {
            format!("Lost contact with Nvim process {target:?}; its status is unknown")
        }
        DisconnectCause::ServerStateUnknown { .. } => {
            format!("Lost contact with Nvim server {target:?}; its state is unknown")
        }
    }
}

impl AppError {
    fn report(&self) -> FailureReport {
        if let Self::Refused {
            reason,
            origin,
            attached,
        } = self
        {
            FailureReport::session(reason, origin, *attached)
        } else {
            FailureReport::new(self)
        }
    }

    fn exit_code(&self) -> ExitCode {
        match self {
            Self::ReadInput { source, .. }
                if matches!(
                    source.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::InvalidData
                ) =>
            {
                ExitCode::from(2)
            }
            Self::Config(_)
            | Self::DevModeRequired
            | Self::Logging(LoggingError::InvalidFilter { .. })
            | Self::ParseTrace { .. }
            | Self::Json { .. } => ExitCode::from(2),
            Self::Manual(_)
            | Self::Stdout(_)
            | Self::Window(_)
            | Self::DesktopStopped
            | Self::Logging(LoggingError::OpenLogFile { .. })
            | Self::Io { .. }
            | Self::ReadInput { .. }
            | Self::Refused { .. }
            | Self::Disconnected { .. }
            | Self::SessionTimeout { .. }
            | Self::ReplayDivergence(_) => ExitCode::from(1),
        }
    }
}

fn main() -> ExitCode {
    #[cfg(feature = "dhat-heap")]
    let _dhat = dhat::Profiler::new_heap();

    match run() {
        Ok(status) => status,
        Err(err) => {
            let code = err.exit_code();
            // Preserve the established CLI status prefix without repeating the cause.
            let prefix = if matches!(err, AppError::Refused { .. }) {
                "REFUSED: "
            } else {
                ""
            };
            let _ = writeln!(io::stderr().lock(), "{prefix}{}", err.report());
            code
        }
    }
}

fn stdout(result: std::fmt::Arguments<'_>) -> Result<(), AppError> {
    let mut output = io::stdout().lock();
    match output.write_fmt(result).and_then(|()| output.flush()) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(error) => Err(AppError::Stdout(error)),
    }
}

fn launch_config(overrides: &CliConfigOverrides) -> Result<ResolvedConfig, ConfigError> {
    let mut env = BTreeMap::new();
    for name in [
        "NINA_CONFIG",
        "NINA_NVIM",
        "NINA_NVIM_ARGS",
        "NINA_SERVER",
        "NINA_COLUMNS",
        "NINA_LINES",
        "NINA_LOG",
        "RUST_LOG",
        "NINA_LOG_FORMAT",
        "NINA_LOG_FILE",
        "NINA_MOTION",
        "NINA_INTERLINE",
        "NINA_TYPOGRAPHY",
        "NINA_HIGH_CONTRAST",
        "NINA_COMPACT_SIDEBAR",
        "XDG_CONFIG_HOME",
        "HOME",
        "APPDATA",
    ] {
        if (name == "NINA_CONFIG" && overrides.config_path.is_some())
            || (name == "RUST_LOG" && env.contains_key("NINA_LOG"))
        {
            continue;
        }
        let Some(value) = std::env::var_os(name) else {
            continue;
        };
        if let Ok(value) = value.into_string() {
            env.insert(name.to_owned(), value);
        } else if name.starts_with("NINA_") || name == "RUST_LOG" {
            return Err(ConfigError {
                key: name.strip_prefix("NINA_").map_or_else(
                    || name.to_owned(),
                    |key| key.to_ascii_lowercase().replace('_', "-"),
                ),
                origin: ConfigSource::Env,
                value: "<non-Unicode>".into(),
                reason: "use UTF-8 for Nina settings".into(),
            });
        }
    }
    let default_path = default_user_config_path(&env);
    resolve_launch_config(overrides, &env, default_path.as_deref())
}

fn dev_mode() -> bool {
    std::env::var_os("NINA_DEV").is_some_and(|value| value == "1")
}

fn run() -> Result<ExitCode, AppError> {
    let command = parse_args(std::env::args_os().skip(1))?;

    match command {
        Command::Version => stdout(format_args!("nina {}\n", nina_core::VERSION))?,
        Command::Manual => nina::cli::open_manual().map_err(AppError::Manual)?,
        Command::FontLicenses => stdout(format_args!(
            "{}\n{}\n{}\n{}\n",
            include_str!("../fonts/nugu/IBM-Plex.txt"),
            include_str!("../fonts/nugu/OFL-1.1.txt"),
            include_str!("../fonts/nugu/Code-icons.txt"),
            include_str!("../fonts/SymbolsNerdFontMono-LICENSE")
        ))?,
        Command::Inspect(path) => {
            if !dev_mode() {
                return Err(AppError::DevModeRequired);
            }
            let text = read_input(&path)?;
            let capture = serde_json::from_str(&text).map_err(|source| AppError::Json {
                context: path.display().to_string(),
                source,
            })?;
            desktop::inspect(capture)?;
        }
        Command::Help => stdout(format_args!("{}", usage_text()))?,
        Command::PrintConfig { overrides } => {
            stdout(format_args!(
                "{}",
                launch_config(&overrides)?.format_report()
            ))?;
        }
        Command::Replay {
            trace_path,
            expect_path,
            check_rebatch,
        } => run_replay(&trace_path, expect_path.as_deref(), check_rebatch)?,
        Command::RunSession {
            overrides,
            capture_path,
            check,
            files,
        } => {
            let mut resolved = match launch_config(&overrides) {
                Ok(resolved) => resolved,
                Err(error) => return startup_failure(error.into(), !check),
            };
            if !files.is_empty() {
                if resolved.server.value.is_some() {
                    return startup_failure(
                        ConfigError {
                            key: "files".into(),
                            origin: ConfigSource::Cli,
                            value: "file arguments".into(),
                            reason: "cannot open files when attaching to a server".into(),
                        }
                        .into(),
                        !check,
                    );
                }
                // Pass filenames directly to the owned process, never as Ex commands.
                let args = &mut resolved.nvim_args.value;
                if !args.iter().any(|arg| arg == "--") {
                    args.push("--".into());
                }
                args.extend(files);
            }
            let _log_guard = match init_logging(&resolved) {
                Ok(guard) => guard,
                Err(error) => return startup_failure(error.into(), !check),
            };
            if check {
                run_live_session(resolved, capture_path.as_deref())?;
            } else {
                return desktop::launch(resolved, capture_path, dev_mode());
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn startup_failure(error: AppError, graphical: bool) -> Result<ExitCode, AppError> {
    if graphical && desktop::show_failure(error.report()) {
        Ok(error.exit_code())
    } else {
        Err(error)
    }
}

fn run_live_session(resolved: ResolvedConfig, capture_path: Option<&Path>) -> Result<(), AppError> {
    tracing::info!(
        version = nina_core::VERSION,
        columns = resolved.columns.value,
        lines = resolved.lines.value,
        capture_enabled = capture_path.is_some(),
        "starting nina CLI session"
    );
    let recorder = capture_path.map(|_| {
        Recorder::new(
            resolved.launch_mode(),
            resolved.columns.value,
            resolved.lines.value,
            "live-cli",
            "nina --check --capture",
        )
    });

    let mut session = LiveSession::start(resolved, SpawnEnv::default(), recorder);
    let lifecycle = session.wait_for_eligibility(Duration::from_secs(10));

    let outcome = match lifecycle {
        SessionLifecycle::Active => {
            let result = format!(
                "ELIGIBLE: nvim={} mode={} flushes={}",
                session
                    .core()
                    .nvim_version()
                    .map_or_else(|| "unknown".into(), ToString::to_string),
                match session.core().launch_mode() {
                    LaunchMode::Owned { .. } => "Owned",
                    LaunchMode::Attach { .. } => "Attach",
                },
                session.presented_frame().flush_index
            );
            session.send_user_action(UserAction::RequestClose);
            session.wait_until(Duration::from_secs(2), |s| {
                matches!(
                    s.lifecycle(),
                    SessionLifecycle::Detached
                        | SessionLifecycle::ExitedCleanly
                        | SessionLifecycle::Disconnected { .. }
                )
            });
            match session.lifecycle() {
                SessionLifecycle::Detached | SessionLifecycle::ExitedCleanly => Ok(result),
                SessionLifecycle::Disconnected { info } => Err(AppError::Disconnected {
                    info: Box::new(info.clone()),
                }),
                other => Err(AppError::SessionTimeout {
                    operation: "close",
                    state: other.kind(),
                }),
            }
        }
        SessionLifecycle::Refused { reason } => {
            let config = session.config();
            let attached = config.server.value.is_some();
            let origin = if attached {
                &config.server.source
            } else {
                &config.nvim.source
            };
            Err(AppError::Refused {
                reason,
                origin: origin.clone(),
                attached,
            })
        }
        SessionLifecycle::Disconnected { info } => Err(AppError::Disconnected {
            info: Box::new(info),
        }),
        other => Err(AppError::SessionTimeout {
            operation: "become eligible",
            state: other.kind(),
        }),
    };

    if let (Some(path), Some(capture)) = (capture_path, session.finish_capture()) {
        let json = serde_json::to_string_pretty(&capture).map_err(|source| AppError::Json {
            context: "serialize capture".to_string(),
            source,
        })?;
        std::fs::write(path, json).map_err(|source| AppError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    }

    stdout(format_args!("{}\n", outcome?))
}

fn read_input(path: &Path) -> Result<String, AppError> {
    std::fs::read_to_string(path).map_err(|source| AppError::ReadInput {
        path: path.to_path_buf(),
        source,
    })
}

fn run_replay(
    trace_path: &Path,
    expect_path: Option<&Path>,
    check_rebatch: bool,
) -> Result<(), AppError> {
    let raw = read_input(trace_path)?;

    let capture: Capture = match serde_json::from_str(&raw) {
        Ok(cap) => cap,
        Err(capture_err) => {
            capture_from_research_redraw_json(&raw, trace_path.display().to_string()).map_err(
                |fixture_err| AppError::ParseTrace {
                    path: trace_path.to_path_buf(),
                    capture_err,
                    fixture_err,
                },
            )?
        }
    };

    let run = if check_rebatch {
        verify_determinism_and_rebatch_invariance(&capture)?
    } else {
        replay_capture(&capture)
    };

    if let Some(exp_path) = expect_path {
        let exp_raw = read_input(exp_path)?;
        let expectations: Vec<Expectation> =
            serde_json::from_str(&exp_raw).map_err(|source| AppError::Json {
                context: format!("expectations `{}`", exp_path.display()),
                source,
            })?;
        verify_expectations(&run, &expectations)?;
    }

    stdout(format_args!(
        "PASS: trace={} flushes={} steps={} effects={} lifecycle={:?} rebatch_checked={}\n",
        trace_path.display(),
        run.published_frames.len(),
        run.steps.len(),
        run.all_effects.len(),
        run.final_lifecycle,
        check_rebatch
    ))
}
