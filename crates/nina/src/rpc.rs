//! Asynchronous MsgPack-RPC transport and Neovim redraw decoder.
//!
//! A background reader thread demultiplexes responses and `redraw` notifications so
//! outbound requests never block inbound redraws or user input forwarding.

use std::collections::{BTreeMap, HashMap};
use std::io::{self, BufReader, Read, Write};
#[cfg(target_os = "linux")]
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak, mpsc};
use std::time::Duration;

use nina_core::protocol::{
    BufferEntry, CursorShape, CursorStyle, GridLineCell, ModeCursorInfo, OptionValue,
    PopupmenuItem, RedrawEvent, TabEntry, WorkerFailure,
};
use thiserror::Error;

use crate::io_batch::{BatchedWriter, WriteDisposition};
use crate::msgpack::{Value, decode, encode};
use crate::worker::{self, WakeSlot};

/// Typed error returned by [`RpcClient`] operations.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RpcError {
    /// Failed to write an RPC frame. It must not be retried on this stream.
    #[error("failed to send `{method}`: {detail}")]
    SendFailed {
        /// RPC method name.
        method: String,
        /// Underlying I/O error message.
        detail: String,
        /// Whether any bytes may have entered the stream. This does not confirm execution.
        disposition: WriteDisposition,
    },
    /// Timed out waiting for the response to a synchronous RPC call.
    #[error("timed out waiting for `{method}` after {timeout:?}")]
    Timeout {
        /// RPC method name.
        method: String,
        /// Elapsed timeout duration.
        timeout: Duration,
    },
    /// Transport closed before a response arrived.
    #[error("transport closed while waiting for `{context}`: {detail}")]
    TransportClosed {
        /// Operation or method name in flight.
        context: String,
        /// Underlying EOF or I/O error detail.
        detail: String,
    },
    /// Neovim returned an explicit RPC error object.
    #[error("{message}")]
    Remote {
        /// Human-readable error message from Neovim.
        message: String,
    },
    /// The RPC reader is unavailable; a previously sent request may have taken effect.
    #[error("Nina's RPC reader {0}")]
    ReaderFailed(WorkerFailure),
    /// Internal synchronization lock was poisoned.
    #[error("internal RPC lock poisoned: {0}")]
    LockPoisoned(&'static str),
}

/// Inbound RPC message delivered asynchronously to the session host.
#[derive(Debug, Clone)]
pub enum RpcEvent {
    /// Decoded batch of ordered Neovim UI redraw events.
    Redraw(Vec<RedrawEvent>),
    /// Effective language mapping state observed inside Nvim.
    LanguageMap(bool),
    /// Effective layout option for an external completion menu.
    PopupOption(String, OptionValue),
    /// Ordered notification from the session's ui2 observer.
    Ui2 {
        /// Window handles verified against ui2's current buffers.
        windows: nina_core::state::Ui2Windows,
        /// Effective bottom reservation.
        cmdheight: i64,
        /// Effective message presentation policy.
        messagesopt: String,
        /// Effective `'laststatus'`, which decides who owns default-grid status rows.
        laststatus: i64,
    },
    /// Ordered terminal metadata from the attachment's Nvim subscription.
    Terminal {
        /// Nvim buffer handle.
        buffer: i64,
        /// Observed metadata change.
        update: nina_core::terminal::TerminalUpdate,
    },
    /// Nvim detached this UI and requested attachment to another server.
    Connect {
        /// Address reported by `:connect`.
        endpoint: String,
    },
    /// Nvim announced a restart in the UI stream, before attempting to quit.
    Restart {
        /// Wire arguments `[listen_addr, chan_config]`, validated by the owned session host.
        args: Vec<Value>,
    },
    /// A user mapping or `:NinaSidebar` asked this UI, as the unique attached Nina, to focus
    /// its sidebar.
    SidebarFocusRequest,
    /// A positive `error_exit` announces an intentional `:cquit`, not a crash.
    /// Status zero is ambiguous with UI detachment.
    Cquit(i64),
    /// Owned Nvim reached `VimLeave`; EOF is still needed to complete the handoff or quit.
    NvimLeaving {
        /// Nvim's reported `v:exiting` status.
        status: i64,
        /// Nvim reported `restart` or `restart!` as its exit reason.
        restarting: bool,
    },
    /// Response to an asynchronous request sent via [`RpcClient::send_request_async`].
    AsyncResponse {
        /// RPC message ID returned by [`RpcClient::send_request_async`].
        msgid: u64,
        /// `Ok(result)` or typed [`RpcError`].
        result: Result<Value, RpcError>,
    },
    /// The reader failed to start or stopped unexpectedly, without evidence of peer closure.
    ReaderFailed(WorkerFailure),
    /// Underlying stream hit EOF or an I/O error.
    TransportClosed {
        /// Distinguishes EOF, peer reset and decode errors without parsing OS messages.
        kind: io::ErrorKind,
        /// Reason string describing EOF or error.
        detail: String,
    },
}

