//! Live Neovim session host driving [`nina_core::state::SessionCore`] over real RPC transports.
//!
//! Supports both owned Nvim child processes (`nvim --embed` over stdio) and attach mode
//! (connecting to an existing server socket or TCP endpoint without requiring a local `nvim`
//! executable).

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::net::{Shutdown, TcpStream};
#[cfg(target_os = "linux")]
use std::os::fd::OwnedFd;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use nina_core::config::{ConfigSource, LaunchMode, ResolvedConfig};
use nina_core::protocol::{
    NvimVersion, RefusalReason, SessionWorker, Ui2ProbeStatus, UiAttachOptions, WorkerFailure,
};
use nina_core::replay::{Capture, CaptureSaveError, Recorder};
use nina_core::state::{
    AsyncCompletion, BufferMetadata, CoreEffect, CoreInput, DisconnectCause, DispatchOutcome,
    InterruptedDispatch, MetadataTarget, PasteClipboardOutcome, PresentedFrame, RetryOffer,
    SessionCore, SessionLifecycle, SidebarFocusRefusal, SplitBuffer, SystemBackground, UserAction,
    WindowKind,
};

use crate::io_batch::WriteDisposition;
use crate::msgpack::Value;
use crate::rpc::{RpcClient, RpcError, RpcEvent, RpcWaker};
use crate::worker::{self, WakeSlot};

/// Read-only Lua probe that inspects `vim._core.ui2` without ever calling `require` or `enable`.
const READ_ONLY_UI2_PROBE_LUA: &str = "
local mode = vim.api.nvim_get_mode()
if vim.v.vim_did_enter == 0 or mode.blocking then
  return {
    status = 'pending',
    loaded = false,
    reason = 'waiting for startup / modal prompt to finish',
  }
end
local m = package.loaded['vim._core.ui2']
if m == nil then
  return { status = 'inactive', loaded = false, reason = 'vim._core.ui2 is not loaded' }
end
if type(m) ~= 'table' or type(m.cfg) ~= 'table' or type(m.augroup) ~= 'number' then
  return {
    status = 'unverifiable',
    loaded = true,
    reason = 'vim._core.ui2 has unexpected internal structure',
  }
end
if m.cfg.enable == false then
  return { status = 'inactive', loaded = true, reason = 'vim._core.ui2.cfg.enable is false' }
end
if m.cmd == nil or m.msg == nil then
  return {
    status = 'inactive',
    loaded = true,
    reason = 'vim._core.ui2 handlers not initialized (enable() had no attached UI)',
  }
end
local ok, autocmds = pcall(vim.api.nvim_get_autocmds, { group = m.augroup })
if not ok or type(autocmds) ~= 'table' then
  return {
    status = 'unverifiable',
    loaded = true,
    reason = 'failed to inspect nvim.ui2 autocmd group',
  }
end
if #autocmds == 0 then
  return { status = 'inactive', loaded = true, reason = 'nvim.ui2 autocmd group is empty' }
