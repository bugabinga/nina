//! Nina CLI entry point.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use nina::cli::{Command, parse_args, usage_text};
use nina::session::{LiveSession, SpawnEnv};
use nina_core::config::{default_user_config_path, resolve_launch_config};
use nina_core::replay::{
    Capture, Expectation, Recorder, capture_from_research_redraw_json, replay_capture,
    verify_determinism_and_rebatch_invariance, verify_expectations,
};
use nina_core::state::{SessionLifecycle, UserAction};

fn main() -> ExitCode {
    let command = match parse_args(std::env::args().skip(1)) {
        Ok(cmd) => cmd,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::from(2);
        }
    };

    match command {
        Command::Version => {
            println!("nina {}", nina_core::VERSION);
            ExitCode::SUCCESS
        }
        Command::Help => {
            print!("{}", usage_text());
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
                    eprintln!("{err}");
                    ExitCode::from(2)
                }
            }
        }
        Command::Replay {
            trace_path,
            expect_path,
            check_rebatch,
        } => run_replay(&trace_path, expect_path.as_deref(), check_rebatch),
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
                        eprintln!("{err}");
                        return ExitCode::from(2);
                    }
                };
            run_live_session(resolved, capture_path.as_deref())
        }
    }
}

fn run_live_session(
    resolved: nina_core::config::ResolvedConfig,
    capture_path: Option<&Path>,
) -> ExitCode {
    let recorder = capture_path.map(|_| {
        Recorder::new(
            resolved.launch_mode(),
            resolved.columns.value,
            resolved.lines.value,
            "live-cli",
            "nina cli --capture",
        )
    });

    let mut session = LiveSession::start(resolved, SpawnEnv::default(), recorder);
    let lifecycle = session.wait_for_eligibility(Duration::from_secs(10));

    let exit_code = match lifecycle {
        SessionLifecycle::Active => {
            println!(
                "ELIGIBLE: nvim={} mode={:?} flushes={}",
                session
                    .core()
                    .nvim_version()
                    .map(ToString::to_string)
                    .unwrap_or_else(|| "unknown".into()),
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
            ExitCode::SUCCESS
        }
        SessionLifecycle::Refused { reason } => {
            eprintln!("REFUSED: {reason}");
            ExitCode::from(1)
        }
        SessionLifecycle::Disconnected { info } => {
            eprintln!("DISCONNECTED: {} ({:?})", info.session_id, info.cause);
            ExitCode::from(1)
        }
        other => {
            eprintln!("FAILED: session did not reach eligibility (state: {other:?})");
            ExitCode::from(1)
        }
    };

    if let (Some(path), Some(capture)) = (capture_path, session.finish_capture()) {
        match serde_json::to_string_pretty(&capture) {
            Ok(json) => {
                if let Err(err) = std::fs::write(path, json) {
                    eprintln!("failed to write capture `{}`: {err}", path.display());
                    return ExitCode::from(2);
                }
            }
            Err(err) => {
                eprintln!("failed to serialize capture: {err}");
                return ExitCode::from(2);
            }
        }
    }

    exit_code
}

fn run_replay(
    trace_path: &Path,
    expect_path: Option<&Path>,
    check_rebatch: bool,
) -> ExitCode {
    let raw = match std::fs::read_to_string(trace_path) {
        Ok(text) => text,
        Err(err) => {
            eprintln!("failed to read trace `{}`: {err}", trace_path.display());
            return ExitCode::from(2);
        }
    };

    let capture: Capture = match serde_json::from_str(&raw) {
        Ok(cap) => cap,
        Err(cap_err) => match capture_from_research_redraw_json(
            &raw,
            trace_path.display().to_string(),
        ) {
            Ok(cap) => cap,
            Err(res_err) => {
                eprintln!(
                    "failed to parse `{}` as Nina Capture ({cap_err}) or research redraw JSON ({res_err})",
                    trace_path.display()
                );
                return ExitCode::from(2);
            }
        },
    };

    let run = if check_rebatch {
        match verify_determinism_and_rebatch_invariance(&capture) {
            Ok(run) => run,
            Err(div) => {
                eprintln!("FAIL (determinism/rebatch): {div}");
                return ExitCode::from(1);
            }
        }
    } else {
        replay_capture(&capture)
    };

    if let Some(exp_path) = expect_path {
        let exp_raw = match std::fs::read_to_string(exp_path) {
            Ok(text) => text,
            Err(err) => {
                eprintln!("failed to read expectations `{}`: {err}", exp_path.display());
                return ExitCode::from(2);
            }
        };
        let expectations: Vec<Expectation> = match serde_json::from_str(&exp_raw) {
            Ok(list) => list,
            Err(err) => {
                eprintln!("invalid expectations JSON `{}`: {err}", exp_path.display());
                return ExitCode::from(2);
            }
        };
        if let Err(div) = verify_expectations(&run, &expectations) {
            eprintln!("FAIL: {div}");
            return ExitCode::from(1);
        }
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
    ExitCode::SUCCESS
}
