//! Structured logging initialization for Nina.
//!
//! Libraries emit `tracing` events without installing a global subscriber. Binaries call
//! [`init_logging`] once from `main()` using the resolved launch configuration:
//! - Built on composable `tracing_subscriber::registry()` layers so future in-memory ring
//!   capture layers (e.g., `:NinaBug`) attach via `.with(...)` without rewriting setup.
//! - Default output is `stderr` (never `stdout`, keeping `--version`, `--print-config`, and
//!   `replay` output clean).
//! - When `config.log_file` is explicitly configured, logs flow through a non-blocking file
//!   writer (`tracing-appender`) whose [`LogGuard`] flushes cleanly on drop.
//! - Bridges `log::*` records (including GPUI's internal diagnostics) via `tracing-log`.

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use miette::Diagnostic;
use nina_core::config::{ConfigSource, LogFormat, ResolvedConfig};
use thiserror::Error;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;

/// Installs Nina's process-wide panic hook. Call at binary startup, before configuring logging.
///
/// Contained RPC worker failures are reported through the session instead. Other panics
/// attempt one fixed stderr diagnostic and exit with status 1, without inspecting the payload,
/// invoking the logging subscriber, or promising cleanup or delivery.
///
/// # Panics
/// Panics if called from a panicking thread.
pub fn install_fatal_panic_hook() {
    static REPORTING: AtomicBool = AtomicBool::new(false);
    std::panic::set_hook(Box::new(|_| {
        if cfg!(panic = "unwind")
            && matches!(
                crate::worker::CONTAINED.try_with(std::cell::Cell::get),
                Ok(true)
            )
        {
            return;
        }
        if !REPORTING.swap(true, Ordering::Relaxed) {
            let _ = std::io::stderr()
                .write_all(b"nina::fatal::panic: Nina stopped after an internal error.\n");
        }
        std::process::exit(1);
    }));
}

/// Guard keeping any non-blocking file logging worker alive until process shutdown.
///
/// Hold this value in `main()` for the lifetime of the process so buffered log records flush
/// before exit.
#[derive(Debug)]
pub struct LogGuard {
    _file_guard: Option<WorkerGuard>,
}

/// Error returned when Nina's logging subscriber cannot be initialized.
#[derive(Debug, Error, Diagnostic)]
pub enum LoggingError {
    /// Configured `log` filter directive could not be parsed by `EnvFilter`.
    #[error("invalid `log` filter `{filter}` (source: {origin}): {source}")]
    #[diagnostic(
        code(nina::log::invalid_filter),
        help("use standard tracing directives such as `nina=debug,nina_core=info`")
    )]
    InvalidFilter {
        /// Rejected filter string.
        filter: String,
        /// Winning configuration source for `log`.
        origin: ConfigSource,
        /// Underlying parse error.
        #[source]
        source: tracing_subscriber::filter::ParseError,
    },
    /// Failed to create parent directories or open the opt-in log file.
    #[error("failed to open `log-file` `{}` (source: {origin}): {source}", path.display())]
    #[diagnostic(
        code(nina::log::open_file),
        help("Use a writable path, or remove the log-file setting to log to stderr.")
    )]
    OpenLogFile {
        /// Target log file path.
        path: PathBuf,
        /// Winning configuration source for `log-file`.
        origin: ConfigSource,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
}

/// Initializes the global composable `tracing` subscriber once according to `config`.
///
/// # Errors
/// Returns [`LoggingError`] if `config.log` is not a valid `EnvFilter` directive or if an
/// explicitly configured `log-file` cannot be opened. Parent directories created before a
/// failed open are retained. Output after initialization is best effort; a failed write to
/// stderr is not a second diagnostic and does not change the command's status.
pub fn init_logging(config: &ResolvedConfig) -> Result<LogGuard, LoggingError> {
    let filter =
        EnvFilter::try_new(&config.log.value).map_err(|source| LoggingError::InvalidFilter {
            filter: config.log.value.clone(),
            origin: config.log.source.clone(),
            source,
        })?;

    if let Some(path) = &config.log_file.value {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|source| LoggingError::OpenLogFile {
                path: path.clone(),
                origin: config.log_file.source.clone(),
                source,
            })?;
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|source| LoggingError::OpenLogFile {
                path: path.clone(),
                origin: config.log_file.source.clone(),
                source,
            })?;
        let (non_blocking, guard) = tracing_appender::non_blocking(file);
        match config.log_format.value {
            LogFormat::Compact => {
                let fmt_layer = tracing_subscriber::fmt::layer()
                    .with_writer(non_blocking)
                    .with_ansi(false)
                    .compact();
                let subscriber = tracing_subscriber::registry().with(filter).with(fmt_layer);
                #[cfg(feature = "profiling-tracy")]
                let subscriber = subscriber.with(tracing_tracy::TracyLayer::default());
                let _ = subscriber.try_init();
            }
            LogFormat::Json => {
                let fmt_layer = tracing_subscriber::fmt::layer()
                    .with_writer(non_blocking)
                    .with_ansi(false)
                    .json();
                let subscriber = tracing_subscriber::registry().with(filter).with(fmt_layer);
                #[cfg(feature = "profiling-tracy")]
                let subscriber = subscriber.with(tracing_tracy::TracyLayer::default());
                let _ = subscriber.try_init();
            }
        }
        return Ok(LogGuard {
            _file_guard: Some(guard),
        });
    }

    match config.log_format.value {
        LogFormat::Compact => {
            let fmt_layer = tracing_subscriber::fmt::layer()
                .with_writer(std::io::stderr)
                .compact();
            let subscriber = tracing_subscriber::registry().with(filter).with(fmt_layer);
            #[cfg(feature = "profiling-tracy")]
            let subscriber = subscriber.with(tracing_tracy::TracyLayer::default());
            let _ = subscriber.try_init();
        }
        LogFormat::Json => {
            let fmt_layer = tracing_subscriber::fmt::layer()
                .with_writer(std::io::stderr)
                .json();
            let subscriber = tracing_subscriber::registry().with(filter).with(fmt_layer);
            #[cfg(feature = "profiling-tracy")]
            let subscriber = subscriber.with(tracing_tracy::TracyLayer::default());
            let _ = subscriber.try_init();
        }
    }

    Ok(LogGuard { _file_guard: None })
}