end
-- The UI option event alone cannot distinguish the stock list from a user choice.
local ok, font = pcall(vim.api.nvim_get_option_info2, 'guifont', {})
-- A same-size reattach can receive win_viewport and cells without win_pos.
-- Sample only current-tab splits, without entering windows or resizing the UI.
local tiles = {}
if ... then
  local api = vim.api
  for _, win in ipairs(api.nvim_tabpage_list_wins(0)) do
    local cfg = api.nvim_win_get_config(win)
    if cfg.relative == '' and not cfg.external then
      local pos = api.nvim_win_get_position(win)
      tiles[#tiles + 1] = {win, pos[1], pos[2], cfg.width, cfg.height}
    end
  end
end
return {
  tiles = tiles,
  status = 'active', loaded = true, reason = 'ui2 handlers and autocmds active',
  inherited_guifont = ok and not font.was_set and font.default or nil,
}
";

const READ_SPLIT_BUFFERS_LUA: &str = concat!(
    include_str!("ui2_snapshot.lua"),
    include_str!("read_windows.lua")
);
const OBSERVE_UI2_LUA: &str = concat!(
    include_str!("ui2_snapshot.lua"),
    include_str!("observe_ui2.lua")
);
const SNAPSHOT_UI2_LUA: &str = concat!(include_str!("ui2_snapshot.lua"), "publish()");
const SIDEBAR_BRIDGE_LUA: &str = include_str!("sidebar_bridge.lua");
const SELECT_TAB_LUA: &str = concat!(
    include_str!("sidebar_guard.lua"),
    include_str!("select_tab.lua")
);
const SELECT_BUFFER_LUA: &str = concat!(
    include_str!("sidebar_guard.lua"),
    include_str!("select_buffer.lua")
);

// Use VimL via nvim_call_function so the option setter retains our RPC script context.
// Neovim's SID_API_CLIENT (-9) and last_set_chan distinguish our writes from local scripts,
// including a user setting the same value again. Check provenance and UI ownership in the
// same request as the write; a Rust-side read followed by a write would race with either.
fn sync_background_expression(channel: u64, background: &'static str) -> String {
    format!(
        "({{uis, info, scheme -> \
          len(uis) != 1 || uis[0].chan != {channel} ? ['shared', &background] : \
          info.was_set && (info.last_set_chan != {channel} || info.last_set_sid != -9) \
            ? ['explicit', &background] : \
          &background ==# '{background}' ? ['unchanged', &background] : \
          [nvim_set_option_value('background', '{background}', {{}}), \
           [scheme ==# get(g:, 'colors_name', '') ? 'applied' : 'scheme-changed', &background]][1] \
        }})(nvim_list_uis(), nvim_get_option_info2('background', {{}}), get(g:, 'colors_name', ''))"
    )
}

/// Environment overrides used when spawning an owned Nvim child process (primarily for isolated tests).
#[derive(Debug, Default, Clone)]
pub struct SpawnEnv {
    /// If `true`, clear inherited environment before applying `vars`.
    pub clear_inherited: bool,
    /// Environment variables to set on the child process.
    pub vars: BTreeMap<String, String>,
    /// Environment variable names to remove from the child process.
    pub remove: Vec<String>,
}

#[derive(Debug)]
enum PendingRpc {
    SeedInitSettings,
    ObserveExit,
    NvimPid,
    InitSettings,
    UiAttach,
    ApiInfo,
    Ui2Probe { version: NvimVersion },
    Metadata { core_request_id: u64 },
    SplitBuffers { epoch: usize },
    OptionValue { name: String },
    PopupShadow { through: bool },
    SyncBackground { requested: &'static str },
    SidebarBridge,
    Quit,
}

enum TransportHandle {
    Owned {
        executable: String,
        child: Child,
        rpc: RpcClient,
    },
    Socket {
        endpoint: String,
        rpc: RpcClient,
        shutdown: SocketShutdown,
    },
    None,
}

impl TransportHandle {
    fn rpc(&self) -> Option<&RpcClient> {
        match self {
            Self::Owned { rpc, .. } | Self::Socket { rpc, .. } => Some(rpc),
            Self::None => None,
        }
    }
}

/// Live Neovim session host wrapping [`SessionCore`] and a real RPC transport.
pub struct LiveSession {
    config: ResolvedConfig,
    spawn_env: SpawnEnv,
    core: SessionCore,
    transport: TransportHandle,
    connecting: Option<PendingConnect>,
    channel: Option<u64>,
    restart_args: Option<Vec<Value>>,
    nvim_leaving: Option<(i64, bool)>,
    pending_cquit: Option<i64>,
    exit_status: u8,
    /// Process ID reported by the owned child's Nvim, to recognise its exit status.
    nvim_pid: Option<u32>,
    restart_count: u64,
    transport_epoch: u64,
    sent_unconfirmed_action: bool,
    pending_rpcs: HashMap<u64, PendingRpc>,
    pending_ui2_recheck: Option<(NvimVersion, Instant)>,
    recorder: Option<Recorder>,
    waker: Option<RpcWaker>,
    hold_metadata_replies: bool,
    held_metadata_replies: Vec<(u64, Result<BufferMetadata, String>)>,
}

impl LiveSession {
    /// Launches an owned Nvim session or attaches to an existing server according to `config`.
    ///
    /// Recording is disabled by default; pass `recorder = Some(...)` only for opt-in
    /// development captures. Failed launch or worker creation is reflected in the session
    /// lifecycle, without falling back to another executable or endpoint.
    pub fn start(config: ResolvedConfig, spawn_env: SpawnEnv, recorder: Option<Recorder>) -> Self {
        let mut session = Self::new(config, spawn_env, recorder);
        session.connect_current_mode();
        session
    }

    fn new(config: ResolvedConfig, spawn_env: SpawnEnv, recorder: Option<Recorder>) -> Self {
        let mode = config.launch_mode();
        let core = SessionCore::new(mode, config.columns.value, config.lines.value);
        let mut session = Self {
            config,
            spawn_env,
            core,
            transport: TransportHandle::None,
            connecting: None,
            channel: None,
            restart_args: None,
            nvim_leaving: None,
            pending_cquit: None,
            exit_status: 0,
            nvim_pid: None,
            restart_count: 0,
            transport_epoch: 0,
            sent_unconfirmed_action: false,
            pending_rpcs: HashMap::new(),
            pending_ui2_recheck: None,
            recorder: recorder.map(Recorder::with_recorded_transport),
            waker: None,
            hold_metadata_replies: false,
            held_metadata_replies: Vec::new(),
        };
        // Replay recognizes a leading tuning input as launch configuration.
        let tuning = session.config.launch_tuning();
        if tuning != session.core.environment().tuning {
            session.set_tuning(tuning);
        }
        if session.config.high_contrast.value {
            session.set_high_contrast(true);
        }
        session
    }

    /// Records a user-selected palette change for the next published frame.
    pub fn set_high_contrast(&mut self, enabled: bool) {
        self.feed_core_input(CoreInput::HighContrast { enabled });
    }

    /// Records a desktop color preference for this session and its replay.
    ///
    /// `None` means no automatic write. Explicit Nvim settings and shared UIs take precedence.
    pub fn set_system_background(&mut self, background: Option<SystemBackground>) {
        tracing::debug!(
            ?background,
            owned = self.is_owned(),
            "observed desktop background preference"
        );
        self.feed_core_input(CoreInput::SystemBackground { background });
    }

    /// Applies session-local presentation overrides from the development inspector.
    ///
    /// Recorded in a development capture so replay reproduces the experiment; never sent to Nvim.
    pub fn set_tuning(&mut self, value: nina_core::presentation::scene::Tuning) {
        self.feed_core_input(CoreInput::Tuning { value });
    }

    /// Whether a decorative transition is still running and needs another frame tick.
    pub fn motion_active(&self) -> bool {
        self.core.motion_active()
    }

    /// Advances the deterministic virtual clock by `delta_ms`; recorded so a replay reproduces
    /// any decorative transition that was running.
    pub fn frame_tick(&mut self, delta_ms: u64) {
        self.feed_core_input(CoreInput::FrameTick { delta_ms });
    }

    /// Reports the layout inputs the host measured; recorded so a replay lays frames out as
    /// they were painted.
    pub fn set_layout(&mut self, layout: nina_core::presentation::scene::LayoutParams) {
        self.feed_core_input(CoreInput::Presentation { layout });
    }

    /// Record host-selected typography when native font options change.
    pub fn set_typography(&mut self, fonts: nina_core::typography::RoleFonts) {
        self.feed_core_input(CoreInput::Typography {
            fonts: Arc::new(fonts),
        });
    }

    /// Returns the layout inputs the host last reported.
    pub fn layout(&self) -> nina_core::presentation::scene::LayoutParams {
        self.core.layout()
    }

    /// Registers a nonblocking, nonpanicking wake callback for RPC and attach worker events.
    /// A pending wake may invoke it on the calling thread before this returns.
    pub fn set_waker(&mut self, waker: RpcWaker) {
        if let Some(rpc) = self.transport.rpc() {
            rpc.set_waker(Arc::clone(&waker));
        }
        if let Some(pending) = &self.connecting {
            pending.wake.set(Arc::clone(&waker));
        }
        self.waker = Some(waker);
    }

    /// Borrows the immutable launch configuration snapshot used by this session.
    pub fn config(&self) -> &ResolvedConfig {
        &self.config
    }

    /// Borrows the underlying deterministic [`SessionCore`].
    pub fn core(&self) -> &SessionCore {
        &self.core
    }

    /// Returns the current [`SessionLifecycle`].
    pub fn lifecycle(&self) -> &SessionLifecycle {
        self.core.lifecycle()
    }

    /// Whether a requested grid size has not been confirmed by Nvim's `grid_resize` yet.
    pub fn grid_resize_pending(&self) -> bool {
        self.core.grid_resize_pending()
    }

    /// Returns the latest published [`PresentedFrame`].
    pub fn presented_frame(&self) -> &PresentedFrame {
        self.core.presented_frame()
    }

    /// Returns a zero-copy `Arc` handle to the latest published [`PresentedFrame`].
    pub fn presented_frame_arc(&self) -> Arc<PresentedFrame> {
        self.core.presented_frame_arc()
    }

    /// Returns the active outbound transport writer backend (`"io_uring"`, `"std-write"`, or `"none"`).
    pub fn writer_backend_name(&self) -> &'static str {
        self.transport
            .rpc()
            .map_or("none", RpcClient::writer_backend_name)
    }

    /// Sends a user action (`KeyInput`, `PointerClick`, `RequestClose`, `RequestRetry`, etc.)
    /// through [`SessionCore`] and executes any resulting [`CoreEffect`]s.
    pub fn send_user_action(&mut self, action: UserAction) -> Vec<CoreEffect> {
        if self
            .transport
            .rpc()
            .and_then(RpcClient::reader_failure)
            .is_some()
        {
            // Process ordered reader events before letting a user action target the view.
            self.poll();
        }
        let input = CoreInput::UserAction { action };
        self.feed_core_input(input)
    }

    /// Pumps all currently available inbound RPC events (redraws, async replies, disconnects)
    /// into [`SessionCore`] without blocking.
    pub fn poll(&mut self) -> usize {
        let mut processed = usize::from(self.poll_connect(Duration::ZERO));
        processed += usize::from(self.check_failed_send());
        loop {
            let ev = self.transport.rpc().and_then(RpcClient::try_recv_event);
            match ev {
                Some(event) => {
                    self.handle_rpc_event(event);
                    processed += 1;
                }
                None => break,
            }
        }
        self.maybe_recheck_pending_ui2();
        processed + usize::from(self.check_failed_send())
    }

    /// Instant at which a deferred `ui2` eligibility probe must be re-sent, if any.
    ///
    /// A probe can come back `Pending` while Nvim is still starting up; the recheck only runs
    /// inside [`Self::poll`]. An event-driven host that otherwise wakes only on RPC traffic must
    /// schedule a wakeup for this deadline, or eligibility stays pending once Nvim goes idle.
    pub fn next_recheck_deadline(&self) -> Option<Instant> {
        self.pending_ui2_recheck.as_ref().map(|(_, at)| *at)
    }

    /// Waits up to `timeout` for at least one inbound RPC event and drains any immediately
    /// following events.
    pub fn wait_event(&mut self, timeout: Duration) -> bool {
        if self.connecting.is_some() {
            return self.poll_connect(timeout);
        }
        self.maybe_recheck_pending_ui2();
        if self.check_failed_send() {
            return true;
        }
        let first = self
            .transport
            .rpc()
            .and_then(|rpc| rpc.recv_event_timeout(timeout));
        if let Some(event) = first {
            self.handle_rpc_event(event);
            self.poll();
            true
        } else {
            self.maybe_recheck_pending_ui2();
            self.check_failed_send()
        }
    }

    /// Pumps events until `predicate` becomes `true` or `timeout` elapses.
    pub fn wait_until<F>(&mut self, timeout: Duration, mut predicate: F) -> bool
    where
        F: FnMut(&Self) -> bool,
    {
        let deadline = Instant::now() + timeout;
        loop {
            self.poll();
            if predicate(self) {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let step = (deadline - now).min(Duration::from_millis(25));
            self.wait_event(step);
        }
    }

    /// Waits until eligibility verification completes (`Active`, `Refused`, or `Disconnected`).
    pub fn wait_for_eligibility(&mut self, timeout: Duration) -> SessionLifecycle {
        self.wait_until(timeout, |s| {
            matches!(
                s.lifecycle(),
                SessionLifecycle::Active
                    | SessionLifecycle::Refused { .. }
                    | SessionLifecycle::Disconnected { .. }
            )
        });
        self.lifecycle().clone()
    }

    /// Executes an explicit RPC call directly on the underlying transport (for test/inspector probes).
    ///
    /// # Errors
    /// Returns [`RpcError`] if no transport is active or the RPC call fails.
    pub fn rpc_call_sync(
        &self,
        method: &str,
        params: Vec<Value>,
        timeout: Duration,
    ) -> Result<Value, RpcError> {
        let rpc = self
            .transport
            .rpc()
            .ok_or_else(|| RpcError::TransportClosed {
                context: method.to_string(),
                detail: "no active RPC transport".to_string(),
            })?;
        rpc.call_sync(method, params, timeout)
    }

    /// Enables or disables holding asynchronous metadata replies in a local queue before
    /// delivering them to [`SessionCore`].
    ///
    /// Used by verification harnesses to hold a metadata reply pending during a modal prompt
    /// and release it after the prompt has rendered and accepted input.
    pub fn set_hold_metadata_replies(&mut self, hold: bool) {
        self.hold_metadata_replies = hold;
        if !hold {
            self.release_held_metadata_replies();
        }
    }

    /// Delivers all metadata replies held while [`Self::set_hold_metadata_replies`] was active.
    pub fn release_held_metadata_replies(&mut self) {
        let held = std::mem::take(&mut self.held_metadata_replies);
        for (request_id, result) in held {
            self.feed_core_input(CoreInput::AsyncCompletion {
                completion: AsyncCompletion::Metadata { request_id, result },
            });
        }
    }

    /// Returns the number of metadata replies currently held pending.
    pub fn held_metadata_count(&self) -> usize {
        self.held_metadata_replies.len()
    }

    /// Terminates an owned child process forcefully (simulating an unexpected crash/kill in tests).
    ///
    /// # Errors
    /// Returns an `io::Error` if signaling the owned child process fails.
    pub fn kill_owned_child(&mut self) -> io::Result<()> {
        if let TransportHandle::Owned { child, .. } = &mut self.transport {
            child.kill()?;
        }
        Ok(())
    }

    /// Extracts a clone of the recorded [`Capture`] if opt-in recording was enabled.
    pub fn snapshot_capture(&self) -> Option<Capture> {
        self.recorder.as_ref().map(|r| r.capture().clone())
    }

    /// Consumes the session and returns the finalized [`Capture`] if recording was enabled.
    pub fn finish_capture(mut self) -> Option<Capture> {
        self.take_capture()
    }

    /// Finalizes and returns the [`Capture`] if recording was enabled, without consuming the
    /// session. Hosts that own the session inside a UI entity call this once the session has
    /// ended; the recorder is taken, so a second call returns `None`.
    pub fn take_capture(&mut self) -> Option<Capture> {
        self.cleanup_transport();
        self.recorder.take().map(Recorder::finish)
    }

    /// Finalizes the recording and writes it independently of the editor lifecycle.
    ///
    /// Does not send a quit request or stop the transport.
    ///
    /// # Errors
    /// Returns [`CaptureSaveError::MissingRecorder`] if no recorder was installed or it was
    /// already finalized. A recorder is consumed even if serialization or writing fails, so
    /// the caller cannot offer to retry this recording. A failed write may leave a partial file.
    pub fn save_capture(&mut self, path: &Path) -> Result<(), CaptureSaveError> {
        self.recorder
            .take()
            .ok_or(CaptureSaveError::MissingRecorder)?
            .finish()
            .write_json(path)
    }

    /// Caller status for a completed owned quit. Zero unless Nvim confirmed cancellation.
    pub fn exit_status(&self) -> u8 {
        self.exit_status
    }

    /// Counts Nvim restart and `:connect` handoffs.
    pub fn restart_count(&self) -> u64 {
        self.restart_count
    }

    /// Generation of the input route, advanced on retirement and before explicit retry.
    /// A target captured in an earlier generation must not be used, even if its ID was reused.
    pub fn transport_epoch(&self) -> u64 {
        self.transport_epoch
    }

    fn is_owned(&self) -> bool {
        matches!(self.core.launch_mode(), LaunchMode::Owned { .. })
    }

    fn startup_target(&self) -> String {
        match self.core.launch_mode() {
            LaunchMode::Attach { endpoint } => endpoint.clone(),
            LaunchMode::Owned { executable, .. } => {
                executable.clone().unwrap_or_else(|| "nvim".into())
            }
        }
    }

    fn clear_transport_work(&mut self) {
        self.channel = None;
        self.restart_args = None;
        self.nvim_leaving = None;
        self.pending_cquit = None;
        self.nvim_pid = None;
        self.sent_unconfirmed_action = false;
        self.pending_rpcs.clear();
        self.held_metadata_replies.clear();
        self.pending_ui2_recheck = None;
    }

    fn connect_current_mode(&mut self) {
        self.cleanup_transport();
        self.clear_transport_work();

        match self.core.launch_mode().clone() {
            LaunchMode::Owned { executable, args } => {
                // A new child starts with the launch baseline, not the previous init's override.
                if self.core.environment().high_contrast != self.config.high_contrast.value {
                    self.set_high_contrast(self.config.high_contrast.value);
                }
                let selected = executable.unwrap_or_else(|| "nvim".to_string());
                let mut cmd = Command::new(&selected);
                cmd.arg("--embed").args(&args);
                cmd.stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null());
                if self.spawn_env.clear_inherited {
                    cmd.env_clear();
                }
                for key in &self.spawn_env.remove {
                    cmd.env_remove(key);
                }
                for (k, v) in &self.spawn_env.vars {
                    cmd.env(k, v);
                }

                match cmd.spawn() {
                    Ok(mut child) => {
                        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take())
                        else {
                            let _ = child.kill();
                            let _ = child.wait();
                            let reason = RefusalReason::MissingExecutable {
                                executable: selected,
                                reason: "spawned child did not expose piped stdio".to_string(),
                            };
                            self.feed_core_input(CoreInput::AsyncCompletion {
                                completion: AsyncCompletion::StartupFailed { reason },
                            });
                            return;
                        };
                        #[cfg(target_os = "linux")]
                        let rpc = RpcClient::start_fd(stdout, OwnedFd::from(stdin));
                        #[cfg(not(target_os = "linux"))]
                        let rpc = RpcClient::start(stdout, stdin);
                        if let Some(failure) = rpc.reader_failure() {
                            self.transport = TransportHandle::Owned {
                                executable: selected.clone(),
                                child,
                                rpc,
                            };
                            self.cleanup_transport();
                            self.finish_attach(Err(RefusalReason::WorkerFailed {
                                session: selected,
                                worker: SessionWorker::RpcReader,
                                failure,
                            }));
                            return;
                        }
                        if let Some(waker) = &self.waker {
                            rpc.set_waker(Arc::clone(waker));
                        }
                        tracing::info!(
                            executable = %selected,
                            writer = rpc.writer_backend_name(),
                            "launched owned Neovim process"
                        );
                        self.transport = TransportHandle::Owned {
                            executable: selected,
                            child,
                            rpc,
                        };
                        self.feed_core_input(CoreInput::AsyncCompletion {
                            completion: AsyncCompletion::TransportReady,
                        });
                    }
                    Err(err) => {
                        let reason = RefusalReason::MissingExecutable {
                            executable: selected,
                            reason: err.to_string(),
                        };
                        self.feed_core_input(CoreInput::AsyncCompletion {
                            completion: AsyncCompletion::StartupFailed { reason },
                        });
                    }
                }
            }
            LaunchMode::Attach { endpoint } => self.connect_server(endpoint),
        }
    }

    /// Connects to `endpoint` and reads its API version on a worker thread.
    ///
    /// Neither DNS, connect nor the version handshake may block the GUI, including the first
    /// attach, which runs before the window exists. Only the session thread issues
    /// `nvim_ui_attach`, after consuming the result in [`Self::poll_connect`].
    fn connect_server(&mut self, endpoint: String) {
        self.start_attach(endpoint, None);
    }

    fn start_attach(&mut self, endpoint: String, restart: Option<(Value, AsyncCompletion)>) {
        self.start_attach_with(endpoint, restart, probe_server);
    }

    fn start_attach_with<P>(
        &mut self,
        endpoint: String,
        restart: Option<(Value, AsyncCompletion)>,
        probe: P,
    ) where
        P: FnOnce(String, Option<Value>) -> Result<ServerProbe, RefusalReason> + Send + 'static,
    {
        self.cleanup_transport();
        self.clear_transport_work();
        let (tx, rx) = std::sync::mpsc::channel();
        // The host may register its waker after the worker has started.
        let wake = Arc::new(WakeSlot::default());
        if let Some(waker) = &self.waker {
            wake.set(Arc::clone(waker));
        }
        let worker_wake = Arc::clone(&wake);
        let address = endpoint.clone();
        let (config, original_loss) = restart.unzip();
        match worker::spawn("nina-connect", move || {
            let result = worker::contain(|| probe(address.clone(), config)).unwrap_or_else(|| {
                Err(RefusalReason::WorkerFailed {
                    session: address,
                    worker: SessionWorker::Attach,
                    failure: WorkerFailure::Stopped,
                })
            });
            if tx.send(result).is_ok() {
                let _ = worker::contain(|| worker_wake.notify());
            }
        }) {
            Ok(()) => {
                self.connecting = Some(PendingConnect {
                    original_loss,
                    endpoint,
                    result: rx,
                    wake,
                });
            }
            Err(_) => {
                if let Some(completion) = original_loss {
                    self.feed_core_input(CoreInput::AsyncCompletion { completion });
                } else {
                    self.finish_attach(Err(RefusalReason::WorkerFailed {
                        session: endpoint,
                        worker: SessionWorker::Attach,
                        failure: WorkerFailure::Unavailable,
                    }));
                }
            }
        }
    }

    fn poll_connect(&mut self, timeout: Duration) -> bool {
        let Some(pending) = self.connecting.take() else {
            return false;
        };
        let result = match pending.result.recv_timeout(timeout) {
            Ok(result) => result,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                self.connecting = Some(pending);
                return false;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                Err(RefusalReason::WorkerFailed {
                    session: pending.endpoint.clone(),
                    worker: SessionWorker::Attach,
                    failure: WorkerFailure::Stopped,
                })
            }
        };
        if let Some(completion) = pending.original_loss {
            if !matches!(&result, Ok(probe) if probe.version.is_supported()) {
                tracing::debug!("no verified restart successor after server disconnect");
                self.feed_core_input(CoreInput::AsyncCompletion { completion });
                return true;
            }
            self.begin_handoff(pending.endpoint);
        }
        self.finish_attach(result);
        true
    }

    fn finish_attach(&mut self, result: Result<ServerProbe, RefusalReason>) {
        let completion = match result {
            Err(reason) => AsyncCompletion::StartupFailed { reason },
            Ok(probe) if !probe.version.is_supported() => AsyncCompletion::EligibilityChecked {
                version: probe.version.clone(),
                ui2: Ui2ProbeStatus::Unverifiable {
                    reason: "skipped ui2 probe for unsupported Nvim version".into(),
                },
            },
            Ok(mut probe) => {
                if let Some((columns, lines)) = probe.size {
                    self.feed_core_input(CoreInput::AsyncCompletion {
                        completion: AsyncCompletion::ServerSize { columns, lines },
                    });
                }
                self.transport = std::mem::replace(&mut probe.transport, TransportHandle::None);
                if let Some(rpc) = self.transport.rpc() {
                    if let Some(waker) = &self.waker {
                        rpc.set_waker(Arc::clone(waker));
                    }
                    tracing::info!(
                        writer = rpc.writer_backend_name(),
                        "connected to Neovim server"
                    );
                }
                if let Some(rec) = &mut self.recorder {
                    rec.set_nvim_version(probe.version.clone());
                }
                AsyncCompletion::TransportReady
            }
        };
        self.feed_core_input(CoreInput::AsyncCompletion { completion });
    }

    /// Deliver a legacy host clipboard observation for offline replay.
    /// An error on this interface does not distinguish failure from absence. For explicit
    /// pastes, use [`Self::complete_paste_clipboard_read`] for typed failure feedback.
    pub fn complete_clipboard_read(&mut self, request_id: u64, result: Result<String, String>) {
        self.feed_core_input(CoreInput::AsyncCompletion {
            completion: AsyncCompletion::ClipboardRead { request_id, result },
        });
    }

    /// Resolve one explicit paste read, recording the observation for offline replay.
    ///
    /// Sends nonempty text to Nvim once if the request is current. The returned effects
    /// describe requests, not confirmation that Nvim inserted the text. A reported read
    /// failure emits host feedback and sends nothing. Cancelled, empty, duplicate, and
    /// stale results send nothing and produce no feedback.
    pub fn complete_paste_clipboard_read(
        &mut self,
        request_id: u64,
        outcome: PasteClipboardOutcome,
    ) -> Vec<CoreEffect> {
        self.feed_core_input(CoreInput::AsyncCompletion {
            completion: AsyncCompletion::PasteClipboardRead {
                request_id,
                outcome,
            },
        })
    }

    /// Record changes to the host's display scale (in thousandths) and motion preference.
    /// Focus is independently supplied through the window's focus events.
    pub fn set_window_environment(&mut self, scale_factor_milli: u32, reduce_motion: bool) {
        let env = self.core.environment();
        if env.reduce_motion != reduce_motion || env.scale_factor_milli != scale_factor_milli {
            self.feed_core_input(CoreInput::EnvironmentChange {
                scale_factor_milli,
                focused: env.focused,
                reduce_motion,
            });
        }
    }

    /// Record the host's current resolution for a named resource without repeating it on paint.
    /// `None` records an explicit absence, distinct from a resource not observed yet.
    pub fn record_resource_resolution(&mut self, name: &str, resolved: Option<&str>) {
        if self.core.resources().get(name).map(Option::as_deref) != Some(resolved) {
            self.feed_core_input(CoreInput::ResourceResolution {
                name: name.into(),
                resolved: resolved.map(str::to_owned),
            });
        }
    }

    /// Record the remainder of a wheel gesture for deterministic pixel scrolling.
    pub fn wheel_offset(&mut self, grid: u64, win: i64, rows: f32) {
        self.feed_core_input(CoreInput::WheelOffset { grid, win, rows });
    }

    /// Pin the current flush and visible float origins, including changes caused by resizing.
    pub fn mark_frame_painted(
        &mut self,
        floats: &[nina_core::presentation::scene::FloatingSurface],
    ) {
        let origins: Vec<_> = floats
            .iter()
            .filter(|f| f.scroll_row_start != 0 || f.scroll_col_start != 0)
            .map(|f| nina_core::state::CursorPosition {
                grid: f.grid,
                row: f.scroll_row_start,
                col: f.scroll_col_start,
            })
            .collect();
        if self.core.painted_frame().is_none_or(|frame| {
            frame.flush_index != self.presented_frame().flush_index
                || frame.menu_alpha.to_bits() != self.presented_frame().menu_alpha.to_bits()
                || self.presented_frame().popup_options_changed(frame)
                || frame.feedback.origins != origins
        }) {
            self.feed_core_input(if origins.is_empty() {
                CoreInput::FramePainted
            } else {
                CoreInput::ScrolledFramePainted { origins }
            });
        }
    }

    /// Pin the external surface's flush and current scroll motion without advancing main-window hits.
    pub fn mark_external_painted(&mut self, grid: u64) {
        let current = self.presented_frame();
        if self.core.grid_paint(grid).is_none_or(|painted| {
            painted.flush_index != current.flush_index
                || painted.menu_alpha.to_bits() != current.menu_alpha.to_bits()
                || current.popup_options_changed(painted)
                || painted.scroll.get(&grid) != current.scroll.get(&grid)
        }) {
            self.feed_core_input(CoreInput::ExternalFramePainted { grid });
        }
    }

    /// Record the current completion layout's row count for Nvim page navigation.
    ///
    /// Duplicate reports are ignored until the menu is reopened or its height changes.
    pub fn report_popupmenu_height(&mut self, rows: usize) {
        if let Ok(rows) = u16::try_from(rows)
            && self.core.needs_popupmenu_height(rows)
        {
            self.feed_core_input(CoreInput::PopupmenuPainted { rows });
        }
    }

    fn record_and_step(&mut self, input: CoreInput) -> Vec<CoreEffect> {
        if let Some(rec) = &mut self.recorder {
            rec.record(input.clone());
        }
        self.core.step(input)
    }

    fn feed_core_input(&mut self, input: CoreInput) -> Vec<CoreEffect> {
        let effects = self.record_and_step(input);
        self.execute_effects(effects.clone());
        effects
    }

    fn execute_effects(&mut self, effects: Vec<CoreEffect>) {
        // Stage outbound RPC frames into a bounded batch and flush them in one batched write
        // (via Linux `io_uring` or standard write fallback) instead of one syscall per effect.
        let mut staged: Vec<Value> = Vec::with_capacity(effects.len());

        let mut has_editor_action = false;
        for effect in effects {
            has_editor_action |= matches!(
                effect,
                CoreEffect::SendInput { .. }
                    | CoreEffect::Paste { .. }
                    | CoreEffect::SendMouse { .. }
                    | CoreEffect::SelectPopupmenuItem { .. }
                    | CoreEffect::SetCurrentTabpage { .. }
                    | CoreEffect::SetCurrentBuf { .. }
                    | CoreEffect::SetCurrentWindow { .. }
                    | CoreEffect::CloseWindow { .. }
            );
            match effect {
                CoreEffect::AttachUi {
                    width,
                    height,
                    options,
                } => {
                    if let Some(rpc) = self.transport.rpc() {
                        if self.is_owned() {
                            // --embed waits for nvim_ui_attach before sourcing user init.
                            let msgid = rpc.alloc_msgid();
                            self.pending_rpcs
                                .insert(msgid, PendingRpc::SeedInitSettings);
                            staged.push(encode_request(
                                msgid,
                                "nvim_set_var",
                                vec![
                                    Value::Str("nina".into()),
                                    Value::Map(vec![(
                                        Value::Str("high-contrast".into()),
                                        Value::Bool(self.config.high_contrast.value),
                                    )]),
                                ],
                            ));
                        }
                        if matches!(self.transport, TransportHandle::Owned { .. }) {
                            // Nvim reserves channel 1 for stdio (see :help channel-stdio).
                            let msgid = rpc.alloc_msgid();
                            self.pending_rpcs.insert(msgid, PendingRpc::ObserveExit);
                            staged.push(encode_request(
                                msgid,
                                "nvim_create_autocmd",
                                observe_exit_args(1),
                            ));
                            // Extra API call: whether the child is Nvim itself or a launcher.
                            let msgid = rpc.alloc_msgid();
                            self.pending_rpcs.insert(msgid, PendingRpc::NvimPid);
                            staged.push(encode_request(
                                msgid,
                                "nvim_call_function",
                                vec![Value::Str("getpid".into()), Value::Array(vec![])],
                            ));
                        }
                        let msgid = rpc.alloc_msgid();
                        self.pending_rpcs.insert(msgid, PendingRpc::UiAttach);
                        staged.push(encode_request(
                            msgid,
                            "nvim_ui_attach",
                            vec![
                                Value::Uint(u64::from(width)),
                                Value::Uint(u64::from(height)),
                                encode_ui_attach_options(&options),
                            ],
                        ));
                    }
                }
                CoreEffect::ObserveUi2 { subscribe } => {
                    if let Some(channel) = self.channel {
                        staged.push(encode_notification(
                            "nvim_exec_lua",
                            vec![
                                Value::Str(
                                    if subscribe {
                                        OBSERVE_UI2_LUA
                                    } else {
                                        SNAPSHOT_UI2_LUA
                                    }
                                    .into(),
                                ),
                                Value::Array(vec![Value::Uint(channel)]),
                            ],
                        ));
                        if subscribe {
                            for observer in [
                                include_str!("observe_terminals.lua"),
                                include_str!("observe_language_map.lua"),
                            ] {
                                staged.push(encode_notification(
                                    "nvim_exec_lua",
                                    vec![
                                        Value::Str(observer.into()),
                                        Value::Array(vec![Value::Uint(channel)]),
                                    ],
                                ));
                            }
                            if let Some(rpc) = self.transport.rpc() {
                                let msgid = rpc.alloc_msgid();
                                self.pending_rpcs.insert(msgid, PendingRpc::SidebarBridge);
                                staged.push(encode_request(
                                    msgid,
                                    "nvim_exec_lua",
                                    vec![
                                        Value::Str(SIDEBAR_BRIDGE_LUA.into()),
                                        Value::Array(vec![Value::Uint(channel)]),
                                    ],
                                ));
                            }
                        }
                    }
                }
                CoreEffect::CheckEligibility => {
                    if let Some(rpc) = self.transport.rpc() {
                        let msgid = rpc.alloc_msgid();
                        self.pending_rpcs.insert(msgid, PendingRpc::ApiInfo);
                        staged.push(encode_request(msgid, "nvim_get_api_info", vec![]));
                    }
                }
                CoreEffect::SyncBackground { background } => {
                    if self.is_owned()
                        && let (Some(rpc), Some(channel)) = (self.transport.rpc(), self.channel)
                    {
                        let requested = match background {
                            SystemBackground::Light => "light",
                            SystemBackground::Dark => "dark",
                        };
                        let msgid = rpc.alloc_msgid();
                        self.pending_rpcs
                            .insert(msgid, PendingRpc::SyncBackground { requested });
                        staged.push(encode_request(
                            msgid,
                            "nvim_call_function",
                            vec![
                                Value::Str("eval".into()),
                                Value::Array(vec![Value::Str(sync_background_expression(
                                    channel, requested,
                                ))]),
                            ],
                        ));
                    }
                }
                CoreEffect::Paste { text } => {
                    staged.push(encode_notification(
                        "nvim_paste",
                        vec![Value::Str(text), Value::Bool(true), Value::Int(-1)],
                    ));
                }
                CoreEffect::SendInput { keys } => {
                    staged.push(encode_notification("nvim_input", vec![Value::Str(keys)]));
                }
                CoreEffect::SetUiFocus { focused } => {
                    staged.push(encode_notification(
                        "nvim_ui_set_focus",
                        vec![Value::Bool(focused)],
                    ));
                }
                CoreEffect::SendMouse {
                    button,
                    action,
                    modifier,
                    grid,
                    row,
                    col,
                } => {
                    staged.push(encode_notification(
                        "nvim_input_mouse",
                        vec![
                            Value::Str(button),
                            Value::Str(action),
                            Value::Str(modifier),
                            Value::Uint(grid),
                            Value::Uint(u64::from(row)),
                            Value::Uint(u64::from(col)),
                        ],
                    ));
                }
                CoreEffect::SelectPopupmenuItem { item, accept } => {
                    staged.push(encode_notification(
                        "nvim_select_popupmenu_item",
                        vec![
                            Value::Uint(item as u64),
                            Value::Bool(accept),
                            Value::Bool(accept),
                            Value::Map(vec![]),
                        ],
                    ));
                }
                CoreEffect::ResizeUi { width, height } => {
                    staged.push(encode_notification(
                        "nvim_ui_try_resize",
                        vec![
                            Value::Uint(u64::from(width)),
                            Value::Uint(u64::from(height)),
                        ],
                    ));
                }
                CoreEffect::ResizeGrid {
                    grid,
                    width,
                    height,
                } => {
                    staged.push(encode_notification(
                        "nvim_ui_try_resize_grid",
                        vec![
                            Value::Uint(grid),
                            Value::Uint(u64::from(width)),
                            Value::Uint(u64::from(height)),
                        ],
                    ));
                }
                CoreEffect::QueryMetadata {
                    request_id,
                    target,
                    epoch: _,
                } => {
                    if let Some(rpc) = self.transport.rpc() {
                        let MetadataTarget::Buffer { buffer } = target;
                        // Direct-object public API read via nvim_call_atomic; never switches
                        // current buffer, window, or editor options.
                        let calls = Value::Array(vec![
                            Value::Array(vec![
                                Value::Str("nvim_get_option_value".into()),
                                Value::Array(vec![
                                    Value::Str("modified".into()),
                                    Value::Map(vec![(
                                        Value::Str("buf".into()),
                                        Value::Int(buffer),
                                    )]),
                                ]),
                            ]),
                            Value::Array(vec![
                                Value::Str("nvim_buf_get_name".into()),
                                Value::Array(vec![Value::Int(buffer)]),
                            ]),
                        ]);
                        let msgid = rpc.alloc_msgid();
                        self.pending_rpcs.insert(
                            msgid,
                            PendingRpc::Metadata {
                                core_request_id: request_id,
                            },
                        );
                        staged.push(encode_request(msgid, "nvim_call_atomic", vec![calls]));
                    }
                }
                CoreEffect::QuerySplitBuffers { epoch, windows } => {
                    if let (Some(rpc), Some(channel)) = (self.transport.rpc(), self.channel) {
                        let msgid = rpc.alloc_msgid();
                        self.pending_rpcs
                            .insert(msgid, PendingRpc::SplitBuffers { epoch });
                        staged.push(encode_request(
                            msgid,
                            "nvim_exec_lua",
                            vec![
                                Value::Str(READ_SPLIT_BUFFERS_LUA.into()),
                                Value::Array(vec![
                                    Value::Uint(channel),
                                    Value::Array(windows.into_iter().map(Value::Int).collect()),
                                ]),
                            ],
                        ));
                    }
                }
                CoreEffect::SetPopupmenuHeight { rows } => {
                    staged.push(encode_notification(
                        "nvim_ui_pum_set_height",
                        vec![Value::Uint(u64::from(rows))],
                    ));
                }
                CoreEffect::QueryPopupShadow { through } => {
                    if let Some(rpc) = self.transport.rpc() {
                        let msgid = rpc.alloc_msgid();
                        let name = if through {
                            "PmenuShadowThrough"
                        } else {
                            "PmenuShadow"
                        };
                        let opts = Value::Map(vec![
                            (Value::Str("name".into()), Value::Str(name.into())),
                            (Value::Str("link".into()), Value::Bool(false)),
                            (Value::Str("create".into()), Value::Bool(false)),
                        ]);
                        self.pending_rpcs
                            .insert(msgid, PendingRpc::PopupShadow { through });
                        staged.push(encode_request(
                            msgid,
                            "nvim_get_hl",
                            vec![Value::Uint(0), opts],
                        ));
                    }
                }
                CoreEffect::QueryOption { name } => {
                    if let Some(rpc) = self.transport.rpc() {
                        let msgid = rpc.alloc_msgid();
                        let method_params = vec![Value::Str(name.clone()), Value::Map(vec![])];
                        self.pending_rpcs
                            .insert(msgid, PendingRpc::OptionValue { name });
                        staged.push(encode_request(
                            msgid,
                            "nvim_get_option_value",
                            method_params,
                        ));
                    }
                }
                CoreEffect::ClipboardRead { .. } | CoreEffect::PasteClipboardReadFailed { .. } => {
                    // Host clipboard integration belongs to the native window layer; no live
                    // clipboard access happens in the headless transport layer.
                }
                CoreEffect::ReportPendingOperator => {
                    staged.push(encode_notification(
                        "nvim_exec_lua",
                        vec![
                            Value::Str(include_str!("sidebar_guard.lua").into()),
                            Value::Array(vec![]),
                        ],
                    ));
                }
                CoreEffect::ReportSidebarFocusRefused { reason } => {
                    // Same channel as a refused buffer or tab switch: the message area.
                    let message = match reason {
                        SidebarFocusRefusal::NoTarget => {
                            "No sidebar card for the current buffer or tab. Nothing focused."
                        }
                        SidebarFocusRefusal::QuitPending => {
                            "Neovim is answering a quit request. Nothing focused."
                        }
                    };
                    staged.push(encode_notification(
                        "nvim_echo",
                        vec![
                            Value::Array(vec![Value::Array(vec![
                                Value::Str(message.into()),
                                Value::Str("ErrorMsg".into()),
                            ])]),
                            Value::Bool(true),
                            Value::Map(vec![]),
                        ],
                    ));
                }
                CoreEffect::SetCurrentTabpage { tab } => {
                    staged.push(encode_notification(
                        "nvim_exec_lua",
                        vec![
                            Value::Str(SELECT_TAB_LUA.into()),
                            Value::Array(vec![Value::Int(tab)]),
                        ],
                    ));
                }
                CoreEffect::SetCurrentBuf { buffer } => {
                    staged.push(encode_notification(
                        "nvim_exec_lua",
                        vec![
                            Value::Str(SELECT_BUFFER_LUA.into()),
                            Value::Array(vec![
                                Value::Int(buffer),
                                Value::Uint(self.channel.unwrap_or_default()),
                            ]),
                        ],
                    ));
                }
                CoreEffect::FocusHoveredSplit { win } => {
                    staged.push(encode_notification(
                        "nvim_exec_lua",
                        vec![
                            Value::Str(include_str!("hover_split.lua").into()),
                            Value::Array(vec![Value::Int(win)]),
                        ],
                    ));
                }
                CoreEffect::SetCurrentWindow { win } => {
                    staged.push(encode_notification(
                        "nvim_set_current_win",
                        vec![Value::Int(win)],
                    ));
                }
                CoreEffect::CloseWindow { win } => {
                    staged.push(encode_notification(
                        "nvim_win_close",
                        vec![Value::Int(win), Value::Bool(false)],
                    ));
                }
                CoreEffect::DetachUi | CoreEffect::RefuseAndClose { .. } => {
                    if !self.send_batch(&staged, has_editor_action) {
                        return;
                    }
                    staged.clear();
                    has_editor_action = false;
                    self.cleanup_transport();
                }
                CoreEffect::RequestQuit => {
                    if let Some(rpc) = self.transport.rpc() {
                        let msgid = rpc.alloc_msgid();
                        self.pending_rpcs.insert(msgid, PendingRpc::Quit);
                        staged.push(encode_request(
                            msgid,
                            "nvim_command",
                            vec![Value::Str("qall".into())],
                        ));
                    }
                }
                CoreEffect::RetrySession { offer } => {
                    staged.clear();
                    has_editor_action = false;
                    self.transport_epoch = self.transport_epoch.wrapping_add(1);
                    match offer {
                        RetryOffer::RetryServer { endpoint } => self.connect_server(endpoint),
                        RetryOffer::NewOwnedLaunch { .. } => {
                            self.connect_current_mode();
                        }
                    }
                }
            }
        }

        self.send_batch(&staged, has_editor_action);
    }

    fn send_batch(&mut self, staged: &[Value], has_editor_action: bool) -> bool {
        if staged.is_empty() {
            return true;
        }
        let Some(rpc) = self.transport.rpc() else {
            return false;
        };
        if rpc.write_batch(staged).is_ok() {
            self.sent_unconfirmed_action |= has_editor_action;
            true
        } else {
            if has_editor_action || !self.observe_close_after_optional_send() {
                self.check_failed_send();
            }
            false
        }
    }

    fn observe_close_after_optional_send(&mut self) -> bool {
        let Some(rpc) = self.transport.rpc() else {
            return false;
        };
        if rpc.failed_send() != Some(WriteDisposition::NotSent) {
            return false;
        }
        // A final redraw can trigger an optional query just as Neovim quits or restarts.
        // The writer is already sealed. Give the reader a bounded chance to supply ordered
        // lifecycle evidence, never running another effect on this stream while waiting.
        let deadline = Instant::now() + Duration::from_millis(25);
        while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
            let Some(rpc) = self.transport.rpc() else {
                return false;
            };
            match rpc.recv_event_timeout(remaining) {
                // :connect can precede a clean exit on the old stream. Losing the
                // handoff here would classify the exit as a request to close Nina.
                Some(event @ RpcEvent::Connect { .. }) => {
                    self.handle_rpc_event(event);
                    return true;
                }
                Some(RpcEvent::Restart { args }) => self.restart_args = Some(args),
                Some(RpcEvent::TransportClosed { kind, detail }) => {
                    self.classify_transport_close(kind, detail);
                    return true;
                }
                Some(RpcEvent::ReaderFailed(failure)) => {
                    self.reader_failed(failure);
                    return true;
                }
                // Pending requests retire with this stream. Don't initiate work
                // from their replies or honor a focus request on the frozen view.
                Some(RpcEvent::AsyncResponse { .. } | RpcEvent::SidebarFocusRequest) => {}
                // Preserve the last frame and capture without dispatching
                // redraw effects back onto the sealed stream.
                Some(update) => self.process_rpc_event(update, Self::record_and_step),
                None => break,
            }
        }
        false
    }

    fn check_failed_send(&mut self) -> bool {
        let Some(disposition) = self.transport.rpc().and_then(RpcClient::failed_send) else {
            return false;
        };
        self.stop_transport(
            "failed to send an RPC batch".into(),
            Some(match disposition {
                WriteDisposition::NotSent => DispatchOutcome::NotSent,
                WriteDisposition::PossiblySent => DispatchOutcome::PossiblyApplied,
            }),
        );
        true
    }

    fn handle_rpc_event(&mut self, event: RpcEvent) {
        self.process_rpc_event(event, Self::feed_core_input);
    }

    fn process_rpc_event(
        &mut self,
        event: RpcEvent,
        apply: fn(&mut Self, CoreInput) -> Vec<CoreEffect>,
    ) {
        match event {
            RpcEvent::Redraw(events) => {
                apply(self, CoreInput::RedrawBatch { events });
            }
            RpcEvent::Ui2 {
                windows,
                cmdheight,
                messagesopt,
                laststatus,
            } => {
                use nina_core::protocol::OptionValue;
                for (name, value) in [
                    ("cmdheight", OptionValue::Int(cmdheight)),
                    ("messagesopt", OptionValue::String(messagesopt)),
                    ("laststatus", OptionValue::Int(laststatus)),
                ] {
                    if self.presented_frame().options.get(name) != Some(&value) {
                        apply(
                            self,
                            CoreInput::AsyncCompletion {
                                completion: AsyncCompletion::OptionValue {
                                    name: name.into(),
                                    value,
                                },
                            },
                        );
                    }
                }
                if self.presented_frame().ui2_windows != windows {
                    apply(
                        self,
                        CoreInput::AsyncCompletion {
                            completion: AsyncCompletion::Ui2Windows { windows },
                        },
                    );
                }
            }
            RpcEvent::PopupOption(name, value) => {
                if self.presented_frame().popupmenu.is_some() {
                    apply(
                        self,
                        CoreInput::AsyncCompletion {
                            completion: AsyncCompletion::OptionValue { name, value },
                        },
                    );
                }
            }
            RpcEvent::LanguageMap(active) => {
                apply(
                    self,
                    CoreInput::AsyncCompletion {
                        completion: AsyncCompletion::LanguageMap { active },
                    },
                );
            }
            RpcEvent::Terminal { buffer, update } => {
                apply(
                    self,
                    CoreInput::AsyncCompletion {
                        completion: AsyncCompletion::Terminal { buffer, update },
                    },
                );
            }
            RpcEvent::Connect { endpoint } => {
                self.begin_handoff(endpoint.clone());
                self.connect_server(endpoint);
            }
            // The announcement precedes QuitPre and may still be canceled.
            RpcEvent::Restart { args } => self.restart_args = Some(args),
            RpcEvent::SidebarFocusRequest => {
                tracing::debug!("Neovim requested sidebar focus");
                self.send_user_action(UserAction::SidebarFocusRequest);
            }
            RpcEvent::Cquit(status) => {
                if self.is_owned() {
                    self.pending_cquit = Some(status);
                }
            }
            RpcEvent::NvimLeaving { status, restarting } => {
                if self.is_owned() {
                    self.nvim_leaving = Some((status, restarting));
                }
            }
            RpcEvent::AsyncResponse { msgid, result } => {
                let Some(pending) = self.pending_rpcs.remove(&msgid) else {
                    return;
                };
                match pending {
                    PendingRpc::SeedInitSettings => {
                        if result.is_err() {
                            tracing::warn!("could not initialize vim.g.nina before Neovim startup");
                        }
                    }
                    PendingRpc::ObserveExit => {
                        if result.is_err() {
                            tracing::warn!("could not observe owned Neovim exit intent");
                        }
                    }
                    PendingRpc::NvimPid => {
                        self.nvim_pid = result
                            .ok()
                            .and_then(|pid| pid.as_u64())
                            .and_then(|pid| u32::try_from(pid).ok());
                    }
                    PendingRpc::InitSettings => self.apply_init_settings(result.as_ref().ok()),
                    PendingRpc::UiAttach => {
                        let completion = if result.is_ok() {
                            AsyncCompletion::UiAttached
                        } else {
                            AsyncCompletion::StartupFailed {
                                reason: RefusalReason::UiAttachFailed {
                                    session: self.startup_target(),
                                },
                            }
                        };
                        self.feed_core_input(CoreInput::AsyncCompletion { completion });
                    }
                    PendingRpc::ApiInfo => {
                        self.channel = result
                            .as_ref()
                            .ok()
                            .and_then(Value::as_array)
                            .and_then(|values| values.first())
                            .and_then(Value::as_u64);
                        if let Some(version) =
                            result.ok().and_then(|v| parse_api_info_version(&v).ok())
                        {
                            tracing::debug!(
                                nvim_version = %version,
                                supported = version.is_supported(),
                                "received Neovim API version"
                            );
                            if let Some(rec) = &mut self.recorder {
                                rec.set_nvim_version(version.clone());
                            }
                            if version.is_supported() {
                                self.send_ui2_probe(version);
                            } else {
                                self.feed_core_input(CoreInput::AsyncCompletion {
                                    completion: AsyncCompletion::EligibilityChecked {
                                        version,
                                        ui2: Ui2ProbeStatus::Unverifiable {
                                            reason: "skipped ui2 probe for unsupported version"
                                                .into(),
                                        },
                                    },
                                });
                            }
                        } else {
                            let reason = RefusalReason::HandshakeFailed {
                                session: self.startup_target(),
                            };
                            self.feed_core_input(CoreInput::AsyncCompletion {
                                completion: AsyncCompletion::StartupFailed { reason },
                            });
                        }
                    }
                    PendingRpc::Ui2Probe { version } => {
                        if let Ok(value) = &result
                            && let Some(tiles) = value.map_get("tiles").and_then(Value::as_array)
                        {
                            for tile in tiles {
                                if let Some(completion) = attached_tile(tile) {
                                    self.feed_core_input(CoreInput::AsyncCompletion { completion });
                                }
                            }
                        }
                        let inherited_guifont = result
                            .as_ref()
                            .ok()
                            .and_then(|value| value.map_get("inherited_guifont"))
                            .and_then(Value::as_string_lossy);
                        match parse_ui2_probe_result(
                            result.map_err(|_| "Nvim did not complete the ui2 probe".into()),
                            self.core.observed_ext_messages(),
                        ) {
                            ParsedUi2Probe::Pending => {
                                tracing::debug!(
                                    "ui2 probe deferred while startup or modal prompt is active"
                                );
                                // Owned Nvim is still in startup (possibly displaying a prompt);
                                // recheck shortly without blocking prompt input or redraws.
                                self.pending_ui2_recheck =
                                    Some((version, Instant::now() + Duration::from_millis(20)));
                            }
                            ParsedUi2Probe::Final(ui2) => {
                                if matches!(ui2, Ui2ProbeStatus::Active)
                                    && let Some(value) = inherited_guifont
                                {
                                    self.feed_core_input(CoreInput::AsyncCompletion {
                                        completion: AsyncCompletion::InheritedGuifont { value },
                                    });
                                }
                                tracing::debug!(
                                    active = matches!(ui2, Ui2ProbeStatus::Active),
                                    "ui2 eligibility probe finished"
                                );
                                if matches!(ui2, Ui2ProbeStatus::Active)
                                    && self.is_owned()
                                    && let Some(rpc) = self.transport.rpc()
                                    && let Ok(msgid) = rpc.send_request_async(
                                        "nvim_get_var",
                                        vec![Value::Str("nina".into())],
                                    )
                                {
                                    self.pending_rpcs.insert(msgid, PendingRpc::InitSettings);
                                }
                                if self.check_failed_send() {
                                    return;
                                }
                                self.feed_core_input(CoreInput::AsyncCompletion {
                                    completion: AsyncCompletion::EligibilityChecked {
                                        version,
                                        ui2,
                                    },
                                });
                            }
                        }
                    }
                    PendingRpc::SyncBackground { requested } => {
                        let outcome = result.as_ref().ok().and_then(Value::as_array);
                        if let Some([status, effective]) = outcome {
                            let effective = effective.as_str();
                            match status.as_str() {
                                Some("scheme-changed") => tracing::warn!(
                                    requested,
                                    ?effective,
                                    "Neovim changed the colorscheme while applying background"
                                ),
                                status => tracing::debug!(
                                    requested,
                                    ?effective,
                                    ?status,
                                    "Neovim background sync result"
                                ),
                            }
                        } else {
                            tracing::warn!(requested, "Neovim background sync failed");
                        }
                    }
                    PendingRpc::Metadata { core_request_id } => {
                        let parsed =
                            parse_atomic_buffer_metadata(result.map_err(|e| e.to_string()));
                        if self.hold_metadata_replies {
                            self.held_metadata_replies.push((core_request_id, parsed));
                        } else {
                            self.feed_core_input(CoreInput::AsyncCompletion {
                                completion: AsyncCompletion::Metadata {
                                    request_id: core_request_id,
                                    result: parsed,
                                },
                            });
                        }
                    }
                    PendingRpc::SplitBuffers { epoch } => {
                        self.feed_core_input(CoreInput::AsyncCompletion {
                            completion: AsyncCompletion::SplitBuffers {
                                epoch,
                                result: result.ok().as_ref().and_then(parse_split_buffers),
                            },
                        });
                    }
                    PendingRpc::PopupShadow { through } => {
                        let number = |key| result.as_ref().ok()?.map_get(key)?.as_i64();
                        let fill = nina_core::state::PopupShadow {
                            background: number("bg").and_then(|n| u32::try_from(n).ok()),
                            blend: number("blend").and_then(|n| u8::try_from(n.clamp(0, 100)).ok()),
                        };
                        self.feed_core_input(CoreInput::AsyncCompletion {
                            completion: AsyncCompletion::PopupShadow { through, fill },
                        });
                    }
                    PendingRpc::OptionValue { name } => {
                        if let Ok(val) = result {
                            let option_val = match val {
                                Value::Bool(b) => nina_core::protocol::OptionValue::Bool(b),
                                Value::Int(i) => nina_core::protocol::OptionValue::Int(i),
                                Value::Uint(u) => i64::try_from(u).map_or_else(
                                    |_| nina_core::protocol::OptionValue::Other(u.to_string()),
                                    nina_core::protocol::OptionValue::Int,
                                ),
                                Value::Str(s) => nina_core::protocol::OptionValue::String(s),
                                other => {
                                    nina_core::protocol::OptionValue::Other(format!("{other:?}"))
                                }
                            };
                            self.feed_core_input(CoreInput::AsyncCompletion {
                                completion: AsyncCompletion::OptionValue {
                                    name,
                                    value: option_val,
                                },
                            });
                        }
                    }
                    PendingRpc::SidebarBridge => log_sidebar_bridge(result.as_ref().ok()),
                    PendingRpc::Quit => {
                        // A returned :qall can mean the user canceled confirmation without
                        // an Ex error. Finalize a successful quit only when transport closes.
                        self.feed_core_input(CoreInput::AsyncCompletion {
                            completion: AsyncCompletion::QuitResult {
                                ok: false,
                                error: result.err().map(|err| err.to_string()),
                            },
                        });
                    }
                }
            }
            RpcEvent::TransportClosed { kind, detail } => self.transport_closed(kind, detail),
            RpcEvent::ReaderFailed(failure) => self.reader_failed(failure),
        }
    }

    fn reader_failed(&mut self, failure: WorkerFailure) {
        if !self.check_failed_send() {
            self.stop_transport(format!("Nina's RPC reader {failure}"), None);
        }
    }

    fn begin_handoff(&mut self, endpoint: String) {
        self.feed_core_input(CoreInput::AsyncCompletion {
            completion: AsyncCompletion::ConnectRequested { endpoint },
        });
        self.restart_count = self.restart_count.wrapping_add(1);
    }

    fn transport_closed(&mut self, kind: io::ErrorKind, detail: String) {
        if !self.check_failed_send() {
            self.classify_transport_close(kind, detail);
        }
    }

    fn classify_transport_close(&mut self, kind: io::ErrorKind, detail: String) {
        let eof = kind == io::ErrorKind::UnexpectedEof;
        let leaving = self.nvim_leaving.take();
        let mut child_status = None;
        let mut child_is_nvim = false;
        let cause = match &mut self.transport {
            TransportHandle::Owned {
                executable, child, ..
            } => match wait_child_bounded(child, Duration::from_millis(500)) {
                Some(status) => {
                    child_status = status.code().map(i64::from);
                    // Read while the unreaped child was alive, so the PID was not reused.
                    // Assumes one PID namespace: a launcher that unshares it (bwrap
                    // --unshare-pid) could report a small PID equal to the child's.
                    child_is_nvim = self.nvim_pid == Some(child.id());
                    DisconnectCause::ChildExited {
                        executable: executable.clone(),
                        exit_code: status.code(),
                        #[cfg(unix)]
                        signal: status.signal(),
                        #[cfg(not(unix))]
                        signal: None,
                    }
                }
                None => DisconnectCause::ChildStatusUnknown {
                    executable: executable.clone(),
                    detail,
                },
            },
            TransportHandle::Socket { endpoint, .. } => DisconnectCause::ServerStateUnknown {
                endpoint: endpoint.clone(),
                detail,
            },
            TransportHandle::None => return,
        };
        // A socket may close before VimLeave. Neither EOF nor reset proves a
        // restart: probe_server must verify the successor's startreason first.
        #[cfg(target_os = "linux")]
        if !self.is_owned()
            && let Some(args) = self.restart_args.take()
            && let Some((endpoint, config)) = attached_restart_target(kind, &args)
        {
            self.feed_core_input(CoreInput::AsyncCompletion {
                completion: AsyncCompletion::CheckingRestart,
            });
            let completion = self.loss_completion(cause, None);
            self.start_attach(endpoint.to_owned(), Some((config.clone(), completion)));
            return;
        }
        if (eof || leaving.is_some()) && self.is_owned() {
            let is_child = matches!(self.transport, TransportHandle::Owned { .. });
            let child_succeeded = child_status == Some(0);
            // VimLeave distinguishes a canceled restart followed by a normal quit.
            // The original child additionally has an independently observable exit status.
            // An announcement alone may be left over from an earlier E37.
            #[cfg(target_os = "linux")]
            if leaving == Some((0, true)) && (!is_child || child_succeeded) {
                let args = self.restart_args.take().unwrap_or_default();
                self.reconnect_after_restart(&args);
                return;
            }
            // A launcher can exit zero even when its Neovim died. Require Neovim's own
            // non-restart exit observation, as for an owned editor reached through a socket.
            // 'eventignore' or :noautocmd can suppress both exit autocmds. getout() sets
            // v:exiting to the status it passes to os_exit(), which only raises it, so Nvim's
            // own zero status is what VimLeave would have reported, except v:exitreason:
            // a restart is recognised by its announcement, even a refused one left over.
            // Deadly signals and a lost stdio channel go through preserve_exit: status 1.
            let quit = match leaving {
                Some((0, false)) => !is_child || child_succeeded,
                None => child_is_nvim && child_succeeded && self.restart_args.is_none(),
                Some(_) => false,
            };
            // A nonzero child status alone could be a crash. Corroborate error_exit
            // with Nvim's own exit observation or the actual child's wait status.
            let cancelled = self.pending_cquit.filter(|&code| {
                let announced = leaving == Some((code, false));
                if !is_child {
                    return announced;
                }
                // Unix wait status retains only the low byte.
                #[cfg(unix)]
                let code = code & 0xff;
                (announced || (leaving.is_none() && child_is_nvim)) && child_status == Some(code)
            });
            let normal_quit = quit && self.pending_cquit.is_none();
            if (normal_quit || cancelled.is_some()) && self.lifecycle().accepts_input() {
                self.cleanup_transport();
                self.clear_transport_work();
                // Nonportable counts must never turn cancellation into success.
                self.exit_status = u8::try_from(cancelled.unwrap_or(0)).unwrap_or(1);
                self.feed_core_input(CoreInput::AsyncCompletion {
                    completion: AsyncCompletion::QuitResult {
                        ok: true,
                        error: None,
                    },
                });
                return;
            }
        }
        self.retire_transport(cause, None);
    }

    // Unsafe transport, without implying a normal quit or following a stale restart announcement.
    fn stop_transport(&mut self, detail: String, outcome: Option<DispatchOutcome>) {
        let cause = match &mut self.transport {
            TransportHandle::Owned {
                executable, child, ..
            } => {
                if let Ok(Some(status)) = child.try_wait() {
                    DisconnectCause::ChildExited {
                        executable: executable.clone(),
                        exit_code: status.code(),
                        #[cfg(unix)]
                        signal: status.signal(),
                        #[cfg(not(unix))]
                        signal: None,
                    }
                } else {
                    DisconnectCause::ChildStatusUnknown {
                        executable: executable.clone(),
                        detail,
                    }
                }
            }
            TransportHandle::Socket { endpoint, .. } => DisconnectCause::ServerStateUnknown {
                endpoint: endpoint.clone(),
                detail,
            },
            TransportHandle::None => return,
        };
        self.retire_transport(cause, outcome);
    }

    fn loss_completion(
        &self,
        cause: DisconnectCause,
        outcome: Option<DispatchOutcome>,
    ) -> AsyncCompletion {
        let earlier_action_unconfirmed = self.sent_unconfirmed_action
            || (outcome.is_none()
                && self
                    .pending_rpcs
                    .values()
                    .any(|rpc| matches!(rpc, PendingRpc::Quit)));
        if outcome.is_some() || earlier_action_unconfirmed {
            AsyncCompletion::TransportInterrupted {
                cause,
                dispatch: InterruptedDispatch {
                    outcome,
                    earlier_action_unconfirmed,
                },
            }
        } else {
            AsyncCompletion::TransportLost { cause }
        }
    }

    fn retire_transport(&mut self, cause: DisconnectCause, outcome: Option<DispatchOutcome>) {
        let completion = self.loss_completion(cause, outcome);
        self.cleanup_transport();
        self.clear_transport_work();
        self.feed_core_input(CoreInput::AsyncCompletion { completion });
    }

    #[cfg(target_os = "linux")]
    fn reconnect_after_restart(&mut self, args: &[Value]) {
        self.cleanup_transport();
        self.clear_transport_work();
        let endpoint = args.first().and_then(Value::as_str).unwrap_or_default();
        match connect_restarted_nvim(endpoint, args.get(1)) {
            Ok((rpc, shutdown)) => {
                if let Some(waker) = &self.waker {
                    rpc.set_waker(Arc::clone(waker));
                }
                self.transport = TransportHandle::Socket {
                    endpoint: endpoint.to_owned(),
                    rpc,
                    shutdown,
                };
                self.restart_count = self.restart_count.wrapping_add(1);
                tracing::info!(%endpoint, "reconnected to Neovim's restart successor");
                if self.core.environment().high_contrast != self.config.high_contrast.value {
                    self.set_high_contrast(self.config.high_contrast.value);
                }
                self.feed_core_input(CoreInput::AsyncCompletion {
                    completion: AsyncCompletion::RestartTransportReady,
                });
            }
            Err(err) => {
                self.feed_core_input(CoreInput::AsyncCompletion {
                    completion: AsyncCompletion::TransportLost {
                        cause: DisconnectCause::ServerStateUnknown {
                            endpoint: endpoint.to_owned(),
                            detail: format!("Neovim restart handoff failed: {err}"),
                        },
                    },
                });
            }
        }
    }

    fn apply_init_settings(&mut self, settings: Option<&Value>) {
        let Some(entries) = settings.and_then(Value::as_map) else {
            tracing::warn!("ignoring vim.g.nina: expected a settings table");
            return;
        };
        let baseline = &self.config.high_contrast;
        let mut high_contrast = baseline.value;
        for (key, value) in entries {
            match (key.as_str(), value) {
                (Some("high-contrast"), Value::Bool(enabled)) => {
                    if baseline.source == ConfigSource::Default {
                        high_contrast = *enabled;
                    } else if *enabled != baseline.value {
                        tracing::warn!(key = "high-contrast", source = %baseline.source,
                            "ignoring vim.g.nina override of explicit launch configuration");
                    }
                }
                (Some("high-contrast"), _) => {
                    tracing::warn!(
                        key = "high-contrast",
                        "ignoring vim.g.nina setting: expected a boolean"
                    );
                }
                (key, _) => {
                    tracing::warn!(?key, "ignoring unsupported vim.g.nina setting");
                }
            }
        }
        if high_contrast != self.core.environment().high_contrast {
            self.set_high_contrast(high_contrast);
            // HighContrast takes effect at a flush; request one even if Nvim is idle.
            self.send_batch(
                &[encode_notification(
                    "nvim_command",
                    vec![Value::Str("redraw!".into())],
                )],
                false,
            );
        }
    }

    fn send_ui2_probe(&mut self, version: NvimVersion) {
        if let Some(rpc) = self.transport.rpc()
            && let Ok(msgid) = rpc.send_request_async(
                "nvim_exec_lua",
                vec![
                    Value::Str(READ_ONLY_UI2_PROBE_LUA.to_string()),
                    Value::Array(vec![Value::Bool(!self.is_owned())]),
                ],
            )
        {
            self.pending_rpcs
                .insert(msgid, PendingRpc::Ui2Probe { version });
        } else {
            self.check_failed_send();
        }
    }

    fn maybe_recheck_pending_ui2(&mut self) {
        if let Some((version, at)) = self.pending_ui2_recheck.clone()
            && Instant::now() >= at
        {
            self.pending_ui2_recheck = None;
            self.send_ui2_probe(version);
        }
    }

    fn cleanup_transport(&mut self) {
        if !matches!(self.transport, TransportHandle::None) {
            self.transport_epoch = self.transport_epoch.wrapping_add(1);
        }
        match std::mem::replace(&mut self.transport, TransportHandle::None) {
            TransportHandle::Owned { mut child, rpc, .. } => {
                drop(rpc);
                // Closing stdio is the ownership boundary. Nvim may deliberately
                // survive it (:detach! or another owning channel), and a slow
                // shutdown can still be writing recovery files. Reap, never kill.
                if wait_child_bounded(&mut child, Duration::from_millis(200)).is_none()
                    && let Err(error) = std::thread::Builder::new()
                        .name("nina-reap-nvim".into())
                        .spawn(move || {
                            if let Err(error) = child.wait() {
                                tracing::warn!(%error, "could not reap Neovim");
                            }
                        })
                {
                    tracing::warn!(%error, "could not start Neovim reaper");
                }
            }
            // The reader thread still holds socket handles. Shut down the channel explicitly
            // so Nvim detaches this UI and the reader unblocks even if the server is idle.
            TransportHandle::Socket { shutdown, .. } => drop(shutdown),
            TransportHandle::None => {}
        }
    }
}