type SyncWaiter = mpsc::Sender<Result<Value, RpcError>>;

/// Nonblocking wake callback invoked on RPC progress, including terminal events.
pub type RpcWaker = Arc<dyn Fn() + Send + Sync>;

/// Thread-safe asynchronous MsgPack-RPC client backed by [`BatchedWriter`].
pub struct RpcClient {
    writer: Arc<Mutex<BatchedWriter>>,
    next_msgid: AtomicU64,
    sync_waiters: Arc<Mutex<HashMap<u64, SyncWaiter>>>,
    waker: Arc<WakeSlot>,
    events_rx: mpsc::Receiver<RpcEvent>,
    reader_exit: Arc<OnceLock<RpcError>>,
}

impl RpcClient {
    /// Starts an [`RpcClient`] over a generic readable and writable byte stream.
    /// If the OS cannot start the reader, the client refuses writes and queues
    /// [`RpcEvent::ReaderFailed`]; drop it to release the writer.
    pub fn start<R, W>(reader: R, writer: W) -> Self
    where
        R: Read + Send + 'static,
        W: Write + Send + 'static,
    {
        Self::start_with_batched(reader, BatchedWriter::from_write(writer))
    }

    /// Starts an [`RpcClient`] using a Linux `io_uring`-backed [`BatchedWriter`] over `fd`
    /// (falling back cleanly to standard writes if `io_uring` is unavailable).
    /// A failed reader start has the same behavior as [`Self::start`].
    #[cfg(target_os = "linux")]
    pub fn start_fd<R>(reader: R, fd: OwnedFd) -> Self
    where
        R: Read + Send + 'static,
    {
        Self::start_with_batched(reader, BatchedWriter::from_fd(fd))
    }

    fn start_with_batched<R>(reader: R, batched: BatchedWriter) -> Self
    where
        R: Read + Send + 'static,
    {
        let writer: Arc<Mutex<BatchedWriter>> = Arc::new(Mutex::new(batched));
        let sync_waiters: Arc<Mutex<HashMap<u64, SyncWaiter>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let waker = Arc::new(WakeSlot::default());
        let (events_tx, events_rx) = mpsc::channel();
        let reader_exit = Arc::new(OnceLock::new());

        // Never hold the child's stdin open while waiting on its stdout.
        // Dropping the client must deliver EOF even if the peer is idle.
        let weak_writer = Arc::downgrade(&writer);
        let waiters = Arc::clone(&sync_waiters);
        let wake = Arc::clone(&waker);
        let exit = Arc::clone(&reader_exit);
        let events = events_tx.clone();
        if worker::spawn("nina-rpc-reader", move || {
            let (error, event) = worker::contain(|| {
                let mut reader = BufReader::with_capacity(16 * 1024, reader);
                loop {
                    match decode(&mut reader) {
                        Ok(frame) => {
                            if dispatch_frame(&frame, &weak_writer, &waiters, &events) {
                                wake.notify();
                            }
                        }
                        Err(error) => {
                            let kind = error.kind();
                            let detail = if kind == io::ErrorKind::UnexpectedEof {
                                "EOF".into()
                            } else {
                                error.to_string()
                            };
                            return (
                                RpcError::TransportClosed {
                                    context: "rpc call".into(),
                                    detail: detail.clone(),
                                },
                                RpcEvent::TransportClosed { kind, detail },
                            );
                        }
                    }
                }
            })
            .unwrap_or((
                RpcError::ReaderFailed(WorkerFailure::Stopped),
                RpcEvent::ReaderFailed(WorkerFailure::Stopped),
            ));
            // Publish terminal state and drain under the registration lock. No waiter can
            // register after the drain and sleep until its deadline on a dead reader.
            let mut map = waiters
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = exit.set(error.clone());
            for (_, tx) in map.drain() {
                let _ = tx.send(Err(error.clone()));
            }
            drop(map);
            let _ = events.send(event);
            // Even a broken host callback cannot undo the published terminal outcome.
            let _ = worker::contain(|| wake.notify());
        })
        .is_err()
        {
            let _ = reader_exit.set(RpcError::ReaderFailed(WorkerFailure::Unavailable));
            let _ = events_tx.send(RpcEvent::ReaderFailed(WorkerFailure::Unavailable));
            waker.notify();
        }

        Self {
            writer,
            next_msgid: AtomicU64::new(1),
            sync_waiters,
            waker,
            events_rx,
            reader_exit,
        }
    }

