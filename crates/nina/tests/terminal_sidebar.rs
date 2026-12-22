//! Live acceptance checks for the embedded Nvim terminal subscription.
#![cfg(unix)]
#![expect(
    clippy::unwrap_used,
    reason = "live fixture failures should stop the integration test"
)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use nina::msgpack::Value;
use nina::session::LiveSession;
use nina_core::config::{CliConfigOverrides, resolve_launch_config_from_parts};
use nina_core::presentation::sidebar::SidebarLayout;
use nina_core::replay::{Recorder, replay_capture, verify_determinism_and_rebatch_invariance};
use nina_core::state::{SessionLifecycle, UserAction};
use nina_core::terminal::{Command as ShellCommand, Job, Progress};

#[path = "../../../tests/support/nvim.rs"]
mod test_nvim;
use test_nvim::{isolated_spawn_env, resolve_real_nvim_path};

const WAIT: Duration = Duration::from_secs(5);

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

fn shell(session: &LiveSession, job: i64, text: &str) {
    lua(
        session,
        "local job, text = ...; vim.api.nvim_chan_send(job, text .. '\\n')",
        vec![Value::Int(job), Value::Str(text.into())],
    );
}

// Delete from the observed progress event, not an unrelated later RPC that
// might arrive after the progress timer. An independent terminal then supplies
// a positive control for delivery of the next batch.
fn check_pending_progress_removal(session: &mut LiveSession, buffer: i64) {
    use nina_core::state::{AsyncCompletion, CoreInput};
    use nina_core::terminal::TerminalUpdate;

    lua(
        session,
        r"
local a, old = vim.api, ...
a.nvim_create_autocmd('TermRequest', {buffer=old, callback=function(ev)
  if not ev.data.sequence:find('9;4;1;66', 1, true) then return end
  vim.schedule(function()
    a.nvim_buf_delete(old, {force=true})
    local next_buf = a.nvim_create_buf(true, false)
    a.nvim_buf_set_name(next_buf, 'review')
    local chan = a.nvim_open_term(next_buf, {})
    a.nvim_chan_send(chan, '\027]9;4;1;42\007')
  end)
end})
a.nvim_chan_send(vim.g.review_channel, '\027]9;4;1;66\007')
",
        vec![Value::Int(buffer)],
    );
    assert!(session.wait_until(WAIT, |s| {
        let terminals = &s.presented_frame().terminals;
        !terminals.contains_key(&buffer)
            && terminals
                .values()
                .any(|t| t.progress == Some(Progress::Percent(42)))
    }));
    let capture = session.snapshot_capture().unwrap();
    assert!(
        !capture.inputs.iter().any(|input| matches!(input,
            CoreInput::AsyncCompletion { completion: AsyncCompletion::Terminal {
                buffer: handle, update: TerminalUpdate::Progress(_)
            }} if *handle == buffer
        )),
        "deleted terminal emitted queued progress"
    );
}