impl Drop for LiveSession {
    fn drop(&mut self) {
        self.cleanup_transport();
    }
}

fn wait_child_bounded(child: &mut Child, timeout: Duration) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => return None,
        }
    }
}

fn encode_request(msgid: u64, method: &str, params: Vec<Value>) -> Value {
    Value::Array(vec![
        Value::Uint(0),
        Value::Uint(msgid),
        Value::Str(method.to_string()),
        Value::Array(params),
    ])
}

/// Logs whether Nina's entry points yielded to a user's own `:NinaSidebar` or `nina` module.
fn log_sidebar_bridge(status: Option<&Value>) {
    let field = |name| status.and_then(|s| s.map_get(name)).and_then(Value::as_str);
    match (field("command"), field("module")) {
        (Some(command), Some(module)) if command == "preserved" || module == "preserved" => {
            tracing::warn!(
                command,
                module,
                "kept an existing NinaSidebar command or nina module"
            );
        }
        (Some(command), Some(module)) => {
            tracing::debug!(command, module, "installed sidebar entry points");
        }
        _ => tracing::warn!("could not install sidebar entry points"),
    }
}

fn encode_notification(method: &str, params: Vec<Value>) -> Value {
    Value::Array(vec![
        Value::Uint(2),
        Value::Str(method.to_string()),
        Value::Array(params),
    ])
}

