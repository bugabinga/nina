//! Launch-time configuration resolution for Nina.
//!
//! Each Nina-owned key is resolved once at launch using strict precedence:
//!
//! `CLI > environment > per-user KDL v2 file > built-in default`
//!
//! List keys (such as `nvim-args`) replace lower-precedence lists rather than merging.
//! Every resolved setting retains its winning [`ConfigSource`], and invalid inputs fail
//! with a [`ConfigError`] identifying the key, source, and rejected value.
//!
//! Configuration is snapshotted at launch: later edits to the KDL file never affect an
//! already-resolved [`ResolvedConfig`] or a running session.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use kdl::{KdlDocument, KdlValue};
use miette::Diagnostic;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::presentation::scene::{EffectsConfig, MotionMode, Tuning};
use crate::typography::Typography;

/// Default initial UI width in columns.
pub const DEFAULT_COLUMNS: u16 = 80;

/// Default initial UI height in lines.
pub const DEFAULT_LINES: u16 = 24;

/// Default `tracing` filter directive (keeps noisy transitive crates silent unless opted in).
pub const DEFAULT_LOG_FILTER: &str = "nina=warn,nina_core=warn,nina_gpui=warn";

/// Output format for Nina's structured logging subscriber.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LogFormat {
    /// Human-readable single-line compact format (default).
    #[default]
    Compact,
    /// Structured newline-delimited JSON (NDJSON) for agents and log tooling.
    Json,
}

impl fmt::Display for LogFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Compact => f.write_str("compact"),
            Self::Json => f.write_str("json"),
        }
    }
}

/// Origin that supplied a resolved configuration value or caused a validation failure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConfigSource {
    /// Supplied on the command line.
    Cli,
    /// Supplied via an environment variable (`NINA_*`).
    Env,
    /// Supplied by a per-user KDL v2 configuration file.
    ConfigFile(PathBuf),
    /// Built-in default value.
    Default,
}

impl ConfigSource {
    /// Returns a compact human-readable label for diagnostics and `--print-config`.
    pub fn label(&self) -> String {
        match self {
            Self::Cli => "cli".to_string(),
            Self::Env => "env".to_string(),
            Self::ConfigFile(path) => format!("config-file:{}", path.display()),
            Self::Default => "default".to_string(),
        }
    }
}

impl fmt::Display for ConfigSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.label())
    }
}

/// A resolved configuration value paired with the source that won precedence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourcedValue<T> {
    /// Effective value used for the session.
    pub value: T,
    /// Precedence source that supplied `value`.
    pub source: ConfigSource,
}

impl<T> SourcedValue<T> {
    /// Creates a new [`SourcedValue`].
    pub fn new(value: T, source: ConfigSource) -> Self {
        Self { value, source }
    }
}

/// Session ownership mode selected by the resolved launch configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LaunchMode {
    /// Launch and own a child Nvim process (`nvim --embed`).
    ///
    /// When `executable` is `None`, the host resolves `nvim` on `PATH`.
    /// When `executable` is `Some`, the host must execute that exact path without falling back.
    Owned {
        /// Explicitly configured Nvim executable, or `None` for `PATH` lookup.
        executable: Option<String>,
        /// Extra arguments passed to the owned Nvim process alongside `--embed`.
        args: Vec<String>,
    },
    /// Attach to an already running Nvim server endpoint without starting or requiring local Nvim.
    Attach {
        /// Server socket path or `host:port` endpoint.
        endpoint: String,
    },
}

/// Immutable snapshot of all Nina-owned settings resolved once at launch.
///
/// # Invariants
/// - `columns.value >= 1` and `lines.value >= 1`.
/// - `nvim.value` and `server.value`, when `Some`, are non-empty strings.
/// - Editing the configuration file on disk after resolution never changes this value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedConfig {
    /// Ordered typography declarations, resolved per property at launch.
    pub typography: SourcedValue<Typography>,
    /// Path of the KDL v2 configuration file that was loaded, if any existed.
    pub loaded_config_file: Option<PathBuf>,
    /// Explicit Nvim executable path (`None` means resolve `nvim` on `PATH` in owned mode).
    pub nvim: SourcedValue<Option<String>>,
    /// Extra arguments passed when launching an owned Nvim process.
    pub nvim_args: SourcedValue<Vec<String>>,
    /// Explicit server address; when `Some`, selects attach mode.
    pub server: SourcedValue<Option<String>>,
    /// Initial UI column count.
    pub columns: SourcedValue<u16>,
    /// Initial UI line count.
    pub lines: SourcedValue<u16>,
    /// `tracing` filter directive (`--log`, `NINA_LOG`/`RUST_LOG`, KDL `log`).
    pub log: SourcedValue<String>,
    /// Structured log output format (`compact` or `json`).
    pub log_format: SourcedValue<LogFormat>,
    /// Optional opt-in log file path (`None` means `stderr` only).
    pub log_file: SourcedValue<Option<PathBuf>>,
    /// Use Nina's high-contrast palette without changing Neovim options.
    pub high_contrast: SourcedValue<bool>,
    /// Cap sidebar text and layout at their default size when enlarging the editor.
    pub compact_sidebar: SourcedValue<bool>,
    /// User-selected motion policy, independent of Neovim options.
    pub motion: SourcedValue<MotionMode>,
    /// Allow verified inspection previews to use a gap in the source window.
    pub interline: SourcedValue<bool>,
}

impl ResolvedConfig {
    /// Effective presentation settings before any session-local inspector overrides.
    #[must_use]
    pub fn launch_tuning(&self) -> Tuning {
        Tuning {
            compact_sidebar: self.compact_sidebar.value,
            motion_mode: self.motion.value,
            effects: EffectsConfig {
                interline: self.interline.value,
                ..EffectsConfig::default()
            },
            ..Tuning::default()
        }
    }

    /// Returns the effective [`LaunchMode`] implied by this resolved configuration.
    pub fn launch_mode(&self) -> LaunchMode {
        if let Some(endpoint) = &self.server.value {
            LaunchMode::Attach {
                endpoint: endpoint.clone(),
            }
        } else {
            LaunchMode::Owned {
                executable: self.nvim.value.clone(),
                args: self.nvim_args.value.clone(),
            }
        }
    }

