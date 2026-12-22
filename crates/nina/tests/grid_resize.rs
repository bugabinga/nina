//! Live acceptance: a role with its own cell metrics asks Nvim to resize its grids.
#![cfg(unix)]
#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "live fixture failures should stop the integration test"
)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use nina::msgpack::Value;
use nina::session::LiveSession;
use nina_core::config::{CliConfigOverrides, resolve_launch_config_from_parts};
use nina_core::font::GridFace;
use nina_core::presentation::scene::{CellMetrics, LayoutParams};
use nina_core::replay::{Recorder, verify_determinism_and_rebatch_invariance};
use nina_core::state::{CoreEffect, SessionLifecycle, WindowKind};
use nina_core::typography::{Ink, Role, RoleFont, RoleFonts};

#[path = "../../../tests/support/nvim.rs"]
mod test_nvim;
use test_nvim::{isolated_spawn_env, resolve_real_nvim_path};

const WAIT: Duration = Duration::from_secs(5);
const EDITOR: CellMetrics = CellMetrics {
    cell_width: 10.0,
    line_height: 22.0,
};
const TERMINAL: CellMetrics = CellMetrics {
    cell_width: 7.5,
    line_height: 17.6,
};

struct Server(Child, PathBuf);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

fn lua(session: &LiveSession, code: &str, args: Vec<Value>) -> Value {
    session
        .rpc_call_sync(
            "nvim_exec_lua",
            vec![Value::Str(code.into()), Value::Array(args)],
            WAIT,
        )
        .unwrap()
}

fn terminal_face() -> Arc<RoleFonts> {
    Arc::new(RoleFonts::from([(
        Role::Terminal,
        RoleFont {
            ink: Arc::new(Ink {
                requested_families: vec!["Nugu Mono".into()],
                ..Ink::default()
            }),
            families: vec!["Nugu Mono".into()],
            size_px: 12.0,
            explicit_size: true,
            completion_metrics: None,
            grid_metrics: Some(TERMINAL),
            linespace_px: 0.0,
            face: GridFace::default(),
        },
    )]))
}

/// The split showing the terminal, with Nvim's frame for it.
fn terminal_grid(frame: &nina_core::state::PresentedFrame, win: i64) -> (u64, (u32, u32)) {
    let placement = frame
        .placements
        .values()
        .find(|p| p.win == win)
        .expect("the terminal split is placed");
    (placement.grid, (placement.width, placement.height))
}

#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "grid dimensions fit well inside exact f32 integer range"
)]
fn cells(frame: (u32, u32)) -> (u32, u32) {
    (
        (frame.0 as f32 * EDITOR.cell_width / TERMINAL.cell_width).floor() as u32,
        (frame.1 as f32 * EDITOR.line_height / TERMINAL.line_height).floor() as u32,
    )
}

