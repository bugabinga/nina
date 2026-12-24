//! Command-line argument parsing for `nina`.

use std::ffi::OsString;
use std::path::PathBuf;

use nina_core::config::{CliConfigOverrides, ConfigError, ConfigSource};

/// Top-level command selected on the `nina` command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Print the installed Nina version and exit without starting an editor.
    Version,
    /// Print CLI usage help and exit without starting an editor.
    Help,
    /// Open this installation’s offline manual without resolving editor configuration.
    Manual,
    /// Display the licenses of the bundled fonts.
    FontLicenses,
    /// Inspect a recorded capture in the desktop Frame lab.
    Inspect(PathBuf),
    /// Resolve launch configuration and print each key with its winning source.
    PrintConfig {
        /// CLI overrides to merge above environment, KDL v2 file, and defaults.
        overrides: CliConfigOverrides,
    },
    /// Replay a recorded capture or canonical redraw fixture without Nvim, window, or GPU.
    Replay {
        /// Path to a versioned `Capture` JSON file or canonical research redraw JSON file.
        trace_path: PathBuf,
        /// Optional JSON file containing a list of independent [`nina_core::replay::Expectation`]s.
        expect_path: Option<PathBuf>,
        /// Verify double-replay determinism and redraw rebatching invariance.
        check_rebatch: bool,
    },
    /// Run a live Neovim session (owned or attached depending on resolved config).
    RunSession {
        /// CLI overrides to merge above environment, KDL v2 file, and defaults.
        overrides: CliConfigOverrides,
        /// Optional opt-in path to write a development session capture.
        capture_path: Option<PathBuf>,
        /// Probe eligibility and close instead of opening a desktop window.
        check: bool,
        /// Literal file names appended after the resolved owned Nvim arguments.
        files: Vec<String>,
    },
}