    /// Formats a deterministic, human-readable summary showing every key, value, and winning source.
    pub fn format_report(&self) -> String {
        use std::fmt::Write as _;

        let mut out = String::new();
        match &self.loaded_config_file {
            Some(path) => {
                let _ = writeln!(out, "config-file: {}", path.display());
            }
            None => out.push_str("config-file: <none>\n"),
        }
        let _ = writeln!(
            out,
            "nvim = {} [source: {}]",
            self.nvim.value.as_deref().unwrap_or("<PATH:nvim>"),
            self.nvim.source
        );
        let _ = writeln!(
            out,
            "nvim-args = {:?} [source: {}]",
            self.nvim_args.value, self.nvim_args.source
        );
        let _ = writeln!(
            out,
            "server = {} [source: {}]",
            self.server.value.as_deref().unwrap_or("<none>"),
            self.server.source
        );
        let _ = writeln!(
            out,
            "columns = {} [source: {}]",
            self.columns.value, self.columns.source
        );
        let _ = writeln!(
            out,
            "lines = {} [source: {}]",
            self.lines.value, self.lines.source
        );
        let _ = writeln!(
            out,
            "high-contrast = {} [source: {}]",
            self.high_contrast.value, self.high_contrast.source
        );
        let _ = writeln!(
            out,
            "compact-sidebar = {} [source: {}]",
            self.compact_sidebar.value, self.compact_sidebar.source
        );
        let _ = writeln!(
            out,
            "motion = {} [source: {}]",
            self.motion.value, self.motion.source
        );
        let _ = writeln!(
            out,
            "interline = {} [source: {}]",
            self.interline.value, self.interline.source
        );
        let _ = writeln!(
            out,
            "log = {:?} [source: {}]",
            self.log.value, self.log.source
        );
        let _ = writeln!(
            out,
            "log-format = {} [source: {}]",
            self.log_format.value, self.log_format.source
        );
        let _ = writeln!(
            out,
            "log-file = {} [source: {}]",
            self.log_file
                .value
                .as_ref()
                .map_or_else(|| "<stderr>".to_string(), |p| p.display().to_string()),
            self.log_file.source
        );
        let _ = writeln!(
            out,
            "typography = {} [source: {}]",
            serde_json::json!(self.typography.value),
            self.typography.source
        );
        out
    }
}

/// Structured diagnostic returned when any configuration surface contains invalid syntax or values.
///
/// Always identifies the offending `key`, `origin`, rejected `value`, and `reason`.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub struct ConfigError {
    /// Configuration key or CLI option name involved.
    pub key: String,
    /// Input surface where the invalid value originated.
    pub origin: ConfigSource,
    /// Rejected raw value or offending source snippet.
    pub value: String,
    /// Human-readable explanation of why the value was rejected.
    pub reason: String,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            out,
            "Invalid configuration: {} received {:?} ({})",
            self.setting(),
            self.value,
            self.reason
        )
    }
}

impl Diagnostic for ConfigError {
    fn code<'a>(&'a self) -> Option<Box<dyn fmt::Display + 'a>> {
        Some(Box::new("nina::config::invalid"))
    }

    fn help<'a>(&'a self) -> Option<Box<dyn fmt::Display + 'a>> {
        Some(Box::new(self.correction()))
    }
}

impl ConfigError {
    fn setting(&self) -> String {
        let key = self.key.escape_debug();
        match &self.origin {
            ConfigSource::Cli if !self.key.starts_with('-') => format!("--{key} (cli)"),
            ConfigSource::Cli => format!("{key} (cli)"),
            ConfigSource::Env if self.key == "RUST_LOG" => "RUST_LOG (env)".into(),
            ConfigSource::Env => {
                format!("NINA_{} (env)", self.key.to_uppercase().replace('-', "_"))
            }
            ConfigSource::ConfigFile(path) => format!("`{key}` in {}", path.display()),
            ConfigSource::Default => format!("`{key}` in the default configuration"),
        }
    }

    fn correction(&self) -> String {
        let key = self.key.escape_debug();
        match (&self.origin, self.key.as_str()) {
            (ConfigSource::Cli, "columns" | "lines") => {
                format!("Pass an integer from 1 to 65535 or omit --{key} to inherit the setting.")
            }
            (ConfigSource::Env, "columns" | "lines") => {
                let variable = self.key.to_uppercase();
                format!("Set NINA_{variable} to an integer from 1 to 65535 or unset it.")
            }
            (ConfigSource::ConfigFile(_), "columns" | "lines") => {
                format!("Use `{key} 80` (an integer from 1 to 65535) or remove the node.")
            }
            (ConfigSource::Cli, "config") => "Pass a readable KDL v2 file or omit --config.".into(),
            (ConfigSource::Env, "config") => {
                "Set NINA_CONFIG to a readable KDL v2 file or unset it.".into()
            }
            (ConfigSource::ConfigFile(_), "config") => "Fix the KDL v2 syntax on that line.".into(),
            (ConfigSource::Default, "config") => {
                "Make the default file readable, move it aside or select one with --config.".into()
            }
            (ConfigSource::Cli, "files") => "Pass files only to a new desktop session.".into(),
            (ConfigSource::Cli, _) => "Correct the indicated argument; see `nina --help`.".into(),
            (ConfigSource::Env, _) => format!("Correct or unset {}.", self.setting()),
            (ConfigSource::ConfigFile(_), _) => format!("Correct or remove the `{key}` node."),
            (ConfigSource::Default, _) => "Override the setting with a valid value.".into(),
        }
    }
}

