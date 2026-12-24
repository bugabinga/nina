//! Live Neovim v0.13 session lifecycle, eligibility, metadata, disconnect, and replay tests.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "integration test helpers panic on setup failure"
)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use nina::msgpack::Value;
use nina::session::LiveSession;
use nina_core::config::{CliConfigOverrides, resolve_launch_config_from_parts};
use nina_core::protocol::RefusalReason;
use nina_core::replay::{
    Expectation, Recorder, verify_determinism_and_rebatch_invariance, verify_expectations,
};
#[cfg(unix)]
use nina_core::state::RetryStatus;
use nina_core::state::{
    AsyncCompletion, CoreEffect, CoreInput, DisconnectCause, PasteClipboardOutcome,
    SessionLifecycle, SessionLifecycleKind, UserAction,
};

fn fresh_temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nina-live-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[path = "../../../tests/support/nvim.rs"]
mod test_nvim;
use test_nvim::{isolated_spawn_env, resolve_real_nvim_path};

fn write_ui2_init(dir: &Path, extra_lua: &str) -> PathBuf {
    let init = dir.join("init-ui2.lua");
    let script = format!(
        "vim.api.nvim_create_autocmd('UIEnter', {{\n\
         \x20 once = true,\n\
         \x20 callback = function()\n\
         \x20   require('vim._core.ui2').enable({{}})\n\
         \x20 end,\n\
         }})\n{extra_lua}\n"
    );
    std::fs::write(&init, script).unwrap();
    init
}

struct ServerGuard {
    child: Child,
}

#[cfg(unix)]
impl ServerGuard {
    fn assert_exit(&mut self, timeout: Duration, code: i32) {
        let deadline = Instant::now() + timeout;
        while self.child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "original server did not exit");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(self.child.wait().unwrap().code(), Some(code));
    }
}

impl Drop for ServerGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start_headless_server(dir: &Path, init_lua: Option<&Path>) -> (ServerGuard, PathBuf) {
    std::fs::create_dir_all(dir).unwrap();
    let sock = dir.join("server.sock");
    let mut cmd = Command::new(resolve_real_nvim_path());
    cmd.arg("--clean")
        .arg("--headless")
        .arg("--listen")
        .arg(&sock);
    if let Some(init) = init_lua {
        cmd.arg("-u").arg(init);
    }
    cmd.args(["-c", "call writefile([], expand('~/server.ready'))"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env("HOME", dir)
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("XDG_DATA_HOME", dir.join("data"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .env_remove("NVIM")
        .env_remove("NVIM_LISTEN_ADDRESS")
        .env_remove("VIMINIT");

    let mut guard = ServerGuard {
        child: cmd.spawn().expect("spawn headless nvim server"),
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    let ready = dir.join("server.ready");
    while Instant::now() < deadline {
        if ready.exists() && sock.exists() {
            std::fs::remove_file(&ready).unwrap();
            return (guard, sock);
        }
        if let Some(status) = guard.child.try_wait().unwrap() {
            panic!("headless nvim exited early with {status}");
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    panic!("timed out waiting for server socket {}", sock.display());
}

#[test]
fn missing_explicit_executable_reports_exact_path_without_path_fallback() {
    let _ = nina::test_logging::init_test_logging();
    let dir = fresh_temp_dir("missing-exe");
    let missing = "/nonexistent/nina-explicit-nvim-binary";
    let cfg = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            nvim: Some(missing.into()),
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
        "missing",
        "launch",
    );
    let mut session = LiveSession::start(cfg, isolated_spawn_env(&dir, None), Some(recorder));
    let state = session.wait_for_eligibility(Duration::from_secs(3));
    match state {
        SessionLifecycle::Refused {
            reason: RefusalReason::MissingExecutable { executable, .. },
        } => assert_eq!(executable, missing),
        other => panic!("expected MissingExecutable refusal, got {other:?}"),
    }

    let run =
        verify_determinism_and_rebatch_invariance(&session.finish_capture().unwrap()).unwrap();
    assert!(
        !run.all_effects
            .iter()
            .any(|e| matches!(e, CoreEffect::AttachUi { .. }))
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn eligibility_distinguishes_unloaded_loaded_inactive_and_unverifiable_ui2() {
    let dir = fresh_temp_dir("ui2-states");

    // 1. Clean Nvim without ui2 -> Ui2Inactive { module_loaded: false }
    let cfg_unloaded = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            nvim_args: Some(vec!["--clean".into()]),
            ..Default::default()
        },
        &BTreeMap::new(),
        None,
    )
    .unwrap();
    let mut s1 = LiveSession::start(cfg_unloaded, isolated_spawn_env(&dir, None), None);
    match s1.wait_for_eligibility(Duration::from_secs(5)) {
        SessionLifecycle::Refused {
            reason: reason @ RefusalReason::Ui2Inactive { module_loaded, .. },
        } => {
            assert!(!module_loaded, "ui2 should not be loaded");
            // The refusal names what was checked: the PATH-resolved executable.
            assert!(reason.to_string().contains("\"nvim\""), "{reason}");
        }
        other => panic!("expected Ui2Inactive(loaded=false), got {other:?}"),
    }
    // The refused session must reject input, and that drop must leave a trace: this is the
    // "sidebar click does nothing" symptom, so assert it rather than trust it.
    let dropped = s1.send_user_action(UserAction::SelectTab { tab: 0 });
    assert!(dropped.is_empty(), "refused session emitted effects");
    drop(s1);

    // 2. ui2 module loaded via require(), but enable() never called -> Ui2Inactive { module_loaded: true }
    let loaded_init = dir.join("loaded-only.lua");
    std::fs::write(&loaded_init, "require('vim._core.ui2')\n").unwrap();
    let cfg_loaded = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            nvim_args: Some(vec![
                "--clean".into(),
                "-u".into(),
                loaded_init.display().to_string(),
            ]),
            ..Default::default()
        },
        &BTreeMap::new(),
        None,
    )
    .unwrap();
    let mut s2 = LiveSession::start(cfg_loaded, isolated_spawn_env(&dir, None), None);
    match s2.wait_for_eligibility(Duration::from_secs(5)) {
        SessionLifecycle::Refused {
            reason: RefusalReason::Ui2Inactive { module_loaded, .. },
        } => assert!(
            module_loaded,
            "loaded-but-inactive must report module_loaded=true"
        ),
        other => panic!("expected Ui2Inactive(loaded=true), got {other:?}"),
    }
    drop(s2);

    // 3. Unexpected ui2 internal structure -> Ui2Unverifiable
    let unv_init = dir.join("unverifiable.lua");
    std::fs::write(
        &unv_init,
        "package.loaded['vim._core.ui2'] = { unexpected = true }\n",
    )
    .unwrap();
    let cfg_unv = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            nvim_args: Some(vec![
                "--clean".into(),
                "-u".into(),
                unv_init.display().to_string(),
            ]),
            ..Default::default()
        },
        &BTreeMap::new(),
        None,
    )
    .unwrap();
    let mut s3 = LiveSession::start(cfg_unv, isolated_spawn_env(&dir, None), None);
    match s3.wait_for_eligibility(Duration::from_secs(5)) {
        SessionLifecycle::Refused {
            reason: reason @ RefusalReason::Ui2Unverifiable { .. },
        } => assert!(reason.to_string().contains("\"nvim\""), "{reason}"),
        other => panic!("expected Ui2Unverifiable, got {other:?}"),
    }
    drop(s3);

    let _ = std::fs::remove_dir_all(&dir);
}

/// Attaches through the address Nvim listens on by default: a named pipe on Windows
/// (e.g. `//./pipe/nvim.<pid>.0`), a Unix socket elsewhere.
#[test]
fn attach_detach_and_reattach_through_nvims_default_server_address() {
    let _ = nina::test_logging::init_test_logging();
    let dir = fresh_temp_dir("default-address");
    let init = write_ui2_init(&dir, "");
    let owned_cfg = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            nvim_args: Some(vec![
                "--clean".into(),
                "-u".into(),
                init.display().to_string(),
            ]),
            ..Default::default()
        },
        &BTreeMap::new(),
        None,
    )
    .unwrap();
    let timeout = Duration::from_secs(5);
    let mut owner = LiveSession::start(owned_cfg, isolated_spawn_env(&dir, None), None);
    assert_eq!(
        owner.wait_for_eligibility(timeout),
        SessionLifecycle::Active
    );
    let Value::Str(address) = owner
        .rpc_call_sync(
            "nvim_get_vvar",
            vec![Value::Str("servername".into())],
            timeout,
        )
        .unwrap()
    else {
        panic!("v:servername is not a string");
    };
    if cfg!(windows) {
        assert!(
            address.replace('\\', "/").starts_with("//./pipe/"),
            "{address}"
        );
    }
    let attach_cfg = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            server: Some(address.clone()),
            ..Default::default()
        },
        &BTreeMap::new(),
        None,
    )
    .unwrap();
    let attach =
        || LiveSession::start(attach_cfg.clone(), isolated_spawn_env(&dir, Some("")), None);
    let channels = |s: &LiveSession| {
        s.rpc_call_sync("nvim_list_chans", vec![], timeout)
            .unwrap()
            .as_array()
            .unwrap()
            .len()
    };
    let before = channels(&owner);

    // Eligibility needs several request/reply round trips while the reader waits.
    let mut viewer = attach();
    assert_eq!(
        viewer.wait_for_eligibility(timeout),
        SessionLifecycle::Active
    );
    viewer.send_user_action(UserAction::KeyInput {
        keys: "iover the pipe<Esc>".into(),
    });
    assert!(viewer.wait_until(timeout, |s| {
        s.rpc_call_sync("nvim_get_current_line", vec![], timeout)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .as_deref()
            == Some("over the pipe")
    }));
    assert_eq!(channels(&owner), before + 1);

    // Detaching closes the client's channel and leaves the server editing.
    viewer.send_user_action(UserAction::RequestClose);
    assert_eq!(viewer.lifecycle(), &SessionLifecycle::Detached);
    drop(viewer);
    assert!(
        owner.wait_until(timeout, |s| channels(s) == before),
        "the detached client's channel stayed open"
    );
    assert_eq!(owner.lifecycle(), &SessionLifecycle::Active);

    let mut again = attach();
    assert_eq!(
        again.wait_for_eligibility(timeout),
        SessionLifecycle::Active
    );
    assert_eq!(
        again
            .rpc_call_sync("nvim_get_current_line", vec![], timeout)
            .unwrap(),
        Value::Str("over the pipe".into())
    );
    again.send_user_action(UserAction::RequestClose);
    drop(again);
    owner
        .rpc_call_sync(
            "nvim_command",
            vec![Value::Str("set nomodified".into())],
            timeout,
        )
        .unwrap();
    owner.send_user_action(UserAction::RequestClose);
    assert!(owner.wait_until(timeout, |s| {
        *s.lifecycle() == SessionLifecycle::ExitedCleanly
    }));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[cfg(unix)]
fn reattach_preserves_text_in_the_previously_inactive_tab() {
    let _ = nina::test_logging::init_test_logging();
    let dir = fresh_temp_dir("tabs");
    let init = write_ui2_init(&dir, "");
    let (server, socket) = start_headless_server(&dir, Some(&init));
    let cfg = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            server: Some(socket.display().to_string()),
            ..Default::default()
        },
        &BTreeMap::new(),
        None,
    )
    .unwrap();
    let timeout = Duration::from_secs(5);
    let attach = || {
        let recorder = Recorder::new(cfg.launch_mode(), 80, 24, "clean+ui2", "reattach tabs");
        let mut session = LiveSession::start(
            cfg.clone(),
            isolated_spawn_env(&dir, Some("")),
            Some(recorder),
        );
        assert_eq!(
            session.wait_for_eligibility(timeout),
            SessionLifecycle::Active
        );
        session
    };
    let cursor_line = |frame: &nina_core::state::PresentedFrame| {
        let grid = frame.cursor?.grid;
        let tile = frame.placements.get(&grid)?;
        let row = frame.grids.get(&tile.grid)?.row_slice(0)?;
        let line: String = row.iter().map(|cell| cell.text.as_str()).collect();
        Some(line.trim_end().to_owned())
    };
    let mut first = attach();
    for (keys, text) in [
        ("iAtlas<Esc>", "Atlas"),
        (":tabnew<CR>iBirch<Esc>", "Birch"),
        ("gt", "Atlas"),
        ("gt", "Birch"),
    ] {
        first.send_user_action(UserAction::KeyInput { keys: keys.into() });
        assert!(
            first.wait_until(timeout, |s| cursor_line(s.presented_frame()).as_deref()
                == Some(text)),
            "before detach: {text}"
        );
    }
    first.send_user_action(UserAction::RequestClose);
    drop(first);
    // Keep the server's 80x24 layout. A resize can mask missing placement
    // and allocation events by forcing Nvim to send them again.
    let mut again = attach();
    assert!(
        again.wait_until(timeout, |s| cursor_line(s.presented_frame()).as_deref()
            == Some("Birch")),
        "active tab after reattach"
    );
    for (keys, text) in [
        ("gt", "Atlas"),
        ("Ax<Esc>", "Atlasx"),
        ("gt", "Birch"),
        ("gt", "Atlasx"),
    ] {
        again.send_user_action(UserAction::KeyInput { keys: keys.into() });
        assert!(
            again.wait_until(timeout, |s| cursor_line(s.presented_frame()).as_deref()
                == Some(text)),
            "after reattach: {text}"
        );
    }
    let capture = again.finish_capture().unwrap();
    verify_determinism_and_rebatch_invariance(&capture).unwrap();
    let replay = nina_core::replay::replay_capture(&capture);
    assert_eq!(cursor_line(&replay.final_frame).as_deref(), Some("Atlasx"));
    drop(server);
    std::fs::remove_dir_all(dir).unwrap();
}

