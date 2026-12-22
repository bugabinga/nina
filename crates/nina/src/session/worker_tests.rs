//! Real worker threads and socket traffic with deterministic failure injection.

#![expect(clippy::unwrap_used, reason = "worker failure fixtures")]

use std::collections::BTreeMap;
use std::io::Read;
use std::net::TcpListener;
use std::os::unix::net::UnixStream;
use std::sync::mpsc;

use nina_core::config::{CliConfigOverrides, resolve_launch_config_from_parts};
use nina_core::protocol::RedrawEvent;
use nina_core::replay::verify_determinism_and_rebatch_invariance;

use super::*;

const WAIT: Duration = Duration::from_secs(3);

fn attach_config(endpoint: &str) -> ResolvedConfig {
    resolve_launch_config_from_parts(
        &CliConfigOverrides {
            server: Some(endpoint.into()),
            columns: Some("40".into()),
            lines: Some("10".into()),
            ..Default::default()
        },
        &BTreeMap::new(),
        None,
    )
    .unwrap()
}

fn refusal(session: &LiveSession, resource: &str, worker: SessionWorker, failure: WorkerFailure) {
    assert_eq!(
        session.lifecycle(),
        &SessionLifecycle::Refused {
            reason: RefusalReason::WorkerFailed {
                session: resource.into(),
                worker,
                failure
            },
        }
    );
    assert_eq!(session.writer_backend_name(), "none");
    assert!(session.connecting.is_none());
}