type AttachedConnection = (RpcClient, SocketShutdown);

// Dropping the writer alone does not close a stream whose reader still owns a handle.
// This also covers cancellation or unwind before the probe hands off the transport.
struct SocketShutdown(Option<Box<dyn FnOnce() + Send>>);

impl Drop for SocketShutdown {
    fn drop(&mut self) {
        if let Some(shutdown) = self.0.take() {
            shutdown();
        }
    }
}
struct ServerProbe {
    transport: TransportHandle,
    version: NvimVersion,
    /// Server screen size before Nina attaches, if it could be read.
    size: Option<(u16, u16)>,
}

/// A server connection running on a worker thread; see [`LiveSession::connect_server`].
struct PendingConnect {
    original_loss: Option<AsyncCompletion>,
    endpoint: String,
    result: std::sync::mpsc::Receiver<Result<ServerProbe, RefusalReason>>,
    wake: Arc<WakeSlot>,
}

#[cfg(target_os = "linux")]
fn attached_restart_target(kind: io::ErrorKind, args: &[Value]) -> Option<(&str, &Value)> {
    let [Value::Str(endpoint), config @ Value::Map(_)] = args else {
        return None;
    };
    // Linux resets a Unix socket if Nvim closes with UI requests still unread.
    (matches!(
        kind,
        io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset
    ) && Path::new(endpoint).is_absolute()
        && config.map_get("detach") != Some(&Value::Bool(false)))
    .then_some((endpoint.as_str(), config))
}