    /// Returns the active outbound I/O writer backend (`"io_uring"` or `"std-write"`).
    pub fn writer_backend_name(&self) -> &'static str {
        self.writer
            .lock()
            .map_or("unknown", |guard| guard.backend_name())
    }

    /// Registers a nonblocking, nonpanicking wake callback for inbound [`RpcEvent`]s.
    /// A wake already pending may invoke it on the calling thread before this returns.
    pub fn set_waker(&self, callback: RpcWaker) {
        self.waker.set(callback);
    }

    pub(crate) fn reader_failure(&self) -> Option<WorkerFailure> {
        match self.reader_exit.get() {
            Some(RpcError::ReaderFailed(failure)) => Some(*failure),
            _ => None,
        }
    }

    /// Sends an RPC request asynchronously; its reply arrives as [`RpcEvent::AsyncResponse`].
    ///
    /// # Errors
    /// Returns [`RpcError::ReaderFailed`] if the reader failed before dispatch, or
    /// [`RpcError::SendFailed`] if writing fails. A failed write may have sent a prefix.
    pub fn send_request_async(&self, method: &str, params: Vec<Value>) -> Result<u64, RpcError> {
        let msgid = self.next_msgid.fetch_add(1, Ordering::Relaxed);
        let msg = Value::Array(vec![
            Value::Uint(0),
            Value::Uint(msgid),
            Value::Str(method.to_string()),
            Value::Array(params),
        ]);
        self.write_frames(method, &[msg])?;
        Ok(msgid)
    }

    /// Sends an RPC notification (no reply expected).
    ///
    /// # Errors
    /// Returns [`RpcError::ReaderFailed`] if the reader failed before dispatch, or
    /// [`RpcError::SendFailed`] if writing fails. A failed write may have sent a prefix.
    pub fn send_notification(&self, method: &str, params: Vec<Value>) -> Result<(), RpcError> {
        let msg = Value::Array(vec![
            Value::Uint(2),
            Value::Str(method.to_string()),
            Value::Array(params),
        ]);
        self.write_frames(method, &[msg])
    }

    /// Sends an RPC request and waits up to `timeout` for its reply while inbound redraws
    /// continue buffering cleanly in the event queue.
    ///
    /// # Errors
    /// Returns [`RpcError`] if writing fails, the transport closes, the reader fails, the remote
    /// returns an error, or `timeout` elapses. Losing the reader after dispatch does not establish
    /// whether the request took effect.
    pub fn call_sync(
        &self,
        method: &str,
        params: Vec<Value>,
        timeout: Duration,
    ) -> Result<Value, RpcError> {
        let msgid = self.next_msgid.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        {
            let mut map = self
                .sync_waiters
                .lock()
                .map_err(|_| RpcError::LockPoisoned("sync_waiters"))?;
            if let Some(error) = self.reader_exit.get() {
                return Err(error.clone());
            }
            map.insert(msgid, tx);
        }

        let msg = Value::Array(vec![
            Value::Uint(0),
            Value::Uint(msgid),
            Value::Str(method.to_string()),
            Value::Array(params),
        ]);
        if let Err(err) = self.write_frames(method, &[msg]) {
            if let Ok(mut map) = self.sync_waiters.lock() {
                map.remove(&msgid);
            }
            return Err(err);
        }

        match rx.recv_timeout(timeout) {
            Ok(res) => res,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Ok(mut map) = self.sync_waiters.lock() {
                    map.remove(&msgid);
                }
                tracing::warn!(
                    method,
                    timeout_ms = timeout.as_millis(),
                    "synchronous RPC call timed out"
                );
                Err(RpcError::Timeout {
                    method: method.to_string(),
                    timeout,
                })
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(RpcError::TransportClosed {
                context: method.to_string(),
                detail: "reader thread stopped".to_string(),
            }),
        }
    }

    /// Returns the next buffered [`RpcEvent`] without blocking.
    pub fn try_recv_event(&self) -> Option<RpcEvent> {
        self.events_rx.try_recv().ok()
    }

    /// Waits up to `timeout` for the next [`RpcEvent`].
    pub fn recv_event_timeout(&self, timeout: Duration) -> Option<RpcEvent> {
        self.events_rx.recv_timeout(timeout).ok()
    }

    /// Encodes and flushes a bounded batch of outbound RPC frames in one single batched write
    /// using the reusable staging buffer (zero per-message heap `Vec` allocations).
    ///
    /// # Errors
    /// Returns [`RpcError::ReaderFailed`] if the reader failed before dispatch, or
    /// [`RpcError::SendFailed`] if the batched flush fails or the stream was already retired.
    /// Some frames may have reached Nvim on a failed flush.
    pub fn write_batch(&self, messages: &[Value]) -> Result<(), RpcError> {
        self.write_frames("batch", messages)
    }

    /// Allocates a unique RPC message ID for use in batched async requests.
    pub fn alloc_msgid(&self) -> u64 {
        self.next_msgid.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn failed_send(&self) -> Option<WriteDisposition> {
        self.writer
            .lock()
            .map_or(Some(WriteDisposition::PossiblySent), |writer| {
                writer.failure()
            })
    }

    fn write_frames(&self, method: &str, messages: &[Value]) -> Result<(), RpcError> {
        if messages.is_empty() {
            return Ok(());
        }
        let result = {
            let mut writer = self
                .writer
                .lock()
                .map_err(|_| RpcError::LockPoisoned("writer"))?;
            if let Some(failure) = self.reader_failure() {
                return Err(RpcError::ReaderFailed(failure));
            }
            for msg in messages {
                writer.stage(|buf| encode(msg, buf));
            }
            writer.flush_classified()
        };
        result.map_err(|failure| {
            self.waker.notify();
            RpcError::SendFailed {
                method: method.to_string(),
                detail: failure.error.to_string(),
                disposition: failure.disposition,
            }
        })
    }
}

