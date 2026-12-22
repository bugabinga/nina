//! Live capture to offline CLI replay boundary, separate from the offline-only CI target.

use std::collections::BTreeMap;
use std::process::Command;
use std::time::Duration;

use nina::session::LiveSession;
use nina_core::config::{CliConfigOverrides, resolve_launch_config_from_parts};
use nina_core::replay::{CaptureSaveError, Expectation, Recorder};
use nina_core::state::{SessionLifecycle, UserAction};

#[path = "../../../tests/support/nvim.rs"]
mod test_nvim;

#[test]
fn live_edit_capture_replays_offline_with_rebatch_and_first_divergence() {
    let workspace = tempfile::tempdir().unwrap();
    let dir = workspace.path();
    let init = dir.join("init.lua");
    std::fs::write(
        &init,
        "vim.api.nvim_create_autocmd('UIEnter', { once = true, callback = function()\n\
         require('vim._core.ui2').enable({}) end })\n",
    )
    .unwrap();
    let file = dir.join("edit.txt");
    // Give Nvim an existing LF file even on systems defaulting to CRLF.
    std::fs::write(&file, b"\n").unwrap();
    let cfg = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            nvim: Some(test_nvim::resolve_real_nvim_path().display().to_string()),
            nvim_args: Some(vec![
                "--clean".into(),
                "-u".into(),
                init.display().to_string(),
                file.display().to_string(),
            ]),
            ..Default::default()
        },
        &BTreeMap::new(),
        None,
    )
    .unwrap();
    let recorder = Recorder::new(
        cfg.launch_mode(),
        cfg.columns.value,
        cfg.lines.value,
        "clean+ui2",
        "cli-replay-live-edit",
    );
    let mut session = LiveSession::start(
        cfg,
        test_nvim::isolated_spawn_env(dir, None),
        Some(recorder),
    );
    assert_eq!(
        session.wait_for_eligibility(Duration::from_secs(5)),
        SessionLifecycle::Active
    );
    session.send_user_action(UserAction::KeyInput {
        keys: "inina界Z<Esc>:write<CR>".into(),
    });
    assert!(
        session.wait_until(Duration::from_secs(5), |s| {
            std::fs::read(&file).is_ok_and(|bytes| bytes == "nina界Z\n".as_bytes())
                && s.presented_frame().placements.values().any(|p| {
                    !p.floating && s.presented_frame().cell_text(p.grid, 0, 6) == Some("Z")
                })
        }),
        "saved edit and redraw did not arrive"
    );
    // Disk bytes are an independent Nvim outcome, not output inferred from replay.
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "nina界Z\n");
    let frame = session.presented_frame();
    let grid = frame
        .placements
        .values()
        .find(|p| !p.floating && frame.cell_text(p.grid, 0, 6) == Some("Z"))
        .unwrap()
        .grid;
    let flush = frame.flush_index;
    session.send_user_action(UserAction::RequestClose);
    assert!(session.wait_until(Duration::from_secs(5), |s| {
        s.lifecycle() == &SessionLifecycle::ExitedCleanly
    }));
    let capture_path = dir.join("capture.json");
    session.save_capture(&capture_path).unwrap();
    assert_eq!(
        session.save_capture(&capture_path),
        Err(CaptureSaveError::MissingRecorder)
    );
    let expectation_path = dir.join("expect.json");
    let cell = |col, expected: &str| Expectation::CellEquals {
        flush,
        grid,
        row: 0,
        col,
        expected: expected.into(),
    };
    std::fs::write(
        &expectation_path,
        serde_json::to_vec(&vec![cell(4, "界"), cell(5, ""), cell(6, "Z")]).unwrap(),
    )
    .unwrap();
    let run = |rebatch: bool| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_nina"));
        cmd.env_clear()
            .arg("replay")
            .arg(&capture_path)
            .arg("--expect")
            .arg(&expectation_path);
        if rebatch {
            cmd.arg("--check-rebatch");
        }
        cmd.output().unwrap()
    };
    let good = run(true);
    assert!(
        good.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&good.stdout),
        String::from_utf8_lossy(&good.stderr)
    );
    assert!(String::from_utf8_lossy(&good.stdout).contains("rebatch_checked=true"));
    // Two mismatches prove the CLI reports the first, not merely any mismatch.
    std::fs::write(
        &expectation_path,
        serde_json::to_vec(&vec![cell(6, "Q"), cell(4, "X")]).unwrap(),
    )
    .unwrap();
    let bad = run(false);
    assert!(!bad.status.success());
    let stderr = String::from_utf8(bad.stderr).unwrap();
    assert!(
        stderr.contains(&format!("first divergence at flush {flush}")),
        "{stderr}"
    );
    assert!(
        stderr.contains(&format!("grid {grid}, row 0, col 6")),
        "{stderr}"
    );
    assert!(
        stderr.contains("\"Q\"") && stderr.contains("\"Z\""),
        "{stderr}"
    );
}