fn probe_server(endpoint: String, restart: Option<Value>) -> Result<ServerProbe, RefusalReason> {
    let unavailable = |reason| RefusalReason::UnreachableEndpoint {
        endpoint: endpoint.clone(),
        reason,
    };
    // One budget for connect and handshake keeps a caller's own timeout meaningful.
    let deadline = Instant::now() + PROBE_TIMEOUT;
    let (rpc, shutdown) =
        connect_endpoint(&endpoint, deadline).map_err(|e| unavailable(e.to_string()))?;
    let result = rpc
        .call_sync(
            "nvim_get_api_info",
            vec![],
            deadline.saturating_duration_since(Instant::now()),
        )
        .map_err(|e| e.to_string())
        .and_then(|value| parse_api_info_version(&value))
        .and_then(|version| {
            if version.is_supported() {
                let config = if let Some(config) = restart {
                    let reason = rpc
                        .call_sync(
                            "nvim_get_vvar",
                            vec![Value::Str("startreason".into())],
                            deadline.saturating_duration_since(Instant::now()),
                        )
                        .map_err(|e| e.to_string())?;
                    if !matches!(reason.as_str(), Some("restart" | "restart!")) {
                        return Err("endpoint is not a Neovim restart successor".into());
                    }
                    config
                } else {
                    // Preserve the address as reached by this UI, not the server's local alias.
                    Value::Map(vec![(
                        Value::Str("addr".into()),
                        Value::Str(endpoint.clone()),
                    )])
                };
                rpc.call_sync(
                    "nvim_chan_set",
                    vec![Value::Uint(0), config],
                    deadline.saturating_duration_since(Instant::now()),
                )
                .map_err(|e| e.to_string())?;
            }
            Ok(version)
        });
    let size = result
        .as_ref()
        .ok()
        .and_then(|_| read_server_size(&rpc, deadline));
    if let Some(failure) = rpc.reader_failure() {
        return Err(RefusalReason::WorkerFailed {
            session: endpoint,
            worker: SessionWorker::RpcReader,
            failure,
        });
    }
    let version = result.map_err(|_| RefusalReason::HandshakeFailed {
        session: endpoint.clone(),
    })?;
    Ok(ServerProbe {
        transport: TransportHandle::Socket {
            endpoint,
            rpc,
            shutdown,
        },
        version,
        size,
    })
}