// Final state alone cannot distinguish a notification that overtook progress.
fn check_progress_order(session: &mut LiveSession, job: i64, buffer: i64) {
    use nina_core::state::{AsyncCompletion, CoreInput};
    use nina_core::terminal::TerminalUpdate;

    let start = session.snapshot_capture().unwrap().inputs.len();
    shell(
        session,
        job,
        r"printf '\033]9;4;1;41\007\033]9;review needs a visit\007\033]9;4;1;43\007'",
    );
    assert!(session.wait_until(WAIT, |s| {
        let t = &s.presented_frame().terminals[&buffer];
        t.unread && t.progress == Some(Progress::Percent(43))
    }));
    let capture = session.snapshot_capture().unwrap();
    let updates: Vec<_> = capture.inputs[start..]
        .iter()
        .filter_map(|input| match input {
            CoreInput::AsyncCompletion {
                completion:
                    AsyncCompletion::Terminal {
                        buffer: handle,
                        update,
                    },
            } if *handle == buffer
                && matches!(
                    update,
                    TerminalUpdate::Attention | TerminalUpdate::Progress(_)
                ) =>
            {
                Some(update.clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        updates,
        [
            TerminalUpdate::Progress(Some(Progress::Percent(41))),
            TerminalUpdate::Attention,
            TerminalUpdate::Progress(Some(Progress::Percent(43))),
        ]
    );
}

#[test]
fn terminal_sidebar_observes_existing_new_exited_and_removed_jobs() {
    let root = std::env::temp_dir().join(format!("nina-terminals-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let init = root.join("init.lua");
    let socket = root.join("server.sock");
    std::fs::write(
        &init,
        r"
vim.api.nvim_create_autocmd('UIEnter', { once=true, callback=function()
  require('vim._core.ui2').enable({})
end })
vim.o.showtabline = 2
vim.o.hidden = true
vim.cmd('file ordinary')
vim.cmd('enew')
vim.g.existing_job = vim.fn.jobstart({'/bin/sh'}, {term=true})
vim.g.existing_buffer = vim.api.nvim_get_current_buf()
vim.cmd('tab split')
vim.cmd('tab split')
vim.cmd('tabfirst')
vim.cmd('buffer ordinary')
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
    let server = Server(command.spawn().unwrap(), root);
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
        "terminal sidebar",
    );
    let mut session = LiveSession::start(config.clone(), env.clone(), Some(recorder));
    assert_eq!(session.wait_for_eligibility(WAIT), SessionLifecycle::Active);
    let existing = lua(&session, "return vim.g.existing_buffer", vec![])
        .as_i64()
        .unwrap();
    assert!(session.wait_until(WAIT, |s| {
        s.presented_frame()
            .terminals
            .get(&existing)
            .is_some_and(|t| t.job == Job::Live)
    }));

    let created = lua(
        &session,
        r#"
vim.cmd('enew')
local job = vim.fn.jobstart({'/bin/sh'}, {term=true})
local buf = vim.api.nvim_get_current_buf()
vim.cmd('buffer ordinary')
vim.api.nvim_chan_send(job, ":; printf '\\033]2;review\\007'\n")
return {buf, job}"#,
        vec![],
    );
    let fields = created.as_array().unwrap();
    let (buffer, job) = (fields[0].as_i64().unwrap(), fields[1].as_i64().unwrap());
    assert!(session.wait_until(WAIT, |s| {
        s.presented_frame()
            .terminals
            .get(&buffer)
            .is_some_and(|t| t.job == Job::Live && t.title.as_deref() == Some("review"))
    }));

    shell(
        &session,
        job,
        concat!(
            r"printf '\033]7;file:///work/two%%20words\007\033]133;A\007'; ",
            "echo 'exit 9 / progress 88% / attention'",
        ),
    );
    assert!(
        session.wait_until(WAIT, |s| s
            .presented_frame()
            .terminals
            .get(&buffer)
            .is_some_and(|t| t.directory.as_deref() == Some("/work/two words")
                && t.job == Job::Live
                && t.command == ShellCommand::Unknown
                && t.progress.is_none()
                && !t.unread)),
        "terminal facts: {:?}",
        session.presented_frame().terminals.get(&buffer)
    );
    assert_ne!(
        lua(&session, "return vim.fn.getcwd()", vec![]).as_str(),
        Some("/work/two words")
    );
    shell(
        &session,
        job,
        concat!(
            r#"printf '\033]133;C\007'; i=0; while [ "$i" -le 100 ]; do "#,
            r#"printf '\033]9;4;1;%s\007' "$i"; i=$((i+1)); done"#,
        ),
    );
    session.send_user_action(UserAction::KeyInput {
        keys: "ikeep this edit<Esc>:write<CR>".into(),
    });
    assert!(session.wait_until(WAIT, |s| {
        s.presented_frame().terminals.get(&buffer).is_some_and(|t| {
            t.command == ShellCommand::Running && t.progress == Some(Progress::Percent(100))
        }) && std::fs::read(server.1.join("ordinary"))
            .is_ok_and(|bytes| bytes == b"keep this edit\n")
    }));
    for (signal, expected) in [
        (r"printf '\033]9;4;3\007'", Some(Progress::Indeterminate)),
        (r"printf '\033]9;4;4\007'", Some(Progress::Paused(None))),
        (
            r"printf '\033]9;4;2;73\007'",
            Some(Progress::Error(Some(73))),
        ),
        (r"printf '\033]9;4;0\007'", None),
    ] {
        shell(&session, job, signal);
        assert!(
            session.wait_until(WAIT, |s| s.presented_frame().terminals[&buffer].progress
                == expected)
        );
    }
    // Join after C. The live job alone cannot establish command history.
    let recorder = Recorder::new(config.launch_mode(), 80, 24, "clean+ui2", "mid-command");
    let mut joined = LiveSession::start(config.clone(), env.clone(), Some(recorder));
    assert_eq!(joined.wait_for_eligibility(WAIT), SessionLifecycle::Active);
    assert!(joined.wait_until(WAIT, |s| {
        s.presented_frame()
            .terminals
            .get(&buffer)
            .is_some_and(|t| t.job == Job::Live)
    }));
    assert_eq!(
        joined.presented_frame().terminals[&buffer].command,
        ShellCommand::Unknown
    );
    let other = lua(&session, "return vim.g.existing_job", vec![])
        .as_i64()
        .unwrap();
    shell(
        &session,
        other,
        // Bare D, then aborted input (B → D without C). Neither reports a
        // command result. The directory update fences both observations.
        concat!(
            r"printf '\033]133;D\007\033]133;A\007\033]133;B\007",
            r"\033]133;D;0\007\033]7;file:///other\007'",
        ),
    );
    assert!(joined.wait_until(WAIT, |s| {
        s.presented_frame().terminals[&existing]
            .directory
            .as_deref()
            == Some("/other")
    }));
    assert_eq!(
        joined.presented_frame().terminals[&existing].command,
        ShellCommand::Unknown
    );
    // ConEmu's OSC 9;12 marks a prompt: a numeric control, never a message. The directory
    // update fences it; a text payload is the positive control.
    shell(
        &session,
        other,
        r"printf '\033]9;12\007\033]7;file:///controls\007'",
    );
    assert!(session.wait_until(WAIT, |s| {
        s.presented_frame().terminals[&existing]
            .directory
            .as_deref()
            == Some("/controls")
    }));
    assert!(!session.presented_frame().terminals[&existing].unread);
    check_progress_order(&mut session, other, existing);
    shell(
        &session,
        job,
        r#"false; printf '\033]133;D;%s\007\033]777;notify;build;failed\007' "$?""#,
    );
    assert!(session.wait_until(WAIT, |s| {
        s.presented_frame().terminals.get(&buffer).is_some_and(|t| {
            t.job == Job::Live
                && t.command == ShellCommand::Finished(Some(1))
                && t.progress.is_none()
                && t.unread
        })
    }));

    assert!(joined.wait_until(WAIT, |s| s.presented_frame().terminals[&buffer].unread));
    let observed = &joined.presented_frame().terminals;
    assert_eq!(observed[&buffer].command, ShellCommand::Finished(Some(1)));
    assert_eq!(observed[&buffer].job, Job::Live);
    assert_eq!(observed[&existing].command, ShellCommand::Unknown);
    let replay =
        verify_determinism_and_rebatch_invariance(&joined.snapshot_capture().unwrap()).unwrap();
    assert_eq!(&replay.final_frame.terminals, observed);
    joined.send_user_action(UserAction::RequestClose);
    assert_eq!(*joined.lifecycle(), SessionLifecycle::Detached);

    // A later attachment can recover the title and live job, not the first
    // attachment's command, progress, directory or unread notification history.
    let mut late = LiveSession::start(config, env, None);
    assert_eq!(late.wait_for_eligibility(WAIT), SessionLifecycle::Active);
    assert!(late.wait_until(WAIT, |s| {
        s.presented_frame()
            .terminals
            .get(&buffer)
            .is_some_and(|t| t.job == Job::Live && t.title.as_deref() == Some("review"))
    }));
    let recovered = &late.presented_frame().terminals[&buffer];
    assert_eq!(recovered.command, ShellCommand::Unknown);
    assert!(!recovered.unread && recovered.progress.is_none() && recovered.directory.is_none());
    late.send_user_action(UserAction::RequestClose);
    assert_eq!(*late.lifecycle(), SessionLifecycle::Detached);

    lua(
        &session,
        "vim.o.hidden = false; vim.bo.modified = true",
        vec![],
    );
    session.send_user_action(UserAction::SelectBuffer { buffer });
    // A round trip after selection proves Nvim has attempted the refused switch.
    assert_eq!(
        lua(&session, "return vim.api.nvim_get_current_buf()", vec![]).as_i64(),
        Some(1)
    );
    assert!(session.presented_frame().terminals[&buffer].unread);
    lua(&session, "vim.o.hidden = true", vec![]);

    let layout = SidebarLayout::build(session.presented_frame(), 750.0, 0.0, 14.0);
    assert_eq!(
        layout
            .buffers
            .iter()
            .map(|b| (b.buffer, b.terminal.is_some()))
            .collect::<Vec<_>>(),
        vec![(1, false), (existing, true), (buffer, true)]
    );
    session.send_user_action(UserAction::SelectBuffer { buffer: existing });
    assert!(
        session.wait_until(WAIT, |s| s.presented_frame().tabline.current_buffer
            == existing)
    );
    session.send_user_action(UserAction::SelectBuffer { buffer });
    assert!(
        session.wait_until(WAIT, |s| s.presented_frame().tabline.current_buffer
            == buffer
            && !s.presented_frame().terminals[&buffer].unread)
    );
    assert_eq!(
        session.presented_frame().terminals[&buffer].command,
        ShellCommand::Finished(Some(1))
    );
    shell(
        &session,
        job,
        r#"printf '\033]133;C\007'; true; printf '\033]133;D;%s\007' "$?""#,
    );
    assert!(session.wait_until(WAIT, |s| {
        s.presented_frame()
            .terminals
            .get(&buffer)
            .is_some_and(|t| t.job == Job::Live && t.command == ShellCommand::Finished(Some(0)))
    }));
    shell(&session, job, r"printf '\033]9;4;1;92\007'; exit 7");
    assert!(session.wait_until(WAIT, |s| {
        s.presented_frame()
            .terminals
            .get(&buffer)
            .is_some_and(|t| t.job == Job::Exited(7) && t.progress.is_none())
    }));
    lua(
        &session,
        "vim.api.nvim_buf_delete(..., {force=true})",
        vec![Value::Int(buffer)],
    );
    assert!(session.wait_until(WAIT, |s| {
        !s.presented_frame().terminals.contains_key(&buffer)
            && !s
                .presented_frame()
                .tabline
                .buffers
                .iter()
                .any(|b| b.buffer == buffer)
    }));
    let replacement = lua(
        &session,
        r"
local b = vim.api.nvim_create_buf(true, false)
vim.api.nvim_buf_set_name(b, 'review')
vim.g.review_channel = vim.api.nvim_open_term(b, {})
return b
",
        vec![],
    )
    .as_i64()
    .unwrap();
    assert!(session.wait_until(WAIT, |s| {
        s.presented_frame().terminals.contains_key(&replacement)
    }));
    assert_eq!(
        session.presented_frame().terminals[&replacement],
        nina_core::terminal::TerminalState::default()
    );

    check_pending_progress_removal(&mut session, replacement);

    let short_job = lua(
        &session,
        r"
vim.cmd('enew')
vim.fn.jobstart({'/bin/sh', '-c', 'exit 0'}, {term=true})
return vim.api.nvim_get_current_buf()
",
        vec![],
    )
    .as_i64()
    .unwrap();
    assert!(session.wait_until(WAIT, |s| {
        s.presented_frame()
            .terminals
            .get(&short_job)
            .is_some_and(|t| t.job == Job::Exited(0))
    }));

    let capture = session.snapshot_capture().unwrap();
    let replay = verify_determinism_and_rebatch_invariance(&capture).unwrap();
    assert_eq!(
        replay.final_frame.terminals,
        session.presented_frame().terminals
    );
    assert!(
        replay
            .steps
            .iter()
            .filter_map(|s| s.retained_frame.as_ref())
            .any(|frame| frame
                .terminals
                .get(&buffer)
                .is_some_and(|t| t.command == ShellCommand::Finished(Some(1)) && t.unread))
    );
    assert_eq!(replay, replay_capture(&capture));
    assert!(replay.steps.iter().any(|step| {
        step.retained_frame.as_ref().is_some_and(|frame| {
            frame.terminals.get(&buffer).is_some_and(|t| {
                t.command == ShellCommand::Running && t.progress == Some(Progress::Percent(100))
            })
        })
    }));
    assert_eq!(
        lua(
            &session,
            "return vim.api.nvim_buf_get_lines(1, 0, -1, false)[1]",
            vec![]
        )
        .as_str(),
        Some("keep this edit")
    );
}