#[test]
fn worker_creation_failures_refuse_the_selected_session() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = listener.local_addr().unwrap().to_string();
    worker::fail_next_spawn("nina-connect");
    let session = LiveSession::start(attach_config(&endpoint), SpawnEnv::default(), None);
    refusal(
        &session,
        &endpoint,
        SessionWorker::Attach,
        WorkerFailure::Unavailable,
    );
    assert!(matches!(listener.accept(), Err(error) if error.kind() == io::ErrorKind::WouldBlock));

    let mut session = LiveSession::new(attach_config(&endpoint), SpawnEnv::default(), None);
    session.start_attach_with(endpoint.clone(), None, |address, restart| {
        worker::fail_next_spawn("nina-rpc-reader");
        probe_server(address, restart)
    });
    assert!(session.wait_event(WAIT));
    refusal(
        &session,
        &endpoint,
        SessionWorker::RpcReader,
        WorkerFailure::Unavailable,
    );
    let (mut peer, _) = listener.accept().unwrap();
    peer.set_nonblocking(false).unwrap();
    peer.set_read_timeout(Some(WAIT)).unwrap();
    assert_eq!(
        peer.read(&mut [0]).unwrap(),
        0,
        "connected peer must see EOF, not RPC traffic"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn owned_reader_creation_failure_reaps_unattached_child() {
    use std::{fs, os::unix::fs::PermissionsExt as _, thread};

    struct Remove(std::path::PathBuf);
    impl Drop for Remove {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let root = std::env::temp_dir().join(format!("nina-reader-creation-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let _remove = Remove(root.clone());
    let executable = root.join("owned-fixture");
    let marker = root.join("pid");
    fs::write(
        &executable,
        "#!/bin/sh\nprintf '%s' \"$$\" > \"$MARKER\"\nread -r unused || exit 0\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    let executable = executable.to_str().unwrap();
    let config = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            nvim: Some(executable.into()),
            ..Default::default()
        },
        &BTreeMap::new(),
        None,
    )
    .unwrap();
    let spawn_env = SpawnEnv {
        clear_inherited: true,
        vars: BTreeMap::from([("MARKER".into(), marker.to_str().unwrap().into())]),
        ..Default::default()
    };
    worker::fail_next_spawn("nina-rpc-reader");
    let session = LiveSession::start(config, spawn_env, None);
    refusal(
        &session,
        executable,
        SessionWorker::RpcReader,
        WorkerFailure::Unavailable,
    );
    assert!(session.is_owned());
    let deadline = Instant::now() + WAIT;
    loop {
        if let Ok(pid) = fs::read_to_string(&marker)
            && let Ok(pid) = pid.parse::<u32>()
            && !Path::new(&format!("/proc/{pid}")).exists()
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "unattached child did not run and get reaped"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn attach_worker_death_wakes_frontend_and_releases_connected_peer() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = listener.local_addr().unwrap().to_string();
    let (woke, wakeup) = mpsc::channel();
    let mut session = LiveSession::new(attach_config(&endpoint), SpawnEnv::default(), None);
    session.set_waker(Arc::new(move || {
        let _ = woke.send(());
    }));
    session.start_attach_with(endpoint.clone(), None, |address, _| {
        let _connection = connect_endpoint(&address, Instant::now() + WAIT).unwrap();
        panic!("synthetic attach worker defect");
    });
    wakeup.recv_timeout(WAIT).unwrap();
    assert_eq!(session.poll(), 1);
    refusal(
        &session,
        &endpoint,
        SessionWorker::Attach,
        WorkerFailure::Stopped,
    );
    let (mut peer, _) = listener.accept().unwrap();
    peer.set_nonblocking(false).unwrap();
    peer.set_read_timeout(Some(WAIT)).unwrap();
    assert_eq!(peer.read(&mut [0]).unwrap(), 0);
    assert_eq!(session.poll(), 0);
}

struct GatedReader {
    socket: UnixStream,
    gate: mpsc::Receiver<bool>,
}

impl Read for GatedReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        assert!(
            !self.gate.recv_timeout(WAIT).unwrap(),
            "synthetic RPC reader defect"
        );
        self.socket.read(buf)
    }
}

#[test]
fn reader_death_and_peer_close_each_retire_once_without_replaying_edit() {
    for reader_wins in [true, false] {
        let endpoint = "synthetic socket";
        let config = attach_config(endpoint);
        let recorder = Recorder::new(config.launch_mode(), 40, 10, "worker", "socket pair");
        let mut session = LiveSession::new(config, SpawnEnv::default(), Some(recorder));
        for completion in [
            AsyncCompletion::UiAttached,
            AsyncCompletion::EligibilityChecked {
                version: NvimVersion::new(0, 13, 0, false),
                ui2: Ui2ProbeStatus::Active,
            },
        ] {
            session.feed_core_input(CoreInput::AsyncCompletion { completion });
        }
        session.feed_core_input(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::GridResize {
                    grid: 1,
                    width: 40,
                    height: 10,
                },
                RedrawEvent::Flush,
            ],
        });
        let (socket, mut peer) = UnixStream::pair().unwrap();
        peer.set_read_timeout(Some(WAIT)).unwrap();
        let (decide, gate) = mpsc::channel();
        let reader = GatedReader {
            socket: socket.try_clone().unwrap(),
            gate,
        };
        let shutdown = socket.try_clone().unwrap();
        session.transport = TransportHandle::Socket {
            endpoint: endpoint.into(),
            rpc: RpcClient::start(reader, socket),
            shutdown: SocketShutdown(Some(Box::new(move || {
                let _ = shutdown.shutdown(Shutdown::Both);
            }))),
        };
        let (woke, wakeup) = mpsc::channel();
        session.set_waker(Arc::new(move || {
            let _ = woke.send(());
        }));
        // Healthy idle reader, not a melange of timeouts and disconnects.
        assert_eq!(session.poll(), 0);
        assert!(session.lifecycle().accepts_input());
        let flush = session.presented_frame().flush_index;
        session.send_user_action(UserAction::KeyInput { keys: "x".into() });
        assert_eq!(
            crate::msgpack::decode(&mut peer).unwrap(),
            encode_notification("nvim_input", vec![Value::Str("x".into())])
        );
        if reader_wins {
            // A stale restart announcement is not permission to follow a different endpoint.
            session.restart_args = Some(vec![Value::Str("/unselected".into()), Value::Map(vec![])]);
        } else {
            peer.shutdown(Shutdown::Write).unwrap();
        }
        decide.send(reader_wins).unwrap();
        wakeup.recv_timeout(WAIT).unwrap();
        assert_eq!(
            session.transport.rpc().and_then(RpcClient::reader_failure),
            reader_wins.then_some(WorkerFailure::Stopped)
        );
        if reader_wins {
            peer.shutdown(Shutdown::Write).unwrap();
        }
        assert!(session.wait_event(WAIT));
        let SessionLifecycle::Disconnected { info } = session.lifecycle() else {
            panic!("expected a contained, read-only session");
        };
        let DisconnectCause::ServerStateUnknown { endpoint: addr, .. } = &info.cause else {
            panic!("reader failure must not imply a known server exit");
        };
        assert_eq!(addr, endpoint);
        assert_eq!(
            info.dispatch,
            Some(InterruptedDispatch {
                outcome: None,
                earlier_action_unconfirmed: true
            })
        );
        assert_eq!(session.presented_frame().flush_index, flush);
        assert_eq!(session.restart_count, 0);
        assert_eq!(
            session.send_user_action(UserAction::KeyInput { keys: "y".into() }),
            Vec::new()
        );
        assert_eq!(session.poll(), 0);
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);

        let mut capture = session.finish_capture().unwrap();
        let original = verify_determinism_and_rebatch_invariance(&capture).unwrap();
        let mut losses = 0;
        for input in &mut capture.inputs {
            if let CoreInput::AsyncCompletion {
                completion:
                    AsyncCompletion::TransportInterrupted {
                        cause: DisconnectCause::ServerStateUnknown { detail, .. },
                        ..
                    },
            } = input
            {
                *detail = "replacement human wording".into();
                losses += 1;
            }
        }
        assert_eq!(losses, 1);
        let reworded = verify_determinism_and_rebatch_invariance(&capture).unwrap();
        assert_eq!(original.all_effects, reworded.all_effects);
        assert_eq!(original.final_lifecycle, reworded.final_lifecycle);
    }
}

#[test]
fn reader_death_releases_inflight_and_future_sync_calls() {
    let (socket, mut peer) = UnixStream::pair().unwrap();
    peer.set_read_timeout(Some(WAIT)).unwrap();
    let (decide, gate) = mpsc::channel();
    let reader = GatedReader {
        socket: socket.try_clone().unwrap(),
        gate,
    };
    let rpc = RpcClient::start(reader, socket);
    let (finished, result) = mpsc::channel();
    let waiter = std::thread::spawn(move || {
        let pending = rpc.call_sync("test_request", vec![], Duration::from_secs(30));
        let later = rpc.call_sync("must_not_send", vec![], Duration::from_secs(30));
        let _ = finished.send((pending, later));
    });
    let request = crate::msgpack::decode(&mut peer).unwrap();
    assert_eq!(
        request.as_array().unwrap()[2].as_str(),
        Some("test_request")
    );
    decide.send(true).unwrap();
    let (pending, later) = result.recv_timeout(WAIT).unwrap();
    assert!(matches!(
        pending,
        Err(RpcError::ReaderFailed(WorkerFailure::Stopped))
    ));
    assert!(matches!(
        later,
        Err(RpcError::ReaderFailed(WorkerFailure::Stopped))
    ));
    waiter.join().unwrap();
    assert_eq!(peer.read(&mut [0]).unwrap(), 0);
}