/// Reads `[&columns, &lines]` with one extra API call, before any UI attach.
///
/// Attaching at this size leaves the server's screen unchanged: Nvim sizes its screen to the
/// smallest attached UI and keeps the last size once no UI remains. `None` falls back to
/// attaching at Nina's own size.
fn read_server_size(rpc: &RpcClient, deadline: Instant) -> Option<(u16, u16)> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    let size = rpc
        .call_sync(
            "nvim_eval",
            vec![Value::Str("[&columns, &lines]".into())],
            remaining,
        )
        .ok();
    let dimension = |index: usize| {
        let value = size.as_ref()?.as_array()?.get(index)?.as_u64()?;
        u16::try_from(value).ok().filter(|value| *value > 0)
    };
    let read = dimension(0).zip(dimension(1));
    if read.is_none() {
        tracing::debug!("could not read the server's screen size; attaching at Nina's size");
    }
    read
}

fn observe_exit_args(channel: u64) -> Vec<Value> {
    vec![
        // Either event may be suppressed by 'eventignore'. Both run after
        // Nvim sets v:exiting and v:exitreason, not on a canceled quit.
        Value::Array(vec![
            Value::Str("VimLeavePre".into()),
            Value::Str("VimLeave".into()),
        ]),
        Value::Map(vec![
            (Value::Str("once".into()), Value::Bool(true)),
            (
                Value::Str("command".into()),
                Value::Str(format!(
                    "call rpcnotify({channel}, 'nina_nvim_leaving', v:exiting, v:exitreason)"
                )),
            ),
        ]),
    ]
}