/// Raw CLI overrides parsed from command-line arguments.
///
/// All fields are optional so unset flags fall through to environment, KDL v2 file, or defaults.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CliConfigOverrides {
    /// Ordered JSON declarations, replacing the lower-precedence list.
    pub typography: Option<String>,
    /// Explicit KDL v2 config file path (`--config <path>`).
    pub config_path: Option<PathBuf>,
    /// Explicit Nvim executable (`--nvim <path>`).
    pub nvim: Option<String>,
    /// Replacement list for owned Nvim arguments (`--nvim-arg <arg>` or `--nvim-args-clear`).
    pub nvim_args: Option<Vec<String>>,
    /// Explicit server address (`--server <addr>`).
    pub server: Option<String>,
    /// Initial columns (`--columns <n>`).
    pub columns: Option<String>,
    /// Initial lines (`--lines <n>`).
    pub lines: Option<String>,
    /// Log filter directive (`--log <filter>`).
    pub log: Option<String>,
    /// Log output format (`--log-format compact|json`).
    pub log_format: Option<String>,
    /// Opt-in log file path (`--log-file <path>`).
    pub log_file: Option<String>,
    /// High-contrast override (`true` or `false`, also `1` or `0`).
    pub high_contrast: Option<String>,
    /// Cap sidebar text and layout at their default size when enlarging the editor.
    pub compact_sidebar: Option<String>,
    /// Motion override (`auto`, `full`, `reduced`, or `none`).
    pub motion: Option<String>,
    /// Allow verified interline inspection (`true` or `false`).
    pub interline: Option<String>,
}

/// Raw string values extracted from one input layer before validation.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Layer {
    typography: Option<Typography>,
    nvim: Option<String>,
    nvim_args: Option<Vec<String>>,
    server: Option<String>,
    columns: Option<u16>,
    lines: Option<u16>,
    log: Option<String>,
    log_format: Option<LogFormat>,
    log_file: Option<PathBuf>,
    high_contrast: Option<bool>,
    compact_sidebar: Option<bool>,
    motion: Option<MotionMode>,
    interline: Option<bool>,
}

/// Resolves Nina's launch configuration once from CLI overrides, environment variables,
/// an optional KDL v2 file, and built-in defaults.
///
/// # Contracts
/// - Precedence per key is strictly `CLI > env > KDL v2 file > built-in default`.
/// - `nvim-args` replaces lower-precedence lists completely rather than merging.
/// - The KDL file is read once if present; when `config_path` is explicitly provided via CLI
///   or `NINA_CONFIG` and does not exist, an error is returned rather than silently using defaults.
/// - When no explicit config path is given and `default_config_path` is absent on disk, defaults apply.
///
/// # Errors
/// Returns [`ConfigError`] when any CLI, environment, or KDL v2 setting is invalid, unknown,
/// duplicated, or fails KDL v2 parsing.
///
/// # Examples
/// ```
/// use std::collections::BTreeMap;
/// use nina_core::config::{
///     resolve_launch_config_from_parts, CliConfigOverrides, ConfigSource,
/// };
///
/// let mut env = BTreeMap::new();
/// env.insert("NINA_COLUMNS".to_string(), "120".to_string());
///
/// let cli = CliConfigOverrides {
///     lines: Some("40".to_string()),
///     ..Default::default()
/// };
///
/// let resolved = resolve_launch_config_from_parts(
///     &cli,
///     &env,
///     Some((std::path::Path::new("config.kdl"), "columns 100\nlines 30\n")),
/// ).unwrap();
///
/// assert_eq!(resolved.columns.value, 120);
/// assert_eq!(resolved.columns.source, ConfigSource::Env);
/// assert_eq!(resolved.lines.value, 40);
/// assert_eq!(resolved.lines.source, ConfigSource::Cli);
/// ```
pub fn resolve_launch_config_from_parts(
    cli: &CliConfigOverrides,
    env: &BTreeMap<String, String>,
    kdl_document: Option<(&Path, &str)>,
) -> Result<ResolvedConfig, ConfigError> {
    let cli_layer = parse_cli_layer(cli)?;
    let env_layer = parse_env_layer(env)?;
    let (loaded_config_file, file_source, file_layer) = match kdl_document {
        Some((path, text)) => {
            let source = ConfigSource::ConfigFile(path.to_path_buf());
            let layer = parse_kdl_v2_layer(text, &source)?;
            (Some(path.to_path_buf()), Some(source), layer)
        }
        None => (None, None, Layer::default()),
    };

    let nvim = pick_optional(
        cli_layer.nvim,
        env_layer.nvim,
        file_layer.nvim,
        file_source.as_ref(),
    );
    let nvim_args = pick_value(
        cli_layer.nvim_args,
        env_layer.nvim_args,
        file_layer.nvim_args,
        file_source.as_ref(),
        Vec::new(),
    );
    let server = pick_optional(
        cli_layer.server,
        env_layer.server,
        file_layer.server,
        file_source.as_ref(),
    );
    let columns = pick_value(
        cli_layer.columns,
        env_layer.columns,
        file_layer.columns,
        file_source.as_ref(),
        DEFAULT_COLUMNS,
    );
    let lines = pick_value(
        cli_layer.lines,
        env_layer.lines,
        file_layer.lines,
        file_source.as_ref(),
        DEFAULT_LINES,
    );
    let log = pick_value(
        cli_layer.log,
        env_layer.log,
        file_layer.log,
        file_source.as_ref(),
        DEFAULT_LOG_FILTER.to_string(),
    );
    let log_format = pick_value(
        cli_layer.log_format,
        env_layer.log_format,
        file_layer.log_format,
        file_source.as_ref(),
        LogFormat::Compact,
    );
    let log_file = pick_optional_generic(
        cli_layer.log_file,
        env_layer.log_file,
        file_layer.log_file,
        file_source.as_ref(),
    );

    Ok(ResolvedConfig {
        typography: pick_value(
            cli_layer.typography,
            env_layer.typography,
            file_layer.typography,
            file_source.as_ref(),
            Typography::default(),
        ),
        high_contrast: pick_value(
            cli_layer.high_contrast,
            env_layer.high_contrast,
            file_layer.high_contrast,
            file_source.as_ref(),
            false,
        ),
        compact_sidebar: pick_value(
            cli_layer.compact_sidebar,
            env_layer.compact_sidebar,
            file_layer.compact_sidebar,
            file_source.as_ref(),
            false,
        ),
        motion: pick_value(
            cli_layer.motion,
            env_layer.motion,
            file_layer.motion,
            file_source.as_ref(),
            MotionMode::Auto,
        ),
        interline: pick_value(
            cli_layer.interline,
            env_layer.interline,
            file_layer.interline,
            file_source.as_ref(),
            true,
        ),
        loaded_config_file,
        nvim,
        nvim_args,
        server,
        columns,
        lines,
        log,
        log_format,
        log_file,
    })
}