/// Parses command-line arguments (excluding `argv[0]`) into a [`Command`].
///
/// # Errors
/// Returns [`ConfigError`] (with `origin = ConfigSource::Cli`) for invalid UTF-8, unknown flags or missing values.
pub fn parse_args<I, S>(args: I) -> Result<Command, ConfigError>
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let items = args
        .into_iter()
        .map(|arg| {
            arg.into().into_string().map_err(|_| ConfigError {
                key: "argument".into(),
                origin: ConfigSource::Cli,
                value: "invalid encoding".into(),
                reason: "Nina requires UTF-8 arguments and file names".into(),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    if items.first().map(String::as_str) == Some("replay") {
        return parse_replay_args(&items[1..]);
    }
    let mut overrides = CliConfigOverrides::default();
    let mut files = Vec::new();
    let mut check = false;
    let mut print_config = false;
    let mut capture_path: Option<PathBuf> = None;
    let mut i = 0;

    while i < items.len() {
        let arg = &items[i];
        match arg.as_str() {
            "--version" | "-V" => return Ok(Command::Version),
            "--help" | "-h" => return Ok(Command::Help),
            "--" => {
                files.extend_from_slice(&items[i + 1..]);
                break;
            }
            "--check" => {
                check = true;
                i += 1;
            }
            "--font-licenses" => return Ok(Command::FontLicenses),
            "--inspect" => {
                if i != 0 || items.len() != 2 {
                    return Err(ConfigError {
                        key: "inspect".into(),
                        origin: ConfigSource::Cli,
                        value: "arguments".into(),
                        reason: "use nina --inspect <TRACE.json>".into(),
                    });
                }
                return Ok(Command::Inspect(PathBuf::from(&items[1])));
            }
            "--manual" => return Ok(Command::Manual),
            "--print-config" => {
                print_config = true;
                i += 1;
            }
            "--nvim" => {
                let val = next_value(&items, &mut i, "--nvim")?;
                overrides.nvim = Some(val);
            }
            "--server" => {
                let val = next_value(&items, &mut i, "--server")?;
                overrides.server = Some(val);
            }
            "--config" => {
                let val = next_value(&items, &mut i, "--config")?;
                overrides.config_path = Some(PathBuf::from(val));
            }
            "--columns" => {
                let val = next_value(&items, &mut i, "--columns")?;
                overrides.columns = Some(val);
            }
            "--lines" => {
                let val = next_value(&items, &mut i, "--lines")?;
                overrides.lines = Some(val);
            }
            "--log" => {
                let val = next_value(&items, &mut i, "--log")?;
                overrides.log = Some(val);
            }
            "--motion" => overrides.motion = Some(next_value(&items, &mut i, "--motion")?),
            "--interline" => overrides.interline = Some(next_value(&items, &mut i, "--interline")?),
            "--typography" => {
                overrides.typography = Some(next_value(&items, &mut i, "--typography")?);
            }
            "--compact-sidebar" => {
                overrides.compact_sidebar = Some(next_value(&items, &mut i, "--compact-sidebar")?);
            }
            "--high-contrast" => {
                overrides.high_contrast = Some(next_value(&items, &mut i, "--high-contrast")?);
            }
            "--log-format" => {
                let val = next_value(&items, &mut i, "--log-format")?;
                overrides.log_format = Some(val);
            }
            "--log-file" => {
                let val = next_value(&items, &mut i, "--log-file")?;
                overrides.log_file = Some(val);
            }
            "--nvim-arg" => {
                let val = next_value(&items, &mut i, "--nvim-arg")?;
                overrides.nvim_args.get_or_insert_with(Vec::new).push(val);
            }
            "--nvim-args-clear" => {
                overrides.nvim_args = Some(Vec::new());
                i += 1;
            }
            "--capture" => {
                let val = next_value(&items, &mut i, "--capture")?;
                capture_path = Some(PathBuf::from(val));
            }
            file if !file.starts_with('-') => {
                files.push(file.to_owned());
                i += 1;
            }
            other => {
                if let Some((flag, val)) = other.split_once('=') {
                    match flag {
                        "--nvim" => {
                            overrides.nvim = Some(val.to_string());
                            i += 1;
                            continue;
                        }
                        "--server" => {
                            overrides.server = Some(val.to_string());
                            i += 1;
                            continue;
                        }
                        "--config" => {
                            overrides.config_path = Some(PathBuf::from(val));
                            i += 1;
                            continue;
                        }
                        "--columns" => {
                            overrides.columns = Some(val.to_string());
                            i += 1;
                            continue;
                        }
                        "--lines" => {
                            overrides.lines = Some(val.to_string());
                            i += 1;
                            continue;
                        }
                        "--log" => {
                            overrides.log = Some(val.to_string());
                            i += 1;
                            continue;
                        }
                        "--motion" => {
                            overrides.motion = Some(val.to_string());
                            i += 1;
                            continue;
                        }
                        "--interline" => {
                            overrides.interline = Some(val.to_string());
                            i += 1;
                            continue;
                        }
                        "--typography" => {
                            overrides.typography = Some(val.to_string());
                            i += 1;
                            continue;
                        }
                        "--compact-sidebar" => {
                            overrides.compact_sidebar = Some(val.to_string());
                            i += 1;
                            continue;
                        }
                        "--high-contrast" => {
                            overrides.high_contrast = Some(val.to_string());
                            i += 1;
                            continue;
                        }
                        "--log-format" => {
                            overrides.log_format = Some(val.to_string());
                            i += 1;
                            continue;
                        }
                        "--log-file" => {
                            overrides.log_file = Some(val.to_string());
                            i += 1;
                            continue;
                        }
                        "--nvim-arg" => {
                            overrides
                                .nvim_args
                                .get_or_insert_with(Vec::new)
                                .push(val.to_string());
                            i += 1;
                            continue;
                        }
                        "--capture" => {
                            capture_path = Some(PathBuf::from(val));
                            i += 1;
                            continue;
                        }
                        _ => {}
                    }
                }
                return Err(ConfigError {
                    key: "argument".into(),
                    origin: ConfigSource::Cli,
                    value: other.to_string(),
                    reason: "unknown CLI argument".into(),
                });
            }
        }
    }

    if !cfg!(debug_assertions)
        && let Some(path) = &capture_path
    {
        return Err(ConfigError {
            key: "capture".into(),
            origin: ConfigSource::Cli,
            value: path.display().to_string(),
            reason: "session recording requires a development build".into(),
        });
    }
    if !files.is_empty() && (check || print_config) {
        return Err(ConfigError {
            key: "files".into(),
            origin: ConfigSource::Cli,
            value: "file arguments".into(),
            reason: "files require an owned desktop session, not --check or --print-config".into(),
        });
    }
    if print_config {
        Ok(Command::PrintConfig { overrides })
    } else {
        Ok(Command::RunSession {
            overrides,
            capture_path,
            check,
            files,
        })
    }
}

fn next_value(items: &[String], index: &mut usize, flag: &str) -> Result<String, ConfigError> {
    if *index + 1 >= items.len() {
        return Err(ConfigError {
            key: flag.trim_start_matches('-').to_string(),
            origin: ConfigSource::Cli,
            value: String::new(),
            reason: format!("missing value after `{flag}`"),
        });
    }
    let value = items[*index + 1].clone();
    *index += 2;
    Ok(value)
}

/// Opens the HTML manual beside this installation's bin directory.
///
/// # Errors
/// Returns an error if the executable cannot be located, the manual is
/// missing, or the OS cannot dispatch the local file to a browser.
pub fn open_manual() -> std::io::Result<()> {
    let exe = std::env::current_exe()?;
    let prefix = exe
        .parent()
        .and_then(std::path::Path::parent)
        .ok_or_else(|| std::io::Error::other("cannot locate Nina installation"))?;
    let path = prefix.join("share/nina/help/index.html");
    if !path.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("missing {}; keep bin and share together", path.display()),
        ));
    }
    open::that(&path).map_err(|error| {
        std::io::Error::new(
            error.kind(),
            format!("cannot open {}: {error}", path.display()),
        )
    })
}

