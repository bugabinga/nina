//! Integration tests for `nina --version` and launch configuration precedence.

#![expect(
    clippy::unwrap_used,
    reason = "integration test helpers panic on setup failure"
)]

use std::path::PathBuf;
use std::process::Command;

fn nina_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_nina"))
}

fn fresh_temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nina-cli-test-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn version_reports_installed_version_without_starting_editor_or_creating_config() {
    let dir = fresh_temp_dir("version");
    let xdg = dir.join("xdg");
    let out = Command::new(nina_bin())
        .arg("--version")
        .env_clear()
        .env("XDG_CONFIG_HOME", &xdg)
        .env("PATH", "")
        .output()
        .unwrap();

    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert_eq!(stdout.trim(), format!("nina {}", nina_core::VERSION));
    assert!(
        !xdg.exists(),
        "--version must not create or rewrite config directories"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn four_value_override_cascade_across_successive_launches() {
    let dir = fresh_temp_dir("cascade");
    let cfg_path = dir.join("config.kdl");
    std::fs::write(
        &cfg_path,
        "columns 100\nlines 30\nnvim \"/kdl/nvim\"\nnvim-args \"--clean\" \"-u\" \"NONE\"\n",
    )
    .unwrap();

    // 1. CLI wins over env, KDL, default
    let out1 = Command::new(nina_bin())
        .args([
            "--print-config",
            "--config",
            cfg_path.to_str().unwrap(),
            "--columns",
            "140",
            "--nvim-arg",
            "--cli-only",
        ])
        .env_clear()
        .env("NINA_COLUMNS", "120")
        .env("NINA_NVIM_ARGS", r#"["--env-only"]"#)
        .output()
        .unwrap();
    assert!(out1.status.success());
    let s1 = String::from_utf8(out1.stdout).unwrap();
    assert!(s1.contains("columns = 140 [source: cli]"), "{s1}");
    assert!(
        s1.contains("nvim-args = [\"--cli-only\"] [source: cli]"),
        "{s1}"
    );

    // 2. Remove CLI -> env wins (and replaces KDL list)
    let out2 = Command::new(nina_bin())
        .args(["--print-config", "--config", cfg_path.to_str().unwrap()])
        .env_clear()
        .env("NINA_COLUMNS", "120")
        .env("NINA_NVIM_ARGS", r#"["--env-only"]"#)
        .output()
        .unwrap();
    assert!(out2.status.success());
    let s2 = String::from_utf8(out2.stdout).unwrap();
    assert!(s2.contains("columns = 120 [source: env]"), "{s2}");
    assert!(
        s2.contains("nvim-args = [\"--env-only\"] [source: env]"),
        "{s2}"
    );

    // 3. Remove env -> KDL v2 wins
    let out3 = Command::new(nina_bin())
        .args(["--print-config", "--config", cfg_path.to_str().unwrap()])
        .env_clear()
        .output()
        .unwrap();
    assert!(out3.status.success());
    let s3 = String::from_utf8(out3.stdout).unwrap();
    assert!(
        s3.contains(&format!(
            "columns = 100 [source: config-file:{}]",
            cfg_path.display()
        )),
        "{s3}"
    );
    assert!(
        s3.contains(&format!(
            "nvim-args = [\"--clean\", \"-u\", \"NONE\"] [source: config-file:{}]",
            cfg_path.display()
        )),
        "{s3}"
    );

    // 4. Remove KDL -> built-in default wins
    let out4 = Command::new(nina_bin())
        .arg("--print-config")
        .env_clear()
        .env("XDG_CONFIG_HOME", dir.join("missing-xdg"))
        .output()
        .unwrap();
    assert!(out4.status.success());
    let s4 = String::from_utf8(out4.stdout).unwrap();
    assert!(s4.contains("columns = 80 [source: default]"), "{s4}");
    assert!(s4.contains("nvim-args = [] [source: default]"), "{s4}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn invalid_config_exits_nonzero_with_key_source_and_value() {
    let dir = fresh_temp_dir("invalid");
    let cfg_path = dir.join("bad.kdl");
    std::fs::write(&cfg_path, "columns \"wide\"\n").unwrap();

    let out = Command::new(nina_bin())
        .args(["--print-config", "--config", cfg_path.to_str().unwrap()])
        .env_clear()
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stderr.contains("columns"), "{stderr}");
    assert!(stderr.contains(&cfg_path.display().to_string()), "{stderr}");
    assert!(stderr.contains("wide"), "{stderr}");

    let _ = std::fs::remove_dir_all(&dir);
}