/// Resolves Nina's launch configuration by loading the KDL v2 file from disk (if present)
/// and applying `CLI > env > KDL v2 file > default`.
///
/// Config file lookup order:
/// 1. `cli.config_path` (must exist; missing file is an error)
/// 2. `env["NINA_CONFIG"]` (must exist; missing file is an error)
/// 3. `default_config_path` (optional; missing file is ignored)
///
/// # Errors
/// Returns [`ConfigError`] if an explicit config file is unreadable/missing, `NINA_CONFIG` is
/// empty, or any setting across CLI, env, or KDL v2 fails validation.
pub fn resolve_launch_config(
    cli: &CliConfigOverrides,
    env: &BTreeMap<String, String>,
    default_config_path: Option<&Path>,
) -> Result<ResolvedConfig, ConfigError> {
    let config_target: Option<(PathBuf, ConfigSource, bool)> = if let Some(path) = &cli.config_path
    {
        Some((path.clone(), ConfigSource::Cli, true))
    } else if let Some(raw) = env.get("NINA_CONFIG") {
        if raw.trim().is_empty() {
            return Err(ConfigError {
                key: "config".to_string(),
                origin: ConfigSource::Env,
                value: raw.clone(),
                reason: "NINA_CONFIG must be a non-empty path".to_string(),
            });
        }
        Some((PathBuf::from(raw), ConfigSource::Env, true))
    } else {
        default_config_path.map(|p| (p.to_path_buf(), ConfigSource::Default, false))
    };

    let file_contents: Option<(PathBuf, String)> = match config_target {
        Some((path, source, required)) => match std::fs::read_to_string(&path) {
            Ok(text) => Some((path, text)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound && !required => None,
            Err(err) => {
                return Err(ConfigError {
                    key: "config".to_string(),
                    origin: source,
                    value: path.display().to_string(),
                    reason: format!("failed to read config file: {err}"),
                });
            }
        },
        None => None,
    };

    let borrowed = file_contents
        .as_ref()
        .map(|(path, text)| (path.as_path(), text.as_str()));
    resolve_launch_config_from_parts(cli, env, borrowed)
}

/// Computes the per-user default KDL v2 config path from environment variables without mutating state.
///
/// - On Unix, checks `XDG_CONFIG_HOME/nina/config.kdl`, then `HOME/.config/nina/config.kdl`.
/// - On Windows, checks `APPDATA\nina\config.kdl`.
pub fn default_user_config_path(env: &BTreeMap<String, String>) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        env.get("APPDATA")
            .filter(|v| !v.is_empty())
            .map(|dir| PathBuf::from(dir).join("nina").join("config.kdl"))
    }
    #[cfg(not(windows))]
    {
        if let Some(xdg) = env.get("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(xdg).join("nina").join("config.kdl"));
        }
        env.get("HOME").filter(|v| !v.is_empty()).map(|home| {
            PathBuf::from(home)
                .join(".config")
                .join("nina")
                .join("config.kdl")
        })
    }
}

fn pick_optional(
    cli: Option<String>,
    env: Option<String>,
    file: Option<String>,
    file_source: Option<&ConfigSource>,
) -> SourcedValue<Option<String>> {
    pick_optional_generic(cli, env, file, file_source)
}

fn pick_optional_generic<T>(
    cli: Option<T>,
    env: Option<T>,
    file: Option<T>,
    file_source: Option<&ConfigSource>,
) -> SourcedValue<Option<T>> {
    if let Some(v) = cli {
        SourcedValue::new(Some(v), ConfigSource::Cli)
    } else if let Some(v) = env {
        SourcedValue::new(Some(v), ConfigSource::Env)
    } else if let Some(v) = file {
        SourcedValue::new(
            Some(v),
            file_source.cloned().unwrap_or(ConfigSource::Default),
        )
    } else {
        SourcedValue::new(None, ConfigSource::Default)
    }
}

fn pick_value<T>(
    cli: Option<T>,
    env: Option<T>,
    file: Option<T>,
    file_source: Option<&ConfigSource>,
    default: T,
) -> SourcedValue<T> {
    if let Some(v) = cli {
        SourcedValue::new(v, ConfigSource::Cli)
    } else if let Some(v) = env {
        SourcedValue::new(v, ConfigSource::Env)
    } else if let Some(v) = file {
        SourcedValue::new(v, file_source.cloned().unwrap_or(ConfigSource::Default))
    } else {
        SourcedValue::new(default, ConfigSource::Default)
    }
}

fn parse_non_empty_string(
    key: &str,
    raw: &str,
    source: &ConfigSource,
) -> Result<String, ConfigError> {
    if raw.trim().is_empty() {
        Err(ConfigError {
            key: key.to_string(),
            origin: source.clone(),
            value: raw.to_string(),
            reason: "must be a non-empty string".to_string(),
        })
    } else {
        Ok(raw.to_string())
    }
}

fn parse_positive_u16(key: &str, raw: &str, source: &ConfigSource) -> Result<u16, ConfigError> {
    let parsed: u16 = raw.trim().parse().map_err(|_| ConfigError {
        key: key.to_string(),
        origin: source.clone(),
        value: raw.to_string(),
        reason: "expected an integer between 1 and 65535".to_string(),
    })?;
    if parsed == 0 {
        return Err(ConfigError {
            key: key.to_string(),
            origin: source.clone(),
            value: raw.to_string(),
            reason: "must be at least 1".to_string(),
        });
    }
    Ok(parsed)
}

fn parse_bool(key: &str, raw: &str, source: &ConfigSource) -> Result<bool, ConfigError> {
    match raw.trim() {
        "1" | "true" => Ok(true),
        "0" | "false" => Ok(false),
        _ => Err(ConfigError {
            key: key.into(),
            origin: source.clone(),
            value: raw.into(),
            reason: "expected true or false (1 or 0)".into(),
        }),
    }
}