fn parse_ui2(params: &[Value]) -> Option<RpcEvent> {
    let [
        cmd,
        dialog,
        msg,
        pager,
        height,
        Value::Str(options),
        laststatus,
    ] = params
    else {
        return None;
    };
    let handles = [
        cmd.as_i64()?,
        dialog.as_i64()?,
        msg.as_i64()?,
        pager.as_i64()?,
    ];
    for (i, &id) in handles.iter().enumerate() {
        if id < 0 || (id > 0 && handles[..i].contains(&id)) {
            return None;
        }
    }
    let [command, dialog, message, pager] = handles.map(|id| (id != 0).then_some(id));
    Some(RpcEvent::Ui2 {
        windows: nina_core::state::Ui2Windows {
            command,
            dialog,
            message,
            pager,
        },
        cmdheight: i64::from(height.as_u32()?),
        messagesopt: options.clone(),
        laststatus: laststatus
            .as_i64()
            .filter(|value| (0..=3).contains(value))?,
    })
}

fn parse_terminal(params: &[Value]) -> Option<RpcEvent> {
    use nina_core::terminal::{Job, Progress, TerminalUpdate as Update};
    let [buffer, event, args @ ..] = params else {
        return None;
    };
    let buffer = buffer.as_i64().filter(|id| *id > 0)?;
    let update = match (event.as_str()?, args) {
        ("opened", []) => Update::Opened(Job::Unknown),
        ("opened-live", []) => Update::Opened(Job::Live),
        ("live", []) => Update::Live,
        ("removed", []) => Update::Removed,
        ("exit", [status]) => {
            Update::Exited(i32::try_from(status.as_i64()?).ok().filter(|n| *n >= 0)?)
        }
        ("title", [title]) => Update::Title(terminal_label(&title.as_string_lossy()?)),
        ("directory", [directory]) => {
            Update::Directory(terminal_label(&directory.as_string_lossy()?))
        }
        ("prompt", []) => Update::Prompt,
        ("command-start", []) => Update::CommandStarted,
        ("command-finish", []) => Update::CommandFinished(None),
        ("command-finish", [status]) => {
            Update::CommandFinished(Some(u8::try_from(status.as_i64()?).ok()?))
        }
        ("progress", [state, percent]) => {
            let percent = if matches!(percent, Value::Nil) {
                None
            } else {
                Some(u8::try_from(percent.as_i64()?).ok().filter(|n| *n <= 100)?)
            };
            Update::Progress(match state.as_i64()? {
                0 => None,
                1 => Some(Progress::Percent(percent?)),
                2 => Some(Progress::Error(percent)),
                3 => Some(Progress::Indeterminate),
                4 => Some(Progress::Paused(percent)),
                _ => return None,
            })
        }
        ("attention", []) => Update::Attention,
        ("visited", []) => Update::Visited,
        _ => return None,
    };
    Some(RpcEvent::Terminal { buffer, update })
}

