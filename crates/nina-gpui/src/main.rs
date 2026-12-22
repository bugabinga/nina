//! Single entry point for the desktop editor and offline tools.

mod desktop;
#[cfg(test)]
mod fatal_privacy;

#[cfg(feature = "dhat-heap")]
#[global_allocator]
static GLOBAL: dhat::Alloc = dhat::Alloc;

#[cfg(all(not(feature = "dhat-heap"), not(target_env = "msvc")))]
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use miette::{Diagnostic, Report};
use nina::cli::{Command, parse_args, usage_text};
use nina::logging::{LoggingError, init_logging, install_fatal_panic_hook};
use nina::session::{LiveSession, SpawnEnv};
use nina_core::config::{ConfigError, default_user_config_path, resolve_launch_config};
use nina_core::protocol::RefusalReason;
use nina_core::replay::{
    Capture, CaptureError, Expectation, FirstDivergence, Recorder,
    capture_from_research_redraw_json, replay_capture, verify_determinism_and_rebatch_invariance,
    verify_expectations,
};
use nina_core::state::{DisconnectInfo, SessionLifecycle, UserAction};
use thiserror::Error;

/// Top-level CLI failure rendered via [`miette::Report`].
#[derive(Debug, Error, Diagnostic)]
enum AppError {
    #[error("Nina Help: {0}")]
    Manual(std::io::Error),
    /// Invalid CLI flag, environment variable, or KDL v2 configuration.
    #[error(transparent)]
    #[diagnostic(transparent)]
    Config(#[from] ConfigError),
    /// Frame lab was requested outside development mode.
    #[error(
        "Frame lab requires development mode (NINA_DEV=1). Use `nina replay` for headless replay."
    )]
    DevModeRequired,
    /// Invalid log filter directive or unreadable/unwritable opt-in log file.
    #[error(transparent)]
    #[diagnostic(transparent)]
    Logging(#[from] LoggingError),
    /// Live session was refused before entering active editing.
    #[error("REFUSED: {0}")]
    #[diagnostic(transparent)]
    Refused(#[from] RefusalReason),
    /// Live session disconnected unexpectedly before reaching eligibility.
    #[error("DISCONNECTED: {} ({:?})", info.session_id, info.cause)]
    #[diagnostic(code(nina::session::disconnected))]
    Disconnected {
        /// Disconnect details.
        info: Box<DisconnectInfo>,
    },
    /// Live session did not reach eligibility before timeout.
    #[error("FAILED: session did not reach eligibility (state: {state})")]
    #[diagnostic(code(nina::session::timeout))]
    SessionTimeout {
        /// Lifecycle state observed at timeout.
        state: String,
    },
    /// Replay diverged from determinism, rebatch invariance, or independent expectations.
    #[error("FAIL: {0}")]
    #[diagnostic(transparent)]
    ReplayDivergence(#[from] FirstDivergence),
    /// Failed to read or write a file on disk.
    #[error("I/O error for `{}`: {source}", path.display())]
    #[diagnostic(code(nina::io::error))]
    Io {
        /// File path involved.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Failed to parse a trace as either a Nina `Capture` or a research redraw fixture.
    #[error(
        "failed to parse `{}` as Nina Capture ({capture_err}) \
         or research redraw JSON ({fixture_err})",
        path.display()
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
    #[error("JSON error ({context}): {source}")]
    #[diagnostic(code(nina::json::error))]
    Json {
        /// Short description of what was being parsed/serialized.
        context: String,
        /// Underlying JSON error.
        #[source]
        source: serde_json::Error,
    },
}

impl AppError {
    fn exit_code(&self) -> ExitCode {
        match self {
            Self::Manual(_)
            | Self::Config(_)
            | Self::DevModeRequired
            | Self::Logging(_)
            | Self::Io { .. }
            | Self::ParseTrace { .. }
            | Self::Json { .. } => ExitCode::from(2),
            Self::Refused(_)
            | Self::Disconnected { .. }
            | Self::SessionTimeout { .. }
            | Self::ReplayDivergence(_) => ExitCode::from(1),
        }
    }
}

fn main() -> ExitCode {
    entrypoint(run)
}

fn entrypoint(run: impl FnOnce() -> Result<ExitCode, AppError>) -> ExitCode {
    install_fatal_panic_hook();
    #[cfg(feature = "dhat-heap")]
    let _dhat = dhat::Profiler::new_heap();

    let _ = miette::set_hook(Box::new(|_| {
        Box::new(miette::MietteHandlerOpts::new().wrap_lines(false).build())
    }));
    match run() {
        Ok(status) => status,
        Err(err) => {
            let code = err.exit_code();
            eprintln!("{:?}", Report::new(err));
            code
        }
    }
}

fn dev_mode() -> bool {
    std::env::var_os("NINA_DEV").is_some_and(|value| value == "1")
}

fn run() -> Result<ExitCode, AppError> {
    let command = parse_args(std::env::args_os().skip(1))?;

    match command {
        Command::Version => {
            println!("nina {}", nina_core::VERSION);
        }
        Command::Manual => nina::cli::open_manual().map_err(AppError::Manual)?,
        Command::FontLicenses => println!(
            "{}\n{}\n{}\n{}",
            include_str!("../fonts/nugu/IBM-Plex.txt"),
            include_str!("../fonts/nugu/OFL-1.1.txt"),
            include_str!("../fonts/nugu/Code-icons.txt"),
            include_str!("../fonts/SymbolsNerdFontMono-LICENSE")
        ),
        Command::Inspect(path) => {
            if !dev_mode() {
                return Err(AppError::DevModeRequired);
            }
            let text = std::fs::read_to_string(&path).map_err(|source| AppError::Io {
                path: path.clone(),
                source,
            })?;
            let capture = serde_json::from_str(&text).map_err(|source| AppError::Json {
                context: path.display().to_string(),
                source,
            })?;
            desktop::inspect(capture);
        }
        Command::Help => {
            print!("{}", usage_text());
        }
        Command::PrintConfig { overrides } => {
            let env_map: BTreeMap<String, String> = std::env::vars().collect();
            let default_path = default_user_config_path(&env_map);
            let resolved = resolve_launch_config(&overrides, &env_map, default_path.as_deref())?;
            print!("{}", resolved.format_report());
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
            let env_map: BTreeMap<String, String> = std::env::vars().collect();
            let default_path = default_user_config_path(&env_map);
            let mut resolved =
                resolve_launch_config(&overrides, &env_map, default_path.as_deref())?;
            if !files.is_empty() {
                if resolved.server.value.is_some() {
                    return Err(ConfigError {
                        key: "files".into(),
                        origin: nina_core::config::ConfigSource::Cli,
                        value: "file arguments".into(),
                        reason: "cannot open files when attaching to a server".into(),
                    }
                    .into());
                }
                // Pass filenames directly to the owned process, never as Ex commands.
                let args = &mut resolved.nvim_args.value;
                if !args.iter().any(|arg| arg == "--") {
                    args.push("--".into());
                }
                args.extend(files);
            }
            let _log_guard = init_logging(&resolved)?;
            if check {
                run_live_session(resolved, capture_path.as_deref())?;
            } else {
                return Ok(desktop::launch(resolved, capture_path, dev_mode()));
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn run_live_session(
    resolved: nina_core::config::ResolvedConfig,
    capture_path: Option<&Path>,
) -> Result<(), AppError> {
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
            println!(
                "ELIGIBLE: nvim={} mode={:?} flushes={}",
                session
                    .core()
                    .nvim_version()
                    .map_or_else(|| "unknown".into(), ToString::to_string),
                session.config().launch_mode(),
                session.presented_frame().flush_index
            );
            session.send_user_action(UserAction::RequestClose);
            session.wait_until(Duration::from_secs(2), |s| {
                matches!(
                    s.lifecycle(),
                    SessionLifecycle::Detached | SessionLifecycle::ExitedCleanly
                )
            });
            Ok(())
        }
        SessionLifecycle::Refused { reason } => Err(AppError::Refused(reason)),
        SessionLifecycle::Disconnected { info } => Err(AppError::Disconnected {
            info: Box::new(info),
        }),
        other => Err(AppError::SessionTimeout {
            state: format!("{other:?}"),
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

    outcome
}

fn run_replay(
    trace_path: &Path,
    expect_path: Option<&Path>,
    check_rebatch: bool,
) -> Result<(), AppError> {
    let raw = std::fs::read_to_string(trace_path).map_err(|source| AppError::Io {
        path: trace_path.to_path_buf(),
        source,
    })?;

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
        let exp_raw = std::fs::read_to_string(exp_path).map_err(|source| AppError::Io {
            path: exp_path.to_path_buf(),
            source,
        })?;
        let expectations: Vec<Expectation> =
            serde_json::from_str(&exp_raw).map_err(|source| AppError::Json {
                context: format!("expectations `{}`", exp_path.display()),
                source,
            })?;
        verify_expectations(&run, &expectations)?;
    }

    println!(
        "PASS: trace={} flushes={} steps={} effects={} lifecycle={:?} rebatch_checked={}",
        trace_path.display(),
        run.published_frames.len(),
        run.steps.len(),
        run.all_effects.len(),
        run.final_lifecycle,
        check_rebatch
    );
    Ok(())
}