fn parse_motion(raw: &str, source: &ConfigSource) -> Result<MotionMode, ConfigError> {
    match raw {
        "auto" => Ok(MotionMode::Auto),
        "full" => Ok(MotionMode::Full),
        "reduced" => Ok(MotionMode::Reduced),
        "none" => Ok(MotionMode::None),
        _ => Err(ConfigError {
            key: "motion".into(),
            origin: source.clone(),
            value: raw.into(),
            reason: "expected auto, full, reduced, or none".into(),
        }),
    }
}

fn parse_log_format(raw: &str, source: &ConfigSource) -> Result<LogFormat, ConfigError> {
    match raw.trim() {
        "compact" => Ok(LogFormat::Compact),
        "json" => Ok(LogFormat::Json),
        _ => Err(ConfigError {
            key: "log-format".to_string(),
            origin: source.clone(),
            value: raw.to_string(),
            reason: "expected `compact` or `json`".to_string(),
        }),
    }
}

fn parse_cli_layer(cli: &CliConfigOverrides) -> Result<Layer, ConfigError> {
    let source = ConfigSource::Cli;
    let nvim = match &cli.nvim {
        Some(v) => Some(parse_non_empty_string("nvim", v, &source)?),
        None => None,
    };
    let server = match &cli.server {
        Some(v) => Some(parse_non_empty_string("server", v, &source)?),
        None => None,
    };
    let columns = match &cli.columns {
        Some(v) => Some(parse_positive_u16("columns", v, &source)?),
        None => None,
    };
    let lines = match &cli.lines {
        Some(v) => Some(parse_positive_u16("lines", v, &source)?),
        None => None,
    };
    let log = match &cli.log {
        Some(v) => Some(parse_non_empty_string("log", v, &source)?),
        None => None,
    };
    let log_format = match &cli.log_format {
        Some(v) => Some(parse_log_format(v, &source)?),
        None => None,
    };
    let log_file = match &cli.log_file {
        Some(v) => Some(PathBuf::from(parse_non_empty_string(
            "log-file", v, &source,
        )?)),
        None => None,
    };
    Ok(Layer {
        motion: cli
            .motion
            .as_deref()
            .map(|v| parse_motion(v, &source))
            .transpose()?,
        interline: cli
            .interline
            .as_deref()
            .map(|v| parse_bool("interline", v, &source))
            .transpose()?,
        high_contrast: cli
            .high_contrast
            .as_deref()
            .map(|v| parse_bool("high-contrast", v, &source))
            .transpose()?,
        compact_sidebar: cli
            .compact_sidebar
            .as_deref()
            .map(|v| parse_bool("compact-sidebar", v, &source))
            .transpose()?,
        nvim,
        typography: cli
            .typography
            .as_deref()
            .map(|raw| parse_typography(raw, &source))
            .transpose()?,
        nvim_args: cli.nvim_args.clone(),
        server,
        columns,
        lines,
        log,
        log_format,
        log_file,
    })
}

fn parse_typography(raw: &str, source: &ConfigSource) -> Result<Typography, ConfigError> {
    Typography::parse(raw).map_err(|reason| ConfigError {
        key: "typography".into(),
        origin: source.clone(),
        value: raw.into(),
        reason,
    })
}

fn parse_env_args(raw: &str, source: &ConfigSource) -> Result<Vec<String>, ConfigError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    if trimmed.starts_with('[') {
        let parsed: Vec<String> = serde_json::from_str(trimmed).map_err(|err| ConfigError {
            key: "nvim-args".to_string(),
            origin: source.clone(),
            value: raw.to_string(),
            reason: format!("invalid JSON string array for NINA_NVIM_ARGS: {err}"),
        })?;
        return Ok(parsed);
    }
    Ok(trimmed.split_whitespace().map(str::to_string).collect())
}

fn parse_env_layer(env: &BTreeMap<String, String>) -> Result<Layer, ConfigError> {
    let source = ConfigSource::Env;
    let nvim = match env.get("NINA_NVIM") {
        Some(v) => Some(parse_non_empty_string("nvim", v, &source)?),
        None => None,
    };
    let nvim_args = match env.get("NINA_NVIM_ARGS") {
        Some(v) => Some(parse_env_args(v, &source)?),
        None => None,
    };
    let server = match env.get("NINA_SERVER") {
        Some(v) => Some(parse_non_empty_string("server", v, &source)?),
        None => None,
    };
    let columns = match env.get("NINA_COLUMNS") {
        Some(v) => Some(parse_positive_u16("columns", v, &source)?),
        None => None,
    };
    let lines = match env.get("NINA_LINES") {
        Some(v) => Some(parse_positive_u16("lines", v, &source)?),
        None => None,
    };
    let log = if let Some(v) = env.get("NINA_LOG") {
        Some(parse_non_empty_string("log", v, &source)?)
    } else {
        env.get("RUST_LOG")
            .map(|v| parse_non_empty_string("RUST_LOG", v, &source))
            .transpose()?
    };
    let log_format = match env.get("NINA_LOG_FORMAT") {
        Some(v) => Some(parse_log_format(v, &source)?),
        None => None,
    };
    let log_file = match env.get("NINA_LOG_FILE") {
        Some(v) => Some(PathBuf::from(parse_non_empty_string(
            "log-file", v, &source,
        )?)),
        None => None,
    };
    Ok(Layer {
        motion: env
            .get("NINA_MOTION")
            .map(|v| parse_motion(v, &source))
            .transpose()?,
        interline: env
            .get("NINA_INTERLINE")
            .map(|v| parse_bool("interline", v, &source))
            .transpose()?,
        high_contrast: env
            .get("NINA_HIGH_CONTRAST")
            .map(|v| parse_bool("high-contrast", v, &source))
            .transpose()?,
        typography: env
            .get("NINA_TYPOGRAPHY")
            .map(|raw| parse_typography(raw, &source))
            .transpose()?,
        compact_sidebar: env
            .get("NINA_COMPACT_SIDEBAR")
            .map(|v| parse_bool("compact-sidebar", v, &source))
            .transpose()?,
        nvim,
        nvim_args,
        server,
        columns,
        lines,
        log,
        log_format,
        log_file,
    })
}

