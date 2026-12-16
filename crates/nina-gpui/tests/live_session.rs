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
use nina::session::{LiveSession, SpawnEnv};
use nina_core::config::{CliConfigOverrides, resolve_launch_config_from_parts};
use nina_core::protocol::RefusalReason;
use nina_core::replay::{
    Expectation, Recorder, verify_determinism_and_rebatch_invariance, verify_expectations,
};
use nina_core::state::{
    CoreEffect, DisconnectCause, SessionLifecycle, SessionLifecycleKind, UserAction,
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

fn resolve_real_nvim_path() -> PathBuf {
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("nvim");
            if candidate.is_file() {
                // Skip mise shims which break when HOME/XDG_DATA_HOME are isolated to temp dirs.
                if let Ok(canon) = std::fs::canonicalize(&candidate)
                    && canon.file_name().and_then(|n| n.to_str()) == Some("mise")
                {
                    continue;
                }
                return candidate;
            }
        }
    }
    PathBuf::from("/usr/bin/nvim")
}

fn isolated_spawn_env(root: &Path, path_override: Option<&str>) -> SpawnEnv {
    let mut vars = BTreeMap::new();
    vars.insert("HOME".into(), root.display().to_string());
    vars.insert(
        "XDG_CONFIG_HOME".into(),
        root.join("config").display().to_string(),
    );
    vars.insert(
        "XDG_DATA_HOME".into(),
        root.join("data").display().to_string(),
    );
    vars.insert(
        "XDG_STATE_HOME".into(),
        root.join("state").display().to_string(),
    );
    vars.insert(
        "XDG_CACHE_HOME".into(),
        root.join("cache").display().to_string(),
    );
    vars.insert("LC_ALL".into(), "C.UTF-8".into());
    if let Some(p) = path_override {
        vars.insert("PATH".into(), p.to_string());
    } else {
        let nvim_dir = resolve_real_nvim_path()
            .parent()
            .expect("nvim parent dir")
            .display()
            .to_string();
        vars.insert("PATH".into(), nvim_dir);
    }
    SpawnEnv {
        clear_inherited: true,
        vars,
        remove: vec![
            "NVIM".into(),
            "NVIM_LISTEN_ADDRESS".into(),
            "VIMINIT".into(),
            "EXINIT".into(),
            "VIM".into(),
            "VIMRUNTIME".into(),
        ],
    }
}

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
    cmd.stdin(Stdio::null())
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
    while Instant::now() < deadline {
        if sock.exists() {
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
            reason: RefusalReason::Ui2Inactive { module_loaded, .. },
        } => assert!(!module_loaded, "ui2 should not be loaded"),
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
            reason: RefusalReason::Ui2Unverifiable { .. },
        } => {}
        other => panic!("expected Ui2Unverifiable, got {other:?}"),
    }
    drop(s3);

    let _ = std::fs::remove_dir_all(&dir);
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
            reason: RefusalReason::Ui2Inactive { .. },
        } => {}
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
                    "local group = 'nina.ui2.' .. ...; return vim.fn.exists('#' .. group) == 0"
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

    // Killing server while attached -> Disconnected with ServerStateUnknown (distinct from ChildExited).
    let _ = server_guard.child.kill();
    assert!(s2.wait_until(Duration::from_secs(5), |s| {
        matches!(s.lifecycle(), SessionLifecycle::Disconnected { .. })
    }));
    match s2.lifecycle() {
        SessionLifecycle::Disconnected { info } => match &info.cause {
            DisconnectCause::ServerStateUnknown { endpoint, .. } => {
                assert_eq!(endpoint, &sock.display().to_string());
            }
            DisconnectCause::ChildExited { .. } | DisconnectCause::ChildStatusUnknown { .. } => {
                panic!("expected ServerStateUnknown, got {:?}", info.cause)
            }
        },
        other => panic!("expected Disconnected, got {other:?}"),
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
    assert_eq!(session.lifecycle(), &SessionLifecycle::ExitedCleanly);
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

    // Hold metadata replies pending, open a second buffer (triggering tabline_update + QueryMetadata),
    // and open a modal prompt before releasing any metadata reply.
    session.set_hold_metadata_replies(true);
    session.send_user_action(UserAction::KeyInput {
        keys: ":enew<CR>:let g:modal_ans = input('MODAL_LIVE: ')<CR>".into(),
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
    session.set_hold_metadata_replies(false);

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

    let old_flush = session.presented_frame().flush_index;
    session.send_user_action(UserAction::RequestRetry);
    assert!(session.presented_frame().grids.is_empty());
    assert!(session.presented_frame().buffer_metadata.is_empty());
    assert!(session.core().nvim_version().is_none());
    assert_eq!(session.presented_frame().flush_index, old_flush);
    assert_eq!(
        session.wait_for_eligibility(Duration::from_secs(5)),
        SessionLifecycle::Active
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
    let captured = Command::new(&nina_bin)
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
            capture_path.to_str().unwrap(),
        ])
        .env_clear()
        .env("HOME", &dir)
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("XDG_DATA_HOME", dir.join("data"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .output()
        .unwrap();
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
