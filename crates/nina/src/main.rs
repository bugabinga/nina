//! Nina CLI entry point.

mod cli;

use std::collections::BTreeMap;
use std::process::ExitCode;

use nina_core::config::{default_user_config_path, resolve_launch_config};
use nina_core::replay::{
    Capture, Expectation, capture_from_research_redraw_json, replay_capture,
    verify_determinism_and_rebatch_invariance, verify_expectations,
};

use crate::cli::{Command, parse_args, usage_text};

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
            capture_path: _,
        } => {
            let env_map: BTreeMap<String, String> = std::env::vars().collect();
            let default_path = default_user_config_path(&env_map);
            match resolve_launch_config(&overrides, &env_map, default_path.as_deref()) {
                Ok(resolved) => {
                    eprintln!(
                        "session host not yet wired for launch mode: {:?}",
                        resolved.launch_mode()
                    );
                    ExitCode::from(1)
                }
                Err(err) => {
                    eprintln!("{err}");
                    ExitCode::from(2)
                }
            }
        }
    }
}

fn run_replay(
    trace_path: &std::path::Path,
    expect_path: Option<&std::path::Path>,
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