fn parse_kdl_v2_layer(text: &str, source: &ConfigSource) -> Result<Layer, ConfigError> {
    let doc = KdlDocument::parse_v2(text).map_err(|err| {
        let (value, reason) = if let Some(issue) = err.diagnostics.first() {
            let offset = text.floor_char_boundary(issue.span.offset());
            let line = text[..offset].matches('\n').count();
            // With a malformed document there is no trustworthy general node boundary.
            // Include an identifiable numeric setting, never an arbitrary source line.
            let start = text[..offset].rfind(['\n', ';']).map_or(0, |i| i + 1);
            let snippet = text[start..].split(['\n', ';']).next().unwrap_or_default();
            let mut words = snippet.split_whitespace();
            let value = match (words.next(), words.next()) {
                (Some(key @ ("columns" | "lines")), Some(value))
                    if value
                        .bytes()
                        .all(|c| c.is_ascii_digit() || matches!(c, b'.' | b'-' | b'+')) =>
                {
                    format!("{key} {value}")
                }
                _ => "<malformed syntax>".into(),
            };
            (
                value,
                format!("KDL v2 parse error on line {}: {issue}", line + 1),
            )
        } else {
            ("<document>".into(), format!("KDL v2 parse error: {err}"))
        };
        ConfigError {
            key: "config".to_string(),
            origin: source.clone(),
            value,
            reason,
        }
    })?;

    let mut layer = Layer::default();

    for node in doc.nodes() {
        let name = node.name().value();
        match name {
            "nvim" => {
                if layer.nvim.is_some() {
                    return Err(duplicate_key_error(name, source, &node.to_string()));
                }
                let val = expect_single_string_arg(name, node, source)?;
                layer.nvim = Some(parse_non_empty_string(name, val, source)?);
            }
            "server" => {
                if layer.server.is_some() {
                    return Err(duplicate_key_error(name, source, &node.to_string()));
                }
                let val = expect_single_string_arg(name, node, source)?;
                layer.server = Some(parse_non_empty_string(name, val, source)?);
            }
            "columns" => {
                if layer.columns.is_some() {
                    return Err(duplicate_key_error(name, source, &node.to_string()));
                }
                layer.columns = Some(expect_single_positive_u16(name, node, source)?);
            }
            "lines" => {
                if layer.lines.is_some() {
                    return Err(duplicate_key_error(name, source, &node.to_string()));
                }
                layer.lines = Some(expect_single_positive_u16(name, node, source)?);
            }
            "typography" => {
                if layer.typography.is_some() {
                    return Err(duplicate_key_error(name, source, &node.to_string()));
                }
                layer.typography = Some(parse_typography(
                    expect_single_string_arg(name, node, source)?,
                    source,
                )?);
            }
            "nvim-args" => {
                if layer.nvim_args.is_some() {
                    return Err(duplicate_key_error(name, source, &node.to_string()));
                }
                layer.nvim_args = Some(parse_kdl_string_list(name, node, source)?);
            }
            "log" => {
                if layer.log.is_some() {
                    return Err(duplicate_key_error(name, source, &node.to_string()));
                }
                let val = expect_single_string_arg(name, node, source)?;
                layer.log = Some(parse_non_empty_string(name, val, source)?);
            }
            "motion" => {
                if layer.motion.is_some() {
                    return Err(duplicate_key_error(name, source, &node.to_string()));
                }
                layer.motion = Some(parse_motion(
                    expect_single_string_arg(name, node, source)?,
                    source,
                )?);
            }
            "high-contrast" | "compact-sidebar" | "interline" => {
                let setting = match name {
                    "interline" => &mut layer.interline,
                    "compact-sidebar" => &mut layer.compact_sidebar,
                    _ => &mut layer.high_contrast,
                };
                if setting.is_some() {
                    return Err(duplicate_key_error(name, source, &node.to_string()));
                }
                let [entry] = node.entries() else {
                    return Err(invalid_bool(node, source));
                };
                if entry.name().is_some() || node.children().is_some() {
                    return Err(invalid_bool(node, source));
                }
                let KdlValue::Bool(enabled) = entry.value() else {
                    return Err(invalid_bool(node, source));
                };
                *setting = Some(*enabled);
            }
            "log-format" => {
                if layer.log_format.is_some() {
                    return Err(duplicate_key_error(name, source, &node.to_string()));
                }
                let val = expect_single_string_arg(name, node, source)?;
                layer.log_format = Some(parse_log_format(val, source)?);
            }
            "log-file" => {
                if layer.log_file.is_some() {
                    return Err(duplicate_key_error(name, source, &node.to_string()));
                }
                let val = expect_single_string_arg(name, node, source)?;
                layer.log_file = Some(PathBuf::from(parse_non_empty_string(name, val, source)?));
            }
            other => {
                return Err(ConfigError {
                    key: other.to_string(),
                    origin: source.clone(),
                    value: node.to_string().trim().to_string(),
                    reason: format!("unknown configuration key `{other}`"),
                });
            }
        }
    }

    Ok(layer)
}

fn invalid_bool(node: &kdl::KdlNode, source: &ConfigSource) -> ConfigError {
    ConfigError {
        key: node.name().value().into(),
        origin: source.clone(),
        value: node.to_string().trim().into(),
        reason: "expected exactly one KDL boolean (#true or #false)".into(),
    }
}

fn duplicate_key_error(key: &str, source: &ConfigSource, raw: &str) -> ConfigError {
    ConfigError {
        key: key.to_string(),
        origin: source.clone(),
        value: raw.trim().to_string(),
        reason: format!("duplicate `{key}` entry in KDL config"),
    }
}