/// A refused attach leaves the server's screen size alone; an eligible one takes Nina's size.
#[test]
fn attach_keeps_a_refused_servers_size_and_resizes_an_eligible_one() {
    let _ = nina::test_logging::init_test_logging();
    let dir = fresh_temp_dir("attach-size");
    // Read independently of Nina, through Nvim's own RPC client (not a UI).
    let server_size = |sock: &Path| {
        let out = Command::new(resolve_real_nvim_path())
            .args(["--clean", "--headless", "-i", "NONE", "--server"])
            .arg(sock)
            .args(["--remote-expr", "&columns .. 'x' .. &lines"])
            .env("HOME", &dir)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned()
            + &String::from_utf8_lossy(&out.stderr);
        text.trim().to_owned()
    };

    let (_plain, plain_sock) = start_headless_server(&dir.join("plain"), None);
    assert_eq!(server_size(&plain_sock), "80x24");
    let check = Command::new(env!("CARGO_BIN_EXE_nina"))
        .env_clear()
        .env("XDG_CONFIG_HOME", dir.join("xdg"))
        .env("PATH", "")
        .args(["--check", "--columns", "132", "--lines", "40", "--server"])
        .arg(&plain_sock)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&check.stderr);
    assert_eq!(check.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("ui2 is inactive"), "{stderr}");
    assert_eq!(
        server_size(&plain_sock),
        "80x24",
        "a refused attach resized the server"
    );

    let ui2_dir = dir.join("ui2");
    std::fs::create_dir_all(&ui2_dir).unwrap();
    let init = write_ui2_init(&ui2_dir, "");
    let (_ui2, ui2_sock) = start_headless_server(&ui2_dir, Some(&init));
    let cfg = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            server: Some(ui2_sock.display().to_string()),
            columns: Some("132".into()),
            lines: Some("40".into()),
            ..Default::default()
        },
        &BTreeMap::new(),
        None,
    )
    .unwrap();
    let timeout = Duration::from_secs(5);
    let recorder = Recorder::new(cfg.launch_mode(), 132, 40, "clean+ui2", "attach size");
    let mut session =
        LiveSession::start(cfg, isolated_spawn_env(&ui2_dir, Some("")), Some(recorder));
    assert_eq!(
        session.wait_for_eligibility(timeout),
        SessionLifecycle::Active
    );
    assert!(
        session.wait_until(timeout, |_| server_size(&ui2_sock) == "132x40"),
        "an eligible attach stayed at {}",
        server_size(&ui2_sock)
    );
    // The capture holds the observed size before the attach, and replays the same sizing.
    let capture = session.finish_capture().unwrap();
    let completions: Vec<_> =
        capture
            .inputs
            .iter()
            .filter_map(|input| match input {
                CoreInput::AsyncCompletion {
                    completion:
                        completion @ (AsyncCompletion::ServerSize { .. }
                        | AsyncCompletion::TransportReady),
                } => Some(completion.clone()),
                _ => None,
            })
            .collect();
    assert_eq!(
        completions,
        [
            AsyncCompletion::ServerSize {
                columns: 80,
                lines: 24
            },
            AsyncCompletion::TransportReady
        ]
    );
    let sizing: Vec<_> = verify_determinism_and_rebatch_invariance(&capture)
        .unwrap()
        .all_effects
        .into_iter()
        .filter_map(|effect| match effect {
            CoreEffect::AttachUi { width, height, .. } => Some(("attach", width, height)),
            CoreEffect::ResizeUi { width, height } => Some(("resize", width, height)),
            _ => None,
        })
        .collect();
    assert_eq!(sizing, [("attach", 80, 24), ("resize", 132, 40)]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn first_attach_returns_before_the_server_answers_and_wakes_a_late_waker() {
    let _ = nina::test_logging::init_test_logging();
    let dir = fresh_temp_dir("attach-pending");
    // The kernel completes the TCP handshake, but nothing answers the API request.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = listener.local_addr().unwrap().to_string();
    let cfg = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            server: Some(endpoint.clone()),
            ..Default::default()
        },
        &BTreeMap::new(),
        None,
    )
    .unwrap();
    let started = Instant::now();
    let mut session = LiveSession::start(cfg, isolated_spawn_env(&dir, Some("")), None);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "the first attach blocked its caller for {:?}",
        started.elapsed()
    );
    assert_eq!(session.lifecycle(), &SessionLifecycle::Starting);

    // A GUI registers its waker only after the session exists.
    let (wake, outcome) = std::sync::mpsc::channel();
    session.set_waker(std::sync::Arc::new(move || {
        let _ = wake.send(());
    }));
    let (peer, _) = listener.accept().unwrap();
    drop(peer);
    outcome
        .recv_timeout(Duration::from_secs(5))
        .expect("the connection outcome must wake the host");
    match session.wait_for_eligibility(Duration::from_secs(1)) {
        SessionLifecycle::Refused {
            reason: RefusalReason::HandshakeFailed { session },
        } => assert_eq!(session, endpoint),
        other => panic!("expected HandshakeFailed after accepting TCP, got {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(target_os = "linux")]
#[test]
fn attached_restart_refused_before_quit_preserves_the_disconnected_frame() {
    let dir = fresh_temp_dir("attached-refused");
    let init = write_ui2_init(&dir, "");
    let (mut server, socket) = start_headless_server(&dir, Some(&init));
    let endpoint = socket.display().to_string();
    let config = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            server: Some(endpoint.clone()),
            ..Default::default()
        },
        &BTreeMap::new(),
        None,
    )
    .unwrap();
    let recorder = Recorder::new(config.launch_mode(), 80, 24, "clean+ui2", "restart refused");
    let mut session =
        LiveSession::start(config, isolated_spawn_env(&dir, Some("")), Some(recorder));
    let timeout = Duration::from_secs(5);
    assert_eq!(
        session.wait_for_eligibility(timeout),
        SessionLifecycle::Active
    );
    session.send_user_action(UserAction::KeyInput {
        keys: "idraft<Esc>:restart<CR>".into(),
    });
    assert!(session.wait_until(timeout, |s| {
        matches!(s.rpc_call_sync("nvim_eval", vec![Value::Str("v:errmsg".into())], timeout),
            Ok(Value::Str(err)) if err.contains("E37"))
    }));
    let file = dir.join("draft.txt");
    session.send_user_action(UserAction::KeyInput {
        keys: format!(":write {}<CR>:qall<CR>", file.display()),
    });
    assert!(session.wait_until(timeout, |s| matches!(
        s.lifecycle(),
        SessionLifecycle::Disconnected { .. }
    )));
    let SessionLifecycle::Disconnected { info } = session.lifecycle() else {
        unreachable!()
    };
    // A clean quit can reset the socket when Nvim exits with unread requests.
    // Verify the process exit independently of how the socket closed.
    let reset = std::io::Error::from_raw_os_error(104).to_string();
    assert!(
        matches!(&info.cause,
            DisconnectCause::ServerStateUnknown { endpoint: lost, detail }
                if lost == &endpoint && (detail == "EOF" || detail == &reset)
        ),
        "unexpected disconnect: {:?}",
        info.cause
    );
    server.assert_exit(timeout, 0);
    assert_eq!(session.restart_count(), 0);
    assert_eq!(std::fs::read(file).unwrap(), b"draft\n");
    assert!(!session.presented_frame().editable);
    assert_eq!(session.presented_frame().tabline.buffers.len(), 1);
    let run =
        verify_determinism_and_rebatch_invariance(&session.finish_capture().unwrap()).unwrap();
    assert_eq!(run.final_frame.tabline.buffers.len(), 1);
    assert!(!run.final_frame.editable);
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn attached_restart_restores_channel_properties_and_remains_detachable() {
    let _ = nina::test_logging::init_test_logging();
    let dir = fresh_temp_dir("attached-restart");
    let init = write_ui2_init(
        &dir,
        "
        vim.defer_fn(function() vim.cmd('qa!') end, 10000)
        if vim.v.startreason == 'restart!' then
            vim.api.nvim_create_autocmd('UILeave', { once = true, callback = function()
                vim.schedule(function() vim.cmd('qa!') end)
            end })
        end",
    );
    let (mut original, socket) = start_headless_server(&dir, Some(&init));
    let config = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            server: Some(socket.display().to_string()),
            ..Default::default()
        },
        &BTreeMap::new(),
        None,
    )
    .unwrap();
    let mut session = LiveSession::start(config, isolated_spawn_env(&dir, Some("")), None);
    let timeout = Duration::from_secs(5);
    assert_eq!(
        session.wait_for_eligibility(timeout),
        SessionLifecycle::Active
    );
    session.send_user_action(UserAction::KeyInput {
        keys: ":restart!<CR>".into(),
    });
    assert!(
        session.wait_until(timeout, |s| s.restart_count() == 1),
        "{:?}",
        session.lifecycle()
    );
    assert_eq!(
        session.wait_for_eligibility(timeout),
        SessionLifecycle::Active
    );
    let lua = "local api = vim.api
               local c = api.nvim_get_chan_info(api.nvim_list_uis()[1].chan)
               return {vim.v.startreason,c.addr,c.detach}";
    let info = session
        .rpc_call_sync(
            "nvim_exec_lua",
            vec![Value::Str(lua.into()), Value::Array(vec![])],
            timeout,
        )
        .unwrap();
    assert_eq!(
        info,
        Value::Array(vec![
            Value::Str("restart!".into()),
            Value::Str(socket.display().to_string()),
            Value::Bool(true)
        ])
    );
    original.assert_exit(timeout, 0);
    assert_eq!(
        session.send_user_action(UserAction::RequestClose),
        [CoreEffect::DetachUi]
    );
    drop(session);
    let deadline = Instant::now() + timeout;
    while socket.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!socket.exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn connect_from_owned_does_not_transfer_ownership_or_retry_the_original_child() {
    let _ = nina::test_logging::init_test_logging();
    let dir = fresh_temp_dir("owned-connect");
    let init = write_ui2_init(&dir, "");
    let (mut second, target) = start_headless_server(&dir.join("target"), Some(&init));
    let config = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            nvim_args: Some(vec![
                "--clean".into(),
                "-u".into(),
                init.display().to_string(),
            ]),
            ..Default::default()
        },
        &BTreeMap::new(),
        None,
    )
    .unwrap();
    let mut session = LiveSession::start(config, isolated_spawn_env(&dir, None), None);
    let timeout = Duration::from_secs(5);
    assert_eq!(
        session.wait_for_eligibility(timeout),
        SessionLifecycle::Active
    );
    session.send_user_action(UserAction::KeyInput {
        keys: format!(":connect {}<CR>", target.display()),
    });
    assert!(
        session.wait_until(timeout, |s| s.restart_count() == 1),
        "{:?}",
        session.lifecycle()
    );
    assert_eq!(
        session.wait_for_eligibility(timeout),
        SessionLifecycle::Active
    );
    second.child.kill().unwrap();
    assert!(session.wait_until(timeout, |s| matches!(
        s.lifecycle(),
        SessionLifecycle::Disconnected { .. }
    )));
    let SessionLifecycle::Disconnected { info } = session.lifecycle() else {
        unreachable!()
    };
    assert_eq!(
        info.retry,
        nina_core::state::RetryOffer::RetryServer {
            endpoint: target.display().to_string()
        }
    );
    drop((session, second));
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn connect_changes_the_attached_server_and_leaves_both_dirty_buffers_alive() {
    let _ = nina::test_logging::init_test_logging();
    let dir = fresh_temp_dir("connect");
    let init = write_ui2_init(
        &dir,
        "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'dirty'})",
    );
    let (mut first, source) = start_headless_server(&dir.join("source"), Some(&init));
    let (mut second, target) = start_headless_server(&dir.join("target"), Some(&init));
    let config = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            server: Some(source.display().to_string()),
            ..Default::default()
        },
        &BTreeMap::new(),
        None,
    )
    .unwrap();
    let recorder = Recorder::new(
        config.launch_mode(),
        config.columns.value,
        config.lines.value,
        "connect",
        "handoff",
    );
    let mut session = LiveSession::start(
        config.clone(),
        isolated_spawn_env(&dir, Some("")),
        Some(recorder),
    );
    let timeout = Duration::from_secs(5);
    assert_eq!(
        session.wait_for_eligibility(timeout),
        SessionLifecycle::Active
    );
    session.send_user_action(UserAction::KeyInput {
        keys: format!(":connect {}<CR>", target.display()),
    });
    assert!(
        session.wait_until(timeout, |s| s.restart_count() == 1),
        "{:?}",
        session.lifecycle()
    );
    assert_eq!(
        session.wait_for_eligibility(timeout),
        SessionLifecycle::Active
    );
    let inspect = |session: &LiveSession| {
        let lua = "local api = vim.api
                   local chan = api.nvim_list_uis()[1].chan
                   return {vim.fn.getpid(), vim.bo.modified, api.nvim_get_chan_info(chan).addr}";
        session
            .rpc_call_sync(
                "nvim_exec_lua",
                vec![Value::Str(lua.into()), Value::Array(vec![])],
                timeout,
            )
            .unwrap()
    };
    let info = inspect(&session);
    assert_eq!(
        info,
        Value::Array(vec![
            Value::Uint(u64::from(second.child.id())),
            Value::Bool(true),
            Value::Str(target.display().to_string())
        ])
    );
    assert_eq!(
        session.send_user_action(UserAction::RequestClose),
        [CoreEffect::DetachUi]
    );
    verify_determinism_and_rebatch_invariance(&session.finish_capture().unwrap()).unwrap();
    assert!(first.child.try_wait().unwrap().is_none());
    assert!(second.child.try_wait().unwrap().is_none());
    let mut original = LiveSession::start(config, isolated_spawn_env(&dir, Some("")), None);
    assert_eq!(
        original.wait_for_eligibility(timeout),
        SessionLifecycle::Active
    );
    assert_eq!(
        inspect(&original),
        Value::Array(vec![
            Value::Uint(u64::from(first.child.id())),
            Value::Bool(true),
            Value::Str(source.display().to_string())
        ])
    );
    drop(original);
    drop((first, second));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn attach_works_without_local_nvim_reports_unreachable_and_preserves_unsaved_edits_across_detach() {
    let _ = nina::test_logging::init_test_logging();
    let dir = fresh_temp_dir("attach");

    // 1. Unreachable endpoint reports exact endpoint without starting local Nvim.
    let missing_sock = dir.join("does-not-exist.sock");
    let cfg_missing = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            server: Some(missing_sock.display().to_string()),
            ..Default::default()
        },
        &BTreeMap::new(),
        None,
    )
    .unwrap();
    let mut bad = LiveSession::start(cfg_missing, isolated_spawn_env(&dir, Some("")), None);
    match bad.wait_for_eligibility(Duration::from_secs(3)) {
        SessionLifecycle::Refused {
            reason: RefusalReason::UnreachableEndpoint { endpoint, .. },
        } => assert_eq!(endpoint, missing_sock.display().to_string()),
        other => panic!("expected UnreachableEndpoint, got {other:?}"),
    }
    drop(bad);

    // 2. Server WITHOUT ui2 -> refused and left untouched (server stays alive).
    let (_guard_plain, plain_sock) = start_headless_server(&dir.join("plain"), None);
    let cfg_plain = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            server: Some(plain_sock.display().to_string()),
            ..Default::default()
        },
        &BTreeMap::new(),
        None,
    )
    .unwrap();
    let mut refused_attach =
        LiveSession::start(cfg_plain, isolated_spawn_env(&dir, Some("")), None);
    match refused_attach.wait_for_eligibility(Duration::from_secs(5)) {
        SessionLifecycle::Refused {
            reason: reason @ RefusalReason::Ui2Inactive { .. },
        } => {
            let endpoint = plain_sock.display().to_string();
            assert!(reason.to_string().contains(&endpoint), "{reason}");
        }
        other => panic!("expected Ui2Inactive refusal on plain server, got {other:?}"),
    }
    drop(refused_attach);
    assert!(
        plain_sock.exists(),
        "refusing attach must leave server alive"
    );

    // 3. Server WITH ui2 -> attach succeeds with empty PATH, edits survive detach + reattach!
    let ui2_dir = dir.join("ui2-server");
    std::fs::create_dir_all(&ui2_dir).unwrap();
    let init = write_ui2_init(&ui2_dir, "vim.g.nina_seen_at_init = not not vim.g.nina");
    let (mut server_guard, sock) = start_headless_server(&ui2_dir, Some(&init));

    let cfg_attach = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            server: Some(sock.display().to_string()),
            ..Default::default()
        },
        &BTreeMap::new(),
        None,
    )
    .unwrap();

    let mut s1 = LiveSession::start(
        cfg_attach.clone(),
        isolated_spawn_env(&ui2_dir, Some("")),
        None,
    );
    assert_eq!(
        s1.wait_for_eligibility(Duration::from_secs(5)),
        SessionLifecycle::Active
    );

    let timeout = Duration::from_secs(2);
    assert_eq!(
        s1.rpc_call_sync(
            "nvim_get_var",
            vec![Value::Str("nina_seen_at_init".into())],
            timeout
        )
        .unwrap(),
        Value::Bool(false)
    );
    let read_settings = || vec![Value::Str("get(g:, 'nina', v:null)".into())];
    assert_eq!(
        s1.rpc_call_sync("nvim_eval", read_settings(), timeout)
            .unwrap(),
        Value::Nil
    );
    let server_settings = Value::Map(vec![(
        Value::Str("high-contrast".into()),
        Value::Bool(true),
    )]);
    s1.rpc_call_sync(
        "nvim_set_var",
        vec![Value::Str("nina".into()), server_settings.clone()],
        timeout,
    )
    .unwrap();

    // Make an unsaved edit.
    s1.send_user_action(UserAction::KeyInput {
        keys: "iunsaved server text<Esc>".into(),
    });
    assert!(s1.wait_until(Duration::from_secs(5), |s| {
        s.rpc_call_sync(
            "nvim_get_option_value",
            vec![
                Value::Str("modified".into()),
                Value::Map(vec![(Value::Str("buf".into()), Value::Int(0))]),
            ],
            Duration::from_secs(2),
        )
        .ok()
        .and_then(|v| v.as_bool())
            == Some(true)
    }));

    let old_channel = s1
        .rpc_call_sync("nvim_get_api_info", vec![], Duration::from_secs(2))
        .unwrap()
        .as_array()
        .unwrap()[0]
        .clone();
    let mut sibling = LiveSession::start(
        cfg_attach.clone(),
        isolated_spawn_env(&ui2_dir, Some("")),
        None,
    );
    assert_eq!(
        sibling.wait_for_eligibility(timeout),
        SessionLifecycle::Active
    );

    // Close one of two attached views without disrupting the other or losing edits.
    s1.send_user_action(UserAction::RequestClose);
    assert_eq!(*s1.lifecycle(), SessionLifecycle::Detached);
    drop(s1);
    assert_eq!(
        sibling
            .rpc_call_sync("nvim_eval", read_settings(), timeout)
            .unwrap(),
        server_settings
    );
    drop(sibling);

    // Reattach -> unsaved edits still intact!
    let mut s2 = LiveSession::start(cfg_attach, isolated_spawn_env(&ui2_dir, Some("")), None);
    assert_eq!(
        s2.wait_for_eligibility(Duration::from_secs(5)),
        SessionLifecycle::Active
    );
    assert!(
        s2.wait_until(Duration::from_secs(2), |s| {
            matches!(
                s.rpc_call_sync(
                    "nvim_get_chan_info",
                    vec![old_channel.clone()],
                    Duration::from_secs(1),
                ),
                Ok(Value::Map(fields)) if fields.is_empty()
            )
        }),
        "detaching left Nina's old RPC channel open"
    );
    assert!(s2.wait_until(timeout, |s| {
        s.presented_frame().ui2_windows.command.is_some()
    }));
    assert_eq!(
        s2.rpc_call_sync(
            "nvim_exec_lua",
            vec![
                Value::Str(
                    "local channel = ...; return vim.fn.exists('#nina.ui2.' .. channel) == 0
                     and package.loaded['nina.sidebar.' .. channel] == nil"
                        .into()
                ),
                Value::Array(vec![old_channel]),
            ],
            timeout
        )
        .unwrap(),
        Value::Bool(true),
        "detaching left Nina's ui2 observer on the server"
    );
    let lines = s2
        .rpc_call_sync(
            "nvim_buf_get_lines",
            vec![
                Value::Int(0),
                Value::Int(0),
                Value::Int(-1),
                Value::Bool(true),
            ],
            Duration::from_secs(2),
        )
        .unwrap();
    let first_line = lines.as_array().unwrap()[0].as_str().unwrap();
    assert_eq!(first_line, "unsaved server text");
    assert_eq!(
        s2.rpc_call_sync("nvim_eval", read_settings(), timeout)
            .unwrap(),
        server_settings,
        "attaching and detaching must preserve the server's own variable"
    );
    assert!(!s2.presented_frame().high_contrast);

    #[cfg(unix)]
    let previous_win = s2
        .rpc_call_sync("nvim_get_current_win", vec![], timeout)
        .unwrap();
    s2.send_user_action(UserAction::KeyInput {
        keys: "A!<Esc>".into(),
    });
    assert!(s2.wait_until(timeout, |s| {
        s.rpc_call_sync("nvim_get_current_line", vec![], timeout)
            .is_ok_and(|line| line == Value::Str("unsaved server text!".into()))
    }));
    // Even successful notification writes are not correlated acknowledgments.
    let _ = server_guard.child.kill();
    assert!(s2.wait_until(Duration::from_secs(5), |s| {
        matches!(s.lifecycle(), SessionLifecycle::Disconnected { .. })
    }));
    let SessionLifecycle::Disconnected { info } = s2.lifecycle() else {
        panic!("expected Disconnected, got {:?}", s2.lifecycle());
    };
    assert!(
        matches!(&info.cause, DisconnectCause::ServerStateUnknown { endpoint, .. }
        if endpoint == &sock.display().to_string())
    );
    let evidence = info.dispatch.unwrap();
    assert_eq!(evidence.outcome, None);
    assert!(evidence.earlier_action_unconfirmed);
    #[cfg(unix)]
    {
        server_guard.child.wait().unwrap();
        let _ = std::fs::remove_file(&sock);
        s2.send_user_action(UserAction::RequestRetry);
        let SessionLifecycle::Disconnected { info } = s2.wait_for_eligibility(timeout) else {
            panic!("missing server was not refused");
        };
        assert_eq!(info.dispatch, Some(evidence));
        assert!(matches!(info.retry_status, RetryStatus::Failed { .. }));
        let init = write_ui2_init(
            &ui2_dir,
            "vim.cmd.vnew(); vim.api.nvim_set_current_line('neighbor'); vim.cmd.wincmd('p')",
        );
        let (mut replacement, _) = start_headless_server(&ui2_dir, Some(&init));
        s2.send_user_action(UserAction::RequestRetry);
        assert_eq!(s2.lifecycle(), &SessionLifecycle::Starting);
        assert_eq!(
            s2.send_user_action(UserAction::KeyInput {
                keys: "iSTALE<Esc>".into(),
            }),
            Vec::new()
        );
        assert_eq!(s2.wait_for_eligibility(timeout), SessionLifecycle::Active);
        assert_eq!(
            s2.rpc_call_sync("nvim_get_current_line", vec![], timeout)
                .unwrap(),
            Value::Str(String::new())
        );
        assert_eq!(
            s2.rpc_call_sync("nvim_get_current_win", vec![], timeout)
                .unwrap(),
            previous_win
        );
        s2.send_user_action(UserAction::KeyInput {
            keys: "iZ<Esc>".into(),
        });
        let read_split_lines = "local other = vim.fn.winbufnr(vim.fn.winnr('#')); \
            return { vim.api.nvim_get_current_line(), vim.fn.getbufline(other, 1)[1] }";
        let expected = Value::Array(vec![Value::Str("Z".into()), Value::Str("neighbor".into())]);
        assert!(s2.wait_until(timeout, |s| {
            s.rpc_call_sync(
                "nvim_exec_lua",
                vec![Value::Str(read_split_lines.into()), Value::Array(vec![])],
                timeout,
            )
            .is_ok_and(|lines| lines == expected)
        }));
        replacement.child.kill().unwrap();
        replacement.child.wait().unwrap();
        assert!(s2.wait_until(timeout, |s| matches!(
            s.lifecycle(),
            SessionLifecycle::Disconnected { .. }
        )));

        // A replacement may accept the connection but stall before answering API info.
        // The retry action must return control to the window without that answer.
        let _ = std::fs::remove_file(&sock);
        let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        let (wake, ready) = std::sync::mpsc::channel();
        s2.set_waker(std::sync::Arc::new(move || {
            let _ = wake.send(());
        }));
        s2.send_user_action(UserAction::RequestRetry);
        assert_eq!(s2.lifecycle(), &SessionLifecycle::Starting);
        let (mut peer, _) = listener.accept().unwrap();
        peer.set_read_timeout(Some(timeout)).unwrap();
        let mut bytes = [0; 128];
        // A bare read may be interrupted by a signal; that is not the peer's answer.
        let received = loop {
            match std::io::Read::read(&mut peer, &mut bytes) {
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                result => break result.unwrap(),
            }
        };
        assert!(received > 0);
        s2.poll();
        assert_eq!(s2.lifecycle(), &SessionLifecycle::Starting);
        drop(peer);
        ready.recv_timeout(timeout).unwrap();
        // A failed retry still explains the lost server and offers another retry.
        let SessionLifecycle::Disconnected { info } = s2.wait_for_eligibility(timeout) else {
            panic!("expected a failed retry, got {:?}", s2.lifecycle());
        };
        assert!(matches!(
            info.cause,
            DisconnectCause::ServerStateUnknown { .. }
        ));
        assert!(matches!(&info.retry_status,
            RetryStatus::Failed { detail } if detail.contains(&sock.display().to_string())));
        drop(listener);
        let _ = std::fs::remove_file(&sock);
        let (mut last, _) = start_headless_server(&ui2_dir, Some(&init));
        s2.send_user_action(UserAction::RequestRetry);
        assert_eq!(s2.wait_for_eligibility(timeout), SessionLifecycle::Active);
        last.child.kill().unwrap();
        last.child.wait().unwrap();
    }
    drop(s2);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn owned_init_settings_are_sampled_once_respect_explicit_config_and_replay() {
    let _ = nina::test_logging::init_test_logging();
    let dir = fresh_temp_dir("init-settings");
    let timeout = Duration::from_secs(5);
    let config_file = dir.join("config.kdl");
    for (explicit, assignment, expected_palette) in [
        (None, "true", true),
        (Some(false), "true", false),
        (Some(true), "false", true),
        (None, "'true'", false),
    ] {
        let init = write_ui2_init(
            &dir,
            &format!(
                "if vim.g.nina then
                   local settings = vim.g.nina
                   vim.g.nina_seed = settings['high-contrast']
                   settings['high-contrast'] = {assignment}
                   settings.server = 'missing.sock'
                   vim.g.nina = settings
                 end"
            ),
        );
        let kdl = explicit.map(|enabled| format!("high-contrast #{enabled}\n"));
        let cfg = resolve_launch_config_from_parts(
            &CliConfigOverrides {
                nvim: Some(resolve_real_nvim_path().display().to_string()),
                nvim_args: Some(vec![
                    "--clean".into(),
                    "-u".into(),
                    init.display().to_string(),
                ]),
                ..Default::default()
            },
            &BTreeMap::new(),
            kdl.as_deref().map(|doc| (config_file.as_path(), doc)),
        )
        .unwrap();
        let recorder = Recorder::new(
            cfg.launch_mode(),
            cfg.columns.value,
            cfg.lines.value,
            "clean+ui2",
            "live_session::owned_init_settings_are_sampled_once_respect_explicit_config_and_replay",
        );
        let mut session = LiveSession::start(cfg, isolated_spawn_env(&dir, None), Some(recorder));
        assert_eq!(
            session.wait_for_eligibility(timeout),
            SessionLifecycle::Active
        );
        assert_eq!(
            session
                .rpc_call_sync(
                    "nvim_get_var",
                    vec![Value::Str("nina_seed".into())],
                    timeout
                )
                .unwrap(),
            Value::Bool(explicit.unwrap_or(false)),
            "init must see the launch value before assigning its own"
        );
        if expected_palette {
            assert!(session.wait_until(timeout, |s| s.presented_frame().high_contrast));
        }

        // The init read was sent before this RPC. A late write and forced flush must
        // neither undo a valid init override nor enable a rejected one.
        let flush = session.presented_frame().flush_index;
        let late_palette = !expected_palette;
        session
            .rpc_call_sync(
                "nvim_exec_lua",
                vec![
                    Value::Str(
                        "vim.g.nina = { ['high-contrast'] = ... }; vim.cmd('redraw!')".into(),
                    ),
                    Value::Array(vec![Value::Bool(late_palette)]),
                ],
                timeout,
            )
            .unwrap();
        assert!(session.wait_until(timeout, |s| s.presented_frame().flush_index > flush));
        assert_eq!(session.presented_frame().high_contrast, expected_palette);
        assert!(session.config().server.value.is_none());
        assert_eq!(
            session.config().high_contrast.value,
            explicit.unwrap_or(false)
        );
        let run =
            verify_determinism_and_rebatch_invariance(&session.finish_capture().unwrap()).unwrap();
        assert_eq!(
            run.published_frames.last().unwrap().high_contrast,
            expected_palette
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn owned_startup_prompt_is_visible_and_answerable_while_eligibility_is_pending() {
    let _ = nina::test_logging::init_test_logging();
    let dir = fresh_temp_dir("startup-prompt");
    // Prompt during startup (init.lua before VimEnter) before enabling ui2; startup completes only once answered.
    let init = dir.join("prompt-init.lua");
    std::fs::write(
        &init,
        "
local ans = vim.fn.input('NINA_STARTUP_PROMPT: ')
vim.g.nina_prompt_answer = ans
require('vim._core.ui2').enable({})
",
    )
    .unwrap();

    let cfg = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            nvim_args: Some(vec![
                "--clean".into(),
                "-u".into(),
                init.display().to_string(),
            ]),
            ..Default::default()
        },
        &BTreeMap::new(),
        None,
    )
    .unwrap();

    let mut session = LiveSession::start(cfg, isolated_spawn_env(&dir, None), None);

    // Wait for the prompt text to render on screen while still StartupPrompting (eligibility pending!).
    let saw_prompt = session.wait_until(Duration::from_secs(5), |s| {
        let frame = s.presented_frame();
        frame.grids.values().any(|g| {
            g.rows_iter().any(|row| {
                let line: String = row.iter().map(|c| c.text.as_str()).collect();
                line.contains("NINA_STARTUP_PROMPT:")
            })
        })
    });
    assert!(
        saw_prompt,
        "startup prompt must be visible while eligibility is pending"
    );
    assert_eq!(*session.lifecycle(), SessionLifecycle::StartupPrompting);

    // Answer the prompt -> startup finishes, ui2 enables, eligibility transitions to Active!
    session.send_user_action(UserAction::KeyInput {
        keys: "ok<CR>".into(),
    });
    assert_eq!(
        session.wait_for_eligibility(Duration::from_secs(5)),
        SessionLifecycle::Active
    );

    let answer = session
        .rpc_call_sync(
            "nvim_get_var",
            vec![Value::Str("nina_prompt_answer".into())],
            Duration::from_secs(2),
        )
        .unwrap();
    assert_eq!(answer.as_str(), Some("ok"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn refused_sidebar_buffer_switch_displays_error_and_preserves_edit() {
    let dir = fresh_temp_dir("buffer-refusal");
    let init = write_ui2_init(&dir, "");
    let cfg = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            nvim_args: Some(vec![
                "--clean".into(),
                "-u".into(),
                init.display().to_string(),
            ]),
            ..Default::default()
        },
        &BTreeMap::new(),
        None,
    )
    .unwrap();
    let mut session = LiveSession::start(cfg, isolated_spawn_env(&dir, None), None);
    assert_eq!(
        session.wait_for_eligibility(Duration::from_secs(5)),
        SessionLifecycle::Active
    );
    let lua = |code: &str| vec![Value::Str(code.into()), Value::Array(vec![])];
    let timeout = Duration::from_secs(5);
    let target = session
        .rpc_call_sync(
            "nvim_exec_lua",
            lua("vim.o.hidden = false
             vim.api.nvim_buf_set_name(0, 'draft.txt')
             vim.api.nvim_buf_set_lines(0, 0, -1, false, {'unsaved'})
             return vim.api.nvim_create_buf(true, false)"),
            timeout,
        )
        .unwrap()
        .as_i64()
        .unwrap();
    let visible = |s: &LiveSession, text: &str| {
        s.presented_frame().grids.values().any(|g| {
            g.rows_iter().any(|row| {
                row.iter()
                    .map(|c| c.text.as_str())
                    .collect::<String>()
                    .contains(text)
            })
        })
    };
    assert!(session.wait_until(timeout, |s| visible(s, "unsaved")));
    let original = session.presented_frame().tabline.current_buffer;
    session.send_user_action(UserAction::SelectBuffer { buffer: target });
    assert!(session.wait_until(timeout, |s| visible(s, "E37")));
    assert_eq!(session.presented_frame().tabline.current_buffer, original);
    assert!(visible(&session, "unsaved"));
    session
        .rpc_call_sync("nvim_exec_lua", lua("vim.bo.modified = false"), timeout)
        .unwrap();
    session.send_user_action(UserAction::SelectBuffer { buffer: target });
    assert!(
        session.wait_until(timeout, |s| s.presented_frame().tabline.current_buffer
            == target)
    );
    drop(session);
    let _ = std::fs::remove_dir_all(&dir);
}
#[test]
fn distinct_split_buffers_keep_names_through_focus_search_and_inactive_replacement() {
    use nina_core::accessibility::{Id, tree};
    use nina_core::presentation::scene::{
        CellMetrics, PresentationMemory, PresentationScene, SceneParams,
    };

    let _ = nina::test_logging::init_test_logging();
    let dir = fresh_temp_dir("split-names");
    for (name, text) in [
        ("a.txt", "alpha\n"),
        ("b.txt", "beta\n"),
        ("c.txt", "charlie\n"),
    ] {
        std::fs::write(dir.join(name), text).unwrap();
    }
    let init = write_ui2_init(
        &dir,
        &format!(
            "vim.cmd.cd({:?})\nvim.o.splitright = false\nvim.cmd.badd('c.txt')",
            dir.display().to_string()
        ),
    );
    let cfg = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            nvim_args: Some(vec![
                "--clean".into(),
                "-u".into(),
                init.display().to_string(),
                dir.join("a.txt").display().to_string(),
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
        "distinct split names",
    );
    let mut session = LiveSession::start(cfg, isolated_spawn_env(&dir, None), Some(recorder));
    let timeout = Duration::from_secs(5);
    assert_eq!(
        session.wait_for_eligibility(timeout),
        SessionLifecycle::Active
    );
    let send = |session: &mut LiveSession, keys: &str| {
        session.send_user_action(UserAction::KeyInput { keys: keys.into() });
    };
    send(&mut session, ":vsplit b.txt<CR>");
    assert!(session.wait_until(timeout, |s| s.presented_frame().split_buffers.len() == 2));
    let frame = session.presented_frame();
    let right = frame
        .placements
        .values()
        .filter(|p| !p.floating)
        .max_by_key(|p| p.screen_col)
        .unwrap()
        .win;
    let left = frame
        .placements
        .values()
        .find(|p| !p.floating && p.win != right)
        .unwrap()
        .win;
    let assert_tree = |root: &nina_core::accessibility::Node, expected_left: (&str, &str)| {
        for (win, (name, first_row)) in [(left, expected_left), (right, ("a.txt", "alpha"))] {
            let node = root
                .children
                .iter()
                .find(|n| n.id == Id::Window(win))
                .unwrap();
            assert_eq!(node.name, name);
            assert_eq!(node.value.lines().next().unwrap().trim_end(), first_row);
        }
    };
    let assert_live = |session: &LiveSession, expected_left| {
        let frame = session.presented_frame();
        let scene = PresentationScene::build(
            frame,
            &mut PresentationMemory::new(),
            SceneParams::baseline(1200.0, 700.0, CellMetrics::default()),
        );
        assert_tree(&tree(frame, &scene, None), expected_left);
    };
    assert_live(&session, ("b.txt", "beta"));
    send(&mut session, "<C-w>w");
    assert!(session.wait_until(timeout, |s| {
        let f = s.presented_frame();
        f.cursor
            .and_then(|c| f.placements.get(&c.grid))
            .map(|p| p.win)
            == Some(right)
            && f.split_buffers.len() == 2
    }));
    assert_live(&session, ("b.txt", "beta"));
    let prompt_flushes = ["/alpha", ":echo 42"].map(|prompt| {
        send(&mut session, prompt);
        assert!(session.wait_until(timeout, |s| s.presented_frame().mode.starts_with("cmdline")));
        assert_live(&session, ("b.txt", "beta"));
        let flush = session.presented_frame().flush_index;
        send(&mut session, "<Esc>");
        assert!(session.wait_until(timeout, |s| s.presented_frame().mode.as_str() == "normal"));
        flush
    });

    session
        .rpc_call_sync(
            "nvim_exec_lua",
            vec![
                Value::Str(
                    "local win = ...; vim.api.nvim_win_set_buf(win, vim.fn.bufnr('c.txt'))".into(),
                ),
                Value::Array(vec![Value::Int(left)]),
            ],
            timeout,
        )
        .unwrap();
    assert!(
        session.wait_until(timeout, |s| s
            .presented_frame()
            .split_buffers
            .get(&left)
            .is_some_and(|b| b.name == "c.txt")),
        "inactive split did not pick up its replacement buffer"
    );
    assert_live(&session, ("c.txt", "charlie"));
    send(&mut session, "/alpha");
    assert!(session.wait_until(timeout, |s| s.presented_frame().mode.starts_with("cmdline")));
    let replacement_flush = session.presented_frame().flush_index;
    let capture = serde_json::to_string(&session.finish_capture().unwrap()).unwrap();
    let run = verify_determinism_and_rebatch_invariance(&serde_json::from_str(&capture).unwrap())
        .unwrap();
    for flush in prompt_flushes {
        assert_tree(
            &nina_core::replay::accessible_tree(&run, flush).unwrap(),
            ("b.txt", "beta"),
        );
    }
    assert_tree(
        &nina_core::replay::accessible_tree(&run, replacement_flush).unwrap(),
        ("c.txt", "charlie"),
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn builtin_hover_and_signature_displace_only_the_proven_source() {
    use nina_core::presentation::scene::{
        CellMetrics, PresentationMemory, PresentationScene, SceneHit, SceneParams,
    };
    use nina_core::state::WindowKind;

    let _ = nina::test_logging::init_test_logging();
    let dir = tempfile::tempdir().unwrap();
    let init = write_ui2_init(dir.path(), "vim.o.splitright = true\n");
    let cfg = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            nvim_args: Some(vec![
                "--clean".into(),
                "-u".into(),
                init.display().to_string(),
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
        "builtin inspection with two views of the same source buffer",
    );
    let mut session = LiveSession::start(cfg, isolated_spawn_env(dir.path(), None), Some(recorder));
    assert_eq!(
        session.wait_for_eligibility(Duration::from_secs(5)),
        SessionLifecycle::Active
    );
    let eval = |s: &LiveSession, code: &str| {
        s.rpc_call_sync(
            "nvim_exec_lua",
            vec![Value::Str(code.into()), Value::Array(vec![])],
            Duration::from_secs(5),
        )
        .unwrap()
    };
    eval(
        &session,
        r"
        local api = vim.api
        api.nvim_buf_set_lines(0, 0, -1, false, vim.tbl_map(function(n)
            return n == 4 and 'invoke(apple, banana)' or 'symbol' .. n
        end, vim.fn.range(1, 10)))
        vim.cmd.vsplit()
        api.nvim_win_set_cursor(0, {4, 7})
        _G.source = api.nvim_get_current_win()
        _G.client = vim.lsp.start({name='nina-inspection-fixture', cmd=function(dispatchers)
          local id = 0
          return {
            request=function(method, _, cb)
              id = id + 1
              local result
              if method == 'initialize' then
                result = {capabilities={hoverProvider=true, signatureHelpProvider={}}}
              elseif method == 'textDocument/hover' then
                result = {contents={kind='plaintext', value='Symbol documentation'}}
              elseif method == 'textDocument/signatureHelp' then
                result = {activeSignature=0, signatures={}}
                for active = 0, 1 do
                  table.insert(result.signatures, {label='f(apple, banana)', activeParameter=active,
                    parameters={{label='apple'}, {label='banana'}}})
                end
              end
              vim.schedule(function() cb(nil,result) end)
              return true,id
            end,
            notify=function() return true end,
            is_closing=function() return false end,
            terminate=function() dispatchers.on_exit(0,15) end,
          }
        end})
    ",
    );
    assert!(session.wait_until(Duration::from_secs(5), |s| {
        eval(s, "return vim.lsp.get_client_by_id(client).initialized").as_bool() == Some(true)
            && s.presented_frame()
                .placements
                .values()
                .filter(|p| !p.floating)
                .count()
                == 2
    }));
    let build = |s: &LiveSession| {
        PresentationScene::build(
            s.presented_frame(),
            &mut PresentationMemory::new(),
            SceneParams::baseline(
                1280.0,
                720.0,
                CellMetrics {
                    cell_width: 10.0,
                    line_height: 16.0,
                },
            ),
        )
    };
    let preview = |s: &mut LiveSession, kind| {
        s.mark_frame_painted(&[]);
        assert!(
            s.wait_until(Duration::from_secs(5), |s| {
                s.presented_frame()
                    .split_buffers
                    .values()
                    .any(|b| b.kind == Some(kind) && b.inspection.is_some())
            }),
            "expected verified {kind:?}"
        );
        let (&win, entry) = s
            .presented_frame()
            .split_buffers
            .iter()
            .find(|(_, b)| b.kind == Some(kind) && b.inspection.is_some())
            .unwrap();
        let info = (win, entry.inspection.unwrap());
        s.mark_frame_painted(&[]);
        info
    };
    eval(
        &session,
        "vim.lsp.buf.hover({border='none', close_events={}})",
    );
    let (hover, anchor) = preview(&mut session, WindowKind::LspHover);
    // Both splits display the same buffer, but only the RPC-observed anchor window may move.
    let source = eval(&session, "return source").as_i64().unwrap();
    assert_eq!(anchor.window, source);
    let hover_placement = session
        .presented_frame()
        .placements
        .values()
        .find(|p| p.win == hover)
        .unwrap();
    let source_grid = hover_placement.anchor_grid.unwrap();
    assert_eq!(
        session.presented_frame().placements[&source_grid].win,
        source
    );
    assert_eq!(hover_placement.anchor_row, Some(anchor.row + 1));
    session.frame_tick(36);
    let mid = build(&session);
    assert_eq!(
        mid.windows
            .iter()
            .filter(|w| w.motion_pieces().is_some())
            .map(|w| w.win)
            .collect::<Vec<_>>(),
        [source]
    );
    eval(&session, "vim.api.nvim_win_close(source, true)");
    assert!(session.wait_until(Duration::from_secs(5), |s| {
        !s.presented_frame().placements.contains_key(&source_grid)
    }));
    let closed = build(&session);
    assert!(closed.windows.iter().all(|w| w.motion_pieces().is_none()));
    eval(
        &session,
        "vim.cmd.vsplit(); vim.api.nvim_win_set_cursor(0, {4, 7}); \
         vim.lsp.buf.signature_help({border='none', title='args', close_events={}})",
    );
    let (signature, anchor) = preview(&mut session, WindowKind::LspSignature);
    let signature_mark = |s: &LiveSession| {
        eval(
            s,
            &format!(
                "local b=vim.api.nvim_win_get_buf({signature}); \
         local ns=vim.api.nvim_get_namespaces()['nvim.lsp.signature_help']; \
         local m=vim.api.nvim_buf_get_extmarks(b, ns, 0, -1, {{}}); \
         return m[1] and m[1][3] or -1"
            ),
        )
        .as_i64()
        .unwrap()
    };
    let first_param = signature_mark(&session);
    assert!(first_param >= 0);
    session.frame_tick(144);
    let before = build(&session);
    let tile = before
        .windows
        .iter()
        .find(|w| w.win == anchor.window)
        .unwrap();
    let cell = tile.cell_rect(anchor.row + 1, 0, before.metrics);
    assert!(
        cell.y > tile.rect.y + 16.0 * f32::from(u16::try_from(anchor.row + 1).unwrap()),
        "signature did not make space: anchor={anchor:?}, source={:?}, \
         preview={:?}, region={:?}, cursor={:?}, viewport={:?}",
        tile.rect,
        before
            .floats
            .iter()
            .find(|f| f.win == signature)
            .map(|p| p.rect),
        before.tile_motion_rect,
        session.presented_frame().last_editor_cursor,
        session.presented_frame().viewports.get(&tile.grid)
    );
    let target_at = |s: &LiveSession, scene: &PresentationScene| match scene.hit_test_px(
        s.presented_frame(),
        cell.x + 0.5,
        cell.y + 0.5,
    ) {
        Some(SceneHit::EditorCell(t)) => (t.win, t.row, t.col),
        other => panic!("expected a displaced editor cell, got {other:?}"),
    };
    assert_eq!(
        target_at(&session, &before),
        (Some(anchor.window), anchor.row + 1, 0)
    );
    // The pinned public API either focuses or replaces an existing preview.
    // Invoke its builtin in-place callback instead, without transferring focus.
    let prior_flush = before.flush_index;
    eval(
        &session,
        &format!(
            "local api=vim.api; local buf=api.nvim_win_get_buf({signature}); \
             local update=api.nvim_buf_call(buf, function() \
               return vim.fn.maparg('<Plug>(nvim.lsp.ctrl-s)', 'n', false, true).callback \
             end); \
             assert(api.nvim_get_current_win() == {}); \
             api.nvim_win_set_cursor(0, {{4, 14}}); update(); \
             assert(api.nvim_get_current_win() == {})",
            anchor.window, anchor.window
        ),
    );
    assert!(session.wait_until(Duration::from_secs(5), |s| {
        s.presented_frame().flush_index > prior_flush
            && signature_mark(s) > first_param
            && s.presented_frame().split_buffers[&signature]
                .inspection
                .is_some_and(|updated| updated.col != anchor.col)
    }));
    let after = build(&session);
    let source_grid = tile.grid;
    let check_pose = |frame: &nina_core::state::PresentedFrame, scene: &PresentationScene| {
        assert_eq!(frame.cursor.unwrap().grid, source_grid);
        assert_eq!(scene.inspection_gap, before.inspection_gap);
        assert_eq!(
            scene
                .windows
                .iter()
                .find(|tile| tile.grid == source_grid)
                .unwrap()
                .cell_rect(anchor.row + 1, 0, scene.metrics),
            cell,
        );
        let hit = scene.hit_test_px(frame, cell.x + 0.5, cell.y + 0.5);
        assert!(matches!(hit, Some(SceneHit::EditorCell(t))
            if t.win == Some(anchor.window) && t.row == anchor.row + 1 && t.col == 0));
        assert_eq!(
            scene
                .floats
                .iter()
                .find(|p| p.win == signature)
                .unwrap()
                .rect,
            before
                .floats
                .iter()
                .find(|p| p.win == signature)
                .unwrap()
                .rect,
        );
    };
    check_pose(session.presented_frame(), &after);

    session.set_window_environment(1250, false);
    assert_eq!(session.presented_frame().flush_index, after.flush_index);
    check_pose(session.presented_frame(), &build(&session));
    eval(&session, "vim.cmd.redraw({bang=true})");
    assert!(
        session.wait_until(Duration::from_secs(5), |s| s.presented_frame().flush_index
            > after.flush_index)
    );
    check_pose(session.presented_frame(), &build(&session));

    eval(
        &session,
        &format!("vim.api.nvim_win_close({signature}, true)"),
    );
    assert!(session.wait_until(Duration::from_secs(5), |s| {
        !s.presented_frame()
            .placements
            .values()
            .any(|p| p.win == signature)
    }));
    let closing = build(&session);
    assert_eq!(closing.inspection_gap, before.inspection_gap);
    assert!(closing.floats.iter().all(|p| p.win != signature));
    session.frame_tick(72);
    assert!(
        build(&session).inspection_gap.unwrap().height < closing.inspection_gap.unwrap().height
    );
    session.frame_tick(72);
    assert!(build(&session).inspection_gap.is_none());
    eval(
        &session,
        "vim.lsp.buf.signature_help({border='none', title='args', close_events={}})",
    );
    let (replacement, _) = preview(&mut session, WindowKind::LspSignature);
    assert_ne!(replacement, signature);
    assert!(
        build(&session).inspection_gap.is_none(),
        "new window starts with a closed cut"
    );
    session.frame_tick(144);
    assert!(build(&session).inspection_gap.is_some());

    // A real builtin diagnostic float has the right namespace and reciprocal
    // source backlink even when opened automatically. Those alone aren't intent.
    eval(
        &session,
        &format!("vim.api.nvim_win_close({replacement}, true)"),
    );
    eval(
        &session,
        r"
        local api = vim.api
        api.nvim_win_set_cursor(0, {4, 7})
        local ns = api.nvim_create_namespace('nina-inspection-diagnostic-fixture')
        vim.diagnostic.set(ns, 0, {{lnum=3,col=7,end_lnum=3,end_col=12,message='Unknown argument'}})
        _G.open_diagnostic = function(mark)
          local win, buf = api.nvim_get_current_win(), api.nvim_get_current_buf()
          local at = api.nvim_win_get_cursor(win)
          local tick = api.nvim_buf_get_changedtick(buf)
          local fbuf, float = vim.diagnostic.open_float({bufnr=buf, scope='cursor',
            pos={at[1]-1,at[2]}, focus=false, border='none', close_events={}})
          assert(float)
          if mark then
            vim.w[float].nina_diagnostic_inspection = {win,buf,at[1],at[2] + mark,tick,fbuf}
          end
          return float
        end
    ",
    );
    for mark in ["nil", "1"] {
        let ordinary = eval(&session, &format!("return open_diagnostic({mark})"))
            .as_i64()
            .unwrap();
        assert!(session.wait_until(Duration::from_secs(5), |s| {
            s.presented_frame()
                .split_buffers
                .get(&ordinary)
                .is_some_and(|b| b.kind == Some(WindowKind::LspPreview) && b.inspection.is_none())
        }));
        assert!(build(&session).inspection_gap.is_none());
        eval(
            &session,
            &format!("vim.api.nvim_win_close({ordinary}, true)"),
        );
    }
    let diagnostic = eval(&session, "return open_diagnostic(0)")
        .as_i64()
        .unwrap();
    assert_eq!(
        preview(&mut session, WindowKind::DiagnosticInspection).0,
        diagnostic
    );
    session.frame_tick(144);
    assert!(build(&session).inspection_gap.is_some());
    eval(
        &session,
        &format!("vim.api.nvim_win_close({diagnostic}, true)"),
    );
    eval(
        &session,
        r"
        local api = vim.api
        local ns = api.nvim_create_namespace('nina-inspection-blank-filler')
        vim.wo.signcolumn = 'no'
        api.nvim_buf_set_extmark(0, ns, 0, 0, {
          virt_lines={{{' '}},{{' '}},{{' '}}}, virt_lines_above=true,
        })
        vim.fn.winrestview({topline=1,topfill=3})
    ",
    );
    assert!(session.wait_until(Duration::from_secs(5), |s| {
        s.presented_frame().cursor.is_some_and(|c| c.row >= 6)
    }));
    // The setup changed the viewport. Let Nvim's acknowledged scroll settle
    // before opening a new inspection, as a user would after reading the view.
    session.mark_frame_painted(&[]);
    session.frame_tick(500);
    let above = eval(&session, "return open_diagnostic(0)")
        .as_i64()
        .unwrap();
    let (_, upper_anchor) = preview(&mut session, WindowKind::DiagnosticInspection);
    assert_eq!(upper_anchor.leading_fill, 3);
    assert_eq!(
        upper_anchor.text_rows, 13,
        "ten buffer rows plus three blank filler rows"
    );
    session.frame_tick(144);
    let upper = build(&session);
    let tile = upper
        .windows
        .iter()
        .find(|t| t.win == upper_anchor.window)
        .unwrap();
    let preview = upper.floats.iter().find(|p| p.win == above).unwrap();
    assert_eq!(
        preview.rect.y + preview.rect.height,
        tile.cell_rect(upper_anchor.row, 0, upper.metrics).y
    );
    assert!(
        tile.cell_rect(upper_anchor.row - 1, 0, upper.metrics).y
            < tile.cell_rect(upper_anchor.row, 0, upper.metrics).y - upper.metrics.line_height
    );

    let run =
        verify_determinism_and_rebatch_invariance(&session.finish_capture().unwrap()).unwrap();
    let mut verified_refresh = false;
    for frame in run.published_frames[prior_flush..after.flush_index]
        .iter()
        .chain(
            run.steps
                .iter()
                .filter(|step| (prior_flush + 1..=after.flush_index).contains(&step.flush_index))
                .filter_map(|step| step.retained_frame.as_deref()),
        )
    {
        let scene = PresentationScene::build(
            frame,
            &mut PresentationMemory::new(),
            SceneParams::baseline(1280.0, 720.0, before.metrics),
        );
        check_pose(frame, &scene);
        verified_refresh |= frame.split_buffers[&signature]
            .inspection
            .is_some_and(|updated| updated.col != anchor.col);
    }
    assert!(
        verified_refresh,
        "the trace must include a fresh metadata observation"
    );
}

#[test]
fn completion_filtering_keeps_its_entrance_and_invalidates_old_clicks_in_live_capture() {
    use nina_core::presentation::scene::{SceneHit, Tuning};
    use nina_core::protocol::RedrawEvent;
    use nina_core::replay::scenes_at_step;
    use nina_core::state::CoreInput;

    let _ = nina::test_logging::init_test_logging();
    let dir = fresh_temp_dir("completion-motion");
    let init = write_ui2_init(
        &dir,
        "vim.o.completeopt = 'menu,menuone,noselect'\nvim.o.complete = '.'\n\
         vim.api.nvim_buf_set_lines(0, 0, -1, false, {'alpha alpine beta'})\n",
    );
    let cfg = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            nvim_args: Some(vec![
                "--clean".into(),
                "-u".into(),
                init.display().to_string(),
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
        "completion filter with explicit presentation ticks",
    );
    let mut session = LiveSession::start(cfg, isolated_spawn_env(&dir, None), Some(recorder));
    assert_eq!(
        session.wait_for_eligibility(Duration::from_secs(5)),
        SessionLifecycle::Active
    );
    session.mark_frame_painted(&[]);
    session.set_tuning(Tuning {
        motion_duration_ms: 120,
        ..Tuning::default()
    });
    let keys = |session: &mut LiveSession, keys: &str| {
        session.send_user_action(UserAction::KeyInput { keys: keys.into() });
    };
    let words = |session: &mut LiveSession, expected: &[&str]| {
        assert!(
            session.wait_until(Duration::from_secs(5), |s| {
                s.presented_frame().popupmenu.as_ref().is_some_and(|menu| {
                    menu.items
                        .iter()
                        .map(|item| item.word.as_str())
                        .eq(expected.iter().copied())
                })
            }),
            "expected the live completion candidates {expected:?}"
        );
    };
    keys(&mut session, "oal<C-n>");
    words(&mut session, &["alpha", "alpine"]);
    let opening_flush = session.presented_frame().flush_index;
    session.frame_tick(60);
    session.mark_frame_painted(&[]);
    let click = |flush_index| UserAction::SelectCompletion {
        item: 0,
        flush_index,
        external_grid: None,
    };

    keys(&mut session, "ph");
    words(&mut session, &["alpha"]);
    assert!(
        !session
            .send_user_action(click(opening_flush))
            .iter()
            .any(|effect| { matches!(effect, CoreEffect::SelectPopupmenuItem { .. }) })
    );
    let midway = session.snapshot_capture().unwrap().inputs.len();
    session.mark_frame_painted(&[]);
    let latest_flush = session.presented_frame().flush_index;
    assert_eq!(
        session.send_user_action(click(latest_flush)),
        [CoreEffect::SelectPopupmenuItem {
            item: 0,
            accept: false,
        }]
    );
    assert!(session.wait_until(Duration::from_secs(5), |s| {
        s.presented_frame()
            .popupmenu
            .as_ref()
            .is_some_and(|menu| menu.selected == 0)
    }));
    session.frame_tick(60);
    let settled = session.snapshot_capture().unwrap().inputs.len();
    keys(&mut session, "<C-e>");
    assert!(session.wait_until(Duration::from_secs(5), |s| {
        s.presented_frame().popupmenu.is_none()
    }));
    keys(&mut session, "<C-n>");
    words(&mut session, &["alpha"]);
    let capture = session.finish_capture().unwrap();
    std::fs::remove_dir_all(dir).unwrap();

    assert!(
        !capture.inputs[..midway].iter().any(|input| match input {
            CoreInput::RedrawBatch { events } => events.contains(&RedrawEvent::PopupmenuHide),
            _ => false,
        }),
        "built-in filtering should update the visible list without a hide"
    );
    let replay = verify_determinism_and_rebatch_invariance(&capture).unwrap();
    for (step, alpha) in [(midway, 0.5), (settled, 1.0)] {
        let (frame, scene, _) = scenes_at_step(&replay, step).unwrap();
        assert_eq!(frame.menu_alpha, alpha);
        let menu = scene.popupmenu.unwrap();
        // Sample the painted part of the only row, independently of the hit-test implementation.
        let rect = menu.reveal(alpha);
        assert_eq!(
            menu.hit_test_px(frame, rect.x + 2.0, rect.y + rect.height * 0.5),
            Some(SceneHit::Completion { item: Some(0) })
        );
        assert_eq!(frame.popupmenu.as_ref().unwrap().items[0].word, "alpha");
    }
    assert_eq!(replay.final_frame.menu_alpha, 0.0, "hide + show opens anew");
}

#[test]
fn owned_live_edit_save_wide_split_click_and_capture_to_offline_replay() {
    let _ = nina::test_logging::init_test_logging();
    let dir = fresh_temp_dir("edit-replay");
    let target_file = dir.join("edited.txt");
    let init = write_ui2_init(&dir, "vim.o.mouse = 'a'\nvim.o.splitright = false\n");
    let config_file = dir.join("config.kdl");
    std::fs::write(&config_file, "high-contrast #true\n").unwrap();

    let launch_config = || {
        nina_core::config::resolve_launch_config(
            &CliConfigOverrides {
                nvim_args: Some(vec![
                    "--clean".into(),
                    "-u".into(),
                    init.display().to_string(),
                    target_file.display().to_string(),
                ]),
                ..Default::default()
            },
            &BTreeMap::new(),
            Some(&config_file),
        )
        .unwrap()
    };
    let cfg = launch_config();

    let recorder = Recorder::new(
        cfg.launch_mode(),
        cfg.columns.value,
        cfg.lines.value,
        "clean+ui2",
        "live_session::owned_live_edit_save_wide_split_click_and_capture_to_offline_replay",
    );

    let mut session = LiveSession::start(cfg, isolated_spawn_env(&dir, None), Some(recorder));
    assert_eq!(
        session.wait_for_eligibility(Duration::from_secs(5)),
        SessionLifecycle::Active
    );

    // Editing launch settings must not change this session's palette or ownership.
    std::fs::write(
        &config_file,
        "high-contrast #false\nserver \"missing.sock\"\n",
    )
    .unwrap();
    assert!(session.config().high_contrast.value);
    assert!(session.config().server.value.is_none());
    let next = launch_config();
    assert!(!next.high_contrast.value);
    assert_eq!(next.server.value.as_deref(), Some("missing.sock"));
    // Save then split with both cursors at column zero, starting in the left split.
    // The click must move to a different window and a different column.
    session.send_user_action(UserAction::KeyInput {
        keys: "inina界Z<Esc>:write<CR>0:vsplit<CR>".into(),
    });

    // Wait until saved bytes exist on disk AND both split windows show `界` and `Z` in the presented frame.
    let ready = session.wait_until(Duration::from_secs(5), |s| {
        let saved_ok = std::fs::read(&target_file).is_ok_and(|b| b == "nina界Z\n".as_bytes());
        if !saved_ok {
            return false;
        }
        let frame = s.presented_frame();
        let tiled: Vec<_> = frame.placements.values().filter(|p| !p.floating).collect();
        if tiled.len() < 2 {
            return false;
        }
        tiled.iter().all(|p| {
            frame.cell_text(p.grid, 0, 4) == Some("界")
                && frame.cell_text(p.grid, 0, 5) == Some("")
                && frame.cell_text(p.grid, 0, 6) == Some("Z")
        })
    });
    assert!(
        ready,
        "expected saved bytes and both splits displaying `nina界Z`"
    );
    assert_eq!(std::fs::read_to_string(&target_file).unwrap(), "nina界Z\n");

    // Pick the right-hand split placement and click the cell right after wide glyph `界` (local col 6 -> `Z`).
    let right_split = session
        .presented_frame()
        .placements
        .values()
        .filter(|p| !p.floating)
        .max_by_key(|p| p.screen_col)
        .cloned()
        .unwrap();
    let click_screen_col = right_split.screen_col + 6;
    let click_screen_row = right_split.screen_row;
    let target_flush = session.presented_frame().flush_index;

    let click_step = session.snapshot_capture().unwrap().inputs.len();
    let click_effects = session.send_user_action(UserAction::PointerClick {
        button: "left".into(),
        action: "press".into(),
        modifier: String::new(),
        screen_col: click_screen_col,
        screen_row: click_screen_row,
    });
    assert!(
        click_effects.contains(&CoreEffect::SendMouse {
            button: "left".into(),
            action: "press".into(),
            modifier: String::new(),
            grid: right_split.grid,
            row: 0,
            col: 6,
        }),
        "click after wide glyph must target exact split grid and col 6 ('Z'), got {click_effects:?}"
    );

    // Emitting SendMouse is not enough: verify the real editor moved to the right split
    // and the byte column of `Z` (four ASCII bytes and three UTF-8 bytes before it).
    assert!(
        session.wait_until(Duration::from_secs(5), |s| {
            s.rpc_call_sync(
                "nvim_exec_lua",
                vec![
                    Value::Str(
                        "return { vim.api.nvim_get_current_win(), vim.api.nvim_win_get_cursor(0) }"
                            .into(),
                    ),
                    Value::Array(vec![]),
                ],
                Duration::from_secs(2),
            )
            .is_ok_and(|value| {
                let Some([win, cursor]) = value.as_array() else {
                    return false;
                };
                let Some([row, col]) = cursor.as_array() else {
                    return false;
                };
                win.as_i64() == Some(right_split.win)
                    && row.as_i64() == Some(1)
                    && col.as_i64() == Some(7)
            })
        }),
        "real Nvim did not place the cursor on Z in the right split"
    );

    // Promote the live capture to an offline deterministic replay test (no Nvim, window, or GPU).
    let capture = session.finish_capture().expect("opt-in capture recorded");
    let json = serde_json::to_string(&capture).unwrap();
    let reloaded: nina_core::replay::Capture = serde_json::from_str(&json).unwrap();

    let run = verify_determinism_and_rebatch_invariance(&reloaded).unwrap();
    let tree = nina_core::replay::accessible_tree(&run, target_flush).unwrap();
    let split = tree
        .children
        .iter()
        .find(|node| node.id == nina_core::accessibility::Id::Window(right_split.win))
        .unwrap();
    assert_eq!(split.role, nina_core::accessibility::Role::MultilineText);
    assert_eq!(split.value.lines().next().unwrap().trim_end(), "nina界Z");
    assert_eq!(split.styles[0].attributes.background, Some(0));
    assert!(run.published_frames[target_flush - 1].high_contrast);
    verify_expectations(
        &run,
        &[Expectation::HitTargetAtFlush {
            flush: target_flush,
            screen_col: click_screen_col,
            screen_row: click_screen_row,
            expected_grid: right_split.grid,
            expected_row: 0,
            expected_col: 6,
            expected_text: "Z".into(),
        }],
    )
    .unwrap();

    let target = nina_core::state::HitTarget {
        grid: right_split.grid,
        win: Some(right_split.win),
        row: 0,
        col: 6,
        cell_text: "Z".into(),
        is_wide_continuation: false,
        flush_index: target_flush,
    };
    verify_expectations(
        &run,
        &[
            Expectation::HitTargetAtStep {
                step: click_step,
                expected: Some(target.clone()),
            },
            Expectation::EffectEmittedAtStep {
                step: click_step,
                expected: CoreEffect::SendMouse {
                    button: "left".into(),
                    action: "press".into(),
                    modifier: String::new(),
                    grid: right_split.grid,
                    row: 0,
                    col: 6,
                },
            },
        ],
    )
    .unwrap();
    let wrong = verify_expectations(
        &run,
        &[Expectation::HitTargetAtStep {
            step: click_step,
            expected: Some(nina_core::state::HitTarget { col: 5, ..target }),
        }],
    )
    .unwrap_err();
    assert_eq!(wrong.step_index, Some(click_step));
    assert_eq!(wrong.flush_index, Some(target_flush));
    assert!(wrong.expected.contains("col: 5"));
    assert!(wrong.actual.contains("col: 6"));

    // Deliberately wrong expectation must report the exact first divergence.
    let bad = verify_expectations(
        &run,
        &[Expectation::HitTargetAtFlush {
            flush: target_flush,
            screen_col: click_screen_col,
            screen_row: click_screen_row,
            expected_grid: right_split.grid,
            expected_row: 0,
            expected_col: 6,
            expected_text: "WRONG".into(),
        }],
    )
    .unwrap_err();
    assert_eq!(bad.flush_index, Some(target_flush));
    assert!(bad.expected.contains("WRONG"));
    assert!(bad.actual.contains('Z'));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn owned_quit_respects_unsaved_edits_and_allows_continuing_to_edit() {
    let _ = nina::test_logging::init_test_logging();
    let dir = fresh_temp_dir("owned-quit");
    let file = dir.join("notes.txt");
    let init = write_ui2_init(&dir, "");
    let cfg = resolve_launch_config_from_parts(
        &CliConfigOverrides {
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

    let mut session = LiveSession::start(cfg, isolated_spawn_env(&dir, None), None);
    assert_eq!(
        session.wait_for_eligibility(Duration::from_secs(5)),
        SessionLifecycle::Active
    );

    // Dirty the buffer without saving.
    session.send_user_action(UserAction::KeyInput {
        keys: "idraft<Esc>".into(),
    });
    assert!(session.wait_until(Duration::from_secs(5), |s| {
        s.rpc_call_sync(
            "nvim_get_option_value",
            vec![
                Value::Str("modified".into()),
                Value::Map(vec![(Value::Str("buf".into()), Value::Int(0))]),
            ],
            Duration::from_secs(2),
        )
        .ok()
        .and_then(|v| v.as_bool())
            == Some(true)
    }));

    // Request close -> `:qall` fails with E37 -> returns to Active so editing continues!
    session.send_user_action(UserAction::RequestClose);
    assert!(session.wait_until(Duration::from_secs(5), |s| {
        *s.lifecycle() == SessionLifecycle::Active && s.core().last_quit_error().is_some()
    }));
    assert!(
        session.core().last_quit_error().unwrap().contains("E37"),
        "expected E37 refusal, got {:?}",
        session.core().last_quit_error()
    );

    // The host owns the editor, not just its current split. Enable Nvim's confirmation
    // dialog and cancel the quit from Nina while two windows show the dirty buffer.
    session
        .rpc_call_sync(
            "nvim_set_option_value",
            vec![
                Value::Str("confirm".into()),
                Value::Bool(true),
                Value::Map(vec![]),
            ],
            Duration::from_secs(2),
        )
        .unwrap();
    session.send_user_action(UserAction::KeyInput {
        keys: ":vsplit<CR>".into(),
    });
    assert!(session.wait_until(Duration::from_secs(5), |s| {
        s.presented_frame()
            .placements
            .values()
            .filter(|p| !p.floating)
            .count()
            == 2
    }));
    session.send_user_action(UserAction::RequestClose);
    assert!(session.wait_until(Duration::from_secs(5), |s| {
        s.lifecycle() == &SessionLifecycle::QuitPending
            && s.presented_frame().grids.values().any(|grid| {
                grid.rows_iter().any(|row| {
                    let line: String = row.iter().map(|c| c.text.as_str()).collect();
                    line.contains("ancel")
                })
            })
    }));
    session.send_user_action(UserAction::KeyInput { keys: "c".into() });
    assert!(
        session.wait_until(Duration::from_secs(5), |s| {
            *s.lifecycle() == SessionLifecycle::Active
        }),
        "canceling the quit prompt must not end the session: {:?}",
        session.lifecycle()
    );
    assert_eq!(
        session
            .presented_frame()
            .placements
            .values()
            .filter(|p| !p.floating)
            .count(),
        2
    );
    assert!(
        !file.exists(),
        "canceling the quit prompt must not save the edit"
    );

    // Continue editing and save cleanly, then close cleanly.
    session.send_user_action(UserAction::KeyInput {
        keys: "a more<Esc>:write<CR>".into(),
    });
    assert!(session.wait_until(Duration::from_secs(5), |_| {
        std::fs::read_to_string(&file).ok().as_deref() == Some("draft more\n")
    }));

    session.send_user_action(UserAction::RequestClose);
    assert!(session.wait_until(Duration::from_secs(5), |s| {
        *s.lifecycle() == SessionLifecycle::ExitedCleanly
    }));

    let _ = std::fs::remove_dir_all(&dir);
}

/// An intentional nonzero exit is a completed quit, not a reconnect prompt.
#[test]
fn owned_cquit_returns_the_requested_status_even_without_exit_hooks() {
    let _ = nina::test_logging::init_test_logging();
    let dir = fresh_temp_dir("owned-cquit");
    let init = write_ui2_init(&dir, "");
    let cfg = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            nvim_args: Some(vec![
                "--clean".into(),
                "-u".into(),
                init.display().to_string(),
            ]),
            ..Default::default()
        },
        &BTreeMap::new(),
        None,
    )
    .unwrap();
    let timeout = Duration::from_secs(5);
    for (command, code) in [
        ("cq", 1),
        ("cq 0", 0),
        ("cquit 7", 7),
        ("noautocmd cq 9", 9),
        ("cq 256", 1),
    ] {
        let mut session = LiveSession::start(cfg.clone(), isolated_spawn_env(&dir, None), None);
        assert_eq!(
            session.wait_for_eligibility(timeout),
            SessionLifecycle::Active
        );
        session.send_user_action(UserAction::KeyInput {
            keys: format!("idraft<Esc>:{command}<CR>"),
        });
        assert!(session.wait_until(timeout, |s| !s.lifecycle().accepts_input()));
        assert_eq!(
            session.lifecycle(),
            &SessionLifecycle::ExitedCleanly,
            "{command}"
        );
        assert_eq!(session.exit_status(), code, "{command}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// The same command terminates a shared server, not the attached Nina invocation.
#[test]
#[cfg(unix)]
fn attached_cquit_leaves_the_view_disconnected() {
    let dir = fresh_temp_dir("attached-cquit");
    let init = write_ui2_init(&dir, "");
    let (mut server, sock) = start_headless_server(&dir, Some(&init));
    let cfg = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            server: Some(sock.display().to_string()),
            ..Default::default()
        },
        &BTreeMap::new(),
        None,
    )
    .unwrap();
    let timeout = Duration::from_secs(5);
    let mut view = LiveSession::start(cfg, isolated_spawn_env(&dir, None), None);
    assert_eq!(view.wait_for_eligibility(timeout), SessionLifecycle::Active);
    view.send_user_action(UserAction::KeyInput {
        keys: ":cq 7<CR>".into(),
    });
    assert!(view.wait_until(timeout, |s| matches!(
        s.lifecycle(),
        SessionLifecycle::Disconnected { .. }
    )));
    server.assert_exit(timeout, 7);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Exit autocmds can be suppressed. Nvim's own zero exit status still confirms a quit;
/// a launcher's cannot, because it may exit zero whatever happened to Nvim.
#[test]
fn owned_quit_with_exit_autocmds_ignored_is_clean_only_when_nvim_reports_it() {
    let _ = nina::test_logging::init_test_logging();
    let dir = fresh_temp_dir("quit-eventignore");
    let init = write_ui2_init(&dir, "");
    let executables = [
        (None, SessionLifecycleKind::ExitedCleanly),
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let launcher = dir.join("nvim-launcher");
            std::fs::write(&launcher, "#!/bin/sh\nnvim \"$@\"\nexit 0\n").unwrap();
            std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o700)).unwrap();
            (
                Some(launcher.display().to_string()),
                SessionLifecycleKind::Disconnected,
            )
        },
    ];
    for (nvim, expected) in executables {
        let cfg = resolve_launch_config_from_parts(
            &CliConfigOverrides {
                nvim: nvim.clone(),
                nvim_args: Some(vec![
                    "--clean".into(),
                    "-u".into(),
                    init.display().to_string(),
                ]),
                ..Default::default()
            },
            &BTreeMap::new(),
            None,
        )
        .unwrap();
        let timeout = Duration::from_secs(5);
        let mut session = LiveSession::start(cfg, isolated_spawn_env(&dir, None), None);
        assert_eq!(
            session.wait_for_eligibility(timeout),
            SessionLifecycle::Active
        );
        session
            .rpc_call_sync(
                "nvim_set_option_value",
                vec![
                    Value::Str("eventignore".into()),
                    Value::Str("VimLeavePre,VimLeave".into()),
                    Value::Map(vec![]),
                ],
                timeout,
            )
            .unwrap();
        session.send_user_action(UserAction::RequestClose);
        assert!(
            session.wait_until(timeout, |s| s.lifecycle().kind() == expected),
            "{nvim:?}: expected {expected:?}, got {:?}",
            session.lifecycle()
        );
        if let SessionLifecycle::Disconnected { info } = session.lifecycle() {
            assert!(matches!(
                info.cause,
                DisconnectCause::ChildExited {
                    exit_code: Some(0),
                    ..
                }
            ));
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The other direction: Nvim itself dying with its exit autocmds suppressed must not read as
/// a quit, including after an error message, where `getout()` may wait for a key.
#[cfg(unix)]
#[test]
fn owned_signal_death_with_exit_autocmds_ignored_is_a_disconnect() {
    let _ = nina::test_logging::init_test_logging();
    let dir = fresh_temp_dir("term-eventignore");
    let init = write_ui2_init(&dir, "");
    let cfg = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            nvim_args: Some(vec![
                "--clean".into(),
                "-u".into(),
                init.display().to_string(),
            ]),
            ..Default::default()
        },
        &BTreeMap::new(),
        None,
    )
    .unwrap();
    let timeout = Duration::from_secs(5);
    for (signal, before) in [
        ("-TERM", ""),
        ("-HUP", ""),
        ("-TERM", ":call NoSuchFunction()<CR>"),
    ] {
        let mut session = LiveSession::start(cfg.clone(), isolated_spawn_env(&dir, None), None);
        assert_eq!(
            session.wait_for_eligibility(timeout),
            SessionLifecycle::Active
        );
        session
            .rpc_call_sync(
                "nvim_set_option_value",
                vec![
                    Value::Str("eventignore".into()),
                    Value::Str("VimLeavePre,VimLeave".into()),
                    Value::Map(vec![]),
                ],
                timeout,
            )
            .unwrap();
        if !before.is_empty() {
            session.send_user_action(UserAction::KeyInput {
                keys: before.into(),
            });
            assert!(session.wait_until(timeout, |s| {
                matches!(
                    s.rpc_call_sync("nvim_get_vvar", vec![Value::Str("errmsg".into())], timeout),
                    Ok(Value::Str(err)) if err.contains("E117")
                )
            }));
        }
        let pid = session
            .rpc_call_sync(
                "nvim_call_function",
                vec![Value::Str("getpid".into()), Value::Array(vec![])],
                timeout,
            )
            .unwrap()
            .as_u64()
            .unwrap();
        assert!(
            Command::new("kill")
                .args([signal, &pid.to_string()])
                .status()
                .unwrap()
                .success()
        );
        assert!(
            session.wait_until(timeout, |s| matches!(
                s.lifecycle(),
                SessionLifecycle::Disconnected { .. } | SessionLifecycle::ExitedCleanly
            )),
            "{signal} {before:?}: still {:?}",
            session.lifecycle()
        );
        let SessionLifecycle::Disconnected { info } = session.lifecycle() else {
            panic!(
                "{signal} {before:?}: a signal death read as {:?}",
                session.lifecycle()
            );
        };
        assert!(
            matches!(
                info.cause,
                DisconnectCause::ChildExited {
                    exit_code: Some(1),
                    ..
                }
            ),
            "{signal} {before:?}: {:?}",
            info.cause
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(target_os = "linux")]
#[test]
fn owned_restart_reattaches_to_nvim_successor_and_can_edit_then_quit() {
    let _ = nina::test_logging::init_test_logging();
    let dir = fresh_temp_dir("owned-restart");
    let file = dir.join("notes.txt");
    std::fs::write(&file, "before\n").unwrap();
    let init = write_ui2_init(
        &dir,
        "vim.api.nvim_create_autocmd('UIEnter', { callback = function()
            local channel = vim.api.nvim_get_chan_info(vim.v.event.chan)
            vim.g.restart_channel = { channel.detach, channel.addr }
        end })",
    );
    let cfg = resolve_launch_config_from_parts(
        &CliConfigOverrides {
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
        "live_session::owned_restart_reattaches_to_nvim_successor_and_can_edit_then_quit",
    );
    let mut session = LiveSession::start(cfg, isolated_spawn_env(&dir, None), Some(recorder));
    let timeout = Duration::from_secs(5);
    assert_eq!(
        session.wait_for_eligibility(timeout),
        SessionLifecycle::Active
    );
    let rpc = |s: &LiveSession, method, params| s.rpc_call_sync(method, params, timeout).unwrap();
    let eval = |s: &LiveSession, expr: &str| rpc(s, "nvim_eval", vec![Value::Str(expr.into())]);
    let original_pid = eval(&session, "getpid()");
    let addr = Value::Str("nina-restart-test-address".into());
    rpc(
        &session,
        "nvim_chan_set",
        vec![
            Value::Int(0),
            Value::Map(vec![(Value::Str("addr".into()), addr.clone())]),
        ],
    );
    rpc(&session, "nvim_command", vec![Value::Str("vsplit".into())]);

    let paste = session.send_user_action(UserAction::RequestPaste);
    let [CoreEffect::ClipboardRead { request_id }] = paste.as_slice() else {
        panic!("expected a pending clipboard read");
    };
    let mut previous_pid = original_pid;
    for count in 1..=2 {
        session.send_user_action(UserAction::KeyInput {
            keys: ":restart<CR>".into(),
        });
        assert!(
            session.wait_until(timeout, |s| {
                s.restart_count() == count && s.lifecycle() == &SessionLifecycle::Active
            }),
            "restart {count} ended in {:?}",
            session.lifecycle()
        );
        assert_eq!(
            eval(&session, "v:startreason"),
            Value::Str("restart".into())
        );
        let pid = eval(&session, "getpid()");
        assert_ne!(pid, previous_pid);
        if count == 1 {
            assert!(
                !Path::new(&format!("/proc/{}", previous_pid.as_u64().unwrap())).exists(),
                "original child was not reaped"
            );
        }
        previous_pid = pid;
        assert_eq!(eval(&session, "winnr('$')"), Value::Uint(2));
        assert_eq!(
            eval(&session, "expand('%:p')"),
            Value::Str(file.display().to_string())
        );
        assert_eq!(
            rpc(
                &session,
                "nvim_get_var",
                vec![Value::Str("restart_channel".into())]
            ),
            Value::Array(vec![Value::Bool(false), addr.clone()]),
            "channel properties must already be restored at UIEnter"
        );
    }

    session.complete_clipboard_read(*request_id, Ok("stale paste".into()));
    session.send_user_action(UserAction::KeyInput {
        keys: "gg0iAfter: <Esc>:write<CR>".into(),
    });
    assert!(session.wait_until(timeout, |_| {
        std::fs::read_to_string(&file).ok().as_deref() == Some("After: before\n")
    }));
    session.send_user_action(UserAction::KeyInput {
        keys: ":set eventignore+=VimLeave<CR>:only<CR>:quit<CR>".into(),
    });
    assert!(session.wait_until(timeout, |s| s.lifecycle()
        == &SessionLifecycle::ExitedCleanly));

    let capture = session.finish_capture().unwrap();
    let run = verify_determinism_and_rebatch_invariance(&capture).unwrap();
    let lifecycles: Vec<_> = run.steps.iter().map(|step| step.lifecycle).collect();
    assert_eq!(
        lifecycles.last(),
        Some(&SessionLifecycleKind::ExitedCleanly)
    );
    assert!(
        lifecycles[..lifecycles.len() - 1]
            .iter()
            .all(|lifecycle| !matches!(
                lifecycle,
                SessionLifecycleKind::ExitedCleanly
                    | SessionLifecycleKind::Detached
                    | SessionLifecycleKind::Disconnected
                    | SessionLifecycleKind::Refused
            ))
    );
    assert_eq!(
        lifecycles
            .windows(2)
            .filter(|pair| matches!(
                pair,
                [SessionLifecycleKind::Active, SessionLifecycleKind::Starting]
            ))
            .count(),
        2
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Nina may still be writing to the successor's socket when Neovim exits, e.g. metadata
/// queries prompted by a final redraw. Neovim closing with those bytes unread resets the
/// connection instead of ending it, but the announced exit is still a clean quit.
#[cfg(target_os = "linux")]
#[test]
fn owned_restart_quit_stays_clean_when_requests_are_unread_at_exit() {
    let _ = nina::test_logging::init_test_logging();
    let dir = fresh_temp_dir("restart-unread-exit");
    let init = write_ui2_init(&dir, "");
    let cfg = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            nvim_args: Some(vec![
                "--clean".into(),
                "-u".into(),
                init.display().to_string(),
            ]),
            ..Default::default()
        },
        &BTreeMap::new(),
        None,
    )
    .unwrap();
    let mut session = LiveSession::start(cfg, isolated_spawn_env(&dir, None), None);
    let timeout = Duration::from_secs(5);
    assert_eq!(
        session.wait_for_eligibility(timeout),
        SessionLifecycle::Active
    );
    session.send_user_action(UserAction::KeyInput {
        keys: ":restart<CR>".into(),
    });
    assert!(session.wait_until(timeout, |s| {
        s.restart_count() == 1 && s.lifecycle() == &SessionLifecycle::Active
    }));
    // Show Nina a new tab, then stop reading while it asks about it.
    session
        .rpc_call_sync(
            "nvim_exec_lua",
            vec![
                Value::Str(
                    "vim.api.nvim_create_autocmd('VimLeavePre', { once = true, callback = function()
                       vim.cmd.tabnew()
                       vim.api.nvim__redraw({ flush = true, tabline = true })
                       vim.uv.sleep(500)
                     end })"
                        .into(),
                ),
                Value::Array(vec![]),
            ],
            timeout,
        )
        .unwrap();
    session.send_user_action(UserAction::KeyInput {
        keys: ":qa<CR>".into(),
    });
    assert!(
        session.wait_until(timeout, |s| s.lifecycle()
            == &SessionLifecycle::ExitedCleanly),
        "{:?}",
        session.lifecycle()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(target_os = "linux")]
#[test]
fn owned_restart_refused_for_unsaved_edits_does_not_intercept_a_later_quit() {
    let _ = nina::test_logging::init_test_logging();
    let dir = fresh_temp_dir("restart-refused");
    let init = write_ui2_init(&dir, "");
    let file = dir.join("draft.txt");
    let cfg = resolve_launch_config_from_parts(
        &CliConfigOverrides {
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
    let mut session = LiveSession::start(cfg, isolated_spawn_env(&dir, None), None);
    let timeout = Duration::from_secs(5);
    assert_eq!(
        session.wait_for_eligibility(timeout),
        SessionLifecycle::Active
    );

    // Nvim sends the restart announcement before refusing to quit with a dirty buffer.
    session.send_user_action(UserAction::KeyInput {
        keys: ":set eventignore+=VimLeave,VimLeavePre<CR>idraft<Esc>:restart<CR>".into(),
    });
    assert!(session.wait_until(timeout, |s| {
        matches!(s.rpc_call_sync("nvim_eval", vec![Value::Str("v:errmsg".into())], timeout),
            Ok(Value::Str(err)) if err.contains("E37"))
    }));
    assert_eq!(session.lifecycle(), &SessionLifecycle::Active);
    session.send_user_action(UserAction::KeyInput {
        keys: ":write<CR>:qall<CR>".into(),
    });
    assert!(session.wait_until(timeout, |s| matches!(
        s.lifecycle(),
        SessionLifecycle::ExitedCleanly | SessionLifecycle::Disconnected { .. }
    )));
    // Both exit hooks were intentionally silenced, so only the zero status remains. With the
    // refused restart's announcement still on record, it cannot tell a quit from a restart.
    let SessionLifecycle::Disconnected { info } = session.lifecycle() else {
        panic!("expected unconfirmed exit, got {:?}", session.lifecycle());
    };
    assert!(matches!(
        info.cause,
        DisconnectCause::ChildExited {
            exit_code: Some(0),
            signal: None,
            ..
        }
    ));
    assert_eq!(session.restart_count(), 0);
    assert_eq!(std::fs::read_to_string(file).unwrap(), "draft\n");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn held_metadata_reply_never_blocks_live_modal_prompt_and_disconnect_retry_drops_stale_input() {
    let _ = nina::test_logging::init_test_logging();
    let dir = fresh_temp_dir("meta-and-disconnect");
    let init = write_ui2_init(&dir, "vim.o.showtabline = 2\n");
    let cfg = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            nvim_args: Some(vec![
                "--clean".into(),
                "-u".into(),
                init.display().to_string(),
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
        "clean",
        "retry",
    );
    let mut session = LiveSession::start(cfg, isolated_spawn_env(&dir, None), Some(recorder));
    assert_eq!(
        session.wait_for_eligibility(Duration::from_secs(5)),
        SessionLifecycle::Active
    );

    let request_paste = |session: &mut LiveSession| {
        let effects = session.send_user_action(UserAction::RequestPaste);
        let [CoreEffect::ClipboardRead { request_id }] = effects.as_slice() else {
            panic!("expected a clipboard read request");
        };
        *request_id
    };
    let mut paste_effects = Vec::new();
    let first = request_paste(&mut session);
    let text = PasteClipboardOutcome::Text("<Esc>界".into());
    let effects = session.complete_paste_clipboard_read(first, text);
    assert_eq!(
        effects,
        [CoreEffect::Paste {
            text: "<Esc>界".into()
        }]
    );
    paste_effects.extend(effects);
    assert!(session.wait_until(Duration::from_secs(5), |s| {
        s.presented_frame().grids.values().any(|g| {
            g.rows_iter().any(|row| {
                row.iter()
                    .map(|c| c.text.as_str())
                    .collect::<String>()
                    .contains("<Esc>界")
            })
        })
    }));

    // Hold a real metadata reply pending across a failed paste and a modal prompt.
    session.set_hold_metadata_replies(true);
    session.send_user_action(UserAction::KeyInput {
        keys: ":enew!<CR>".into(),
    });
    assert!(session.wait_until(Duration::from_secs(5), |s| s.held_metadata_count() > 0));
    let denied = request_paste(&mut session);
    let effects = session.complete_paste_clipboard_read(denied, PasteClipboardOutcome::Failed);
    assert_eq!(
        effects,
        [CoreEffect::PasteClipboardReadFailed { request_id: denied }]
    );
    paste_effects.extend(effects);
    let no_effects: [CoreEffect; 0] = [];
    assert_eq!(
        session.complete_paste_clipboard_read(denied, PasteClipboardOutcome::Failed),
        no_effects
    );

    let superseded = request_paste(&mut session);
    let cancelled = request_paste(&mut session);
    assert_eq!(
        session.complete_paste_clipboard_read(
            superseded,
            PasteClipboardOutcome::Text("superseded".into())
        ),
        no_effects
    );
    assert_eq!(
        session.complete_paste_clipboard_read(cancelled, PasteClipboardOutcome::Cancelled),
        no_effects
    );
    let empty = request_paste(&mut session);
    assert_eq!(
        session.complete_paste_clipboard_read(empty, PasteClipboardOutcome::Empty),
        no_effects
    );
    session.send_user_action(UserAction::KeyInput {
        keys: "inext edit<Esc>:let g:modal_ans = input('MODAL_LIVE: ')<CR>".into(),
    });

    let saw_modal = session.wait_until(Duration::from_secs(5), |s| {
        s.presented_frame().grids.values().any(|g| {
            g.rows_iter().any(|row| {
                let line: String = row.iter().map(|c| c.text.as_str()).collect();
                line.contains("MODAL_LIVE:")
            })
        })
    });
    assert!(
        saw_modal,
        "modal prompt must render while metadata replies are held"
    );

    // Answer modal prompt BEFORE releasing held metadata replies.
    session.send_user_action(UserAction::KeyInput {
        keys: "answered<CR>".into(),
    });
    assert!(session.wait_until(Duration::from_secs(5), |s| {
        s.rpc_call_sync(
            "nvim_get_var",
            vec![Value::Str("modal_ans".into())],
            Duration::from_secs(2),
        )
        .ok()
        .and_then(|v| v.as_string_lossy())
        .as_deref()
            == Some("answered")
    }));
    assert_eq!(
        session
            .rpc_call_sync("nvim_get_current_line", vec![], Duration::from_secs(2))
            .unwrap(),
        Value::Str("next edit".into())
    );
    assert!(session.held_metadata_count() > 0);
    session.set_hold_metadata_replies(false);
    let from_lost_session = request_paste(&mut session);

    // Unexpected child exit with input outstanding -> Disconnected (ChildExited), drops stale input,
    // and retry starts a fresh session without replaying stale input!
    session.kill_owned_child().unwrap();
    assert!(session.wait_until(Duration::from_secs(5), |s| {
        matches!(s.lifecycle(), SessionLifecycle::Disconnected { .. })
    }));
    match session.lifecycle() {
        SessionLifecycle::Disconnected { info } => {
            assert!(matches!(info.cause, DisconnectCause::ChildExited { .. }));
            assert!(!session.presented_frame().editable);
            assert!(session.presented_frame().disconnected.is_some());
        }
        other => panic!("expected Disconnected(ChildExited), got {other:?}"),
    }

    // Input sent while disconnected must be dropped and NEVER replayed on retry.
    session.send_user_action(UserAction::KeyInput {
        keys: "iSTALE_AFTER_CRASH<Esc>".into(),
    });

    let frozen = session.presented_frame_arc();
    session.send_user_action(UserAction::RequestRetry);
    let pending = session.presented_frame();
    assert!(!pending.editable);
    assert_eq!(
        pending.grids.keys().collect::<Vec<_>>(),
        frozen.grids.keys().collect::<Vec<_>>()
    );
    assert_eq!(pending.buffer_metadata, frozen.buffer_metadata);
    assert!(session.core().nvim_version().is_none());
    assert_eq!(pending.flush_index, frozen.flush_index);
    assert_eq!(
        session.wait_for_eligibility(Duration::from_secs(5)),
        SessionLifecycle::Active
    );
    let current = request_paste(&mut session);
    assert_ne!(from_lost_session, current);
    assert_eq!(
        session.complete_paste_clipboard_read(
            from_lost_session,
            PasteClipboardOutcome::Text("stale paste".into())
        ),
        no_effects
    );
    assert_eq!(
        session.complete_paste_clipboard_read(from_lost_session, PasteClipboardOutcome::Failed),
        no_effects
    );
    assert_eq!(
        session.complete_paste_clipboard_read(current, PasteClipboardOutcome::Empty),
        no_effects
    );
    let lines = session
        .rpc_call_sync(
            "nvim_buf_get_lines",
            vec![
                Value::Int(0),
                Value::Int(0),
                Value::Int(-1),
                Value::Bool(true),
            ],
            Duration::from_secs(2),
        )
        .unwrap();
    let first_line = lines.as_array().unwrap()[0].as_str().unwrap();
    assert_eq!(
        first_line, "",
        "stale input from disconnected session must never replay into replacement session"
    );

    let run =
        verify_determinism_and_rebatch_invariance(&session.snapshot_capture().unwrap()).unwrap();
    assert_eq!(
        run.all_effects
            .iter()
            .filter(|e| matches!(e, CoreEffect::AttachUi { .. }))
            .count(),
        2
    );
    assert_eq!(run.final_lifecycle, SessionLifecycleKind::Active);
    assert_eq!(
        run.all_effects
            .into_iter()
            .filter(|effect| matches!(
                effect,
                CoreEffect::Paste { .. } | CoreEffect::PasteClipboardReadFailed { .. }
            ))
            .collect::<Vec<_>>(),
        paste_effects
    );

    // An editor-initiated quit does not go through the native close handler.
    session.send_user_action(UserAction::KeyInput {
        keys: ":qall<CR>".into(),
    });
    assert!(session.wait_until(Duration::from_secs(5), |s| {
        matches!(
            s.lifecycle(),
            SessionLifecycle::ExitedCleanly | SessionLifecycle::Disconnected { .. }
        )
    }));
    assert_eq!(
        session.lifecycle().kind(),
        SessionLifecycleKind::ExitedCleanly
    );
    let run =
        verify_determinism_and_rebatch_invariance(&session.finish_capture().unwrap()).unwrap();
    assert_eq!(run.final_lifecycle, SessionLifecycleKind::ExitedCleanly);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cli_live_session_enforces_ui2_never_persists_by_default_and_replays_opt_in_capture() {
    let dir = fresh_temp_dir("cli-live");
    let init = write_ui2_init(&dir, "");
    let nina_bin = PathBuf::from(env!("CARGO_BIN_EXE_nina"));
    let real_nvim = resolve_real_nvim_path();

    // 1. Without ui2 -> refused cleanly.
    let refused = Command::new(&nina_bin)
        .args([
            "--check",
            "--nvim",
            real_nvim.to_str().unwrap(),
            "--nvim-arg",
            "--clean",
        ])
        .env_clear()
        .env("HOME", &dir)
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("XDG_DATA_HOME", dir.join("data"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .output()
        .unwrap();
    assert!(!refused.status.success());
    let stderr = String::from_utf8(refused.stderr).unwrap();
    assert!(stderr.contains("REFUSED:"), "{stderr}");
    assert!(stderr.contains("ui2 is inactive"), "{stderr}");

    // 2. With ui2 and NO --capture -> succeeds and persists no recording file.
    let ok = Command::new(&nina_bin)
        .args([
            "--check",
            "--nvim",
            real_nvim.to_str().unwrap(),
            "--nvim-arg",
            "--clean",
            "--nvim-arg",
            "-u",
            "--nvim-arg",
            init.to_str().unwrap(),
        ])
        .current_dir(&dir)
        .env_clear()
        .env("HOME", &dir)
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("XDG_DATA_HOME", dir.join("data"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&ok.stdout),
        String::from_utf8_lossy(&ok.stderr)
    );
    let stdout = String::from_utf8(ok.stdout).unwrap();
    assert!(stdout.contains("ELIGIBLE:"), "{stdout}");
    let json_files: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("json"))
        .collect();
    assert!(
        json_files.is_empty(),
        "production launch without --capture must not persist recordings"
    );

    // 3. Opt-in --capture writes a trace that replays offline with rebatch invariance.
    let capture_path = dir.join("session-capture.json");
    let capture_session = |path: &Path| {
        Command::new(&nina_bin)
            .args([
                "--check",
                "--nvim",
                real_nvim.to_str().unwrap(),
                "--nvim-arg",
                "--clean",
                "--nvim-arg",
                "-u",
                "--nvim-arg",
                init.to_str().unwrap(),
                "--capture",
            ])
            .arg(path)
            .env_clear()
            .env("HOME", &dir)
            .env("XDG_CONFIG_HOME", dir.join("config"))
            .env("XDG_DATA_HOME", dir.join("data"))
            .env("XDG_STATE_HOME", dir.join("state"))
            .env("XDG_CACHE_HOME", dir.join("cache"))
            .output()
            .unwrap()
    };
    let captured = capture_session(&capture_path);
    if !cfg!(debug_assertions) {
        assert!(!captured.status.success());
        assert!(String::from_utf8_lossy(&captured.stderr).contains("development build"));
        assert!(!capture_path.exists());
        std::fs::remove_dir_all(&dir).unwrap();
        return;
    }
    assert!(
        captured.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&captured.stderr)
    );
    assert!(capture_path.is_file());

    let replayed = Command::new(&nina_bin)
        .args(["replay", capture_path.to_str().unwrap(), "--check-rebatch"])
        .env_clear()
        .output()
        .unwrap();
    assert!(
        replayed.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&replayed.stdout),
        String::from_utf8_lossy(&replayed.stderr)
    );
    let replay_out = String::from_utf8(replayed.stdout).unwrap();
    assert!(replay_out.contains("PASS:"), "{replay_out}");
    assert!(replay_out.contains("rebatch_checked=true"), "{replay_out}");

    // A directory can never be the capture file, including for privileged test users.
    let failed = capture_session(&dir);
    assert_eq!(failed.status.code(), Some(1));
    let stderr = String::from_utf8(failed.stderr).unwrap();
    assert_eq!(
        stderr.matches("nina::capture::write").count(),
        1,
        "{stderr}"
    );

    // 4. Opt-in JSON file logging writes structured NDJSON without polluting stdout.
    let log_path = dir.join("nina.log.jsonl");
    let logged = Command::new(&nina_bin)
        .args([
            "--check",
            "--nvim",
            real_nvim.to_str().unwrap(),
            "--nvim-arg",
            "--clean",
            "--nvim-arg",
            "-u",
            "--nvim-arg",
            init.to_str().unwrap(),
            "--log",
            "nina=info,nina_core=info",
            "--log-format",
            "json",
            "--log-file",
            log_path.to_str().unwrap(),
        ])
        .env_clear()
        .env("HOME", &dir)
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("XDG_DATA_HOME", dir.join("data"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .output()
        .unwrap();
    assert!(
        logged.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&logged.stderr)
    );
    let logged_stdout = String::from_utf8(logged.stdout).unwrap();
    assert!(logged_stdout.starts_with("ELIGIBLE:"), "{logged_stdout}");
    let log_raw = std::fs::read_to_string(&log_path).unwrap();
    let lines: Vec<serde_json::Value> = log_raw
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("valid NDJSON log record"))
        .collect();
    assert!(
        lines.iter().any(|v| {
            v.get("fields")
                .and_then(|f| f.get("message"))
                .and_then(serde_json::Value::as_str)
                == Some("session eligible with ui2 active")
        }),
        "expected structured eligibility log record in {log_raw}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