#[cfg(target_os = "linux")]
fn connect_restarted_nvim(
    endpoint: &str,
    config: Option<&Value>,
) -> Result<AttachedConnection, String> {
    // Never follow a network address from a redraw or treat a restart as permission to spawn.
    if !Path::new(endpoint).is_absolute() {
        return Err("expected a local Unix socket address".into());
    }
    let Some(config @ Value::Map(_)) = config else {
        return Err("missing channel properties".into());
    };
    let (rpc, shutdown) = connect_endpoint(endpoint, Instant::now() + Duration::from_millis(500))
        .map_err(|err| err.to_string())?;
    let handshake = || -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_millis(500);
        let call = |method, params| {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err("restart handshake timed out".into());
            }
            rpc.call_sync(method, params, remaining)
                .map_err(|err| err.to_string())
        };
        let reason = call("nvim_get_vvar", vec![Value::Str("startreason".into())])?;
        if !matches!(reason.as_str(), Some("restart" | "restart!")) {
            return Err("endpoint is not a Neovim restart successor".into());
        }
        let info = call("nvim_get_api_info", vec![])?;
        if !parse_api_info_version(&info)?.is_supported() {
            return Err("restart successor is below Nina's minimum Neovim version".into());
        }
        let channel = info
            .as_array()
            .and_then(|values| values.first())
            .and_then(Value::as_u64)
            .ok_or_else(|| "restart successor did not report a channel ID".to_string())?;
        call("nvim_create_autocmd", observe_exit_args(channel))?;
        call("nvim_chan_set", vec![Value::Uint(0), config.clone()])?;
        Ok(())
    };
    handshake()?;
    Ok((rpc, shutdown))
}

/// Connects to a server endpoint; a TCP connect or busy named pipe gives up at `deadline`.
fn connect_endpoint(endpoint: &str, deadline: Instant) -> io::Result<AttachedConnection> {
    if is_named_pipe(endpoint) {
        #[cfg(windows)]
        {
            let (reader, writer, shutdown) = crate::named_pipe::connect(endpoint, deadline)?;
            let shutdown = SocketShutdown(Some(shutdown));
            return Ok((RpcClient::start(reader, writer), shutdown));
        }
        #[cfg(not(windows))]
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Windows named pipes are only available on Windows",
        ));
    }
    #[cfg(unix)]
    {
        if Path::new(endpoint).exists() || endpoint.starts_with('/') || endpoint.starts_with('.') {
            let stream = UnixStream::connect(endpoint)?;
            let reader = stream.try_clone()?;
            let writer = stream.try_clone()?;
            #[cfg(target_os = "linux")]
            let rpc = RpcClient::start_fd(reader, OwnedFd::from(writer));
            #[cfg(not(target_os = "linux"))]
            let rpc = RpcClient::start(reader, writer);
            return Ok((
                rpc,
                SocketShutdown(Some(Box::new(move || {
                    let _ = stream.shutdown(Shutdown::Both);
                }))),
            ));
        }
    }
    let stream = connect_tcp(endpoint, deadline)?;
    let reader = stream.try_clone()?;
    let writer = stream.try_clone()?;
    #[cfg(target_os = "linux")]
    let rpc = RpcClient::start_fd(reader, OwnedFd::from(writer));
    #[cfg(not(target_os = "linux"))]
    let rpc = RpcClient::start(reader, writer);
    Ok((
        rpc,
        SocketShutdown(Some(Box::new(move || {
            let _ = stream.shutdown(Shutdown::Both);
        }))),
    ))
}

/// Whether `endpoint` names a Windows named pipe, like Nvim's default `\\.\pipe\nvim.<pid>.0`.
///
/// Either slash may separate the prefix, as in `//./pipe/name` from `:help serverstart()`.
fn is_named_pipe(endpoint: &str) -> bool {
    let separator = |byte: &u8| matches!(byte, b'\\' | b'/');
    let [a, b, host, c, rest @ ..] = endpoint.as_bytes() else {
        return false;
    };
    // A pipe needs a non-empty name after `pipe` and its separator.
    let Some((word, [d, _, ..])) = rest.split_at_checked(4) else {
        return false;
    };
    separator(a)
        && separator(b)
        && matches!(host, b'.' | b'?')
        && separator(c)
        && word.eq_ignore_ascii_case(b"pipe")
        && separator(d)
}

/// Bounds connecting to a server and reading its API version, together.
///
/// An unanswered TCP SYN otherwise waits for the OS limit, once per resolved address.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

fn connect_tcp(endpoint: &str, deadline: Instant) -> io::Result<TcpStream> {
    use std::net::ToSocketAddrs as _;

    let mut last_error = None;
    for address in endpoint.to_socket_addrs()? {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(last_error.unwrap_or_else(|| io::ErrorKind::TimedOut.into()));
        }
        match TcpStream::connect_timeout(&address, remaining) {
            Ok(stream) => return Ok(stream),
            Err(err) => last_error = Some(err),
        }
    }
    Err(last_error.unwrap_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "address resolved to no socket addresses",
        )
    }))
}

fn encode_ui_attach_options(opts: &UiAttachOptions) -> Value {
    Value::Map(vec![
        (Value::Str("rgb".into()), Value::Bool(opts.rgb)),
        (
            Value::Str("ext_linegrid".into()),
            Value::Bool(opts.ext_linegrid),
        ),
        (
            Value::Str("ext_multigrid".into()),
            Value::Bool(opts.ext_multigrid),
        ),
        (
            Value::Str("ext_hlstate".into()),
            Value::Bool(opts.ext_hlstate),
        ),
        (
            Value::Str("ext_tabline".into()),
            Value::Bool(opts.ext_tabline),
        ),
        (
            Value::Str("ext_popupmenu".into()),
            Value::Bool(opts.ext_popupmenu),
        ),
    ])
}

fn parse_api_info_version(val: &Value) -> Result<NvimVersion, String> {
    let arr = val
        .as_array()
        .ok_or_else(|| "nvim_get_api_info response was not an array".to_string())?;
    let info = arr
        .get(1)
        .ok_or_else(|| "nvim_get_api_info missing metadata map".to_string())?;
    let ver = info
        .map_get("version")
        .ok_or_else(|| "nvim_get_api_info missing `version` map".to_string())?;
    let major = ver
        .map_get("major")
        .and_then(Value::as_u64)
        .ok_or_else(|| "version missing `major`".to_string())?;
    let minor = ver
        .map_get("minor")
        .and_then(Value::as_u64)
        .ok_or_else(|| "version missing `minor`".to_string())?;
    let patch = ver
        .map_get("patch")
        .and_then(Value::as_u64)
        .ok_or_else(|| "version missing `patch`".to_string())?;
    let prerelease = ver
        .map_get("prerelease")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Ok(NvimVersion::new(major, minor, patch, prerelease))
}

enum ParsedUi2Probe {
    Pending,
    Final(Ui2ProbeStatus),
}

fn attached_tile(value: &Value) -> Option<AsyncCompletion> {
    let [win, row, col, width, height] = value.as_array()? else {
        return None;
    };
    Some(AsyncCompletion::AttachedTile {
        win: win.as_i64()?,
        row: row.as_u32()?,
        col: col.as_u32()?,
        width: width.as_u32()?,
        height: height.as_u32()?,
    })
}

fn parse_ui2_probe_result(
    result: Result<Value, String>,
    observed_ext_messages: Option<bool>,
) -> ParsedUi2Probe {
    let val = match result {
        Ok(v) => v,
        Err(err) => {
            return ParsedUi2Probe::Final(Ui2ProbeStatus::Unverifiable {
                reason: format!("read-only ui2 probe failed: {err}"),
            });
        }
    };

    let status = val.map_get("status").and_then(Value::as_str);
    let loaded = val
        .map_get("loaded")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let reason = val
        .map_get("reason")
        .and_then(Value::as_string_lossy)
        .unwrap_or_else(|| "no detail".to_string());

    match status {
        Some("pending") => ParsedUi2Probe::Pending,
        Some("inactive") => ParsedUi2Probe::Final(Ui2ProbeStatus::Inactive {
            module_loaded: loaded,
            reason,
        }),
        Some("unverifiable") => ParsedUi2Probe::Final(Ui2ProbeStatus::Unverifiable { reason }),
        Some("active") => match observed_ext_messages {
            Some(true) => ParsedUi2Probe::Final(Ui2ProbeStatus::Active),
            Some(false) => ParsedUi2Probe::Final(Ui2ProbeStatus::Inactive {
                module_loaded: true,
                reason: "protocol option_set reported ext_messages=false despite ui2 module state"
                    .to_string(),
            }),
            None => ParsedUi2Probe::Final(Ui2ProbeStatus::Unverifiable {
                reason: "protocol option_set did not report ext_messages".to_string(),
            }),
        },
        _ => ParsedUi2Probe::Final(Ui2ProbeStatus::Unverifiable {
            reason: format!("unexpected ui2 probe payload: {val:?}"),
        }),
    }
}