fn expect_single_string_arg<'a>(
    key: &str,
    node: &'a kdl::KdlNode,
    source: &ConfigSource,
) -> Result<&'a str, ConfigError> {
    if node.children().is_some() {
        return Err(ConfigError {
            key: key.to_string(),
            origin: source.clone(),
            value: node.to_string().trim().to_string(),
            reason: "unexpected child block for scalar key".to_string(),
        });
    }
    let entries = node.entries();
    if entries.len() != 1 || entries[0].name().is_some() {
        return Err(ConfigError {
            key: key.to_string(),
            origin: source.clone(),
            value: node.to_string().trim().to_string(),
            reason: "expected exactly one positional string argument".to_string(),
        });
    }
    match entries[0].value() {
        KdlValue::String(s) => Ok(s.as_str()),
        other => Err(ConfigError {
            key: key.to_string(),
            origin: source.clone(),
            value: other.to_string(),
            reason: "expected a string value".to_string(),
        }),
    }
}

fn expect_single_positive_u16(
    key: &str,
    node: &kdl::KdlNode,
    source: &ConfigSource,
) -> Result<u16, ConfigError> {
    if node.children().is_some() {
        return Err(ConfigError {
            key: key.to_string(),
            origin: source.clone(),
            value: node.to_string().trim().to_string(),
            reason: "unexpected child block for scalar key".to_string(),
        });
    }
    let entries = node.entries();
    if entries.len() != 1 || entries[0].name().is_some() {
        return Err(ConfigError {
            key: key.to_string(),
            origin: source.clone(),
            value: node.to_string().trim().to_string(),
            reason: "expected exactly one positional integer argument".to_string(),
        });
    }
    match entries[0].value() {
        KdlValue::Integer(n) => {
            if let Ok(val) = u16::try_from(*n)
                && val >= 1
            {
                Ok(val)
            } else {
                Err(ConfigError {
                    key: key.to_string(),
                    origin: source.clone(),
                    value: n.to_string(),
                    reason: "expected an integer between 1 and 65535".to_string(),
                })
            }
        }
        other => Err(ConfigError {
            key: key.to_string(),
            origin: source.clone(),
            value: other.to_string(),
            reason: "expected an integer between 1 and 65535".to_string(),
        }),
    }
}