/// `stty size` of the shell's pty, read from outside Nvim: an observation independent of
/// Nvim's grid report and of what the shell chooses to print.
fn pty_size(pid: i64) -> (u32, u32) {
    let out = Command::new("stty")
        .args(["-F", &format!("/proc/{pid}/fd/0"), "size"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let mut parts = text.split_whitespace();
    let rows = parts.next().unwrap().parse().unwrap();
    let cols = parts.next().unwrap().parse().unwrap();
    (cols, rows)
}

fn wait_for_pty(pid: i64, expected: (u32, u32), what: &str) {
    // Nvim resizes the terminal's pty on its refresh after the grid change
    // (`terminal_check_size` leaves it pending), so poll briefly.
    let deadline = Instant::now() + WAIT;
    loop {
        let size = pty_size(pid);
        if size == expected {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{what}: pty stayed {size:?}, expected {expected:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_terminal_at_its_own_cell_size_is_resized_by_nvim_and_restored() {
    let _ = nina::test_logging::init_test_logging();
    let root = std::env::temp_dir().join(format!("nina-grid-resize-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let init = root.join("init.lua");
    let socket = root.join("server.sock");
    std::fs::write(
        &init,
        r"
vim.api.nvim_create_autocmd('UIEnter', { once=true, callback=function()
  require('vim._core.ui2').enable({})
end })
vim.cmd('file ordinary')
vim.api.nvim_buf_set_lines(0, 0, -1, false, {'source'})
vim.cmd('vsplit')
vim.cmd('terminal /bin/sh')
vim.g.term_job = vim.b.terminal_job_id
vim.g.term_win = vim.api.nvim_get_current_win()
vim.g.term_buf = vim.api.nvim_get_current_buf()
",
    )
    .unwrap();
    let env = isolated_spawn_env(&root, None);
    let mut command = Command::new(resolve_real_nvim_path());
    command
        .args(["--clean", "--headless", "--listen"])
        .arg(&socket)
        .arg("-u")
        .arg(init)
        .args(["-c", "call writefile([], 'server.ready')"])
        .current_dir(&root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .envs(&env.vars);
    for key in &env.remove {
        command.env_remove(key);
    }
    let _server = Server(command.spawn().unwrap(), root);
    let deadline = Instant::now() + WAIT;
    // bind creates the socket path before listen accepts connections.
    let ready = socket.with_extension("ready");
    while !ready.exists() {
        assert!(Instant::now() < deadline, "Nvim did not finish setup");
        std::thread::sleep(Duration::from_millis(10));
    }
    let config = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            server: Some(socket.to_string_lossy().into_owned()),
            // The headless server's own size: the root grid needs no resize here.
            columns: Some("80".into()),
            lines: Some("24".into()),
            ..Default::default()
        },
        &BTreeMap::new(),
        None,
    )
    .unwrap();
    let recorder = Recorder::new(
        config.launch_mode(),
        80,
        24,
        "clean+ui2",
        "terminal grid size",
    );
    let mut session = LiveSession::start(config, env, Some(recorder));
    assert_eq!(session.wait_for_eligibility(WAIT), SessionLifecycle::Active);
    let term_win = lua(&session, "return vim.g.term_win", vec![])
        .as_i64()
        .unwrap();
    let term_job = lua(&session, "return vim.g.term_job", vec![])
        .as_i64()
        .unwrap();
    let shell_pid = lua(
        &session,
        "return vim.fn.jobpid(...)",
        vec![Value::Int(term_job)],
    )
    .as_i64()
    .unwrap();

    // The host reports the editor's measured cells; Nvim's splits stay in them.
    session.set_layout(LayoutParams {
        viewport_width_px: 1460.0,
        viewport_height_px: 704.0,
        metrics: EDITOR,
        ..LayoutParams::default()
    });
    assert!(session.wait_until(WAIT, |s| {
        s.presented_frame()
            .split_buffers
            .get(&term_win)
            .is_some_and(|buffer| buffer.kind == Some(WindowKind::Terminal))
    }));
    let (grid, frame) = terminal_grid(session.presented_frame(), term_win);
    let reported = session.presented_frame().grids.get(&grid).unwrap();
    assert_eq!((reported.width, reported.height), frame);
    assert_eq!(
        pty_size(shell_pid),
        (frame.0, frame.1),
        "the terminal starts at Nvim's frame"
    );

    // The terminal's face measures 7.5 × 17.6 px: its frame fits more cells than the editor's.
    let expected = cells(frame);
    assert!(expected.0 > frame.0 && expected.1 > frame.1);
    session.set_typography((*terminal_face()).clone());
    assert!(
        session.wait_until(WAIT, |s| {
            let cells = s
                .presented_frame()
                .grids
                .get(&grid)
                .map(|g| (g.width, g.height));
            cells == Some(expected) && !s.grid_resize_pending()
        }),
        "Nvim confirms the requested cells: {:?}",
        session
            .presented_frame()
            .grids
            .get(&grid)
            .map(|g| (g.width, g.height))
    );
    // Nvim keeps the split layout; only the terminal's own cells changed.
    assert_eq!(
        terminal_grid(session.presented_frame(), term_win),
        (grid, frame)
    );
    // The shell's pty follows: the process inside sees exactly the painted cells. Nvim
    // applies it when Nina repeats the confirmed size (see `sync_grid_sizes`); its terminal
    // refresh is asynchronous, so poll briefly.
    wait_for_pty(shell_pid, expected, "terminal at its own cells");

    // Dropping the rule hands the size back: Nvim follows the frame again.
    session.set_typography(RoleFonts::new());
    assert!(session.wait_until(WAIT, |s| {
        let cells = s
            .presented_frame()
            .grids
            .get(&grid)
            .map(|g| (g.width, g.height));
        cells == Some(frame) && !s.grid_resize_pending()
    }));
    wait_for_pty(
        shell_pid,
        (frame.0, frame.1),
        "terminal back on the editor's cells",
    );

    let replay =
        verify_determinism_and_rebatch_invariance(&session.snapshot_capture().unwrap()).unwrap();
    let requests: Vec<_> = replay
        .all_effects
        .iter()
        .filter_map(|effect| match effect {
            CoreEffect::ResizeGrid { grid: g, .. } => Some(*g),
            _ => None,
        })
        .collect();
    assert_eq!(
        requests,
        vec![grid, grid, grid],
        "the request, its repeat once Nvim confirmed it, then the hand-back"
    );
}
