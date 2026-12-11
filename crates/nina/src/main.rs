//! Nina CLI entry point.

mod cli;

use std::collections::BTreeMap;
use std::process::ExitCode;

use nina_core::config::{default_user_config_path, resolve_launch_config};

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