/// Returns concise CLI usage help text.
pub fn usage_text() -> &'static str {
    "Usage:\n\
  nina [OPTIONS] [--] [FILE ...]    Open the desktop editor\n\
  nina --check [OPTIONS]           Check session eligibility without a window\n\
  nina --inspect <TRACE.json>      Open a capture in Frame lab (requires NINA_DEV=1)\n\
  nina replay <TRACE.json> [--expect <EXPECT.json>] [--check-rebatch]\n\
\n\
Options:\n\
  -V, --version            Print installed Nina version without starting an editor\n\
  -h, --help               Print this help message\n\
      --font-licenses      Print bundled font licenses\n\
      --manual             Open this installation's offline manual in a browser\n\
      --print-config       Resolve launch config and show winning source per key\n\
      --config <PATH>      Path to per-user KDL v2 config file (env: NINA_CONFIG)\n\
      --nvim <PATH>        Explicit Nvim executable for owned launch (env: NINA_NVIM)\n\
      --nvim-arg <ARG>     Extra owned Nvim argument; repeatable, replaces lower lists\n\
      --nvim-args-clear    Override owned Nvim argument list with an empty list\n\
      --server <ADDR>      Attach to existing Nvim server endpoint (env: NINA_SERVER)\n\
      --columns <N>        Initial UI width in columns (env: NINA_COLUMNS)\n\
      --lines <N>          Initial UI height in lines (env: NINA_LINES)\n\
      --log <FILTER>       Tracing filter directive (env: NINA_LOG / RUST_LOG)\n\
      --motion <MODE>      auto, full, reduced, none (env: NINA_MOTION)\n\
      --interline <BOOL>   Allow verified interline inspections (env: NINA_INTERLINE)\n\
      --typography <JSON>  Ordered text styles and role rules (env: NINA_TYPOGRAPHY)\n\
      --compact-sidebar <BOOL>  Cap sidebar at default size (env: NINA_COMPACT_SIDEBAR)\n\
      --high-contrast <BOOL>  High-contrast palette: true or false (env: NINA_HIGH_CONTRAST)\n\
      --log-format <FMT>   Log format: compact or json (env: NINA_LOG_FORMAT)\n\
      --log-file <PATH>    Opt-in non-blocking log file path (env: NINA_LOG_FILE)\n\
      --capture <PATH>     Record a session (development builds only; off by default)\n\
                           A recording that cannot be saved causes exit status 1.\n\
\n\
Owned :cquit returns Neovim's status (default 1; counts above 255 return 1).\n\
Exit status: 0 success, 1 failed operation or session, 2 invalid invocation, config or input.\n\
Command results go to stdout; CLI failures go to stderr.\n"
}

fn parse_replay_args(items: &[String]) -> Result<Command, ConfigError> {
    let mut trace_path: Option<PathBuf> = None;
    let mut expect_path: Option<PathBuf> = None;
    let mut check_rebatch = false;
    let mut i = 0;

    while i < items.len() {
        let arg = &items[i];
        match arg.as_str() {
            "--help" | "-h" => return Ok(Command::Help),
            "--expect" => {
                let val = next_value(items, &mut i, "--expect")?;
                expect_path = Some(PathBuf::from(val));
            }
            "--check-rebatch" => {
                check_rebatch = true;
                i += 1;
            }
            other if other.starts_with("--expect=") => {
                let val = &other["--expect=".len()..];
                expect_path = Some(PathBuf::from(val));
                i += 1;
            }
            other if other.starts_with('-') => {
                return Err(ConfigError {
                    key: "argument".into(),
                    origin: ConfigSource::Cli,
                    value: other.to_string(),
                    reason: "unknown replay option".into(),
                });
            }
            path => {
                if trace_path.is_some() {
                    return Err(ConfigError {
                        key: "trace".to_string(),
                        origin: ConfigSource::Cli,
                        value: path.to_string(),
                        reason: "unexpected extra positional trace argument".to_string(),
                    });
                }
                trace_path = Some(PathBuf::from(path));
                i += 1;
            }
        }
    }

    let trace_path = trace_path.ok_or_else(|| ConfigError {
        key: "trace".to_string(),
        origin: ConfigSource::Cli,
        value: String::new(),
        reason: "missing trace JSON path after `replay`".to_string(),
    })?;

    Ok(Command::Replay {
        trace_path,
        expect_path,
        check_rebatch,
    })
}
