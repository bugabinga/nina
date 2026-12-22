//! Integration tests for `nina --version` and launch configuration precedence.

#![expect(
    clippy::unwrap_used,
    reason = "integration test helpers panic on setup failure"
)]

use std::path::PathBuf;
use std::process::Command;

#[cfg(target_os = "linux")]
#[test]
fn manual_opens_only_the_installed_copy_without_resolving_a_session() {
    use std::os::unix::fs::PermissionsExt as _;
    let prefix = fresh_temp_dir("offline help");
    let bin = prefix.join("bin");
    std::fs::create_dir(&bin).unwrap();
    let exe = bin.join("nina");
    std::fs::hard_link(nina_bin(), &exe)
        .or_else(|_| std::fs::copy(nina_bin(), &exe).map(|_| ()))
        .unwrap();
    let opener = bin.join("xdg-open");
    std::fs::write(
        &opener,
        "#!/bin/sh\n[ \"$#\" = 1 ] && printf %s \"$1\" > \"$RESULT\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&opener, std::fs::Permissions::from_mode(0o755)).unwrap();
    let result = prefix.join("opened");
    let mut launch = Command::new(exe);
    launch
        .env_clear()
        .env("PATH", &bin)
        .env("RESULT", &result)
        .env("NINA_CONFIG", prefix.join("absent.kdl"))
        .args(["--server", "unreachable", "--manual"]);
    let missing = launch.output().unwrap();
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("keep bin and share"));
    assert!(!result.exists());
    let index = prefix.join("share/nina/help/index.html");
    std::fs::create_dir_all(index.parent().unwrap()).unwrap();
    std::fs::write(&index, "installed version").unwrap();
    assert!(launch.output().unwrap().status.success());
    assert_eq!(
        std::fs::read_to_string(result).unwrap(),
        index.to_string_lossy()
    );
    std::fs::remove_dir_all(prefix).unwrap();
}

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
fn typography_replaces_the_whole_workshop_list_at_each_launch_layer() {
    let mut launch = Command::new(nina_bin());
    launch
        .env_clear()
        .args(["--print-config", "--config"])
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/workshop.kdl"
        ));
    let report = |cmd: &mut Command| {
        let output = cmd.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .find(|line| line.starts_with("typography = "))
            .unwrap()
            .to_owned()
    };
    let file = report(&mut launch);
    assert!(file.contains("Nugu Mono") && file.contains("[source: config-file:"));
    let env = report(launch.env("NINA_TYPOGRAPHY", r#"[{"role":"sidebar","size":20}]"#));
    assert!(env.contains("sidebar") && !env.contains("terminal") && env.contains("[source: env]"));
    let cli = report(launch.args(["--typography", "[]"]));
    assert!(!cli.contains("sidebar") && cli.contains("[source: cli]"));
    let equals = report(launch.arg(r#"--typography=[{"role":"pager","size":20}]"#));
    assert!(equals.contains("pager") && equals.contains("[source: cli]"));
    let invalid = launch.arg("--typography=[{}]").output().unwrap();
    assert!(!invalid.status.success());
    let error = String::from_utf8(invalid.stderr).unwrap();
    assert!(
        error.contains("typography") && error.contains("cli") && error.contains("style name"),
        "{error}"
    );
}

#[test]
fn compact_sidebar_reports_the_winning_source() {
    let dir = fresh_temp_dir("compact-sidebar");
    let path = dir.join("config.kdl");
    std::fs::write(&path, "compact-sidebar #true\n").unwrap();
    let mut launch = Command::new(nina_bin());
    launch
        .env_clear()
        .args(["--print-config", "--config"])
        .arg(&path);
    let check = |cmd: &mut Command, expected: &str| {
        let output = cmd.output().unwrap();
        assert!(output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stdout)
                .contains(&format!("compact-sidebar = {expected}"))
        );
    };
    check(&mut launch, "true [source: config-file:");
    check(
        launch.env("NINA_COMPACT_SIDEBAR", "0"),
        "false [source: env]",
    );
    check(
        launch.args(["--compact-sidebar", "true"]),
        "true [source: cli]",
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn contrast_reports_each_winning_source_and_rejects_bad_values() {
    let dir = fresh_temp_dir("contrast");
    let path = dir.join("config.kdl");
    std::fs::write(&path, "high-contrast #true\n").unwrap();
    let mut launch = Command::new(nina_bin());
    launch
        .env_clear()
        .args(["--print-config", "--config"])
        .arg(&path);
    let from_file = launch.output().unwrap();
    assert!(
        String::from_utf8_lossy(&from_file.stdout)
            .contains("high-contrast = true [source: config-file:")
    );
    let from_env = launch.env("NINA_HIGH_CONTRAST", "0").output().unwrap();
    assert!(
        String::from_utf8_lossy(&from_env.stdout).contains("high-contrast = false [source: env]")
    );
    let from_cli = launch.arg("--high-contrast=true").output().unwrap();
    assert!(
        String::from_utf8_lossy(&from_cli.stdout).contains("high-contrast = true [source: cli]")
    );
    let invalid = launch.args(["--high-contrast", "maybe"]).output().unwrap();
    assert!(!invalid.status.success());
    let error = String::from_utf8_lossy(&invalid.stderr);
    for expected in ["high-contrast", "cli", "maybe"] {
        assert!(error.contains(expected), "{error}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn logging_startup_errors_report_the_winning_config_source() {
    let dir = fresh_temp_dir("invalid-logging");
    let path = dir.join("config.kdl");
    std::fs::write(&path, "log \"[invalid\"\n").unwrap();
    let mut launch = Command::new(nina_bin());
    launch.env_clear().args(["--check", "--config"]).arg(&path);

    let invalid_filter = launch.output().unwrap();
    assert_eq!(invalid_filter.status.code(), Some(2));
    assert_eq!(invalid_filter.stdout, Vec::<u8>::new());
    let error = String::from_utf8_lossy(&invalid_filter.stderr);
    for expected in ["`log`", "[invalid", path.to_str().unwrap()] {
        assert!(error.contains(expected), "{error}");
    }

    // Override the file's filter with a valid one; opening a directory as the log file fails.
    let invalid_file = launch
        .env("NINA_LOG", "off")
        .env("NINA_LOG_FILE", &dir)
        .output()
        .unwrap();
    assert_eq!(invalid_file.status.code(), Some(1));
    assert_eq!(invalid_file.stdout, Vec::<u8>::new());
    let error = String::from_utf8_lossy(&invalid_file.stderr);
    for expected in ["`log-file`", "env", dir.to_str().unwrap()] {
        assert!(error.contains(expected), "{error}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn bad_width_names_the_rejected_setting_and_its_correction_only() {
    let dir = fresh_temp_dir("invalid");
    let path = dir.join("config.kdl");
    let mut launch = Command::new(nina_bin());
    launch
        .env_clear()
        .env("UNRELATED_PRIVATE", "env-sentinel")
        .args(["--print-config", "--config"])
        .arg(&path);
    let check = |out: std::process::Output, name: &str, value: &str, remedy: &str| {
        assert_eq!(out.status.code(), Some(2));
        assert_eq!(out.stdout, Vec::<u8>::new());
        let error = String::from_utf8(out.stderr).unwrap();
        for expected in ["nina::config::invalid", name, value, remedy] {
            assert!(error.contains(expected), "{error}");
        }
        assert!(!error.contains("sentinel"), "{error}");
    };
    std::fs::write(&path, "columns 0; server \"file-sentinel\"\n").unwrap();
    check(
        launch.output().unwrap(),
        path.to_str().unwrap(),
        "0",
        "remove the node",
    );
    std::fs::write(&path, "columns 80; server \"file-sentinel\"\n").unwrap();
    check(
        launch.env("NINA_COLUMNS", "wide").output().unwrap(),
        "NINA_COLUMNS",
        "wide",
        "unset it",
    );
    check(
        launch
            .env("NINA_COLUMNS", "80")
            .args(["--columns", "65536"])
            .output()
            .unwrap(),
        "--columns",
        "65536",
        "omit --columns",
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn absent_default_is_normal_but_missing_selected_config_is_invalid() {
    let dir = fresh_temp_dir("absent");
    let explicit = dir.join("missing.kdl");
    let mut launch = Command::new(nina_bin());
    launch
        .env_clear()
        .env("XDG_CONFIG_HOME", &dir)
        .env("APPDATA", &dir)
        .arg("--print-config");
    let default = launch.output().unwrap();
    assert_eq!(default.status.code(), Some(0));
    assert_eq!(default.stderr, Vec::<u8>::new());
    assert!(!dir.join("nina").exists());
    for (selector, output) in [
        (
            "NINA_CONFIG",
            launch.env("NINA_CONFIG", &explicit).output().unwrap(),
        ),
        (
            "--config",
            launch
                .env_remove("NINA_CONFIG")
                .arg("--config")
                .arg(&explicit)
                .output()
                .unwrap(),
        ),
    ] {
        assert_eq!(output.status.code(), Some(2));
        assert_eq!(output.stdout, Vec::<u8>::new());
        let error = String::from_utf8(output.stderr).unwrap();
        for expected in [
            selector,
            explicit.to_str().unwrap(),
            "nina::config::invalid",
            "readable KDL v2 file",
        ] {
            assert!(error.contains(expected), "{error}");
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn malformed_kdl_reports_the_offending_line_not_an_unrelated_setting() {
    let dir = fresh_temp_dir("syntax");
    let path = dir.join("bad.kdl");
    std::fs::write(
        &path,
        "// prior-private-界\r\ncolumns 1.; server \"neighbor-private-界\"\r\nlines 25\r\n",
    )
    .unwrap();
    let out = Command::new(nina_bin())
        .args(["--print-config", "--config"])
        .arg(&path)
        .env_clear()
        .output()
        .unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stderr.contains("columns 1."), "{stderr}");
    assert!(stderr.contains("line 2"), "{stderr}");
    assert!(!stderr.contains("private-界"), "{stderr}");
}

#[test]
fn desktop_files_are_literal_and_never_ignored_by_attach_or_diagnostics() {
    use nina::cli::{Command as Action, parse_args};
    let Action::RunSession { files, check, .. } =
        parse_args(["notes.md", "--", "-draft", "replay", "+quit", "界 = file"]).unwrap()
    else {
        panic!("expected desktop session")
    };
    assert!(!check);
    assert_eq!(
        files,
        ["notes.md", "-draft", "replay", "+quit", "界 = file"]
    );
    assert!(parse_args(["--check", "notes.md"]).is_err());
    assert!(parse_args(["--print-config", "notes.md"]).is_err());
    let output = Command::new(nina_bin())
        .env_clear()
        .env("NINA_SERVER", "unreachable")
        .arg("notes.md")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("cannot open files when attaching"));
}

#[cfg(unix)]
#[test]
fn only_relevant_non_unicode_environment_is_diagnosed() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;
    let non_unicode = OsStr::from_bytes(b"not-UTF8-\xff-sentinel");
    let mut launch = Command::new(nina_bin());
    launch
        .env_clear()
        .env(OsStr::from_bytes(b"UNRELATED\xff"), "opaque-key-sentinel")
        .env("UNRELATED_PRIVATE", non_unicode)
        .arg("--print-config");
    let out = launch.output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stderr, Vec::<u8>::new());
    assert!(!String::from_utf8_lossy(&out.stdout).contains("sentinel"));

    let refused = launch.env("NINA_SERVER", non_unicode).output().unwrap();
    assert_eq!(refused.status.code(), Some(2));
    assert_eq!(refused.stdout, Vec::<u8>::new());
    let error = String::from_utf8(refused.stderr).unwrap();
    assert!(
        error.contains("NINA_SERVER") && error.contains("UTF-8"),
        "{error}"
    );
    assert!(!error.contains("sentinel"), "{error}");
}

#[cfg(unix)]
#[test]
fn startup_refusals_report_once_without_starting_a_fallback() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = fresh_temp_dir("startup");
    let marker = dir.join("unexpected-nvim");
    let fallback = dir.join("nvim");
    std::fs::write(&fallback, "#!/bin/sh\n: > \"$STARTUP_MARKER\"\n").unwrap();
    std::fs::set_permissions(&fallback, std::fs::Permissions::from_mode(0o755)).unwrap();
    for (flag, target, code) in [
        (
            "--nvim",
            dir.join("missing-nvim"),
            "nina::session::missing_executable",
        ),
        (
            "--server",
            dir.join("absent.sock"),
            "nina::session::unreachable_endpoint",
        ),
    ] {
        let output = Command::new(nina_bin())
            .env_clear()
            .env("PATH", &dir)
            .env("STARTUP_MARKER", &marker)
            .args(["--check", flag])
            .arg(&target)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(output.stdout, Vec::<u8>::new());
        let error = String::from_utf8(output.stderr).unwrap();
        assert_eq!(error.matches(code).count(), 1, "{error}");
        assert_eq!(
            error.matches(target.to_str().unwrap()).count(),
            1,
            "{error}"
        );
        assert!(error.contains(flag), "{error}");
        assert!(!marker.exists());
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(debug_assertions)]
#[test]
fn capture_failure_does_not_hide_the_original_refusal() {
    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(nina_bin())
        .env_clear()
        .args(["--check", "--nvim"])
        .arg(dir.path().join("missing-nvim"))
        .arg("--capture")
        .arg(dir.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, Vec::<u8>::new());
    let error = String::from_utf8(output.stderr).unwrap();
    for code in ["nina::session::missing_executable", "nina::capture::write"] {
        assert_eq!(error.matches(code).count(), 1, "{error}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn unusable_display_is_a_failed_desktop_operation_and_starts_no_nvim() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = fresh_temp_dir("no-display");
    let marker = dir.join("spawned");
    let executable = dir.join("nvim");
    std::fs::write(&executable, "#!/bin/sh\n: > \"$STARTUP_MARKER\"\n").unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    let output = Command::new(nina_bin())
        .env_clear()
        .env("XDG_RUNTIME_DIR", &dir)
        .env("WAYLAND_DISPLAY", "absent-display")
        .env("STARTUP_MARKER", &marker)
        .arg("--nvim")
        .arg(executable)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, Vec::<u8>::new());
    let error = String::from_utf8(output.stderr).unwrap();
    assert_eq!(
        error.matches("nina::desktop::open_window").count(),
        1,
        "{error}"
    );
    assert!(!marker.exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn unwritable_stderr_does_not_replace_the_startup_outcome() {
    use std::fs::File;
    let dir = fresh_temp_dir("denied-stderr");
    let missing = dir.join("missing-nvim");
    let status = Command::new(nina_bin()).env_clear()
        .args(["--check", "--log", "nina=debug", "--nvim"]).arg(missing)
        // A valid but read-only descriptor: stdio is present, writes fail.
        .stderr(File::open("/dev/null").unwrap()).status().unwrap();
    assert_eq!(status.code(), Some(1));
    let status = Command::new(nina_bin())
        .env_clear()
        .args(["--print-config", "--columns", "0"])
        .stderr(File::open("/dev/null").unwrap())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(2));
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn invalid_filename_encoding_is_diagnosed_without_starting_an_editor() {
    use std::os::unix::ffi::OsStrExt as _;
    let output = Command::new(nina_bin())
        .env_clear()
        .arg(std::ffi::OsStr::from_bytes(b"bad-\xff"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("UTF-8"));
}
