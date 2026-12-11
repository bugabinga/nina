//! Command-line argument parsing for `nina`.

use std::path::PathBuf;

use nina_core::config::{CliConfigOverrides, ConfigError, ConfigSource};

/// Top-level command selected on the `nina` command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Print the installed Nina version and exit without starting an editor.
    Version,
    /// Print CLI usage help and exit without starting an editor.
    Help,
    /// Resolve launch configuration and print each key with its winning source.
    PrintConfig {
        /// CLI overrides to merge above environment, KDL v2 file, and defaults.
        overrides: CliConfigOverrides,
    },
    /// Run a live Neovim session (owned or attached depending on resolved config).
    RunSession {
        /// CLI overrides to merge above environment, KDL v2 file, and defaults.
        overrides: CliConfigOverrides,
        /// Optional opt-in path to write a development session capture.
        capture_path: Option<PathBuf>,
    },
}

/// Parses command-line arguments (excluding `argv[0]`) into a [`Command`].
///
/// Rejects unknown options or missing option values with a [`ConfigError`] whose
/// `source` is [`ConfigSource::Cli`].
pub fn parse_args<I, S>(args: I) -> Result<Command, ConfigError>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let items: Vec<String> = args.into_iter().map(Into::into).collect();
    let mut overrides = CliConfigOverrides::default();
    let mut print_config = false;
    let mut capture_path: Option<PathBuf> = None;
    let mut i = 0;

    while i < items.len() {
        let arg = &items[i];
        match arg.as_str() {
            "--version" | "-V" => return Ok(Command::Version),
            "--help" | "-h" => return Ok(Command::Help),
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
                    key: other.to_string(),
                    source: ConfigSource::Cli,
                    value: other.to_string(),
                    reason: format!("unknown CLI argument `{other}`"),
                });
            }
        }
    }

    if print_config {
        Ok(Command::PrintConfig { overrides })
    } else {
        Ok(Command::RunSession {
            overrides,
            capture_path,
        })
    }
}

fn next_value(items: &[String], index: &mut usize, flag: &str) -> Result<String, ConfigError> {
    if *index + 1 >= items.len() {
        return Err(ConfigError {
            key: flag.trim_start_matches('-').to_string(),
            source: ConfigSource::Cli,
            value: String::new(),
            reason: format!("missing value after `{flag}`"),
        });
    }
    let value = items[*index + 1].clone();
    *index += 2;
    Ok(value)
}

/// Returns concise CLI usage help text.
pub fn usage_text() -> &'static str {
    "Usage: nina [OPTIONS]\n\
\n\
Options:\n\
  -V, --version            Print installed Nina version without starting an editor\n\
  -h, --help               Print this help message\n\
      --print-config       Resolve launch config and show winning source per key\n\
      --config <PATH>      Path to per-user KDL v2 config file (env: NINA_CONFIG)\n\
      --nvim <PATH>        Explicit Nvim executable for owned launch (env: NINA_NVIM)\n\
      --nvim-arg <ARG>     Extra owned Nvim argument; repeatable, replaces lower lists\n\
      --nvim-args-clear    Override owned Nvim argument list with an empty list\n\
      --server <ADDR>      Attach to existing Nvim server endpoint (env: NINA_SERVER)\n\
      --columns <N>        Initial UI width in columns (env: NINA_COLUMNS)\n\
      --lines <N>          Initial UI height in lines (env: NINA_LINES)\n\
      --capture <PATH>     Opt-in development trace output path (off by default)\n"
}
