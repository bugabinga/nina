//! Integration tests for offline `nina replay` and Frame lab's CLI boundary.

#![expect(
    clippy::unwrap_used,
    reason = "integration test helpers panic on setup failure"
)]

use std::path::PathBuf;
use std::process::Command;

use nina_core::replay::Expectation;

fn nina_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_nina"))
}

fn fresh_temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nina-replay-cli-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn canonical_fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/split-wide-grid.json")
}

#[cfg(unix)]
#[test]
fn a_closed_consumer_pipe_is_not_a_command_failure() {
    let fixture = canonical_fixture();
    for args in [
        vec!["--help"],
        vec!["--print-config"],
        vec!["replay", fixture.to_str().unwrap()],
    ] {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let out = Command::new(nina_bin())
            .env_clear()
            .args(args)
            .stdout(writer)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        assert!(out.stderr.is_empty(), "{out:?}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_failed_result_write_is_an_operation_failure() {
    let out = Command::new(nina_bin())
        .env_clear()
        .arg("--version")
        .stdout(
            std::fs::File::options()
                .write(true)
                .open("/dev/full")
                .unwrap(),
        )
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("nina::output::stdout"));
}

#[cfg(target_os = "linux")]
#[test]
fn frame_lab_reports_no_graphical_window_without_faking_success() {
    let dir = fresh_temp_dir("inspector-window");
    let input = std::fs::read_to_string(canonical_fixture()).unwrap();
    let capture =
        nina_core::replay::capture_from_research_redraw_json(&input, "window-test").unwrap();
    let path = dir.join("capture.json");
    std::fs::write(&path, serde_json::to_string(&capture).unwrap()).unwrap();
    let out = Command::new(nina_bin())
        .env_clear()
        .env("NINA_DEV", "1")
        .arg("--inspect")
        .arg(path)
        .output()
        .unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    let error = String::from_utf8(out.stderr).unwrap();
    assert_eq!(
        error.matches("nina::desktop::open_window").count(),
        1,
        "{error}"
    );
    assert!(error.contains("nina replay"), "{error}");
}

#[test]
fn malformed_replay_is_invalid_input_without_echoing_its_payload() {
    let dir = fresh_temp_dir("invalid-replay");
    let trace = dir.join("bad-capture.json");
    let sentinel = "private-malformed-replay-value";
    std::fs::write(&trace, format!(r#"{{"schema_version":"{sentinel}"}}"#)).unwrap();
    let out = Command::new(nina_bin())
        .env_clear()
        .arg("replay")
        .arg(&trace)
        .output()
        .unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(out.stdout, Vec::<u8>::new());
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(error.contains("nina::replay::parse_trace"), "{error}");
    assert!(error.contains("bad-capture.json"), "{error}");
    assert!(!error.contains(sentinel), "{error}");
}

#[test]
fn frame_lab_requires_dev_mode_but_headless_replay_does_not() {
    let fixture = canonical_fixture();
    let missing = fixture.with_file_name("nonexistent-capture.json");
    for (dev, diagnostic) in [
        (None, "Frame lab requires development mode"),
        (Some("0"), "Frame lab requires development mode"),
        (Some("1"), "I/O error for"),
    ] {
        let mut command = Command::new(nina_bin());
        command.env_clear();
        if let Some(value) = dev {
            command.env("NINA_DEV", value);
        }
        // Missing input distinguishes the dev gate from capture loading without opening a GUI.
        let inspect = command.arg("--inspect").arg(&missing).output().unwrap();
        assert_eq!(inspect.status.code(), Some(2));
        let stderr = String::from_utf8_lossy(&inspect.stderr);
        assert!(stderr.contains(diagnostic), "NINA_DEV={dev:?}: {stderr}");

        let mut command = Command::new(nina_bin());
        command.env_clear();
        if let Some(value) = dev {
            command.env("NINA_DEV", value);
        }
        let replay = command.arg("replay").arg(&fixture).output().unwrap();
        assert!(replay.status.success(), "NINA_DEV={dev:?}: {replay:?}");
        assert!(String::from_utf8_lossy(&replay.stdout).contains("PASS:"));
    }
}

#[test]
fn cli_replay_verifies_canonical_fixture_with_rebatch_and_reports_first_divergence() {
    let dir = fresh_temp_dir("canonical");
    let fixture = canonical_fixture();

    let good_exp = vec![
        Expectation::FlushCount { expected: 8 },
        Expectation::CellEquals {
            flush: 7,
            grid: 4,
            row: 0,
            col: 4,
            expected: "界".into(),
        },
        Expectation::CellEquals {
            flush: 7,
            grid: 4,
            row: 0,
            col: 5,
            expected: String::new(),
        },
        Expectation::CellEquals {
            flush: 7,
            grid: 4,
            row: 0,
            col: 6,
            expected: "Z".into(),
        },
    ];
    let good_exp_path = dir.join("good-expect.json");
    std::fs::write(
        &good_exp_path,
        serde_json::to_string_pretty(&good_exp).unwrap(),
    )
    .unwrap();

    // Run offline with empty PATH/DISPLAY to prove zero Nvim, native window, or GPU dependency.
    let ok_out = Command::new(nina_bin())
        .args([
            "replay",
            fixture.to_str().unwrap(),
            "--expect",
            good_exp_path.to_str().unwrap(),
            "--check-rebatch",
        ])
        .env_clear()
        .output()
        .unwrap();
    assert!(
        ok_out.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&ok_out.stdout),
        String::from_utf8_lossy(&ok_out.stderr)
    );
    let stdout = String::from_utf8(ok_out.stdout).unwrap();
    assert!(stdout.contains("PASS:"), "{stdout}");
    assert!(stdout.contains("flushes=8"), "{stdout}");
    assert!(stdout.contains("rebatch_checked=true"), "{stdout}");

    // Deliberately wrong target expectation must fail and identify the first divergence.
    let bad_exp = vec![Expectation::CellEquals {
        flush: 7,
        grid: 4,
        row: 0,
        col: 6,
        expected: "Q".into(),
    }];
    let bad_exp_path = dir.join("bad-expect.json");
    std::fs::write(
        &bad_exp_path,
        serde_json::to_string_pretty(&bad_exp).unwrap(),
    )
    .unwrap();

    let bad_out = Command::new(nina_bin())
        .args([
            "replay",
            fixture.to_str().unwrap(),
            "--expect",
            bad_exp_path.to_str().unwrap(),
        ])
        .env_clear()
        .output()
        .unwrap();
    assert_eq!(bad_out.status.code(), Some(1));
    assert_eq!(bad_out.stdout, Vec::<u8>::new());
    let stderr = String::from_utf8(bad_out.stderr).unwrap();
    assert!(stderr.contains("first divergence at flush 7"), "{stderr}");
    assert!(stderr.contains("grid 4, row 0, col 6"), "{stderr}");
    assert!(stderr.contains("expected 3 bytes, got 3 bytes"), "{stderr}");
    assert!(stderr.contains("differ at byte 1"), "{stderr}");
    assert!(
        !stderr.contains("\"Q\"") && !stderr.contains("\"Z\""),
        "{stderr}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