fn parse_kdl_string_list(
    key: &str,
    node: &kdl::KdlNode,
    source: &ConfigSource,
) -> Result<Vec<String>, ConfigError> {
    let has_entries = !node.entries().is_empty();
    let has_children = node.children().is_some();

    if has_entries && has_children {
        return Err(ConfigError {
            key: key.to_string(),
            origin: source.clone(),
            value: node.to_string().trim().to_string(),
            reason: "use either positional string arguments or `arg` child nodes, not both"
                .to_string(),
        });
    }

    let mut out = Vec::new();
    if has_entries {
        for entry in node.entries() {
            if entry.name().is_some() {
                return Err(ConfigError {
                    key: key.to_string(),
                    origin: source.clone(),
                    value: entry.to_string(),
                    reason: "properties are not allowed in string list".to_string(),
                });
            }
            match entry.value() {
                KdlValue::String(s) => out.push(s.clone()),
                other => {
                    return Err(ConfigError {
                        key: key.to_string(),
                        origin: source.clone(),
                        value: other.to_string(),
                        reason: "every list element must be a string".to_string(),
                    });
                }
            }
        }
        return Ok(out);
    }

    if let Some(children) = node.children() {
        for child in children.nodes() {
            if child.name().value() != "arg" {
                return Err(ConfigError {
                    key: key.to_string(),
                    origin: source.clone(),
                    value: child.to_string().trim().to_string(),
                    reason: "list child nodes must be named `arg`".to_string(),
                });
            }
            let s = expect_single_string_arg(key, child, source)?;
            out.push(s.to_string());
        }
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn motion_and_interline_use_normal_launch_precedence() {
        let file = (
            Path::new("config.kdl"),
            "motion \"reduced\"\ninterline #false\n",
        );
        let env = BTreeMap::from([("NINA_MOTION".into(), "full".into())]);
        let cli = CliConfigOverrides {
            motion: Some("none".into()),
            ..Default::default()
        };
        let resolved = resolve_launch_config_from_parts(&cli, &env, Some(file)).unwrap();
        assert_eq!(
            resolved.motion,
            SourcedValue::new(MotionMode::None, ConfigSource::Cli)
        );
        assert_eq!(
            resolved.interline,
            SourcedValue::new(false, ConfigSource::ConfigFile(file.0.into()))
        );
        assert_eq!(
            resolve_launch_config_from_parts(&CliConfigOverrides::default(), &env, Some(file))
                .unwrap()
                .motion
                .value,
            MotionMode::Full
        );
        assert!(
            resolve_launch_config_from_parts(
                &CliConfigOverrides::default(),
                &BTreeMap::new(),
                Some((file.0, "motion \"slow\""))
            )
            .is_err()
        );
    }

    #[test]
    fn four_tier_precedence_cascade_and_removal() {
        let path = Path::new("/tmp/nina-test-config.kdl");
        let kdl = "columns 100\nlines 30\nnvim \"/kdl/nvim\"\n";
        let mut env = BTreeMap::new();
        env.insert("NINA_COLUMNS".to_string(), "120".to_string());
        env.insert("NINA_NVIM".to_string(), "/env/nvim".to_string());

        let cli = CliConfigOverrides {
            columns: Some("140".to_string()),
            nvim: Some("/cli/nvim".to_string()),
            ..Default::default()
        };

        // 1. CLI wins
        let r1 = resolve_launch_config_from_parts(&cli, &env, Some((path, kdl))).unwrap();
        assert_eq!(r1.columns.value, 140);
        assert_eq!(r1.columns.source, ConfigSource::Cli);
        assert_eq!(r1.nvim.value.as_deref(), Some("/cli/nvim"));
        assert_eq!(r1.nvim.source, ConfigSource::Cli);

        // 2. Remove CLI override -> Env wins
        let r2 = resolve_launch_config_from_parts(
            &CliConfigOverrides::default(),
            &env,
            Some((path, kdl)),
        )
        .unwrap();
        assert_eq!(r2.columns.value, 120);
        assert_eq!(r2.columns.source, ConfigSource::Env);
        assert_eq!(r2.nvim.value.as_deref(), Some("/env/nvim"));
        assert_eq!(r2.nvim.source, ConfigSource::Env);

        // 3. Remove Env override -> KDL v2 file wins
        let empty_env = BTreeMap::new();
        let r3 = resolve_launch_config_from_parts(
            &CliConfigOverrides::default(),
            &empty_env,
            Some((path, kdl)),
        )
        .unwrap();
        assert_eq!(r3.columns.value, 100);
        assert_eq!(
            r3.columns.source,
            ConfigSource::ConfigFile(path.to_path_buf())
        );
        assert_eq!(r3.nvim.value.as_deref(), Some("/kdl/nvim"));
        assert_eq!(r3.nvim.source, ConfigSource::ConfigFile(path.to_path_buf()));

        // 4. Remove KDL v2 file -> Built-in default wins
        let r4 = resolve_launch_config_from_parts(&CliConfigOverrides::default(), &empty_env, None)
            .unwrap();
        assert_eq!(r4.columns.value, DEFAULT_COLUMNS);
        assert_eq!(r4.columns.source, ConfigSource::Default);
        assert_eq!(r4.nvim.value, None);
        assert_eq!(r4.nvim.source, ConfigSource::Default);
    }

    #[test]
    fn lists_replace_rather_than_merge_across_all_surfaces() {
        let path = Path::new("/tmp/list-test.kdl");
        let kdl = "nvim-args {\n  arg \"--clean\"\n  arg \"-u\"\n  arg \"NONE\"\n}\n";
        let mut env = BTreeMap::new();
        env.insert(
            "NINA_NVIM_ARGS".to_string(),
            r#"["--noplugin", "-n"]"#.to_string(),
        );
        let cli = CliConfigOverrides {
            nvim_args: Some(vec!["--cmd".to_string(), "set number".to_string()]),
            ..Default::default()
        };

        let r_cli = resolve_launch_config_from_parts(&cli, &env, Some((path, kdl))).unwrap();
        assert_eq!(r_cli.nvim_args.value, vec!["--cmd", "set number"]);
        assert_eq!(r_cli.nvim_args.source, ConfigSource::Cli);

        let r_env = resolve_launch_config_from_parts(
            &CliConfigOverrides::default(),
            &env,
            Some((path, kdl)),
        )
        .unwrap();
        assert_eq!(r_env.nvim_args.value, vec!["--noplugin", "-n"]);
        assert_eq!(r_env.nvim_args.source, ConfigSource::Env);

        let r_kdl = resolve_launch_config_from_parts(
            &CliConfigOverrides::default(),
            &BTreeMap::new(),
            Some((path, kdl)),
        )
        .unwrap();
        assert_eq!(r_kdl.nvim_args.value, vec!["--clean", "-u", "NONE"]);
        assert_eq!(
            r_kdl.nvim_args.source,
            ConfigSource::ConfigFile(path.to_path_buf())
        );

        // Explicit empty list from CLI replaces KDL & env lists cleanly.
        let cli_empty = CliConfigOverrides {
            nvim_args: Some(Vec::new()),
            ..Default::default()
        };
        let r_empty =
            resolve_launch_config_from_parts(&cli_empty, &env, Some((path, kdl))).unwrap();
        assert_eq!(r_empty.nvim_args.value, Vec::<String>::new());
        assert_eq!(r_empty.nvim_args.source, ConfigSource::Cli);
    }

    #[test]
    fn invalid_values_report_key_source_and_value() {
        let path = Path::new("/tmp/bad.kdl");
        let err = resolve_launch_config_from_parts(
            &CliConfigOverrides {
                columns: Some("0".to_string()),
                ..Default::default()
            },
            &BTreeMap::new(),
            None,
        )
        .unwrap_err();
        assert_eq!(err.key, "columns");
        assert_eq!(err.origin, ConfigSource::Cli);
        assert_eq!(err.value, "0");

        let mut env = BTreeMap::new();
        env.insert("NINA_LINES".to_string(), "not-a-number".to_string());
        let err = resolve_launch_config_from_parts(&CliConfigOverrides::default(), &env, None)
            .unwrap_err();
        assert_eq!(err.key, "lines");
        assert_eq!(err.origin, ConfigSource::Env);
        assert_eq!(err.value, "not-a-number");

        let err = resolve_launch_config_from_parts(
            &CliConfigOverrides::default(),
            &BTreeMap::new(),
            Some((path, "unknown-option \"abc\"\n")),
        )
        .unwrap_err();
        assert_eq!(err.key, "unknown-option");
        assert_eq!(err.origin, ConfigSource::ConfigFile(path.to_path_buf()));
        assert!(err.value.contains("unknown-option"));

        // KDL v2 rejects bare v1 boolean/invalid syntax cleanly.
        let err = resolve_launch_config_from_parts(
            &CliConfigOverrides::default(),
            &BTreeMap::new(),
            Some((path, "columns #true\n")),
        )
        .unwrap_err();
        assert_eq!(err.key, "columns");
        assert_eq!(err.origin, ConfigSource::ConfigFile(path.to_path_buf()));
        assert_eq!(err.value, "#true");
    }

    #[test]
    fn editing_kdl_file_mid_session_does_not_mutate_resolved_config() {
        let dir = std::env::temp_dir().join(format!(
            "nina-cfg-immut-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg_path = dir.join("config.kdl");
        std::fs::write(&cfg_path, "columns 90\nlines 28\n").unwrap();

        let cli = CliConfigOverrides {
            config_path: Some(cfg_path.clone()),
            ..Default::default()
        };
        let env = BTreeMap::new();

        let first = resolve_launch_config(&cli, &env, None).unwrap();
        assert_eq!(first.columns.value, 90);
        assert_eq!(first.lines.value, 28);

        // Edit KDL on disk mid-session.
        std::fs::write(&cfg_path, "columns 150\nlines 50\n").unwrap();
        // Existing launch snapshot is untouched.
        assert_eq!(first.columns.value, 90);
        assert_eq!(first.lines.value, 28);

        // Next launch sees the updated KDL values.
        let next = resolve_launch_config(&cli, &env, None).unwrap();
        assert_eq!(next.columns.value, 150);
        assert_eq!(next.lines.value, 50);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