// Terminal-provided text is inert, single-line chrome. Drop controls, line separators and
// explicit bidi overrides; do not put notification bodies or raw escape sequences in captures.
fn terminal_label(text: &str) -> Option<String> {
    let text: String = text
        .chars()
        .take(256)
        .filter(|c| {
            !c.is_control()
                && !matches!(c, '\u{061c}' | '\u{200e}'..='\u{200f}')
                && !matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .collect();
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

#[cfg(all(test, unix))]
#[test]
fn dropping_the_client_closes_stdin_even_when_stdout_is_idle() -> io::Result<()> {
    use std::os::unix::net::UnixStream;

    let (stdout, _idle) = UnixStream::pair()?;
    let (stdin, mut peer) = UnixStream::pair()?;
    peer.set_read_timeout(Some(Duration::from_secs(2)))?;
    drop(RpcClient::start(stdout, stdin));
    assert_eq!(peer.read(&mut [0])?, 0);
    Ok(())
}

#[test]
fn only_an_argumentless_sidebar_focus_notification_requests_focus() {
    let mut bytes = Vec::new();
    for params in [vec![Value::Int(1)], vec![Value::Nil], vec![]] {
        let notification = Value::Array(vec![
            Value::Uint(2),
            Value::Str("nina_sidebar_focus".into()),
            Value::Array(params),
        ]);
        encode(&notification, &mut bytes);
    }
    let rpc = RpcClient::start(io::Cursor::new(bytes), io::sink());
    let timeout = Duration::from_secs(5);
    assert!(matches!(
        rpc.recv_event_timeout(timeout),
        Some(RpcEvent::SidebarFocusRequest)
    ));
    assert!(matches!(
        rpc.recv_event_timeout(timeout),
        Some(RpcEvent::TransportClosed {
            kind: io::ErrorKind::UnexpectedEof,
            ..
        })
    ));
}

#[test]
fn invalid_ui2_observations_cannot_steal_a_role_or_clear_the_registry() {
    let mut fields = [
        Value::Uint(1001),
        Value::Uint(0),
        Value::Uint(0),
        Value::Uint(0),
        Value::Uint(1),
        Value::Str(String::new()),
        Value::Uint(3),
    ];
    assert!(
        matches!(parse_ui2(&fields), Some(RpcEvent::Ui2 { windows, .. })
        if windows.command == Some(1001) && windows.dialog.is_none())
    );
    for invalid in [Value::Uint(1001), Value::Int(-1), Value::Nil] {
        fields[1] = invalid;
        assert!(parse_ui2(&fields).is_none());
    }
}

fn dispatch_frame(
    frame: &Value,
    writer: &Weak<Mutex<BatchedWriter>>,
    sync_waiters: &Arc<Mutex<HashMap<u64, SyncWaiter>>>,
    events_tx: &mpsc::Sender<RpcEvent>,
) -> bool {
    let Some(arr) = frame.as_array() else {
        return false;
    };
    let Some(kind) = arr.first().and_then(Value::as_u64) else {
        return false;
    };

    match kind {
        // Response: [1, msgid, error, result]
        1 if arr.len() >= 4 => {
            let Some(msgid) = arr[1].as_u64() else {
                return false;
            };
            let outcome = if matches!(arr[2], Value::Nil) {
                Ok(arr[3].clone())
            } else {
                Err(RpcError::Remote {
                    message: format_rpc_error(&arr[2]),
                })
            };
            let waiter = sync_waiters
                .lock()
                .ok()
                .and_then(|mut map| map.remove(&msgid));
            if let Some(tx) = waiter {
                let _ = tx.send(outcome);
                false
            } else {
                let _ = events_tx.send(RpcEvent::AsyncResponse {
                    msgid,
                    result: outcome,
                });
                true
            }
        }
        // Notification: [2, method, params]
        2 if arr.len() >= 3 => match (arr[1].as_str(), arr[2].as_array()) {
            (Some("redraw"), Some(params)) => dispatch_redraw(params, events_tx),
            (Some("nina_ui2"), params) => {
                let Some(event) = params.and_then(parse_ui2) else {
                    tracing::warn!("ignored malformed ui2 observation");
                    return false;
                };
                events_tx.send(event).is_ok()
            }
            (Some("nina_popup_option"), Some([Value::Str(name), value]))
                if matches!(
                    (name.as_str(), value),
                    (
                        "pumheight" | "pumwidth" | "pummaxwidth",
                        Value::Int(_) | Value::Uint(_)
                    ) | ("pumborder" | "fillchars", Value::Str(_))
                        | ("rightleft", Value::Bool(_))
                ) =>
            {
                events_tx
                    .send(RpcEvent::PopupOption(name.clone(), value_to_option(value)))
                    .is_ok()
            }
            (Some("nina_language_map"), Some([Value::Bool(active)])) => {
                events_tx.send(RpcEvent::LanguageMap(*active)).is_ok()
            }
            (Some("nina_terminal"), Some(params)) => {
                parse_terminal(params).is_some_and(|event| events_tx.send(event).is_ok())
            }
            (Some("nina_sidebar_focus"), Some([])) => {
                events_tx.send(RpcEvent::SidebarFocusRequest).is_ok()
            }
            (Some("nina_nvim_leaving"), Some([status, reason])) => {
                let Some(status) = status.as_i64() else {
                    return false;
                };
                let _ = events_tx.send(RpcEvent::NvimLeaving {
                    status,
                    restarting: matches!(reason.as_str(), Some("restart" | "restart!")),
                });
                true
            }
            _ => false,
        },
        // Server-to-client request: [0, msgid, method, params] -> reject cleanly so Nvim never blocks.
        0 if arr.len() >= 4 => {
            if let Some(msgid) = arr[1].as_u64() {
                tracing::warn!(msgid, "rejected unsupported server-initiated RPC request");
                let reply = Value::Array(vec![
                    Value::Uint(1),
                    Value::Uint(msgid),
                    Value::Str("nina does not accept server-initiated RPC requests".into()),
                    Value::Nil,
                ]);
                if let Some(writer) = writer.upgrade()
                    && let Ok(mut guard) = writer.lock()
                {
                    guard.stage(|buf| encode(&reply, buf));
                    return guard.failure().is_none() && guard.flush().is_err();
                }
            }
            false
        }
        _ => false,
    }
}

fn dispatch_redraw(params: &[Value], events_tx: &mpsc::Sender<RpcEvent>) -> bool {
    let send_redraw = |events: Vec<RedrawEvent>| {
        if events.is_empty() {
            return false;
        }
        let _ = events_tx.send(RpcEvent::Redraw(events));
        true
    };
    let mut events = Vec::new();
    let mut wake = false;
    for (name, calls) in redraw_groups(params) {
        if name == "connect" {
            wake |= send_redraw(std::mem::take(&mut events));
            for call in calls {
                if let Some(endpoint) = call
                    .as_array()
                    .and_then(|args| args.first())
                    .and_then(Value::as_str)
                {
                    let _ = events_tx.send(RpcEvent::Connect {
                        endpoint: endpoint.into(),
                    });
                    wake = true;
                }
            }
        } else if name == "error_exit" {
            wake |= send_redraw(std::mem::take(&mut events));
            for call in calls {
                if let Some(status) = call
                    .as_array()
                    .and_then(|args| args.first())
                    .and_then(Value::as_i64)
                    .filter(|&n| n > 0)
                {
                    let _ = events_tx.send(RpcEvent::Cquit(status));
                    wake = true;
                }
            }
        } else if name == "restart" {
            wake |= send_redraw(std::mem::take(&mut events));
            for call in calls {
                let args = call.as_array().unwrap_or_default().to_vec();
                let _ = events_tx.send(RpcEvent::Restart { args });
                wake = true;
            }
        } else {
            decode_redraw_group(name, calls, &mut events);
        }
    }
    send_redraw(events) || wake
}

fn format_rpc_error(err: &Value) -> String {
    if let Some(arr) = err.as_array() {
        // Nvim RPC errors are typically [error_type_id, message_string].
        if arr.len() >= 2
            && let Some(msg) = arr[1].as_string_lossy()
        {
            return msg;
        }
    }
    if let Some(s) = err.as_string_lossy() {
        return s;
    }
    format!("{err:?}")
}

/// Decodes a Neovim `redraw` notification payload (`[ [event_name, args1, args2, ...], ... ]`)
/// into ordered [`RedrawEvent`] values.
pub fn decode_redraw_batch(params: &[Value]) -> Vec<RedrawEvent> {
    let mut out = Vec::new();
    for (name, calls) in redraw_groups(params) {
        decode_redraw_group(name, calls, &mut out);
    }
    out
}

fn redraw_groups(params: &[Value]) -> impl Iterator<Item = (&str, &[Value])> {
    params.iter().filter_map(|group| {
        let (name, calls) = group.as_array()?.split_first()?;
        Some((name.as_str()?, calls))
    })
}

fn decode_redraw_group(name: &str, calls: &[Value], out: &mut Vec<RedrawEvent>) {
    out.extend(
        calls
            .iter()
            .filter_map(|call| decode_single_redraw(name, call.as_array()?)),
    );
}

fn decode_single_redraw(name: &str, args: &[Value]) -> Option<RedrawEvent> {
    match name {
        "grid_resize" => Some(RedrawEvent::GridResize {
            grid: args.first()?.as_u64()?,
            width: args.get(1)?.as_u32()?,
            height: args.get(2)?.as_u32()?,
        }),
        "grid_clear" => Some(RedrawEvent::GridClear {
            grid: args.first()?.as_u64()?,
        }),
        "grid_destroy" => Some(RedrawEvent::GridDestroy {
            grid: args.first()?.as_u64()?,
        }),
        "grid_line" => {
            let grid = args.first()?.as_u64()?;
            let row = args.get(1)?.as_u32()?;
            let col_start = args.get(2)?.as_u32()?;
            let raw_cells = args.get(3)?.as_array()?;
            let mut cells = Vec::with_capacity(raw_cells.len());
            for cell in raw_cells {
                let arr = cell.as_array()?;
                let text = arr.first()?.as_string_lossy()?;
                let hl_id = arr.get(1).and_then(Value::as_u64);
                let repeat = arr.get(2).and_then(Value::as_u32).unwrap_or(1);
                cells.push(GridLineCell {
                    text,
                    hl_id,
                    repeat,
                });
            }
            let wrap = args.get(4).and_then(Value::as_bool).unwrap_or(false);
            Some(RedrawEvent::GridLine {
                grid,
                row,
                col_start,
                cells,
                wrap,
            })
        }
        "grid_scroll" => Some(RedrawEvent::GridScroll {
            grid: args.first()?.as_u64()?,
            top: args.get(1)?.as_u32()?,
            bot: args.get(2)?.as_u32()?,
            left: args.get(3)?.as_u32()?,
            right: args.get(4)?.as_u32()?,
            rows: args.get(5)?.as_i32()?,
            cols: args.get(6).and_then(Value::as_i32).unwrap_or(0),
        }),
        "grid_cursor_goto" => Some(RedrawEvent::GridCursorGoto {
            grid: args.first()?.as_u64()?,
            row: args.get(1)?.as_u32()?,
            col: args.get(2)?.as_u32()?,
        }),
        "win_pos" => Some(RedrawEvent::WinPos {
            grid: args.first()?.as_u64()?,
            win: args.get(1)?.as_nvim_handle()?,
            start_row: args.get(2)?.as_u32()?,
            start_col: args.get(3)?.as_u32()?,
            width: args.get(4)?.as_u32()?,
            height: args.get(5)?.as_u32()?,
        }),
        "win_float_pos" => Some(RedrawEvent::WinFloatPos {
            grid: args.first()?.as_u64()?,
            win: args.get(1)?.as_nvim_handle()?,
            anchor: args.get(2)?.as_string_lossy()?,
            anchor_grid: args.get(3)?.as_u64()?,
            anchor_row: args.get(4)?.as_f64()?,
            anchor_col: args.get(5)?.as_f64()?,
            focusable: args.get(6).and_then(Value::as_bool).unwrap_or(true),
            zindex: args.get(7).and_then(Value::as_u32).unwrap_or(50),
            compindex: args.get(8).and_then(Value::as_u32),
            screen_row: args.get(9).and_then(Value::as_u32),
            screen_col: args.get(10).and_then(Value::as_u32),
        }),
        "win_external_pos" => Some(RedrawEvent::WinExternalPos {
            grid: args.first()?.as_u64()?,
            win: args.get(1)?.as_nvim_handle()?,
        }),
        "win_hide" => Some(RedrawEvent::WinHide {
            grid: args.first()?.as_u64()?,
        }),
        "win_close" => Some(RedrawEvent::WinClose {
            grid: args.first()?.as_u64()?,
        }),
        "win_viewport" => Some(RedrawEvent::WinViewport {
            grid: args.first()?.as_u64()?,
            win: args.get(1)?.as_nvim_handle()?,
            topline: args.get(2)?.as_u64()?,
            botline: args.get(3)?.as_u64()?,
            curline: args.get(4)?.as_u64()?,
            curcol: args.get(5)?.as_u64()?,
            line_count: args.get(6).and_then(Value::as_u64),
            scroll_delta: args.get(7).and_then(Value::as_i64),
        }),
        "win_viewport_margins" => Some(RedrawEvent::WinViewportMargins {
            grid: args.first()?.as_u64()?,
            win: args.get(1)?.as_nvim_handle()?,
            top: args.get(2)?.as_u32()?,
            bottom: args.get(3)?.as_u32()?,
            left: args.get(4)?.as_u32()?,
            right: args.get(5)?.as_u32()?,
        }),
        "option_set" => Some(RedrawEvent::OptionSet {
            name: args.first()?.as_string_lossy()?,
            value: value_to_option(args.get(1)?),
        }),
        "default_colors_set" => Some(RedrawEvent::DefaultColorsSet {
            fg: args.first()?.as_u32()?,
            bg: args.get(1)?.as_u32()?,
            sp: args.get(2)?.as_u32()?,
        }),
        "hl_attr_define" => {
            let id = args.first()?.as_u64()?;
            let mut rgb_attr = BTreeMap::new();
            if let Some(entries) = args.get(1).and_then(Value::as_map) {
                for (k, v) in entries {
                    if let Some(ks) = k.as_str() {
                        rgb_attr.insert(ks.to_string(), value_to_option(v));
                    }
                }
            }
            let sign_column = args.get(3).and_then(Value::as_array).is_some_and(|info| {
                info.iter().any(|item| {
                    item.map_get("kind").and_then(Value::as_str) == Some("ui")
                        && matches!(
                            item.map_get("ui_name").and_then(Value::as_str),
                            Some("SignColumn" | "CursorLineSign")
                        )
                })
            });
            Some(RedrawEvent::HlAttrDefine {
                id,
                rgb_attr,
                sign_column,
            })
        }
        "hl_group_set" => Some(RedrawEvent::HlGroupSet {
            name: args.first()?.as_string_lossy()?,
            id: args.get(1)?.as_u64()?,
        }),
        "mode_info_set" => {
            let cursor_style_enabled = args.first().and_then(Value::as_bool).unwrap_or(false);
            let mut modes = Vec::new();
            if let Some(raw_modes) = args.get(1).and_then(Value::as_array) {
                for m in raw_modes {
                    let name = m
                        .map_get("name")
                        .and_then(Value::as_string_lossy)
                        .unwrap_or_default();
                    let cursor_shape = match m.map_get("cursor_shape").and_then(Value::as_str) {
                        Some("vertical") => CursorShape::Vertical,
                        Some("horizontal") => CursorShape::Horizontal,
                        _ => CursorShape::Block,
                    };
                    let cell_percentage = m
                        .map_get("cell_percentage")
                        .and_then(Value::as_u64)
                        .and_then(|v| u8::try_from(v).ok())
                        .unwrap_or(0);
                    let number = |name| m.map_get(name).and_then(Value::as_u64).unwrap_or(0);
                    let interval = |name| u32::try_from(number(name)).unwrap_or(u32::MAX);
                    modes.push(ModeCursorInfo {
                        name,
                        style: CursorStyle {
                            cursor_shape,
                            cell_percentage,
                            attr_id: number("attr_id"),
                            attr_id_lm: m.map_get("attr_id_lm").and_then(Value::as_u64),
                            blinkwait: interval("blinkwait"),
                            blinkon: interval("blinkon"),
                            blinkoff: interval("blinkoff"),
                        },
                    });
                }
            }
            Some(RedrawEvent::ModeInfoSet {
                cursor_style_enabled,
                modes,
            })
        }
        "mode_change" => Some(RedrawEvent::ModeChange {
            mode: args.first()?.as_string_lossy()?,
            mode_idx: args.get(1).and_then(Value::as_u64).unwrap_or(0),
        }),
        "set_title" => Some(RedrawEvent::SetTitle {
            title: args.first()?.as_string_lossy()?,
        }),
        "mouse_on" => Some(RedrawEvent::MouseOn),
        "mouse_off" => Some(RedrawEvent::MouseOff),
        "bell" => Some(RedrawEvent::Bell),
        "visual_bell" => Some(RedrawEvent::VisualBell),
        "tabline_update" => {
            let current_tab = args.first()?.as_nvim_handle()?;
            let raw_tabs = args.get(1)?.as_array()?;
            let mut tabs = Vec::with_capacity(raw_tabs.len());
            for t in raw_tabs {
                if let (Some(tab), Some(name)) = (
                    t.map_get("tab").and_then(Value::as_nvim_handle),
                    t.map_get("name").and_then(Value::as_string_lossy),
                ) {
                    tabs.push(TabEntry { tab, name });
                }
            }
            let current_buffer = args.get(2)?.as_nvim_handle()?;
            let raw_bufs = args.get(3)?.as_array()?;
            let mut buffers = Vec::with_capacity(raw_bufs.len());
            for b in raw_bufs {
                if let (Some(buffer), Some(name)) = (
                    b.map_get("buffer").and_then(Value::as_nvim_handle),
                    b.map_get("name").and_then(Value::as_string_lossy),
                ) {
                    buffers.push(BufferEntry { buffer, name });
                }
            }
            Some(RedrawEvent::TablineUpdate {
                current_tab,
                tabs,
                current_buffer,
                buffers,
            })
        }
        "popupmenu_show" => {
            let raw_items = args.first()?.as_array()?;
            let mut items = Vec::with_capacity(raw_items.len());
            for item in raw_items {
                if let Some(arr) = item.as_array() {
                    items.push(PopupmenuItem {
                        word: arr
                            .first()
                            .and_then(Value::as_string_lossy)
                            .unwrap_or_default(),
                        kind: arr
                            .get(1)
                            .and_then(Value::as_string_lossy)
                            .unwrap_or_default(),
                        menu: arr
                            .get(2)
                            .and_then(Value::as_string_lossy)
                            .unwrap_or_default(),
                        info: arr
                            .get(3)
                            .and_then(Value::as_string_lossy)
                            .unwrap_or_default(),
                    });
                }
            }
            Some(RedrawEvent::PopupmenuShow {
                items,
                selected: args.get(1)?.as_i64()?,
                row: args.get(2)?.as_i64()?,
                col: args.get(3)?.as_i64()?,
                grid: args.get(4)?.as_i64()?,
            })
        }
        "popupmenu_select" => Some(RedrawEvent::PopupmenuSelect {
            selected: args.first()?.as_i64()?,
        }),
        "popupmenu_hide" => Some(RedrawEvent::PopupmenuHide),
        "busy_start" => Some(RedrawEvent::BusyStart),
        "busy_stop" => Some(RedrawEvent::BusyStop),
        "flush" => Some(RedrawEvent::Flush),
        other => Some(RedrawEvent::Unknown {
            name: other.to_string(),
        }),
    }
}

fn value_to_option(v: &Value) -> OptionValue {
    match v {
        Value::Bool(b) => OptionValue::Bool(*b),
        Value::Int(i) => OptionValue::Int(*i),
        Value::Uint(u) => {
            i64::try_from(*u).map_or_else(|_| OptionValue::Other(u.to_string()), OptionValue::Int)
        }
        Value::Str(s) => OptionValue::String(s.clone()),
        Value::Bin(b) => OptionValue::String(String::from_utf8_lossy(b).into_owned()),
        other => OptionValue::Other(format!("{other:?}")),
    }
}
