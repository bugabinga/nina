//! Live checks for the Nvim entry points to Nina's sidebar focus (`NINA-SPEC-YFWXLKEE`):
//! `:NinaSidebar` and `require('nina').sidebar.focus()` from user mappings.
#![cfg(unix)]
#![expect(
    clippy::unwrap_used,
    reason = "live fixture failures should stop the integration test"
)]

use std::collections::BTreeMap;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use nina::msgpack::Value;
use nina::rpc::RpcClient;
use nina::session::LiveSession;
use nina_core::config::{CliConfigOverrides, ResolvedConfig, resolve_launch_config_from_parts};
use nina_core::replay::{Recorder, replay_capture};
use nina_core::state::{CoreInput, SessionLifecycle, UserAction};

#[path = "../../../tests/support/nvim.rs"]
mod test_nvim;
use test_nvim::{isolated_spawn_env, resolve_real_nvim_path};

const WAIT: Duration = Duration::from_secs(5);
/// Long enough for a stray notification to round-trip through Nvim and the reader thread.
const SETTLE: Duration = Duration::from_millis(300);
const UI2: &str = "vim.api.nvim_create_autocmd('UIEnter', { once = true, callback = function()
  require('vim._core.ui2').enable({})
end })
";
const BRIDGE_READY: &str = "return package.loaded['nina.sidebar.bridge'] ~= nil";
const TARGETS: &str = "local b = package.loaded['nina.sidebar.bridge']
return b and #b.targets() or 0";
// ui2 creates its own hidden buffers and floats lazily, so compare the user's layout only.
const LAYOUT: &str = "local api = vim.api
local bufs = vim.tbl_filter(function(b) return vim.bo[b].buflisted end, api.nvim_list_bufs())
local wins = vim.tbl_filter(function(w)
  return api.nvim_win_get_config(w).relative == ''
end, api.nvim_list_wins())
return { bufs, wins, api.nvim_list_tabpages() }";

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn temp_dir(label: &str) -> TempDir {
    let dir = std::env::temp_dir().join(format!(
        "nina-bridge-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&dir).unwrap();
    TempDir(dir)
}

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn lua(session: &LiveSession, code: &str) -> Value {
    session
        .rpc_call_sync(
            "nvim_exec_lua",
            vec![Value::Str(code.into()), Value::Array(vec![])],
            WAIT,
        )
        .unwrap()
}

fn raw_lua(rpc: &RpcClient, code: &str) -> Value {
    rpc.call_sync(
        "nvim_exec_lua",
        vec![Value::Str(code.into()), Value::Array(vec![])],
        WAIT,
    )
    .unwrap()
}

fn focused(session: &LiveSession) -> bool {
    session.presented_frame().sidebar_focus.focused.is_some()
}

/// Pumps events for a short while and reports whether the sidebar ever took focus.
fn stays_unfocused(session: &mut LiveSession) -> bool {
    !session.wait_until(SETTLE, focused)
}

fn wait_for_lua(session: &mut LiveSession, code: &str, expected: &Value) -> bool {
    session.wait_until(WAIT, |s| &lua(s, code) == expected)
}

/// Nvim encodes non-negative integers as msgpack unsigned values.
fn wait_for_count(session: &mut LiveSession, code: &str, expected: u64) -> bool {
    session.wait_until(WAIT, |s| lua(s, code).as_u64() == Some(expected))
}

fn owned_config(init: &Path) -> ResolvedConfig {
    resolve_launch_config_from_parts(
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
    .unwrap()
}

fn start_owned(root: &Path, init: &str) -> LiveSession {
    let _ = nina::test_logging::init_test_logging();
    let path = root.join("init.lua");
    std::fs::write(&path, format!("{UI2}{init}")).unwrap();
    let mut session = LiveSession::start(owned_config(&path), isolated_spawn_env(root, None), None);
    assert_eq!(session.wait_for_eligibility(WAIT), SessionLifecycle::Active);
    assert!(wait_for_lua(&mut session, BRIDGE_READY, &Value::Bool(true)));
    session
}

fn attach(socket: &Path, root: &Path, record: bool) -> LiveSession {
    let config = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            server: Some(socket.to_string_lossy().into_owned()),
            ..Default::default()
        },
        &BTreeMap::new(),
        None,
    )
    .unwrap();
    let recorder =
        record.then(|| Recorder::new(config.launch_mode(), 80, 24, "clean+ui2", "sidebar bridge"));
    let mut session = LiveSession::start(config, isolated_spawn_env(root, None), recorder);
    assert_eq!(session.wait_for_eligibility(WAIT), SessionLifecycle::Active);
    assert!(wait_for_lua(&mut session, BRIDGE_READY, &Value::Bool(true)));
    session
}

#[test]
fn clean_and_configured_owned_sessions_focus_by_command_and_user_mapping() {
    let dir = temp_dir("owned");
    let mut clean = start_owned(&dir.0, "");
    assert_eq!(lua(&clean, "return vim.g.nina ~= nil"), Value::Bool(true));
    let layout = lua(&clean, LAYOUT);
    clean.send_user_action(UserAction::KeyInput {
        keys: ":NinaSidebar<CR>".into(),
    });
    assert!(clean.wait_until(WAIT, focused));
    assert_eq!(lua(&clean, LAYOUT), layout, "no scratch buffers or windows");
    drop(clean);

    // The example from the spec: a user mapping, opt-in through vim.g.nina.
    let mut configured = start_owned(
        &dir.0,
        "vim.g.mapleader = ' '
if vim.g.nina then
  vim.keymap.set('n', '<leader>b', function()
    require('nina').sidebar.focus()
  end, { desc = 'Focus Nina sidebar' })
end
",
    );
    assert_eq!(
        lua(&configured, "return vim.fn.maparg('<Space>b', 'n') ~= ''"),
        Value::Bool(true)
    );
    configured.send_user_action(UserAction::KeyInput {
        keys: "<Space>b".into(),
    });
    assert!(configured.wait_until(WAIT, focused));
}

#[test]
fn sidebar_opens_on_first_command_after_write() {
    let dir = temp_dir("write");
    let mut session = start_owned(&dir.0, "vim.o.cmdheight = 0");
    let file = dir.0.join("note.txt");
    let visible = |s: &LiveSession, win: Option<i64>| {
        win.is_some_and(|win| {
            s.presented_frame()
                .placements
                .values()
                .any(|p| p.win == win)
        })
    };
    session
        .rpc_call_sync(
            "nvim_buf_set_name",
            vec![Value::Uint(0), Value::Str(file.display().to_string())],
            WAIT,
        )
        .unwrap();
    session.send_user_action(UserAction::KeyInput {
        keys: "ix<Esc>:write<CR>".into(),
    });
    assert!(session.wait_until(WAIT, |s| {
        let frame = s.presented_frame();
        frame.mode == "normal"
            && visible(s, frame.ui2_windows.command)
            && std::fs::read(&file).is_ok_and(|bytes| bytes == b"x\n")
    }));

    // Enter separately so ui2 moves the write message into its dialog window.
    session.send_user_action(UserAction::KeyInput {
        keys: ":NinaSidebar".into(),
    });
    assert!(session.wait_until(WAIT, |s| visible(s, s.presented_frame().ui2_windows.dialog)));
    session.send_user_action(UserAction::KeyInput {
        keys: "<CR>".into(),
    });
    assert!(session.wait_until(WAIT, focused));
}

#[test]
fn deleting_a_hidden_picker_target_cancels_without_another_editor_key() {
    use nina_core::presentation::sidebar::SidebarTarget;
    use nina_core::state::SidebarKey;

    let dir = temp_dir("delete");
    let mut session = start_owned(&dir.0, "");
    lua(
        &session,
        "vim.cmd('badd target.rs'); vim.cmd('badd neighbor.rs')",
    );
    let target = lua(&session, "return vim.fn.bufnr('target.rs')")
        .as_i64()
        .unwrap();
    assert!(session.wait_until(WAIT, |s| s.presented_frame().tabline.buffers.len() == 3));
    lua(&session, "require('nina').sidebar.focus()");
    assert!(session.wait_until(WAIT, focused));
    session.send_user_action(UserAction::SidebarKey {
        key: SidebarKey::Down,
    });
    assert_eq!(
        session.presented_frame().sidebar_focus.focused,
        Some(SidebarTarget::Buffer(target))
    );
    lua(
        &session,
        "vim.api.nvim_buf_delete(vim.fn.bufnr('target.rs'), {force=true})",
    );
    assert!(
        session.wait_until(WAIT, |s| !focused(s)
            && s.presented_frame().tabline.buffers.len() == 2),
        "deleting an inactive buffer must invalidate the picker while Nvim is idle"
    );
    let effects = session.send_user_action(UserAction::SidebarKey {
        key: SidebarKey::Enter,
    });
    assert_eq!(effects, []);
}

#[test]
fn focus_request_without_a_sidebar_item_reports_it() {
    let dir = temp_dir("no-item");
    let mut session = start_owned(&dir.0, "");
    session.send_user_action(UserAction::KeyInput {
        keys: ":help<CR>".into(),
    });
    // Help is unlisted, and with one tab 'showtabline'=1 hides the only card.
    let no_item = |s: &LiveSession| {
        let frame = s.presented_frame();
        frame.mode == "normal"
            && frame.tabline.current_buffer == 6
            && frame
                .tabline
                .buffers
                .iter()
                .all(|buffer| buffer.buffer != frame.tabline.current_buffer)
            && frame.sidebar_tabs().is_empty()
    };
    assert!(session.wait_until(WAIT, no_item), "precondition");
    assert_eq!(lua(&session, "return vim.bo.buflisted"), Value::Bool(false));
    assert_eq!(
        lua(&session, "return require('nina').sidebar.focus()"),
        Value::Bool(true)
    );
    assert!(stays_unfocused(&mut session));
    let reported = "return vim.api.nvim_exec2('messages', {output=true}).output
:find('No sidebar card for the current buffer or tab. Nothing focused.', 1, true) ~= nil";
    assert!(wait_for_lua(&mut session, reported, &Value::Bool(true)));

    // Once the current buffer has a row, the same request focuses it and reports nothing new.
    lua(&session, "vim.cmd('buffer 1')");
    assert!(session.wait_until(WAIT, |s| s.presented_frame().tabline.current_buffer == 1));
    let before = lua(
        &session,
        "return vim.api.nvim_exec2('messages', {output=true}).output",
    );
    assert_eq!(
        lua(&session, "return require('nina').sidebar.focus()"),
        Value::Bool(true)
    );
    assert!(session.wait_until(WAIT, focused));
    let history = "return vim.api.nvim_exec2('messages', {output=true}).output";
    assert!(!session.wait_until(SETTLE, |s| lua(s, history) != before));
}

#[test]
fn active_prompt_keeps_the_keyboard() {
    let dir = temp_dir("prompt");
    let mut session = start_owned(&dir.0, "");
    session.send_user_action(UserAction::KeyInput {
        keys: ":let g:answer = confirm('Keep?', \"&Yes\\n&No\")<CR>".into(),
    });
    // A confirm() prompt reports `r?` without `blocking`.
    let prompting = |s: &LiveSession| {
        s.rpc_call_sync("nvim_get_mode", vec![], WAIT)
            .unwrap()
            .map_get("mode")
            .and_then(Value::as_str)
            == Some("r?")
    };
    assert!(session.wait_until(WAIT, prompting));
    // Nvim runs RPC requests while the prompt waits, as it would a timer or autocmd.
    assert_eq!(
        lua(&session, "return require('nina').sidebar.focus()"),
        Value::Bool(false)
    );
    assert!(stays_unfocused(&mut session));
    session.send_user_action(UserAction::KeyInput { keys: "n".into() });
    assert!(wait_for_count(&mut session, "return vim.g.answer", 2));
    assert!(stays_unfocused(&mut session));
    assert_eq!(
        lua(&session, "return require('nina').sidebar.focus()"),
        Value::Bool(true)
    );
    assert!(session.wait_until(WAIT, focused));
}

#[test]
fn existing_command_and_module_are_preserved() {
    let dir = temp_dir("preserve");
    let mut mine = start_owned(
        &dir.0,
        "vim.api.nvim_create_user_command('NinaSidebar', 'let g:mine = 1', {})\n",
    );
    let definition = "return vim.api.nvim_get_commands({ builtin = false }).NinaSidebar.definition";
    assert_eq!(lua(&mine, definition).as_str(), Some("let g:mine = 1"));
    mine.send_user_action(UserAction::KeyInput {
        keys: ":NinaSidebar<CR>".into(),
    });
    assert!(wait_for_count(&mut mine, "return vim.g.mine", 1));
    assert!(stays_unfocused(&mut mine));
    lua(&mine, "require('nina').sidebar.focus()");
    assert!(mine.wait_until(WAIT, focused));
    drop(mine);

    let plugin = dir.0.join("plugin");
    std::fs::create_dir_all(plugin.join("lua")).unwrap();
    std::fs::write(plugin.join("lua/nina.lua"), "return { mine = true }\n").unwrap();
    let mut module = start_owned(
        &dir.0,
        &format!("vim.opt.rtp:prepend({:?})\n", plugin.display().to_string()),
    );
    assert_eq!(
        lua(&module, "return require('nina').mine"),
        Value::Bool(true)
    );
    module.send_user_action(UserAction::KeyInput {
        keys: ":NinaSidebar<CR>".into(),
    });
    assert!(module.wait_until(WAIT, focused));
}

#[test]
fn detachable_editor_survives_the_original_view() {
    let dir = temp_dir("detachable");
    let mut session = start_owned(&dir.0, "");
    let endpoint = lua(&session, "return vim.v.servername");
    let socket = UnixStream::connect(endpoint.as_str().unwrap()).unwrap();
    let peer = RpcClient::start(socket.try_clone().unwrap(), socket);
    let dirty = "return vim.bo.modified and vim.api.nvim_get_current_line() == 'retain'";
    raw_lua(&peer, "vim.api.nvim_set_current_line('retain')");
    assert_eq!(raw_lua(&peer, dirty), Value::Bool(true));
    // :detach closes the embedded channel but leaves the modified editor alive.
    // Retry owns a new process, never the old process's edits or sidebar bridge.
    session.send_user_action(UserAction::KeyInput {
        keys: ":detach<CR>".into(),
    });
    let disconnected = session.wait_until(WAIT, |s| {
        matches!(s.lifecycle(), SessionLifecycle::Disconnected { .. })
    });
    session.send_user_action(UserAction::RequestRetry);
    let replacement = session.wait_for_eligibility(WAIT);
    let retained = peer.call_sync(
        "nvim_exec_lua",
        vec![Value::Str(dirty.into()), Value::Array(vec![])],
        WAIT,
    );
    let targets = peer.call_sync(
        "nvim_exec_lua",
        vec![Value::Str(TARGETS.into()), Value::Array(vec![])],
        WAIT,
    );
    let _ = peer.call_sync("nvim_command", vec![Value::Str("qall!".into())], WAIT);
    assert!(disconnected);
    assert_eq!(replacement, SessionLifecycle::Active);
    assert_eq!(retained.unwrap(), Value::Bool(true));
    assert_eq!(targets.unwrap().as_u64(), Some(0));
    assert_eq!(lua(&session, dirty), Value::Bool(false));
}

#[test]
fn attached_sessions_focus_only_a_unique_nina_and_clean_up_on_detach() {
    let dir = temp_dir("attach");
    let socket = dir.0.join("server.sock");
    let init = dir.0.join("init.lua");
    std::fs::write(&init, UI2).unwrap();
    let env = isolated_spawn_env(&dir.0, None);
    let mut command = Command::new(resolve_real_nvim_path());
    command
        .args(["--clean", "--headless", "--listen"])
        .arg(&socket)
        .arg("-u")
        .arg(&init)
        .args(["-c", "call writefile([], 'server.ready')"])
        .current_dir(&dir.0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_clear()
        .envs(&env.vars);
    let _server = Server(command.spawn().unwrap());
    let deadline = Instant::now() + WAIT;
    // bind creates the socket path before listen accepts connections.
    let ready = socket.with_extension("ready");
    while !ready.exists() {
        assert!(Instant::now() < deadline, "Nvim did not finish setup");
        std::thread::sleep(Duration::from_millis(10));
    }
    // A plain RPC client is not a UI and must never become a focus target.
    let stream = UnixStream::connect(&socket).unwrap();
    let observer = RpcClient::start(stream.try_clone().unwrap(), stream);
    let layout = raw_lua(&observer, LAYOUT);
    let installed = "return vim.api.nvim_get_commands({ builtin = false }).NinaSidebar ~= nil";
    assert_eq!(raw_lua(&observer, installed), Value::Bool(false));

    let mut first = attach(&socket, &dir.0, true);
    assert_eq!(raw_lua(&observer, installed), Value::Bool(true));
    raw_lua(&observer, "vim.cmd.NinaSidebar()");
    assert!(first.wait_until(WAIT, focused));
    first.send_user_action(UserAction::SidebarFocusToggle);
    assert!(!focused(&first));

    let mut second = attach(&socket, &dir.0, false);
    assert!(wait_for_count(&mut first, TARGETS, 2));
    let focus = "return require('nina').sidebar.focus()";
    assert_eq!(raw_lua(&observer, focus), Value::Bool(false));
    raw_lua(&observer, "vim.cmd.NinaSidebar()");
    assert!(stays_unfocused(&mut first));
    assert!(stays_unfocused(&mut second));

    drop(second);
    assert!(wait_for_count(&mut first, TARGETS, 1));
    assert_eq!(raw_lua(&observer, focus), Value::Bool(true));
    assert!(first.wait_until(WAIT, focused));

    let capture = first.snapshot_capture().unwrap();
    assert!(capture.inputs.iter().any(|input| matches!(
        input,
        CoreInput::UserAction {
            action: UserAction::SidebarFocusRequest
        }
    )));
    let replay = replay_capture(&capture);
    assert_eq!(
        replay.final_frame.sidebar_focus,
        first.presented_frame().sidebar_focus
    );
    assert_eq!(replay, replay_capture(&capture));
    drop(first);

    let leftovers = "return {
  vim.api.nvim_get_commands({ builtin = false }).NinaSidebar ~= nil,
  package.loaded.nina ~= nil,
  package.loaded['nina.sidebar.bridge'] ~= nil,
  #vim.api.nvim_list_uis(),
}";
    let clean = Value::Array(vec![
        Value::Bool(false),
        Value::Bool(false),
        Value::Bool(false),
        Value::Uint(0),
    ]);
    let deadline = Instant::now() + WAIT;
    while raw_lua(&observer, leftovers) != clean && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(raw_lua(&observer, leftovers), clean);
    assert_eq!(
        raw_lua(&observer, LAYOUT),
        layout,
        "no buffers or windows left behind"
    );

    let mut again = attach(&socket, &dir.0, false);
    assert_eq!(raw_lua(&observer, focus), Value::Bool(true));
    assert!(again.wait_until(WAIT, focused));
}