fn parse_split_buffers(value: &Value) -> Option<Vec<(i64, SplitBuffer)>> {
    value
        .as_array()?
        .iter()
        .map(|value| {
            let fields = value.as_array()?;
            let win = fields.first()?.as_nvim_handle()?;
            let buffer = fields.get(1)?.as_nvim_handle()?;
            let name = fields.get(2)?.as_string_lossy()?;
            let kind = match fields.get(3)?.as_str()? {
                "quickfix" => Some(WindowKind::Quickfix),
                "loclist" => Some(WindowKind::LocationList),
                "preview" => Some(WindowKind::Preview),
                "command" => Some(WindowKind::CommandHistory),
                "help" => Some(WindowKind::Help),
                "terminal" => Some(WindowKind::Terminal),
                "hover" => Some(WindowKind::LspHover),
                "signature" => Some(WindowKind::LspSignature),
                "diagnostic" => Some(WindowKind::DiagnosticInspection),
                "lsp" => Some(WindowKind::LspPreview),
                _ => None,
            };
            let inspection = fields.get(4).and_then(|value| {
                let [
                    window,
                    buffer,
                    row,
                    col,
                    topline,
                    text_rows,
                    height,
                    leading_fill,
                    fixed_col,
                ] = value.as_array()?
                else {
                    return None;
                };
                let cell = |v: &Value| u32::try_from(v.as_i64()?).ok();
                Some(nina_core::state::InspectionAnchor {
                    window: window.as_nvim_handle()?,
                    buffer: buffer.as_nvim_handle()?,
                    row: cell(row)?,
                    col: cell(col)?,
                    topline: topline.as_u64()?,
                    text_rows: cell(text_rows)?,
                    height: cell(height)?,
                    leading_fill: cell(leading_fill)?,
                    fixed_col: Some(cell(fixed_col)?).filter(|c| Some(*c) != cell(col)),
                })
            });
            Some((
                win,
                SplitBuffer {
                    buffer,
                    name,
                    kind,
                    inspection,
                },
            ))
        })
        .collect()
}

fn parse_atomic_buffer_metadata(result: Result<Value, String>) -> Result<BufferMetadata, String> {
    let val = result?;
    let outer = val
        .as_array()
        .ok_or_else(|| "nvim_call_atomic response was not an array".to_string())?;
    if let Some(err_entry) = outer.get(1)
        && !matches!(err_entry, Value::Nil)
    {
        return Err(format!("buffer metadata query failed: {err_entry:?}"));
    }
    let results = outer
        .first()
        .and_then(Value::as_array)
        .ok_or_else(|| "nvim_call_atomic missing results array".to_string())?;
    let modified = results
        .first()
        .and_then(Value::as_bool)
        .ok_or_else(|| "modified flag missing or non-boolean".to_string())?;
    let full_name = results
        .get(1)
        .and_then(Value::as_string_lossy)
        .ok_or_else(|| "buffer name missing or non-string".to_string())?;
    Ok(BufferMetadata {
        modified,
        full_name,
    })
}

#[cfg(all(test, unix))]
mod worker_tests;

#[cfg(test)]
mod tests {
    use super::is_named_pipe;

    #[cfg(unix)]
    fn fail_optional_write(queued: &[super::Value]) -> super::LiveSession {
        use super::{LiveSession, RpcClient, SpawnEnv, TransportHandle, encode_notification};
        use nina_core::config::{CliConfigOverrides, resolve_launch_config_from_parts};
        use std::{io::Write, net::Shutdown, os::unix::net::UnixStream, sync::Arc, time::Duration};

        let config = resolve_launch_config_from_parts(
            &CliConfigOverrides {
                server: Some("old".into()),
                columns: Some("40".into()),
                lines: Some("10".into()),
                ..Default::default()
            },
            &std::collections::BTreeMap::new(),
            None,
        )
        .unwrap();
        let recorder = super::Recorder::new(config.launch_mode(), 40, 10, "redraw", "socket pair");
        let mut session = LiveSession::new(config, SpawnEnv::default(), Some(recorder));
        for completion in [
            super::AsyncCompletion::UiAttached,
            super::AsyncCompletion::EligibilityChecked {
                version: super::NvimVersion::new(0, 13, 0, false),
                ui2: super::Ui2ProbeStatus::Active,
            },
        ] {
            session.feed_core_input(super::CoreInput::AsyncCompletion { completion });
        }
        let (socket, mut peer) = UnixStream::pair().unwrap();
        let shutdown = socket.try_clone().unwrap();
        let rpc = RpcClient::start(socket.try_clone().unwrap(), socket);
        let (wake, ready) = std::sync::mpsc::channel();
        rpc.set_waker(Arc::new(move || {
            let _ = wake.send(());
        }));
        let mut bytes = Vec::new();
        for event in queued {
            crate::msgpack::encode(event, &mut bytes);
        }
        peer.write_all(&bytes).unwrap();
        for _ in queued {
            ready.recv_timeout(Duration::from_secs(2)).unwrap();
        }
        peer.shutdown(Shutdown::Both).unwrap();
        session.transport = TransportHandle::Socket {
            endpoint: "old".into(),
            rpc,
            shutdown: super::SocketShutdown(Some(Box::new(move || {
                let _ = shutdown.shutdown(Shutdown::Both);
            }))),
        };
        assert!(!session.send_batch(&[encode_notification("nvim_get_mode", vec![])], false));
        session
    }

    #[cfg(unix)]
    #[test]
    fn queued_redraw_reaches_read_only_frame_and_capture_after_optional_write_failure() {
        use super::{Value, encode_notification};
        let redraws = ["A", "B"].map(|text| {
            encode_notification(
                "redraw",
                vec![
                    Value::Array(vec![
                        Value::Str("grid_resize".into()),
                        Value::Array(vec![Value::Uint(1), Value::Uint(40), Value::Uint(10)]),
                    ]),
                    Value::Array(vec![
                        Value::Str("grid_line".into()),
                        Value::Array(vec![
                            Value::Uint(1),
                            Value::Uint(0),
                            Value::Uint(0),
                            Value::Array(vec![Value::Array(vec![
                                Value::Str(text.into()),
                                Value::Uint(0),
                            ])]),
                            Value::Bool(false),
                        ]),
                    ]),
                    Value::Array(vec![Value::Str("flush".into()), Value::Array(vec![])]),
                ],
            )
        });
        let mut session = fail_optional_write(&redraws);
        assert!(!session.lifecycle().accepts_input());
        assert_eq!(session.presented_frame().flush_index, 2);
        assert_eq!(session.presented_frame().cell_text(1, 0, 0), Some("B"));
        let capture = session.take_capture().unwrap();
        assert_eq!(
            capture
                .inputs
                .iter()
                .filter(|input| matches!(input, super::CoreInput::RedrawBatch { .. }))
                .count(),
            2
        );
    }

    #[cfg(unix)]
    #[test]
    fn queued_connect_survives_a_failed_optional_write() {
        use super::{Value, encode_notification};
        use nina_core::config::LaunchMode;
        let endpoint = "/nonexistent/nina-failure-fixture/next.sock";
        let connect = encode_notification(
            "redraw",
            vec![Value::Array(vec![
                Value::Str("connect".into()),
                Value::Array(vec![Value::Str(endpoint.into())]),
            ])],
        );
        let session = fail_optional_write(&[connect]);
        assert_eq!(session.restart_count(), 1);
        assert_eq!(
            session.core().launch_mode(),
            &LaunchMode::Attach {
                endpoint: endpoint.into()
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn live_batch_failure_retires_route_before_one_more_action_or_eof() {
        use super::{
            AsyncCompletion, CoreEffect, CoreInput, DispatchOutcome, LaunchMode, LiveSession,
            NvimVersion, RpcClient, RpcEvent, SessionCore, SessionLifecycle, SocketShutdown,
            SpawnEnv, TransportHandle, Ui2ProbeStatus, UserAction, Value, encode_notification,
        };
        use nina_core::{
            config::CliConfigOverrides, config::resolve_launch_config_from_parts,
            protocol::RedrawEvent,
        };
        use std::{
            io::{self, Read, Write},
            net::Shutdown,
            os::unix::net::UnixStream,
        };

        struct CutWriter {
            socket: UnixStream,
            limit: usize,
        }
        impl Write for CutWriter {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                if self.limit == 0 {
                    return Err(io::ErrorKind::BrokenPipe.into());
                }
                let size = self.limit.min(bytes.len());
                let count = self.socket.write(&bytes[..size])?;
                self.limit -= count;
                Ok(count)
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
        }
        let mut first = Vec::new();
        crate::msgpack::encode(
            &encode_notification("nvim_input", vec![Value::Str("x".into())]),
            &mut first,
        );
        for (limit, expected) in [
            (0, DispatchOutcome::NotSent),
            (first.len(), DispatchOutcome::PossiblyApplied),
        ] {
            let config = resolve_launch_config_from_parts(
                &CliConfigOverrides {
                    nvim: Some("/nonexistent/nina-failure-fixture/nvim".into()),
                    ..Default::default()
                },
                &std::collections::BTreeMap::new(),
                None,
            )
            .unwrap();
            let mut session = LiveSession::start(config, SpawnEnv::default(), None);
            let endpoint = "synthetic socket".to_owned();
            session.core = SessionCore::new(
                LaunchMode::Attach {
                    endpoint: endpoint.clone(),
                },
                40,
                10,
            );
            for completion in [
                AsyncCompletion::UiAttached,
                AsyncCompletion::EligibilityChecked {
                    version: NvimVersion::new(0, 13, 0, false),
                    ui2: Ui2ProbeStatus::Active,
                },
            ] {
                session.core.step(CoreInput::AsyncCompletion { completion });
            }
            session.core.step(CoreInput::RedrawBatch {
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
            peer.set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .unwrap();
            let reader = socket.try_clone().unwrap();
            let shutdown = socket.try_clone().unwrap();
            let rpc = RpcClient::start(reader, CutWriter { socket, limit });
            session.transport = TransportHandle::Socket {
                endpoint,
                rpc,
                shutdown: SocketShutdown(Some(Box::new(move || {
                    let _ = shutdown.shutdown(Shutdown::Both);
                }))),
            };

            session.execute_effects(vec![
                CoreEffect::SendInput { keys: "x".into() },
                CoreEffect::SendInput { keys: "y".into() },
            ]);
            assert_eq!(session.writer_backend_name(), "none");
            assert_eq!(
                session.send_user_action(UserAction::KeyInput { keys: "z".into() }),
                Vec::new()
            );
            session.handle_rpc_event(RpcEvent::TransportClosed {
                kind: io::ErrorKind::UnexpectedEof,
                detail: "EOF".into(),
            });
            let SessionLifecycle::Disconnected { info } = session.lifecycle() else {
                panic!("lost the send failure");
            };
            assert_eq!(info.dispatch.unwrap().outcome, Some(expected));
            assert!(!session.presented_frame().editable);
            assert_eq!(session.presented_frame().grids[&1].width, 40);
            let mut received = Vec::new();
            peer.read_to_end(&mut received).unwrap();
            assert_eq!(received, &first[..limit]);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn announced_local_restart_can_be_probed_after_close_with_unread_requests() {
        use super::{RpcClient, RpcEvent, Value, attached_restart_target};
        use std::{
            io::{self, Write},
            os::unix::net::UnixStream,
            time::Duration,
        };

        // Leave bytes in the peer's receive queue so Linux reports ECONNRESET.
        let (mut client, peer) = UnixStream::pair().unwrap();
        client.write_all(b"pending request").unwrap();
        drop(peer);
        let rpc = RpcClient::start(client, io::sink());
        let Some(RpcEvent::TransportClosed { kind, .. }) =
            rpc.recv_event_timeout(Duration::from_secs(2))
        else {
            panic!("expected a socket close")
        };
        assert_eq!(kind, io::ErrorKind::ConnectionReset);
        let mut args = [Value::Str("/tmp/nina.sock".into()), Value::Map(vec![])];
        assert!(attached_restart_target(kind, &args).is_some());
        assert!(attached_restart_target(io::ErrorKind::InvalidData, &args).is_none());
        assert!(attached_restart_target(kind, &[]).is_none());
        args[1] = Value::Map(vec![(Value::Str("detach".into()), Value::Bool(false))]);
        assert!(attached_restart_target(kind, &args).is_none());
        args = [Value::Str("127.0.0.1:1234".into()), Value::Map(vec![])];
        assert!(attached_restart_target(kind, &args).is_none());
    }

    #[test]
    fn named_pipe_addresses_are_recognized_on_every_platform() {
        for pipe in [
            r"\\.\pipe\nvim.4242.0",
            "//./pipe/nvim-pipe-1234",
            r"\\?\PIPE\x",
            r"\\./pipe/mixed",
        ] {
            assert!(is_named_pipe(pipe), "{pipe}");
        }
        for other in [
            r"\\.\pipe\",
            r"\\server\share\nvim",
            r".\pipe\nvim",
            "/run/user/1000/nvim.4242.0",
            "./nvim.sock",
            "127.0.0.1:6666",
            "[::1]:6666",
            "pipe",
        ] {
            assert!(!is_named_pipe(other), "{other}");
        }
    }
}
