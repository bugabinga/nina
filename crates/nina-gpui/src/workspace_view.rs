//! GPUI 0.3 workspace view connecting [`nina::session::LiveSession`] to
//! [`nina_core::presentation::scene::PresentationScene`].

use std::cell::RefCell;
use std::future::Future as _;
use std::ops::Range;
use std::path::PathBuf;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::task::{Poll, Waker};
use std::time::{Duration, Instant};

use gpui::{
    App, Bounds, Context, FocusHandle, Focusable, InputHandler, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels,
    Point, Render, ScrollDelta, ScrollEvent, SharedString, StatefulInteractiveElement, Styled,
    Subscription, UTF16Selection, WeakEntity, Window, canvas, div, fill, point, px, size,
};
use nina::session::LiveSession;
use nina_core::font::{EffectiveFont, GuifontCandidate, pick_available_candidate};
use nina_core::presentation::scene::{
    CellMetrics, FloatRole, FloatingSurface, PresentationMemory, PresentationScene, Rect, SceneHit,
    SceneParams, TiledWindowSurface, Tuning,
};
use nina_core::presentation::sidebar::{DisambiguatedLabel, Rgb, RowPalette, SidebarTarget};
use nina_core::presentation::{ChromeRole, TypeScale};
use nina_core::protocol::{CursorShape, CursorStyle, OptionValue};
use nina_core::replay::CaptureSaveError;
use nina_core::state::{
    CoreEffect, HitTarget, PasteClipboardOutcome, PresentedFrame, SessionLifecycle, TabSnapshot,
    UserAction,
};
use nina_core::typography::Role;

use crate::cell_painter::{
    ChromeSample, DEFAULT_FONT_FAMILY, DEFAULT_FONT_SIZE_PX, GlyphCache, GridFont, GridPaint,
    measure_cell_metrics, measure_text_width, paint_grid, paint_label_line, paint_scrolling_grid,
    paint_text_line, rect_to_bounds, rgb_to_hsla,
};

mod appearance;
mod completion_border;
mod external;
#[cfg(target_os = "linux")]
mod pointer_warp;

/// GPUI entity rendering Nina's workspace presentation and forwarding native input to Neovim.
pub struct NinaWorkspaceView {
    session: LiveSession,
    external: std::collections::BTreeSet<(u64, i64, u64)>,
    inspector: Option<WeakEntity<crate::inspector::Inspector>>,
    announcements: nina_core::accessibility::Announcements,
    paste_notice: Option<(gpui::WindowId, u64)>,
    memory: PresentationMemory,
    glyph_cache: Rc<RefCell<GlyphCache>>,
    focus_handle: FocusHandle,
    recovery_focus: [FocusHandle; 3],
    recovery_details: bool,
    recovery_visible: bool,
    block_old_key_repeat: bool,
    transport_epoch: u64,
    font_family: SharedString,
    grid_face: nina_core::font::GridFace,
    font_size_px: f32,
    linespace_px: f32,
    sidebar_scroll_px: f32,
    sidebar_reveal: SidebarReveal,
    pick_armed: bool,
    selected: Option<nina_core::inspection::ObjectId>,
    picked_cell: Option<crate::inspector::PickedCell>,
    picked_choice: Option<usize>,
    last_grid_size: (u16, u16),
    native_title: String,
    font_changed_this_frame: bool,
    scene: Rc<RefCell<Option<PresentationScene>>>,
    recheck_timer_armed: bool,
    /// Presentation callback owner and last tick, shared with native external grids.
    motion_driver: Option<(gpui::WindowId, Instant)>,
    /// Last whole millisecond delivered to the core; retains sub-millisecond remainder.
    motion_clock: Option<Instant>,
    last_key: Option<Instant>,
    /// Flush index presented when the last key was forwarded.
    key_flush: Option<usize>,
    /// First new flush of a held key paint, if any yet, and its live timer token.
    paint_hold: Option<(Option<Instant>, u64)>,
    hold_token: u64,
    /// First invalidation not yet drawn.
    notified_at: Option<Instant>,
    /// When the last draw started well after its invalidation: GPUI waited for
    /// a compositor frame callback rather than drawing from a parked frame loop.
    paced_at: Option<Instant>,
    /// When a publication was deferred so that pending callback finds no work.
    deferred_since: Option<Instant>,
    /// When a draw first showed a flush after the last key.
    key_drawn_at: Option<Instant>,
    /// Whether the pending deferral is a paced recovery.
    recovery_pending: bool,
    /// When the last paced recovery ended: its deferred paint fired, or the
    /// next key or an undeferred paint took it over.
    recovered_at: Option<Instant>,
    /// No paced recovery before this; the backoff doubles per failed one.
    recovery_off: Option<(Instant, u32)>,
    /// Refresh period observed at the last paint, if the platform reports one.
    refresh: Option<Duration>,
    wheel: WheelAccumulator,
    capture_path: Option<PathBuf>,
    capture_failure: Option<(CaptureSaveError, FocusHandle)>,
    pointer_gesture: Option<PointerGesture>,
    completion_press: Option<(Option<u64>, usize, u64)>,
    hovered_split: Option<i64>,
    hovered_tab: Option<i64>,
    /// Key that just left the picker; its platform auto-repeats stay the picker's.
    sidebar_exit_key: Option<gpui::Keystroke>,
    #[cfg(target_os = "linux")]
    warp: pointer_warp::PointerWarp,
    pointer_hover: Option<(u64, Option<i64>, u32, u32)>,
    _activation_subscription: Subscription,
    appearance_observer: Option<appearance::Observer>,
    _window_close_subscription: Subscription,
    active_editor_window: Option<gpui::WindowId>,
    pending_editor_blur: Option<gpui::Task<()>>,
    last_tile: Option<i64>,
    font_option: SharedString,
    role_fallbacks: Rc<std::collections::BTreeMap<Role, gpui::FontFallbacks>>,
    font_fallbacks: Option<gpui::FontFallbacks>,
    resolved_font: EffectiveFont,
    wide_font_option: SharedString,
    wide_font: Option<Rc<GuifontCandidate>>,
}

/// Where the selected object sat under built-in values, when an override has moved it.
///
/// The development overlay draws this rectangle over the editor so the effect of an override
/// is visible in place. `None` means nothing is selected or nothing moved.
fn baseline_overlay(
    frame: &PresentedFrame,
    tuned: &PresentationScene,
    baseline: &PresentationScene,
    selected: Option<nina_core::inspection::ObjectId>,
) -> Option<Rect> {
    let id = selected?;
    let now = nina_core::inspection::Inspection::build(frame, tuned)
        .get(id)?
        .rect?;
    let before = nina_core::inspection::Inspection::build(frame, baseline)
        .get(id)?
        .rect?;
    (before != now).then_some(before)
}

impl NinaWorkspaceView {
    /// Opens a detached developer window observing only painted workspace frames.
    /// Call only for an explicitly opted-in development session.
    pub fn open_inspector(&mut self, cx: &mut Context<'_, Self>) {
        self.inspector = Some(crate::inspector::open(
            cx.entity().downgrade(),
            self.session.presented_frame().tuning,
            self.session.config().launch_tuning(),
            cx,
        ));
    }

    /// Applies one session-local presentation override.
    ///
    /// Overrides are dev-only, never reach Nvim or the launch settings, and take effect on the
    /// next painted frame. Feeding the core keeps a development capture reproducible.
    /// Call only for a session that opted into the inspector.
    pub fn tune(&mut self, tuning: Tuning, cx: &mut Context<'_, Self>) {
        self.session.set_tuning(tuning);
        cx.notify();
    }

    /// Current effective presentation overrides.
    pub fn tuning(&self) -> Tuning {
        self.session.presented_frame().tuning
    }

    /// Arms or disarms inspector picking. While armed, the next click in the workspace selects
    /// the frontmost presented object for inspection and is never forwarded to Nvim.
    /// Call only for a session that opted into the inspector.
    pub fn set_pick_armed(&mut self, armed: bool, cx: &mut Context<'_, Self>) {
        self.pick_armed = armed;
        cx.notify();
    }

    /// Whether the next workspace click will be consumed by the inspector.
    pub fn pick_armed(&self) -> bool {
        self.pick_armed
    }

    /// Object currently selected in the inspector, if any.
    pub fn selected(&self) -> Option<nina_core::inspection::ObjectId> {
        self.selected
    }

    /// Requests the same non-forced close as the workspace window. A refused quit leaves
    /// recording active; a failed final capture write leaves a report in the workspace.
    /// Call only for a session that opted into the inspector.
    pub fn request_close(&mut self, cx: &mut Context<'_, Self>) {
        self.handle_window_close(cx);
    }

    /// Selects an object for inspection without sending input to Nvim.
    pub fn select(
        &mut self,
        id: Option<nina_core::inspection::ObjectId>,
        cx: &mut Context<'_, Self>,
    ) {
        self.selected = id;
        self.picked_cell = None;
        self.picked_choice = None;
        cx.notify();
    }

    /// Whether a platform shutdown would interrupt a live editor session.
    pub fn session_active(&self) -> bool {
        self.session.lifecycle().accepts_input()
    }

    /// Exit status requested by the owned editor after an intentional quit.
    pub fn exit_status(&self) -> u8 {
        self.session.exit_status()
    }

    /// Whether this window could not save its requested end-of-session recording.
    /// Remains true through acknowledgement so the desktop can return a failed status.
    pub fn capture_failed(&self) -> bool {
        self.capture_failure.is_some()
    }

    /// Reports the current session phase without including endpoint or diagnostic payloads.
    pub fn lifecycle_kind(&self) -> nina_core::state::SessionLifecycleKind {
        self.session.lifecycle().kind()
    }

    /// Creates a new [`NinaWorkspaceView`] wrapping a live Neovim session with event-driven
    /// RPC wakeup (zero polling timers) and a deadline-driven wakeup for deferred `ui2` probes.
    ///
    /// `capture_path` records an opt-in development capture that is written once the session
    /// ends. Native window close requests are intercepted and routed through
    /// [`UserAction::RequestClose`], so an owned Nvim can refuse to quit on unsaved edits.
    pub fn new(
        mut session: LiveSession,
        capture_path: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        // Closing the window must go through the session: an owned Nvim with unsaved edits gets
        // its chance to refuse (`E37`) instead of being killed by `Drop` after 200 ms.
        let view = cx.entity().downgrade();
        window.on_window_should_close(cx, move |_window, cx| {
            view.update(cx, NinaWorkspaceView::handle_window_close)
                .unwrap_or(true)
        });
        // Take focus transitions from the platform, not the next paint: the main window
        // may paint its focus-out after an external window has already painted focus-in.
        let activation_subscription = cx.observe_window_activation(window, |view, window, cx| {
            let focused = window.is_window_active();
            if focused
                && view
                    .session
                    .presented_frame()
                    .active_external_window()
                    .is_some()
            {
                view.session.send_user_action(UserAction::FocusMainWindow {
                    previous: view.last_tile,
                });
            }
            view.editor_window_activation(window.window_handle().window_id(), focused, cx);
        });
        let view = cx.entity().downgrade();
        let window_close_subscription = cx.on_window_closed(move |cx, id| {
            let _ = view.update(cx, |view, cx| view.editor_window_activation(id, false, cx));
        });
        let active_editor_window = window
            .is_window_active()
            .then(|| window.window_handle().window_id());
        if active_editor_window.is_some() {
            session.send_user_action(UserAction::EditorFocusChanged { focused: true });
        }
        let initial_size = (session.config().columns.value, session.config().lines.value);
        tracing::info!(
            columns = initial_size.0,
            lines = initial_size.1,
            writer = session.writer_backend_name(),
            "initialized GPUI workspace view"
        );

        let (wake_tx, wake_rx) = async_channel::bounded::<()>(1);
        session.set_waker(Arc::new(move || {
            let _ = wake_tx.try_send(());
        }));
        let _ = session.poll();

        cx.spawn(async move |this, cx| {
            while wake_rx.recv().await.is_ok() {
                let keep_going = this.update(cx, |view, cx| {
                    if view.poll_for_redraw() {
                        view.request_paint(cx);
                    }
                    // A deferred `ui2` probe has its own deadline; RPC silence must not park it.
                    view.arm_recheck_wakeup(cx);
                    if view.finish_ended_session(cx) {
                        tracing::info!(
                            lifecycle = ?view.session.lifecycle().kind(),
                            "closing GPUI app after clean session end"
                        );
                        cx.quit();
                    }
                });
                if keep_going.is_err() {
                    break;
                }
            }
        })
        .detach();

        let mut view = Self {
            transport_epoch: session.transport_epoch(),
            session,
            external: std::collections::BTreeSet::new(),
            inspector: None,
            announcements: nina_core::accessibility::Announcements::default(),
            paste_notice: None,
            memory: PresentationMemory::new(),
            glyph_cache: Rc::new(RefCell::new(GlyphCache::for_app(cx))),
            focus_handle,
            recovery_focus: std::array::from_fn(|_| cx.focus_handle()),
            recovery_details: false,
            recovery_visible: false,
            block_old_key_repeat: false,
            font_family: SharedString::new_static(DEFAULT_FONT_FAMILY),
            grid_face: nina_core::font::GridFace::default(),
            font_size_px: DEFAULT_FONT_SIZE_PX,
            linespace_px: 0.0,
            sidebar_scroll_px: 0.0,
            sidebar_reveal: SidebarReveal::default(),
            pick_armed: false,
            selected: None,
            picked_cell: None,
            picked_choice: None,
            last_grid_size: initial_size,
            native_title: String::new(),
            font_changed_this_frame: false,
            scene: Rc::new(RefCell::new(None)),
            recheck_timer_armed: false,
            motion_driver: None,
            motion_clock: None,
            last_key: None,
            key_flush: None,
            paint_hold: None,
            hold_token: 0,
            notified_at: None,
            paced_at: None,
            deferred_since: None,
            key_drawn_at: None,
            recovery_pending: false,
            recovered_at: None,
            recovery_off: None,
            refresh: None,
            wheel: WheelAccumulator::default(),
            capture_path,
            capture_failure: None,
            pointer_gesture: None,
            completion_press: None,
            hovered_split: None,
            hovered_tab: None,
            sidebar_exit_key: None,
            #[cfg(target_os = "linux")]
            warp: pointer_warp::PointerWarp::default(),
            pointer_hover: None,
            _activation_subscription: activation_subscription,
            appearance_observer: None,
            _window_close_subscription: window_close_subscription,
            active_editor_window,
            pending_editor_blur: None,
            last_tile: None,
            font_option: SharedString::default(),
            role_fallbacks: Rc::default(),
            font_fallbacks: None,
            resolved_font: EffectiveFont::default_with_scale(1.0),
            wide_font_option: SharedString::default(),
            wide_font: None,
        };
        view.arm_recheck_wakeup(cx);
        view
    }

    /// Starts observing the desktop appearance and reduced-motion preference for this native
    /// workspace window.
    ///
    /// Keep OS subscriptions out of [`Self::new`] so deterministic view tests never query the
    /// desktop or schedule work from platform I/O threads.
    pub fn follow_desktop_appearance(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.appearance_observer = Some(appearance::observe(&mut self.session, window, cx));
    }

    /// Intercepts the native close request so the session decides, not `Drop`.
    ///
    /// Returns `false` to keep the window open: while the session accepts input, closing is
    /// [`UserAction::RequestClose`], which lets an owned Nvim refuse with `E37` on unsaved
    /// edits, and the waker loop quits the app once the session actually ends. A failed
    /// recording retains the window until the user acknowledges the report or closes it again.
    fn handle_window_close(&mut self, cx: &mut Context<'_, Self>) -> bool {
        if self.capture_failed() {
            cx.quit();
            return false;
        }
        if !self.session.lifecycle().accepts_input() {
            return self.finish_capture(cx);
        }
        tracing::info!(
            lifecycle = ?self.session.lifecycle().kind(),
            "window close requested; asking the session to quit"
        );
        self.session.send_user_action(UserAction::RequestClose);
        self.poll_session();
        // Detaching answers synchronously and needs no further RPC traffic, so the waker loop
        // would never run: finalize here and let the window close.
        if self.finish_ended_session(cx) {
            return true;
        }
        cx.notify();
        false
    }

    // A reply can complete bookkeeping without changing anything on screen.
    // Drawing it still consumes a compositor callback and can delay the next
    // edit by a refresh. Observe publication, not just the number of messages.
    fn poll_for_redraw(&mut self) -> bool {
        let now = Instant::now();
        self.advance_motion_clock(now);
        let before = self.session.presented_frame_arc();
        let lifecycle = self.session.lifecycle().clone();
        self.drain_session(now);
        let after = self.session.presented_frame_arc();
        *self.session.lifecycle() != lifecycle
            || (!Arc::ptr_eq(&before, &after) && !confirms_editor(&before, &after))
    }

    /// Paints a publication so that a key's first flush draws at once and the
    /// rest of its burst does not cost the next key a refresh.
    ///
    /// After a commit, GPUI draws again only at the compositor's frame
    /// callback, which can arrive after its repaint deadline. A follow-up draw
    /// there commits after that deadline, its own callback then lands after the
    /// next key, and that key misses its refresh too. Until Nvim's first flush
    /// for a key, hold other changes (at most [`KEY_FLUSH_WAIT`]), then paint as
    /// soon as no window metadata is outstanding (at most [`SETTLE_MAX`]). Once
    /// that flush is drawn, later publications wait at most one refresh: the
    /// pending callback finds no work and GPUI parks, so the next key draws at
    /// once and carries them along.
    fn request_paint(&mut self, cx: &mut Context<'_, Self>) {
        let now = cx.background_executor().now();
        if let Some(until) = self
            .key_drawn_at
            .zip(self.refresh)
            .map(|(drawn, period)| drawn + period)
            .filter(|until| *until > now)
        {
            self.defer_paint(until, false, cx);
            return;
        }
        let Some((key, key_flush)) = self
            .last_key
            .zip(self.key_flush)
            .filter(|(key, _)| now.duration_since(*key) < SETTLE_AFTER_KEY)
        else {
            self.paint(cx);
            return;
        };
        if !self.session.presented_frame().editable {
            self.paint(cx);
            return;
        }
        let flushed = self.session.presented_frame().flush_index != key_flush;
        let first = match self.paint_hold {
            Some((Some(first), _)) => Some(first),
            _ => flushed.then_some(now),
        };
        let until = match first {
            Some(_) if !self.session.core().awaiting_metadata() => {
                self.paint(cx);
                return;
            }
            Some(first) => (now + METADATA_POLL).min(first + SETTLE_MAX),
            None => key + KEY_FLUSH_WAIT,
        };
        self.hold_paint(first, until, cx);
    }

    /// Records a forwarded key. Deferred follow-ups of the previous key now
    /// wait for this key's flush like any other change: their timer must not
    /// draw just before it, which would leave the flush waiting for a callback.
    fn note_key(&mut self, cx: &mut Context<'_, Self>) {
        let now = cx.background_executor().now();
        self.last_key = Some(now);
        self.key_flush = Some(self.session.presented_frame().flush_index);
        self.key_drawn_at = None;
        if self.deferred_since.take().is_some() {
            if std::mem::take(&mut self.recovery_pending) {
                self.recovered_at = Some(now);
            }
            self.hold_paint(None, now + KEY_FLUSH_WAIT, cx);
        }
    }

    fn hold_paint(&mut self, first: Option<Instant>, until: Instant, cx: &mut Context<'_, Self>) {
        self.hold_token += 1;
        let token = self.hold_token;
        self.paint_hold = Some((first, token));
        cx.spawn(async move |this, cx| {
            let executor = cx.background_executor();
            executor
                .timer(until.saturating_duration_since(executor.now()))
                .await;
            let _ = this.update(cx, |view, cx| view.release_paint(token, cx));
        })
        .detach();
    }

    fn release_paint(&mut self, token: u64, cx: &mut Context<'_, Self>) {
        let Some((first, current)) = self.paint_hold else {
            return;
        };
        if current != token {
            return;
        }
        let now = cx.background_executor().now();
        if let Some(first) = first
            && self.session.core().awaiting_metadata()
            && now < first + SETTLE_MAX
        {
            self.hold_paint(
                Some(first),
                (now + METADATA_POLL).min(first + SETTLE_MAX),
                cx,
            );
            return;
        }
        self.paint(cx);
    }

    /// Invalidates for a publication, unless the last draw was paced by a
    /// compositor frame callback.
    ///
    /// After a commit, GPUI draws again only at the compositor's frame callback.
    /// Under headless Weston that callback arrives after the repaint deadline, so
    /// a draw there misses a refresh; under one input per refresh every later
    /// input then waits for a callback as well and the frame loop stays one
    /// refresh late. A paced draw shows that state. Defer the next publication by
    /// at most one refresh, without creating frame demand, so the pending
    /// callback finds nothing to draw and GPUI parks; later publications draw at
    /// once again. A callback right after vblank, as other compositors send,
    /// would present the deferred paint on the same refresh. Running motion
    /// keeps drawing at callbacks, so motion ticks pause while a publication
    /// is deferred (see [`Self::motion_tick`]); the deferred paint carries the
    /// advanced motion. A paced draw older than one refresh has had its callback: the loop is
    /// parked and a publication draws at once.
    ///
    /// Recovery only helps when a parked draw meets the deadline. When Nina
    /// itself is slower than that, the draw after a recovery is paced again
    /// and each recovery costs a second refresh. Then stay on the callback,
    /// one refresh late, and retry after a backoff that doubles per failure
    /// (from [`RECOVERY_BACKOFF`] to [`RECOVERY_BACKOFF_MAX`] refreshes) and
    /// resets once a recovery holds.
    fn paint(&mut self, cx: &mut Context<'_, Self>) {
        self.paint_hold = None;
        let now = cx.background_executor().now();
        let Some(period) = self.refresh else {
            self.notify_paint(cx);
            return;
        };
        let paced = self
            .paced_at
            .is_some_and(|at| now.duration_since(at) < period);
        let recovering = self
            .recovered_at
            .filter(|at| now.duration_since(*at) < period * RECOVERY_WINDOW);
        if !paced {
            if self.recovered_at.is_some() && recovering.is_none() {
                self.recovered_at = None;
                self.recovery_off = None;
            }
            self.notify_paint(cx);
            return;
        }
        if recovering.is_some() {
            let failures = self.recovery_off.map_or(0, |(_, n)| n + 1);
            let refreshes = (RECOVERY_BACKOFF << failures.min(5)).min(RECOVERY_BACKOFF_MAX);
            self.recovery_off = Some((now + period * refreshes, failures));
            self.recovered_at = None;
        }
        if self.recovery_off.is_some_and(|(until, _)| now < until) {
            self.notify_paint(cx);
            return;
        }
        self.defer_paint(now + period, true, cx);
    }

    fn notify_paint(&mut self, cx: &mut Context<'_, Self>) {
        let now = cx.background_executor().now();
        if self.deferred_since.take().is_some() && std::mem::take(&mut self.recovery_pending) {
            self.recovered_at = Some(now);
        }
        self.notified_at.get_or_insert(now);
        cx.notify();
    }

    /// Paints at `until` unless a draw or an undeferred paint comes first;
    /// publications meanwhile join it. Motion ticks pause until then.
    fn defer_paint(&mut self, until: Instant, recovery: bool, cx: &mut Context<'_, Self>) {
        self.paint_hold = None;
        if self.deferred_since.is_some() {
            return;
        }
        let since = cx.background_executor().now();
        self.deferred_since = Some(since);
        self.recovery_pending = recovery;
        cx.spawn(async move |this, cx| {
            let executor = cx.background_executor();
            executor
                .timer(until.saturating_duration_since(executor.now()))
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.deferred_since == Some(since) {
                    let now = cx.background_executor().now();
                    view.deferred_since = None;
                    view.paced_at = None;
                    if std::mem::take(&mut view.recovery_pending) {
                        view.recovered_at = Some(now);
                    }
                    view.notified_at.get_or_insert(now);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn poll_session(&mut self) {
        let now = Instant::now();
        self.advance_motion_clock(now);
        self.drain_session(now);
    }

    fn drain_session(&mut self, now: Instant) {
        self.session.poll();
        self.sync_transport_epoch();
        if self.session.motion_active() {
            self.motion_clock.get_or_insert(now);
        } else {
            self.motion_clock = None;
        }
    }

    fn sync_transport_epoch(&mut self) {
        let epoch = self.session.transport_epoch();
        if self.transport_epoch != epoch {
            self.transport_epoch = epoch;
            self.reset_editor_view();
        }
    }

    // Retry, :connect and :restart can reuse every editor handle. Drop captured
    // gestures without sending their release to the replacement editor.
    fn reset_editor_view(&mut self) {
        self.block_old_key_repeat = true;
        self.sidebar_exit_key = None;
        self.last_key = None;
        self.paint_hold = None;
        self.deferred_since = None;
        self.key_drawn_at = None;
        self.recovered_at = None;
        self.recovery_off = None;
        self.notified_at = None;
        self.paced_at = None;
        self.motion_driver = None;
        self.motion_clock = None;
        self.memory = PresentationMemory::new();
        self.announcements = nina_core::accessibility::Announcements::default();
        self.paste_notice = None;
        self.sidebar_reveal = SidebarReveal::default();
        self.sidebar_scroll_px = 0.0;
        self.pointer_gesture = None;
        self.completion_press = None;
        self.hovered_tab = None;
        self.hovered_split = None;
        self.pointer_hover = None;
        self.last_tile = None;
        self.wheel = WheelAccumulator::default();
        #[cfg(target_os = "linux")]
        {
            self.warp = pointer_warp::PointerWarp::default();
        }
    }

    /// Status and detail while an attach waits for its server, before any grid exists.
    ///
    /// Connecting runs off the GUI thread and may take seconds; say what is pending.
    fn connecting_banner(&self, frame: &PresentedFrame) -> Option<(&'static str, String)> {
        match (self.session.lifecycle(), self.session.core().launch_mode()) {
            (SessionLifecycle::Starting, nina_core::config::LaunchMode::Attach { endpoint })
                if frame.grids.is_empty() && frame.disconnected.is_none() =>
            {
                Some(("CONNECTING", format!("Nvim server `{endpoint}`")))
            }
            _ => None,
        }
    }

    /// Whether a clean editor exit or detach has finished and the window may close.
    fn finish_ended_session(&mut self, cx: &mut Context<'_, Self>) -> bool {
        if matches!(
            self.session.lifecycle(),
            SessionLifecycle::ExitedCleanly | SessionLifecycle::Detached
        ) {
            return self.finish_capture(cx);
        }
        false
    }

    /// Current composition length in UTF-16 units, or `None` when nothing is marked.
    fn marked_text_len(&self) -> Option<usize> {
        self.session
            .presented_frame()
            .ime
            .preedit
            .as_ref()
            .map(|text| text.encode_utf16().count())
    }

    /// Where the platform should place its candidate window: Nvim's cursor cell.
    fn ime_cursor_bounds(&self) -> Option<Bounds<Pixels>> {
        self.scene
            .borrow()
            .as_ref()?
            .cursor_rect
            .map(rect_to_bounds)
    }

    /// Updates the visible composition (`""` clears it); the text is not sent to Nvim yet.
    fn set_ime_preedit(&mut self, text: &str, cx: &mut Context<'_, Self>) {
        let current = self
            .session
            .presented_frame()
            .ime
            .preedit
            .clone()
            .unwrap_or_default();
        if current == text {
            return;
        }
        tracing::debug!(chars = text.chars().count(), "IME preedit from platform");
        self.session.send_user_action(UserAction::ImePreedit {
            text: text.to_string(),
        });
        self.poll_session();
        cx.notify();
    }

    /// Commits composed text; the core sends it to Nvim exactly once.
    fn commit_ime_text(&mut self, text: &str, cx: &mut Context<'_, Self>) {
        tracing::debug!(chars = text.chars().count(), "IME commit from platform");
        self.session.send_user_action(UserAction::ImeCommit {
            text: text.to_string(),
        });
        self.poll_session();
        cx.notify();
    }

    /// A composition that ends while its preedit is still shown was cancelled, not committed.
    fn cancel_ime_if_composing(&mut self, cx: &mut Context<'_, Self>) {
        if self.session.presented_frame().ime.preedit.is_none() {
            return;
        }
        self.session.send_user_action(UserAction::ImeCancel);
        self.poll_session();
        cx.notify();
    }

    fn editor_window_activation(
        &mut self,
        id: gpui::WindowId,
        focused: bool,
        cx: &mut Context<'_, Self>,
    ) {
        if focused {
            if self
                .active_editor_window
                .replace(id)
                .is_some_and(|old| old != id)
            {
                self.clear_surface_input(cx);
            }
            self.pending_editor_blur = None;
            self.session
                .send_user_action(UserAction::FocusChanged { focused: true });
            self.session
                .send_user_action(UserAction::EditorFocusChanged { focused: true });
        } else if self.active_editor_window == Some(id) {
            self.active_editor_window = None;
            self.clear_surface_input(cx);
            // Native blur does not identify the next surface. Suppress quick handoffs,
            // not all handoffs: a slow switch reports blur, a quick departure may not.
            // Surface input is cleared immediately in either case.
            self.pending_editor_blur = Some(cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(32))
                    .await;
                let _ = this.update(cx, |view, _| {
                    view.session
                        .send_user_action(UserAction::EditorFocusChanged { focused: false });
                });
            }));
        } else {
            return;
        }
        cx.notify();
    }

    fn clear_surface_input(&mut self, cx: &mut Context<'_, Self>) {
        self.end_pointer_gesture(cx);
        self.hovered_tab = None;
        self.wheel = WheelAccumulator::default();
        self.pointer_hover = None;
        self.session
            .send_user_action(UserAction::FocusChanged { focused: false });
    }

    /// Arms a one-shot timer for the next deferred `ui2` eligibility recheck.
    ///
    /// The waker only fires on RPC traffic; a probe deferred during startup needs a wakeup even
    /// when Nvim goes idle, otherwise eligibility stays pending until unrelated input arrives.
    fn arm_recheck_wakeup(&mut self, cx: &mut Context<'_, Self>) {
        if self.recheck_timer_armed {
            return;
        }
        let Some(deadline) = self.session.next_recheck_deadline() else {
            return;
        };
        self.recheck_timer_armed = true;
        let delay = deadline.saturating_duration_since(Instant::now());
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |view, cx| {
                view.recheck_timer_armed = false;
                if view.poll_for_redraw() {
                    cx.notify();
                }
                view.arm_recheck_wakeup(cx);
            });
        })
        .detach();
    }

    /// Feed actual elapsed time at presentation cadence, without a 60 Hz timer cap.
    fn arm_motion_ticks(&mut self, window: &Window, cx: &mut Context<'_, Self>) {
        if !self.session.motion_active() {
            self.motion_driver = None;
            self.motion_clock = None;
            return;
        }
        let id = window.window_handle().window_id();
        if self.motion_driver.is_some_and(|(driver, scheduled)| {
            if driver == id {
                self.last_key.is_none_or(|key| key <= scheduled)
            } else {
                !window.is_window_active()
            }
        }) {
            return;
        }
        let scheduled = Instant::now();
        self.motion_clock.get_or_insert(scheduled);
        self.motion_driver = Some((id, scheduled));
        let tick = move |view: &mut Self, cx: &mut Context<'_, Self>| {
            // A newer edit or a focused external surface can take ownership.
            if view.motion_driver == Some((id, scheduled)) {
                view.motion_driver = None;
                view.motion_tick(cx);
            }
        };
        // A compositor callback can precede the next key by part of a refresh.
        // Don't spend that presentation on decoration: the editor redraw advances
        // the clock itself. Allow a quarter-period for its reply, then resume
        // normal callbacks even if the key produced no redraw.
        if let Some(key) = self.last_key
            && let Some(period) = window.refresh_interval(cx)
            && let Some(delay) = (period + period / 4).checked_sub(scheduled.duration_since(key))
        {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(delay).await;
                let _ = this.update(cx, tick);
            })
            .detach();
        } else {
            let view = cx.weak_entity();
            window.on_next_frame(move |_, cx| {
                let _ = view.update(cx, tick);
            });
        }
    }

    /// Advances transitions; draws them unless a publication is deferred.
    ///
    /// During recovery the deferred paint draws once, with the advanced motion.
    /// A motion frame now would land at the pending frame callback and keep the
    /// loop one refresh late.
    fn motion_tick(&mut self, cx: &mut Context<'_, Self>) {
        self.advance_motion_clock(Instant::now());
        if self.deferred_since.is_none() {
            cx.notify();
        }
    }

    fn advance_motion_clock(&mut self, now: Instant) {
        if !self.session.motion_active() {
            self.motion_clock = None;
        } else if let Some(last) = &mut self.motion_clock {
            let elapsed = whole_motion_millis(last, now);
            if elapsed != 0 {
                self.session.frame_tick(elapsed);
            }
        }
    }

    /// Finalizes a requested capture once. Returns false while a failure needs acknowledgement.
    fn finish_capture(&mut self, cx: &mut Context<'_, Self>) -> bool {
        if self.capture_failed() {
            return false;
        }
        if let Some(path) = self.capture_path.take() {
            match self.session.save_capture(&path) {
                Ok(()) => tracing::info!("wrote session capture"),
                Err(error) => {
                    self.capture_failure = Some((error, cx.focus_handle()));
                    cx.notify();
                    return false;
                }
            }
        }
        true
    }

    fn capture_failure_panel(
        &self,
        error: CaptureSaveError,
        close_focus: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let editor = match self.session.lifecycle() {
            SessionLifecycle::Detached => "Nina detached from Nvim.",
            SessionLifecycle::ExitedCleanly => "Nvim exited.",
            _ => "Nina is closing the workspace.",
        };
        let detail = format!("{editor}\n{}", crate::failure::FailureReport::new(&error));
        let description = detail.clone();
        if !close_focus.is_focused(window) {
            window.focus(close_focus, cx);
            window.activate_window();
        }
        div()
            .id("capture-failure")
            .debug_selector(|| "capture-failure".to_owned())
            .role(gpui::Role::AlertDialog)
            .aria_label("Recording not saved")
            .a11y_synthetic_children(move |builder| {
                builder.parent_node().set_modal();
                builder.parent_node().set_description(description.as_str());
            })
            .size_full()
            .overflow_y_scroll()
            .bg(rgb_to_hsla(STATUS_SLATE, 1.0))
            .flex()
            .flex_col()
            .items_start()
            .text_color(gpui::white())
            .text_size(px(self.font_size_px))
            .whitespace_normal()
            .p_4()
            .child(
                div()
                    .font_weight(gpui::FontWeight::BOLD)
                    .child("Recording not saved"),
            )
            .child(div().my_2().child(detail))
            .child(
                div()
                    .id("close-after-capture-failure")
                    .role(gpui::Role::Button)
                    .aria_label("Close Nina")
                    .track_focus(close_focus)
                    .tab_index(0)
                    .cursor_pointer()
                    .border_1()
                    .border_color(gpui::white())
                    .focus(|style| style.bg(rgb_to_hsla(ALERT_RED, 1.0)))
                    .px_3()
                    .py_1()
                    .child("Close Nina")
                    .on_key_down(|event, _, cx| {
                        if event.keystroke.key == "enter" && !event.is_held {
                            cx.stop_propagation();
                            cx.quit();
                        }
                    })
                    .on_click(|_, _, cx| cx.quit()),
            )
    }

    /// Forwards a button event to the grid cell the presenter resolved.
    ///
    /// ui2 leaves float and command-surface placement to the UI, so only the scene knows where
    /// those surfaces are. The resolved grid-local cell goes to the core as-is instead of being
    /// round-tripped through screen coordinates, where it would resolve to a different window.
    fn send_pointer_event(
        &mut self,
        button: &str,
        action: &str,
        modifiers: gpui::Modifiers,
        target: &HitTarget,
    ) -> bool {
        tracing::debug!(
            grid = target.grid,
            row = target.row,
            col = target.col,
            button,
            action,
            "gpui editor cell event"
        );
        let effects = self.session.send_user_action(UserAction::PointerCellClick {
            button: button.to_string(),
            action: action.to_string(),
            modifier: format_modifiers(modifiers),
            grid: target.grid,
            row: target.row,
            col: target.col,
        });
        effects
            .iter()
            .any(|e| matches!(e, CoreEffect::SendMouse { .. }))
    }

    fn read_clipboard_for_paste(
        &mut self,
        request_id: u64,
        window: gpui::WindowId,
        cx: &mut Context<'_, Self>,
    ) {
        if self.paste_notice.take().is_some() {
            cx.notify();
        }
        let mut read = cx.read_from_clipboard_async();
        // Native GPUI reads are ready immediately: dispatch before the next key.
        // A host that needs to await permission can complete later, but core will
        // retire the request if intervening input or a session change overtakes it.
        match Pin::new(&mut read).poll(&mut std::task::Context::from_waker(Waker::noop())) {
            Poll::Ready(result) => self.finish_clipboard_paste(request_id, window, result, cx),
            Poll::Pending => cx
                .spawn(async move |this, cx| {
                    let result = read.await;
                    let _ = this.update(cx, |view, cx| {
                        view.poll_session();
                        view.finish_clipboard_paste(request_id, window, result, cx);
                    });
                })
                .detach(),
        }
    }

    fn finish_clipboard_paste(
        &mut self,
        request_id: u64,
        window: gpui::WindowId,
        result: Result<Option<gpui::ClipboardItem>, gpui::ClipboardReadError>,
        cx: &mut Context<'_, Self>,
    ) {
        // GPUI may not distinguish empty from a platform failure (native backends
        // use Option). Never claim a refusal unless the host actually reports one.
        let outcome = match result {
            Ok(item) => item
                .and_then(|item| item.text())
                .map_or(PasteClipboardOutcome::Empty, PasteClipboardOutcome::Text),
            Err(gpui::ClipboardReadError::UnsupportedContent) => PasteClipboardOutcome::Empty,
            Err(_) => PasteClipboardOutcome::Failed,
        };
        let effects = self
            .session
            .complete_paste_clipboard_read(request_id, outcome);
        self.poll_session();
        if let [CoreEffect::PasteClipboardReadFailed { request_id }] = effects.as_slice()
            && self.session.lifecycle().accepts_input()
        {
            tracing::debug!(
                code = "nina::clipboard::read_failed",
                "clipboard paste read failed"
            );
            let notice = (window, *request_id);
            self.paste_notice = Some(notice);
            let timer = cx.background_executor().timer(Duration::from_secs(5));
            cx.spawn(async move |this, cx| {
                timer.await;
                let _ = this.update(cx, |view, cx| {
                    if view.paste_notice == Some(notice) {
                        view.paste_notice = None;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        cx.notify();
    }

    fn paste_notice(&self, window: &Window) -> Option<gpui::Stateful<gpui::Div>> {
        const MESSAGE: &str =
            "Could not read the clipboard. Check clipboard access or copy the text again.";
        let (origin, request) = self.paste_notice?;
        if origin != window.window_handle().window_id() || !self.session.lifecycle().accepts_input()
        {
            return None;
        }
        Some(
            div()
                .id(("paste-read-failed", request))
                .debug_selector(|| "paste-read-failed".to_owned())
                .role(gpui::Role::Alert)
                .aria_label(MESSAGE)
                .a11y_synthetic_children(|builder| {
                    builder
                        .parent_node()
                        .set_live(gpui::accesskit::Live::Polite);
                    builder.parent_node().set_live_atomic();
                })
                .absolute()
                .top(px(32.0))
                .right(px(8.0))
                .max_w((window.viewport_size().width - px(16.0)).max(px(1.0)))
                .px_3()
                .py_1()
                .bg(rgb_to_hsla(ALERT_RED, 1.0))
                .text_color(gpui::white())
                .text_size(px(self.font_size_px))
                .whitespace_normal()
                .child(MESSAGE),
        )
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.hovered_split = None;
        let ks = &event.keystroke;
        if self.recovery_visible || self.session.presented_frame().disconnected.is_some() {
            if ks.key == "tab"
                && !ks.modifiers.control
                && !ks.modifiers.alt
                && !ks.modifiers.platform
            {
                if let Some(info) = &self.session.presented_frame().disconnected {
                    let first = usize::from(matches!(
                        info.retry_status,
                        nina_core::state::RetryStatus::Pending
                    ));
                    let last = self.recovery_focus.len() - 1;
                    let current = self
                        .recovery_focus
                        .iter()
                        .position(|focus| focus.is_focused(window));
                    let next = if ks.modifiers.shift {
                        current
                            .filter(|index| *index > first)
                            .map_or(last, |index| index - 1)
                    } else {
                        current
                            .filter(|index| *index < last)
                            .map_or(first, |index| (index + 1).max(first))
                    };
                    window.focus(&self.recovery_focus[next], cx);
                }
                cx.stop_propagation();
            } else if ks.key == "r"
                && ks.modifiers.control
                && ks.modifiers.shift
                && !ks.modifiers.alt
                && !ks.modifiers.platform
                && !event.is_held
            {
                self.retry_session(cx);
                cx.stop_propagation();
            }
            // No keyboard event used to navigate the frozen frame is editor input.
            return;
        }
        if self.block_old_key_repeat {
            if event.is_held {
                cx.stop_propagation();
                return;
            }
            self.block_old_key_repeat = false;
        }
        if event.is_held && self.sidebar_exit_key.as_ref() == Some(ks) {
            // The repeats of the key that left the picker complete that press; they are not
            // the editor's next key (a held q would otherwise start a macro recording).
            cx.stop_propagation();
            return;
        }
        self.sidebar_exit_key = None;
        if is_paste(event) {
            if !event.is_held
                && self
                    .session
                    .presented_frame()
                    .sidebar_focus
                    .focused
                    .is_none()
                && let [CoreEffect::ClipboardRead { request_id }] = self
                    .session
                    .send_user_action(UserAction::RequestPaste)
                    .as_slice()
            {
                self.read_clipboard_for_paste(*request_id, window.window_handle().window_id(), cx);
            }
        } else if !self.handle_sidebar_key(event, cx)
            && let Some(keys) = translate_keystroke(event)
        {
            self.note_key(cx);
            tracing::trace!(key_bytes = keys.len(), "forwarding key input");
            self.session.send_user_action(UserAction::KeyInput { keys });
            // Forward each key immediately, but let the RPC waker publish editor updates.
            // Invalidating here makes GPUI draw before dispatching the next native key event.
            if matches!(
                self.session.lifecycle(),
                SessionLifecycle::Disconnected { .. }
            ) {
                // The dropped-input counter changes locally, without an RPC wakeup.
                cx.notify();
            }
        }
        // Keys reach Nvim on exactly one path: this listener. GPUI would otherwise also feed
        // every printable `key_char` to the registered [`InputHandler`] (which exists for IME
        // composition), and each keystroke would arrive twice.
        cx.stop_propagation();
    }

    /// Returns `true` when the key was consumed by sidebar navigation and must not reach Nvim.
    fn handle_sidebar_key(&mut self, event: &KeyDownEvent, cx: &mut Context<'_, Self>) -> bool {
        use nina_core::state::SidebarKey;

        let ks = &event.keystroke;
        let mods = &ks.modifiers;
        if self
            .session
            .presented_frame()
            .sidebar_focus
            .focused
            .is_none()
        {
            return false;
        }
        let key = match ks.key.as_str() {
            _ if mods.control || mods.alt || mods.platform => SidebarKey::Unbound,
            "G" => SidebarKey::Last,
            "g" if mods.shift => SidebarKey::Last,
            _ if mods.shift => SidebarKey::Unbound,
            "q" | "escape" => SidebarKey::Cancel,
            "up" | "k" => SidebarKey::Up,
            "down" | "j" => SidebarKey::Down,
            "home" => SidebarKey::First,
            "end" => SidebarKey::Last,
            "g" => SidebarKey::G,
            "enter" => SidebarKey::Enter,
            digit if digit.len() == 1 && digit.as_bytes()[0].is_ascii_digit() => {
                SidebarKey::Digit(digit.as_bytes()[0] - b'0')
            }
            _ => SidebarKey::Unbound,
        };
        if matches!(key, SidebarKey::Cancel | SidebarKey::Enter) {
            self.sidebar_exit_key = Some(ks.clone());
        }
        self.session
            .send_user_action(UserAction::SidebarKey { key });
        self.after_sidebar_action(cx);
        true
    }

    fn retry_session(&mut self, cx: &mut Context<'_, Self>) {
        if !matches!(
            self.session.lifecycle(),
            SessionLifecycle::Disconnected { .. }
        ) {
            return;
        }
        self.last_grid_size = (
            self.session.config().columns.value,
            self.session.config().lines.value,
        );
        self.session.send_user_action(UserAction::RequestRetry);
        self.poll_session();
        cx.notify();
    }

    fn recovery_panel(
        &self,
        report: nina_core::accessibility::RecoveryReport,
        height: Pixels,
        cx: &mut Context<'_, Self>,
    ) -> gpui::Div {
        let button =
            |index: usize,
             id,
             label: &'static str,
             action: fn(&mut Self, &mut Window, &mut Context<'_, Self>)| {
                let view = cx.weak_entity();
                div()
                    .id(id)
                    .role(gpui::Role::Button)
                    .aria_label(label)
                    .track_focus(&self.recovery_focus[index])
                    .cursor_pointer()
                    .border_1()
                    .border_color(gpui::white())
                    .rounded_sm()
                    .focus(|style| style.bg(gpui::white()).text_color(gpui::black()))
                    .px_2()
                    .py_1()
                    .child(label)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        if view.session.presented_frame().disconnected.is_some() {
                            action(view, window, cx);
                        }
                    }))
                    .on_a11y_action(gpui::accesskit::Action::Click, move |_, window, cx| {
                        let _ = view.update(cx, |view, cx| {
                            if view.session.presented_frame().disconnected.is_some() {
                                action(view, window, cx);
                            }
                        });
                    })
            };
        let retry = report.retry.map(|label| {
            button(0, "recovery-retry", label, |view, window, cx| {
                // The retry button disappears while pending. Retain a keyboard focus target.
                window.focus(&view.recovery_focus[1], cx);
                view.retry_session(cx);
            })
            .aria_keyshortcuts("Control+Shift+R")
        });
        let close = button(1, "recovery-close", "Close view", |view, window, cx| {
            if view.handle_window_close(cx) {
                window.remove_window();
            }
        });
        let details = button(2, "recovery-details", "Details", |view, _, cx| {
            view.recovery_details = !view.recovery_details;
            cx.notify();
        })
        .aria_expanded(self.recovery_details);
        let background = if self.session.presented_frame().high_contrast {
            Rgb(0x0000_0000)
        } else {
            ALERT_RED
        };
        session_panel_base(background, self.font_family.clone(), px(self.font_size_px))
            .border_b_1()
            .border_color(gpui::white())
            .child(
                div()
                    .debug_selector(|| "session-status".to_string())
                    .font_weight(gpui::FontWeight::BOLD)
                    .child(report.heading),
            )
            .child(report.consequence)
            .children(report.guidance)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .py_1()
                    .children(retry)
                    .child(close)
                    .child(details),
            )
            .children(
                self.recovery_details
                    .then(|| session_detail(report.detail, height)),
            )
    }

    fn after_sidebar_action(&mut self, cx: &mut Context<'_, Self>) {
        self.poll_session();
        cx.notify();
    }

    fn handle_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if !self.session.presented_frame().editable || self.recovery_visible {
            return;
        }
        window.focus(&self.focus_handle, cx);
        let x = f32::from(event.position.x);
        let y = f32::from(event.position.y);
        let Some(frame) = self.session.core().painted_frame() else {
            return;
        };
        if self.pick_armed {
            use nina_core::inspection::{Inspection, ObjectId};

            let (picked, cell, choice) = {
                let painted = self.scene.borrow();
                let Some(scene) = painted
                    .as_ref()
                    .filter(|scene| scene.flush_index == frame.flush_index)
                else {
                    return;
                };
                // Use the ordinary pointer mapping on the painted scene, including fractional
                // scroll. Do not select a cell behind a sidebar item or completion menu.
                let inspection = Inspection::build(frame, scene);
                let object = inspection.pick(x, y);
                let picked = object.map(|object| object.id);
                let mut choice = None;
                let hit = match scene.hit_test_px(frame, x, y) {
                    Some(SceneHit::Completion { item }) => {
                        choice = item;
                        None
                    }
                    Some(SceneHit::EditorCell(hit))
                        if match picked {
                            Some(ObjectId::Window { grid, .. } | ObjectId::Float { grid, .. }) => {
                                hit.grid == grid
                            }
                            Some(ObjectId::Cursor) => {
                                object.and_then(|object| object.grid) == Some(hit.grid)
                            }
                            None => inspection.viewport.contains(x, y),
                            _ => false,
                        } =>
                    {
                        Some(hit.into())
                    }
                    _ => None,
                };
                (picked, hit, choice)
            };
            tracing::debug!(?picked, x, y, "inspector pick");
            self.pick_armed = false;
            self.selected = picked;
            self.picked_cell = cell;
            self.picked_choice = choice;
            // The lab owns the controls that armed this pick, so it must see the result too.
            if let Some(inspector) = self.inspector.as_ref().and_then(WeakEntity::upgrade) {
                inspector.update(cx, |inspector, cx| inspector.adopt_pick(picked, cx));
            }
            cx.notify();
            return;
        }
        let hit = {
            let guard = self.scene.borrow();
            let Some(scene) = guard.as_ref() else {
                tracing::warn!("pointer event before the first scene was built; ignored");
                return;
            };
            scene.hit_test_px(frame, x, y)
        };
        let Some(hit) = hit else {
            // A click that resolves to no target is the "does nothing" symptom; leave a trace.
            tracing::debug!(x, y, "pointer event hit no target");
            return;
        };

        match hit {
            SceneHit::Completion { item } => {
                return self.press_completion(event, item, frame.flush_index, None, cx);
            }
            SceneHit::Sidebar(_) if event.button != MouseButton::Left => return,
            SceneHit::Sidebar(SidebarTarget::Tab(tab)) => {
                tracing::debug!(tab, "sidebar tab clicked");
                self.session.send_user_action(UserAction::SelectTab { tab });
            }
            SceneHit::Sidebar(SidebarTarget::Buffer(buffer)) => {
                tracing::debug!(buffer, "sidebar buffer clicked");
                self.session
                    .send_user_action(UserAction::SelectBuffer { buffer });
            }
            SceneHit::EditorCell(target) => {
                return self.press_cell(event, target, cx);
            }
        }
        self.poll_session();
        cx.notify();
    }

    fn press_completion(
        &mut self,
        event: &MouseDownEvent,
        item: Option<usize>,
        flush_index: usize,
        external_grid: Option<u64>,
        cx: &mut Context<'_, Self>,
    ) {
        let first = self.completion_press.take();
        if let Some(item) = item
            && event.button == MouseButton::Left
            && self.pointer_gesture.is_none()
        {
            // Keep the painted index, but let queued replacement or hide events veto it.
            self.poll_session();
            if event.click_count == 1 {
                let effects = self.session.send_user_action(UserAction::SelectCompletion {
                    item,
                    flush_index,
                    external_grid,
                });
                if !effects.is_empty()
                    && let Some(menu) = &self.session.presented_frame().popupmenu
                {
                    self.completion_press = Some((external_grid, item, menu.generation));
                }
            } else if event.click_count == 2
                && let Some((grid, index, generation)) = first
                && (grid, index) == (external_grid, item)
            {
                self.session.send_user_action(UserAction::AcceptCompletion {
                    item,
                    flush_index,
                    generation,
                    external_grid,
                });
            }
            cx.notify();
        }
    }

    fn completion_accessibility(
        node: nina_core::accessibility::Node,
        accept: Option<nina_core::accessibility::Node>,
        frame: &PresentedFrame,
        layout: &nina_core::presentation::scene::PopupmenuSurface,
        external_grid: Option<u64>,
        owner: WeakEntity<Self>,
        transport_epoch: u64,
    ) -> Option<impl IntoElement + use<>> {
        let generation = frame.popupmenu.as_ref()?.generation;
        let invoke = move |item, accept, cx: &mut App| {
            let _ = owner.update(cx, |view, cx| {
                // Reject already-received replacement redraws before dispatching the index.
                view.poll_session();
                if view.session.transport_epoch() != transport_epoch || view.recovery_visible {
                    return;
                }
                view.session
                    .send_user_action(UserAction::AccessibleCompletion {
                        item,
                        generation,
                        external_grid,
                        accept,
                    });
                cx.notify();
            });
        };
        Some(crate::accessibility::completion(
            node,
            accept,
            layout,
            generation,
            frame.editable.then_some(&invoke),
        ))
    }

    fn press_cell(
        &mut self,
        event: &MouseDownEvent,
        target: HitTarget,
        cx: &mut Context<'_, Self>,
    ) {
        // A redraw can already be queued while the previous paint is still on
        // screen. Dispatch against the updated viewport, not a new hit test.
        self.poll_session();
        cx.notify();
        let Some(frame) = self.session.core().grid_paint(target.grid) else {
            return;
        };
        if self.pointer_gesture.is_some() {
            return;
        }
        if !frame.mouse_enabled || !self.session.presented_frame().mouse_enabled {
            if event.button == MouseButton::Left
                && self
                    .session
                    .presented_frame()
                    .sidebar_focus
                    .focused
                    .is_some()
            {
                self.session
                    .send_user_action(UserAction::SidebarFocusToggle);
                self.after_sidebar_action(cx);
            }
            return;
        }
        let Some(button) = mouse_button_name(event.button) else {
            return;
        };
        if self.send_pointer_event(button, "press", event.modifiers, &target) {
            self.pointer_gesture = Some(PointerGesture {
                button,
                last: target,
            });
        }
    }

    /// Resolves a pointer target in the frame the user saw.
    fn painted_hit(&self, position: Point<Pixels>) -> Option<SceneHit> {
        let frame = self.session.core().painted_frame()?;
        self.scene
            .borrow()
            .as_ref()?
            .hit_test_px(frame, position.x.into(), position.y.into())
    }

    /// Ends a press gesture: the release goes to the cell under the pointer, or to the cell
    /// where the gesture last was once the pointer has left the grid, so Nvim always sees the end.
    fn handle_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let hit = match self.painted_hit(event.position) {
            Some(SceneHit::EditorCell(target)) => Some(target),
            _ => None,
        };
        self.release_cell(event, hit, cx);
    }

    fn release_cell(
        &mut self,
        event: &MouseUpEvent,
        hit: Option<HitTarget>,
        cx: &mut Context<'_, Self>,
    ) {
        if self.pointer_gesture.as_ref().map(|g| g.button) != mouse_button_name(event.button) {
            return;
        }
        let Some(gesture) = self.pointer_gesture.take() else {
            return;
        };
        let target = hit.unwrap_or(gesture.last);
        self.send_pointer_event(gesture.button, "release", event.modifiers, &target);
        self.poll_session();
        cx.notify();
    }

    /// Resolve motion through the same painted cells as presses and wheel events.
    fn handle_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let (target, tab) = match self.painted_hit(event.position) {
            Some(SceneHit::EditorCell(target)) => (Some(target), None),
            Some(SceneHit::Sidebar(SidebarTarget::Tab(tab))) => (None, Some(tab)),
            _ => (None, None),
        };
        if self.hovered_tab != tab {
            self.hovered_tab = tab;
            cx.notify();
        }
        let split = target.as_ref().and_then(|hit| {
            (event.pressed_button.is_none()
                && self.pointer_gesture.is_none()
                && !self.pick_armed
                && window.is_window_active()
                && self.session.presented_frame().follows_pointer())
            .then_some((hit.grid, hit.win?))
        });
        let previous = self.hovered_split;
        self.hovered_split = split.map(|(_, win)| win);
        // A fast A → B → A crossing can precede the redraw for B. Send the
        // return even if A still looks current, but not a warp into the current tile.
        if let Some((grid, win)) = split
            && previous != Some(win)
            && (previous.is_some()
                || self
                    .session
                    .presented_frame()
                    .cursor
                    .is_none_or(|c| c.grid != grid))
        {
            self.session
                .send_user_action(UserAction::HoverSplit { grid, win });
        }
        self.move_pointer(event, target, cx);
    }

    fn move_pointer(
        &mut self,
        event: &MouseMoveEvent,
        target: Option<HitTarget>,
        cx: &mut Context<'_, Self>,
    ) {
        if event.pressed_button.is_some() {
            self.pointer_hover = None;
            self.drag_cell(event, target, cx);
        } else if self.session.presented_frame().reports_mouse_move()
            && self.pointer_gesture.is_none()
        {
            let next = target.as_ref().map(|t| (t.grid, t.win, t.row, t.col));
            if self.pointer_hover != next {
                self.pointer_hover = next;
                if let Some(target) = target {
                    self.send_pointer_event("move", "", event.modifiers, &target);
                }
            }
        }
    }

    fn drag_cell(
        &mut self,
        event: &MouseMoveEvent,
        target: Option<HitTarget>,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(pressed_name) = event.pressed_button.and_then(mouse_button_name) else {
            return;
        };
        let Some(gesture) = self.pointer_gesture.as_mut() else {
            return;
        };
        if gesture.button != pressed_name {
            return;
        }
        let Some(target) = target else {
            return;
        };
        if gesture.last.grid == target.grid
            && gesture.last.row == target.row
            && gesture.last.col == target.col
        {
            return;
        }
        gesture.last = target.clone();
        let button = gesture.button;
        self.send_pointer_event(button, "drag", event.modifiers, &target);
        self.poll_session();
        cx.notify();
    }

    /// Releases a drag that was in progress when the view lost focus.
    fn end_pointer_gesture(&mut self, cx: &mut Context<'_, Self>) {
        let Some(gesture) = self.pointer_gesture.take() else {
            return;
        };
        tracing::debug!(
            button = gesture.button,
            "releasing pointer gesture on focus loss"
        );
        self.send_pointer_event(
            gesture.button,
            "release",
            gpui::Modifiers::default(),
            &gesture.last,
        );
        self.poll_session();
        cx.notify();
    }

    // A cancelled gesture may end outside a grid. Unwind it before hit-testing.
    fn begin_scroll_event(&mut self, phase: gpui::TouchPhase, cx: &mut Context<'_, Self>) -> bool {
        let cancelled = phase == gpui::TouchPhase::Cancelled;
        if cancelled || phase == gpui::TouchPhase::Started {
            self.wheel = WheelAccumulator::default();
            if !self.session.presented_frame().scroll.is_empty() {
                self.session.send_user_action(UserAction::CancelWheel);
                cx.notify();
            }
        }
        !cancelled
    }

    /// Handles wheel and trackpad scrolling over the sidebar (Nina-owned offset) or the editor
    /// (Nvim owns whole actions; the fractional remainder shifts the painted viewport).
    fn handle_scroll_wheel(
        &mut self,
        event: &ScrollEvent,
        _window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.recovery_visible
            || !self.session.presented_frame().editable
            || !self.begin_scroll_event(event.touch_phase, cx)
        {
            return;
        }
        let Some(frame) = self.session.core().painted_frame() else {
            return;
        };
        let outcome = {
            let guard = self.scene.borrow();
            let Some(scene) = guard.as_ref() else {
                return;
            };
            let x = f32::from(event.position.x);
            let y = f32::from(event.position.y);
            if x < scene.sidebar.width_px && !scene.floats.iter().any(|f| f.rect.contains(x, y)) {
                let dy = match event.delta {
                    ScrollDelta::Pixels(p) => -f32::from(p.y),
                    ScrollDelta::Lines(l) => -l.y * scene.metrics.line_height,
                };
                let max_scroll = max_sidebar_scroll(
                    scene.sidebar.content_height_px,
                    scene.sidebar.viewport_height_px,
                );
                let proposed = scene.sidebar.scroll_offset_px + dy;
                ScrollOutcome::Sidebar(self.sidebar_reveal.manual_scroll(proposed, max_scroll))
            } else {
                // GPUI reports negative deltas for down and right (X11 `Down => -SCROLL_LINES`,
                // Wayland `vertical_modifier = -1.0`), so negating yields clicks toward the end.
                let target = match scene.hit_test_px(frame, x, y) {
                    Some(SceneHit::EditorCell(target)) => target,
                    None => {
                        let Some(edge) = scene
                            .windows
                            .iter()
                            .find_map(|window| window.wheel_edge_target(frame, x, y))
                        else {
                            return;
                        };
                        edge
                    }
                    Some(SceneHit::Sidebar(_) | SceneHit::Completion { .. }) => return,
                };
                ScrollOutcome::Editor {
                    metrics: scene.grid_metrics(frame, target.grid),
                    target,
                }
            }
        };
        match outcome {
            ScrollOutcome::Sidebar(next_scroll) => {
                self.sidebar_scroll_px = next_scroll;
                tracing::trace!(sidebar_scroll_px = next_scroll, "scrolled sidebar");
                cx.notify();
            }
            ScrollOutcome::Editor { target, metrics } => {
                self.scroll_cell(event, &target, metrics, cx);
            }
        }
    }

    fn scroll_cell(
        &mut self,
        event: &ScrollEvent,
        target: &HitTarget,
        metrics: CellMetrics,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(frame) = self.session.core().grid_paint(target.grid) else {
            return;
        };
        if !frame.mouse_enabled || !self.session.presented_frame().mouse_enabled {
            return;
        }
        let (dx, dy) = match event.delta {
            ScrollDelta::Pixels(p) => (
                -f32::from(p.x) / metrics.cell_width,
                -f32::from(p.y) / metrics.line_height,
            ),
            ScrollDelta::Lines(l) => (-l.x, -l.y),
        };
        let owner = (target.grid, target.win);
        if self.wheel.owner != Some(owner) {
            self.wheel = WheelAccumulator {
                owner: Some(owner),
                ..WheelAccumulator::default()
            };
        }
        let actions = self.wheel.push(dx, dy);
        if dy.is_finite()
            && dy != 0.0
            && let Some(win) = target.win
        {
            self.session
                .wheel_offset(target.grid, win, self.wheel.vertical_rest);
            cx.notify();
        }
        if actions.is_empty() {
            return;
        }
        tracing::trace!(
            grid = target.grid,
            row = target.row,
            col = target.col,
            clicks = actions.len(),
            "forwarding wheel input"
        );
        for action in actions {
            self.send_pointer_event("wheel", action, event.modifiers, target);
        }
        self.poll_session();
        cx.notify();
    }

    /// Scene parameters for the live viewport: what the host last reported and the frame's
    /// recorded overrides.
    fn scene_params(
        &self,
        frame: &PresentedFrame,
        width_px: f32,
        height_px: f32,
        metrics: CellMetrics,
    ) -> SceneParams {
        SceneParams {
            viewport_width_px: width_px,
            viewport_height_px: height_px,
            metrics,
            font_size_px: self.font_size_px,
            sidebar_scroll_px: self.sidebar_scroll_px,
            grid_face: self.grid_face,
            tuning: Some(frame.tuning),
            os_reduce_motion: frame.feedback.reduce_motion,
            pending_redraw_backlog: frame.feedback.backlog,
            // Font-driven grid resizes never animate (NINA-SPEC-RUIBTQWT); a grid waiting
            // for Nvim to confirm its new cells is still resizing (NINA-SPEC-QBPHA3YR L39).
            font_resizing: self.font_changed_this_frame || self.session.grid_resize_pending(),
        }
    }

    /// The live viewport laid out again with launch values, in a copy of the live
    /// presentation memory.
    ///
    /// Launch values, not the frame's recorded overrides: `None` would resolve to those. The
    /// memory is copied from the tuned scene so that tuning is the only difference between
    /// them; a fresh one could classify a float or size the completion menu differently and
    /// draw an overlay for a change the override never made. A copy, not the live one: laying
    /// the baseline out must not reset what the live scene remembers about an open menu.
    fn baseline_scene(
        &mut self,
        frame: &PresentedFrame,
        width_px: f32,
        height_px: f32,
        metrics: CellMetrics,
    ) -> PresentationScene {
        let params = self
            .scene_params(frame, width_px, height_px, metrics)
            .with_tuning(self.session.config().launch_tuning());
        let painted = self.scene.borrow().clone();
        let mut memory = self.memory.clone();
        match painted {
            Some(mut scene) => {
                PresentationScene::build_into(frame, &mut memory, params, &mut scene);
                scene
            }
            None => PresentationScene::build(frame, &mut memory, params),
        }
    }

    fn rebuild_scene_in_place(
        &mut self,
        frame: &PresentedFrame,
        bounds: Bounds<Pixels>,
        metrics: CellMetrics,
    ) -> (f32, f32) {
        let layout = nina_core::presentation::scene::LayoutParams {
            viewport_width_px: f32::from(bounds.size.width),
            viewport_height_px: f32::from(bounds.size.height),
            metrics,
            font_size_px: self.font_size_px,
            sidebar_scroll_px: self.sidebar_scroll_px,
            grid_face: self.grid_face,
        };
        // The core records what the host measured, so a replay of this session lays every
        // frame out exactly as it is painted here.
        if layout != self.session.layout() {
            self.session.set_layout(layout);
        }
        let params = self.scene_params(
            frame,
            f32::from(bounds.size.width),
            f32::from(bounds.size.height),
            metrics,
        );
        let mut guard = self.scene.borrow_mut();
        if let Some(existing) = guard.as_mut() {
            PresentationScene::build_into(frame, &mut self.memory, params, existing);
            (existing.editor_rect.width, existing.editor_rect.height)
        } else {
            let built = PresentationScene::build(frame, &mut self.memory, params);
            let dims = (built.editor_rect.width, built.editor_rect.height);
            *guard = Some(built);
            dims
        }
    }

    fn grid_font(&self) -> GridFont<'_> {
        GridFont {
            family: &self.font_family,
            ink: self
                .session
                .presented_frame()
                .role_fonts
                .get(&Role::Editor)
                .map(|f| &f.ink),
            size_px: self.font_size_px,
            face: self.grid_face,
            fallbacks: self.font_fallbacks.as_ref(),
            wide: self.wide_font.as_deref(),
        }
    }

    /// Applies reported font options. Only `'guifont'` and `'linespace'` change grid metrics;
    /// a reported `'guifontwide'` changes the ink in existing two-cell spans.
    ///
    /// GPUI `Pixels` are logical pixels and apply the display scale themselves, so the font is
    /// resolved at scale `1000`; pre-scaling here would double it on `HiDPI` displays and change
    /// the logical size whenever the window moves between displays.
    fn apply_nvim_font(&mut self, frame: &PresentedFrame, window: &Window) {
        let wide = frame
            .options
            .get("guifontwide")
            .and_then(OptionValue::as_str)
            .unwrap_or_default();
        if wide != self.wide_font_option.as_ref() {
            self.wide_font_option = SharedString::from(wide.to_owned());
            let candidates = nina_core::font::parse_guifont(wide);
            let installed = window.text_system().all_font_names();
            self.wide_font = candidates.into_iter().find_map(|mut candidate| {
                candidate.family.clone_from(
                    installed
                        .iter()
                        .find(|name| name.eq_ignore_ascii_case(&candidate.family))?,
                );
                Some(Rc::new(candidate))
            });
        }
        let guifont = if frame.inherited_guifont {
            ""
        } else {
            frame
                .options
                .get("guifont")
                .and_then(OptionValue::as_str)
                .unwrap_or_default()
        };
        let linespace = frame
            .options
            .get("linespace")
            .and_then(OptionValue::as_int)
            .filter(|v| *v >= 0);
        // A listed face can cover icons without being usable for measuring the grid.
        // Resolve the primary separately so GPUI does not discard the entire cascade.
        let candidates_changed = guifont != self.font_option.as_ref();
        if candidates_changed {
            self.font_option = SharedString::from(guifont.to_owned());
            let effective = nina_core::font::resolve_effective_font(
                Some(guifont),
                linespace,
                LOGICAL_SCALE_MILLI,
            );
            let installed = window.text_system().all_font_names();
            let installed_family =
                |name: &str| installed.iter().find(|n| n.eq_ignore_ascii_case(name));
            let cache = self.glyph_cache.borrow();
            let selected = pick_available_candidate(&effective.candidates, |name| {
                installed_family(name).is_some_and(|family| cache.can_use_primary_font(family))
            });
            self.resolved_font = if let Some(candidate) = selected {
                let mut font = effective.with_candidate(candidate);
                if let Some(canonical) = installed_family(&font.family) {
                    font.family.clone_from(canonical);
                }
                font
            } else if let Some(candidate) =
                pick_available_candidate(&effective.candidates, |name| {
                    installed_family(name).is_some()
                })
            {
                let mut font = effective.with_candidate(candidate);
                font.family = DEFAULT_FONT_FAMILY.into();
                font
            } else {
                if !effective.candidates.is_empty() {
                    let requested: Vec<&str> = effective
                        .candidates
                        .iter()
                        .map(|c| c.family.as_str())
                        .collect();
                    tracing::warn!(
                        requested = ?requested,
                        family = DEFAULT_FONT_FAMILY,
                        "no 'guifont' candidate is installed; using Nina's default"
                    );
                }
                EffectiveFont::default_with_scale(1.0)
            };
            let mut fallbacks = Vec::new();
            for family in effective
                .candidates
                .iter()
                .filter_map(|c| installed_family(&c.family))
            {
                if *family != self.resolved_font.family && !fallbacks.contains(family) {
                    fallbacks.push(family.clone());
                }
            }
            self.font_fallbacks =
                (!fallbacks.is_empty()).then(|| gpui::FontFallbacks::from_fonts(fallbacks));
        }
        // `'linespace'` applies on every frame: it changes on its own, and the installed-family
        // cache above must never pin a stale value or reset it on the fallback path.
        let previous = self.resolved_font.linespace_px;
        self.resolved_font.set_linespace(linespace);
        let spacing_changed = previous.to_bits() != self.resolved_font.linespace_px.to_bits();
        let typography = &self.session.config().typography.value;
        if !typography.is_empty()
            && (candidates_changed || spacing_changed || frame.role_fonts.is_empty())
        {
            let mut fonts =
                typography.resolve(&self.resolved_font, &window.text_system().all_font_names());
            let mut fallbacks = std::collections::BTreeMap::new();
            for (&role, font) in &mut fonts {
                if font.families.len() > 1 {
                    fallbacks.insert(
                        role,
                        gpui::FontFallbacks::from_fonts(font.families[1..].to_vec()),
                    );
                }
                if role == Role::Completion {
                    let font_size =
                        TypeScale::default().size_px(font.size_px, ChromeRole::Popupmenu);
                    font.completion_metrics = Some(crate::cell_painter::measure_font_metrics(
                        window,
                        chrome_font(
                            GridFont {
                                family: &font.families[0],
                                ink: Some(&font.ink),
                                size_px: font.size_px,
                                face: font.face,
                                fallbacks: fallbacks.get(&role),
                                wide: None,
                            },
                            false,
                        ),
                        font_size,
                        font.linespace_px,
                    ));
                } else if role != Role::Editor {
                    // Each grid of this role is measured once per resolution, so replay
                    // lays it out as painted instead of re-measuring on its own host.
                    font.grid_metrics = Some(measure_cell_metrics(
                        window,
                        GridFont {
                            family: &font.families[0],
                            ink: Some(&font.ink),
                            size_px: font.size_px,
                            face: font.face,
                            fallbacks: fallbacks.get(&role),
                            wide: None,
                        },
                        font.linespace_px,
                    ));
                }
                tracing::info!(
                    ?role,
                    families = ?font.families,
                    ink = ?font.ink,
                    submitted_weight = ?font.ink.weight(font.face),
                    size_px = font.size_px,
                    face = ?font.face,
                    grid_metrics = ?font.grid_metrics,
                    "resolved typography"
                );
            }
            self.font_fallbacks = fallbacks.get(&Role::Editor).cloned();
            self.role_fallbacks = Rc::new(fallbacks);
            if fonts != *frame.role_fonts {
                self.session.set_typography(fonts);
            }
        }
        let effective = &self.resolved_font;
        self.session
            .record_resource_resolution("guifont", Some(&effective.family));
        self.session.record_resource_resolution(
            "guifontwide",
            self.wide_font.as_ref().map(|font| font.family.as_str()),
        );
        let editor = self.session.presented_frame().role_fonts.get(&Role::Editor);
        let face = editor.map_or(
            nina_core::font::GridFace {
                bold: effective.bold,
                italic: effective.italic,
            },
            |font| font.face,
        );
        let family = editor.map_or(&effective.family, |font| &font.families[0]);
        let size_px = editor.map_or(effective.size_px, |font| font.size_px);
        let linespace_px = editor.map_or(effective.linespace_px, |font| font.linespace_px);
        let changed = face != self.grid_face
            || family != self.font_family.as_ref()
            || (size_px - self.font_size_px).abs() > f32::EPSILON
            || (linespace_px - self.linespace_px).abs() > f32::EPSILON;
        if changed {
            tracing::info!(
                family,
                size_px,
                linespace_px,
                "applying effective workspace font"
            );
            self.grid_face = face;
            self.font_family = SharedString::new(family.clone());
            self.font_size_px = size_px;
            self.linespace_px = linespace_px;
            self.font_changed_this_frame = true;
        }
    }
}

// An ordinary focused split already gets its accessible name from the current
// tabline buffer. A lookup confirming just that association adds no new ink,
// hit targets or accessible attributes. Never carry it across a flush.
/// Publications this soon after a forwarded key belong to its redraw burst.
const SETTLE_AFTER_KEY: Duration = Duration::from_millis(8);
/// Recheck interval while a key's paint waits for window metadata.
const METADATA_POLL: Duration = Duration::from_micros(100);
/// Refreshes after a recovery in which a paced draw means it failed.
const RECOVERY_WINDOW: u32 = 3;
/// Refreshes without recovery after the first failed one (3.6 s at 144 Hz).
/// Each retry under sustained overload costs one input a second refresh;
/// spacing them out keeps that well under 1% of inputs, at the price of
/// staying one refresh late that much longer once the overload ends.
const RECOVERY_BACKOFF: u32 = 512;
/// Longest backoff, in refreshes.
const RECOVERY_BACKOFF_MAX: u32 = 4096;
/// Delay after an invalidation that marks a draw as paced by a frame callback.
const PACED_DRAW: Duration = Duration::from_millis(1);
/// Longest a key's paint waits for window metadata after its first flush.
const SETTLE_MAX: Duration = Duration::from_millis(1);
/// Longest other changes wait for Nvim's first flush after a key.
const KEY_FLUSH_WAIT: Duration = Duration::from_millis(3);

fn confirms_editor(before: &PresentedFrame, after: &PresentedFrame) -> bool {
    if before.flush_index != after.flush_index
        || !before.split_buffers.is_empty()
        || after.split_buffers.len() != 1
        || after.terminals.contains_key(&after.tabline.current_buffer)
    {
        return false;
    }
    let Some(placement) = after
        .cursor
        .and_then(|cursor| after.placements.get(&cursor.grid))
    else {
        return false;
    };
    let Some(entry) = after.split_buffers.get(&placement.win) else {
        return false;
    };
    if placement.floating
        || entry.kind.is_some()
        || entry.inspection.is_some()
        || entry.buffer != after.tabline.current_buffer
        || !after
            .tabline
            .buffers
            .iter()
            .any(|b| b.buffer == entry.buffer && b.name == entry.name)
    {
        return false;
    }
    let mut confirmed = before.clone();
    confirmed.split_buffers = Arc::clone(&after.split_buffers);
    confirmed == *after
}

impl Focusable for NinaWorkspaceView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for NinaWorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        self.sync_transport_epoch();
        if let Some((error, close_focus)) = &self.capture_failure {
            return self
                .capture_failure_panel(*error, close_focus, window, cx)
                .into_any_element();
        }
        if let SessionLifecycle::Refused { reason } = self.session.lifecycle() {
            let config = self.session.config();
            let attached = config.server.value.is_some();
            let source = if attached {
                &config.server.source
            } else {
                &config.nvim.source
            };
            let report = crate::failure::FailureReport::session(reason, source, attached);
            let view = cx.weak_entity();
            return report
                .refusal_view(&self.focus_handle, move |cx| {
                    let _ = view.update(cx, |view, cx| {
                        if view.handle_window_close(cx) {
                            cx.quit();
                        }
                    });
                })
                .font_family(self.font_family.clone())
                .text_size(px(self.font_size_px))
                .into_any_element();
        }
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "positive platform display scale rounded to thousandths"
        )]
        let display_scale = (window.scale_factor() * 1000.0).round() as u32;
        self.session
            .set_window_environment(display_scale, cx.reduce_motion());
        let frame = self.session.presented_frame_arc();
        if std::mem::replace(&mut self.recovery_visible, frame.disconnected.is_some())
            && !self.recovery_visible
        {
            window.focus(&self.focus_handle, cx);
            self.recovery_details = false;
        }
        // Pacing uses the executor's clock, which tests can drive.
        let now = cx.background_executor().now();
        self.paint_hold = None;
        if self.deferred_since.take().is_some() && std::mem::take(&mut self.recovery_pending) {
            self.recovered_at = Some(now);
        }
        self.refresh = window.refresh_interval(cx);
        // A parked frame loop draws within a fraction of a millisecond.
        self.paced_at = self
            .notified_at
            .take()
            .filter(|notified| now.duration_since(*notified) > PACED_DRAW)
            .map(|_| now);
        // A draw after the key's flush, not an unrelated one long after it.
        if self.key_drawn_at.is_none()
            && self
                .last_key
                .is_some_and(|key| now.duration_since(key) < SETTLE_AFTER_KEY)
            && self
                .key_flush
                .is_some_and(|flush| flush != frame.flush_index)
        {
            self.key_drawn_at = Some(now);
        }
        tracing::trace!(flush = frame.flush_index, "starting workspace render");
        let title = if frame.title.is_empty() {
            "Nina"
        } else {
            frame.title.as_str()
        };
        if self.native_title != title {
            window.set_window_title(title);
            self.native_title.clear();
            self.native_title.push_str(title);
        }
        if !frame.follows_pointer() || !window.is_window_active() {
            self.hovered_split = None;
        }
        if !frame.reports_mouse_move() {
            self.pointer_hover = None;
        }
        cx.set_cursor_hide_mode(
            if frame
                .options
                .get("mousehide")
                .and_then(OptionValue::as_bool)
                == Some(false)
            {
                gpui::CursorHideMode::Never
            } else {
                gpui::CursorHideMode::OnTyping
            },
        );
        self.apply_nvim_font(&frame, window);
        let frame = self.session.presented_frame_arc();
        let metrics = measure_cell_metrics(window, self.grid_font(), self.linespace_px);
        let bounds = window.viewport_size();
        let viewport_bounds = Bounds {
            origin: point(px(0.0), px(0.0)),
            size: bounds,
        };
        let (editor_w, editor_h) = self.rebuild_scene_in_place(&frame, viewport_bounds, metrics);
        let reveal = self
            .scene
            .borrow()
            .as_ref()
            .and_then(|scene| self.sidebar_reveal.update(&frame, &scene.sidebar));
        if let Some(scroll) = reveal
            && (scroll - self.sidebar_scroll_px).abs() > f32::EPSILON
        {
            self.sidebar_scroll_px = scroll;
            self.rebuild_scene_in_place(&frame, viewport_bounds, metrics);
        }
        if let Some(tile) = frame.cursor.and_then(|c| frame.placements.get(&c.grid))
            && !tile.floating
        {
            self.last_tile = Some(tile.win);
        }
        if let Some(scene) = self.scene.borrow().as_ref() {
            #[cfg(target_os = "linux")]
            self.warp.follow_focus(
                window,
                &frame,
                scene,
                self.pointer_gesture.is_some() || self.pick_armed,
                self.hovered_split.is_some(),
            );
            // Re-evaluate the stationary pointer after a sidebar scroll or resize.
            let pointer = window.mouse_position();
            self.hovered_tab =
                if window.is_window_active() && f32::from(pointer.x) < scene.sidebar.width_px {
                    match scene.hit_test_px(&frame, pointer.x.into(), pointer.y.into()) {
                        Some(SceneHit::Sidebar(SidebarTarget::Tab(tab))) => Some(tab),
                        _ => None,
                    }
                } else {
                    None
                };
            self.session.mark_frame_painted(&scene.floats);
            if let Some(menu) = &scene.popupmenu {
                self.session.report_popupmenu_height(menu.visible_rows);
            }
        }
        self.sync_external_windows(&frame, metrics, cx);
        self.arm_motion_ticks(window, cx);

        // Synchronize Neovim grid dimensions once the session accepts input so the
        // initial viewport resize is never dropped during `SessionLifecycle::Starting`.
        let target_cols = pixels_to_grid_u16(editor_w, metrics.cell_width).max(20);
        let target_rows = pixels_to_grid_u16(editor_h, metrics.line_height).max(6);
        if self.session.lifecycle().accepts_input()
            && (target_cols, target_rows) != self.last_grid_size
        {
            tracing::debug!(
                columns = target_cols,
                lines = target_rows,
                "resizing Neovim UI to GPUI viewport"
            );
            self.last_grid_size = (target_cols, target_rows);
            self.session.send_user_action(UserAction::Resize {
                columns: target_cols,
                lines: target_rows,
            });
        }

        let connecting = self.connecting_banner(&frame);
        let status_banner = connecting
            .as_ref()
            .map(|(state, detail)| format!("{state}: {detail}"));
        let visible_disconnect = if let Some(info) = &frame.disconnected {
            let report = nina_core::accessibility::recovery_report(info);
            Some(self.recovery_panel(report, bounds.height, cx))
        } else {
            connecting.map(|(status, detail)| {
                session_panel(
                    status,
                    detail,
                    STATUS_SLATE,
                    bounds.height,
                    self.font_family.clone(),
                    px(self.font_size_px),
                )
            })
        };
        let mut text_cells = std::collections::BTreeMap::new();
        let tree = self
            .scene
            .borrow()
            .as_ref()
            .filter(|_| window.is_a11y_active())
            .map(|scene| {
                nina_core::accessibility::tree_with_cells(
                    &frame,
                    scene,
                    status_banner.as_deref(),
                    Some(&mut text_cells),
                )
            });
        let font_family = self.font_family.clone();
        let wide_font = self.wide_font.clone();
        let font_fallbacks = self.font_fallbacks.clone();
        let role_fallbacks = self.role_fallbacks.clone();
        let font_size_px = self.font_size_px;
        let glyph_cache = Rc::clone(&self.glyph_cache);
        let scene_ref = Rc::clone(&self.scene);
        let inspector = self.inspector.clone();
        let selected = self.selected;
        let picked_cell = self.picked_cell;
        let picked_choice = self.picked_choice;
        // Baseline geometry of the selected object, for the development overlay only.
        let baseline_scene = inspector.is_some().then(|| {
            self.baseline_scene(
                &frame,
                f32::from(bounds.width),
                f32::from(bounds.height),
                metrics,
            )
        });
        // Tab reveal and the inspector baseline can rebuild the same frame.
        // Suppress resize motion in all of them, not just the first layout.
        self.font_changed_this_frame = false;
        let overlay = match (self.scene.borrow().as_ref(), baseline_scene.as_ref()) {
            (Some(scene), Some(baseline)) => baseline_overlay(&frame, scene, baseline, selected),
            _ => None,
        };
        let input_focus = self.focus_handle.clone();
        let input_epoch = self.session.transport_epoch();
        let input_view = cx.entity().downgrade();
        let hovered_tab = self.hovered_tab;

        // A focused path can exceed both the character budget and the actual
        // shaped width (notably for wide glyphs). Give it the viewport to wrap.
        let focused_name = frame.sidebar_focus.focused.as_ref().and_then(|target| {
            let guard = self.scene.borrow();
            let sb = &guard.as_ref()?.sidebar;
            let ring = sb.focus_ring(target)?;
            let (label, _) = sb.focused_item(target)?;
            let terminal = match target {
                SidebarTarget::Buffer(buffer) => frame.terminals.contains_key(buffer),
                SidebarTarget::Tab(_) => false,
            };
            let simple = label.segments.is_empty() && label.basename.is_ascii();
            if simple && !label.truncated && !terminal {
                return None;
            }
            let panel = div()
                .occlude()
                .absolute()
                .left(px(8.0))
                .max_w((bounds.width - px(16.0)).max(px(1.0)))
                .bg(rgb_to_hsla(sb.theme.fill_bg, 1.0))
                .text_color(rgb_to_hsla(sb.theme.fill_fg, 1.0))
                .text_size(px(self.font_size_px))
                .px_2()
                .py_1()
                .shadow_md()
                .child(label.full_name.clone());
            Some(if ring.y > sb.viewport_height_px * 0.5 {
                panel.top(px(8.0))
            } else {
                panel.bottom(px(8.0))
            })
        });
        let mut workspace = div().id("workspace").role(gpui::Role::Application);
        if let Some(mut tree) = tree {
            let speech = self
                .announcements
                .update(
                    &frame,
                    &tree,
                    matches!(
                        self.session.lifecycle(),
                        SessionLifecycle::Active | SessionLifecycle::QuitPending
                    ),
                )
                .join(". ");
            let live = crate::accessibility::announcements(speech);
            let view = cx.entity().downgrade();
            let transport_epoch = self.session.transport_epoch();
            let activate =
                move |target: SidebarTarget, request: gpui::accesskit::Action, cx: &mut App| {
                    let _ = view.update(cx, |view, cx| {
                        let frame = view.session.presented_frame();
                        if !frame.editable
                            || view.recovery_visible
                            || view.session.transport_epoch() != transport_epoch
                        {
                            return;
                        }
                        let action = match target {
                            _ if request == gpui::accesskit::Action::Focus => {
                                UserAction::SidebarFocusItem { target }
                            }
                            SidebarTarget::Tab(tab)
                                if frame.sidebar_tabs().iter().any(|t| t.tab == tab) =>
                            {
                                UserAction::SelectTab { tab }
                            }
                            SidebarTarget::Buffer(buffer)
                                if frame.tabline.buffers.iter().any(|b| b.buffer == buffer) =>
                            {
                                UserAction::SelectBuffer { buffer }
                            }
                            _ => return,
                        };
                        view.session.send_user_action(action);
                        view.after_sidebar_action(cx);
                    });
                };
            // The accept command is placed beside its option, outside the list.
            let mut accept = tree
                .children
                .iter()
                .position(|node| matches!(node.id, nina_core::accessibility::Id::Accept(_)))
                .map(|index| tree.children.remove(index));
            workspace = workspace.child(live).aria_label(tree.name).children(
                tree.children.into_iter().filter_map(|node| {
                    if node.id == nina_core::accessibility::Id::Completion {
                        let scene = self.scene.borrow();
                        Self::completion_accessibility(
                            node,
                            accept.take(),
                            &frame,
                            scene.as_ref()?.popupmenu.as_ref()?,
                            None,
                            cx.weak_entity(),
                            transport_epoch,
                        )
                        .map(IntoElement::into_any_element)
                    } else {
                        let bounds = if let nina_core::accessibility::Id::Window(win) = node.id {
                            self.scene.borrow().as_ref().and_then(|scene| {
                                scene
                                    .windows
                                    .iter()
                                    .find(|p| p.win == win)
                                    .map(TiledWindowSurface::visible_bounds)
                                    .or_else(|| {
                                        scene
                                            .floats
                                            .iter()
                                            .find(|p| p.win == win)
                                            .map(FloatingSurface::visible_rect)
                                    })
                            })
                        } else if node.id == nina_core::accessibility::Id::DefaultGrid {
                            self.scene.borrow().as_ref().map(|scene| scene.editor_rect)
                        } else {
                            None
                        };
                        let cells = match node.id {
                            nina_core::accessibility::Id::DefaultGrid => text_cells
                                .remove(&nina_core::accessibility::DEFAULT_GRID_KEY)
                                .unwrap_or_default(),
                            nina_core::accessibility::Id::Window(win) => {
                                text_cells.remove(&win).unwrap_or_default()
                            }
                            _ => Vec::new(),
                        };
                        let surface = crate::accessibility::surface(
                            node,
                            tree.active,
                            self.scene.borrow().as_ref(),
                            cells,
                            window.scale_factor(),
                            frame.editable.then_some(&activate),
                        );
                        Some(if let Some(r) = bounds {
                            surface
                                .left(px(r.x))
                                .top(px(r.y))
                                .w(px(r.width))
                                .h(px(r.height))
                                .into_any_element()
                        } else {
                            surface.into_any_element()
                        })
                    }
                }),
            );
        }
        workspace
            .size_full()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|view, event, window, cx| {
                // Nvim may still be switching windows or may have refused the switch.
                if view.session.lifecycle().accepts_input()
                    && view
                        .session
                        .presented_frame()
                        .active_external_window()
                        .is_some()
                {
                    cx.stop_propagation();
                    return;
                }
                view.handle_key_down(event, window, cx);
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::handle_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::handle_mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::handle_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::handle_mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::handle_mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::handle_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::handle_mouse_up))
            .on_mouse_up_out(MouseButton::Right, cx.listener(Self::handle_mouse_up))
            .on_mouse_up_out(MouseButton::Middle, cx.listener(Self::handle_mouse_up))
            .on_mouse_move(cx.listener(Self::handle_mouse_move))
            .on_scroll(cx.listener(Self::handle_scroll_wheel))
            .child(
                canvas(
                    |_bounds, _window, _cx| {},
                    move |_bounds, (), window, cx| {
                        // Native text input and IME composition arrive through this handler.
                        window.handle_input(
                            &input_focus,
                            NinaInputHandler {
                                view: input_view.clone(),
                                transport_epoch: input_epoch,
                                external: None,
                            },
                            cx,
                        );
                        let scene_guard = scene_ref.borrow();
                        if let Some(scene) = scene_guard.as_ref() {
                            let mut cache = glyph_cache.borrow_mut();
                            let font = GridFont {
                                ink: frame.role_fonts.get(&Role::Editor).map(|f| &f.ink),
                                family: &font_family,
                                size_px: font_size_px,
                                face: scene.grid_face,
                                fallbacks: font_fallbacks.as_ref(),
                                wide: wide_font.as_deref(),
                            };
                            if inspector.is_some() {
                                use nina_core::inspection::ObjectId;
                                match selected {
                                    Some(
                                        id @ (ObjectId::Tab { .. }
                                        | ObjectId::Buffer { .. }
                                        | ObjectId::Popupmenu { .. }),
                                    ) => {
                                        cache.chrome_sample = Some(ChromeSample {
                                            id,
                                            choice: picked_choice,
                                            ink: None,
                                        });
                                    }
                                    _ => {
                                        if let Some(cell) =
                                            crate::inspector::sample_cell(&frame, picked_cell)
                                        {
                                            cache.sample_row(&frame, cell);
                                        }
                                    }
                                }
                            }
                            paint_scene(
                                window,
                                cx,
                                &mut cache,
                                scene,
                                &frame,
                                font,
                                &role_fallbacks,
                                hovered_tab,
                                overlay,
                            );
                            tracing::trace!(
                                flush = frame.flush_index,
                                "workspace paint commands recorded"
                            );
                            if let (Some(inspector), Some(baseline)) =
                                (&inspector, baseline_scene.as_ref())
                            {
                                let evidence = cache.take_row_sample();
                                crate::inspector::publish(
                                    inspector,
                                    &frame,
                                    scene,
                                    baseline,
                                    (font, &evidence, cache.chrome_sample.take()),
                                    picked_cell,
                                    cx,
                                );
                            }
                        }
                    },
                )
                .size_full(),
            )
            .children(focused_name)
            .children(self.paste_notice(window))
            .children(
                self.recovery_visible
                    .then(|| div().absolute().inset_0().bg(gpui::black().opacity(0.35))),
            )
            .children(visible_disconnect)
            .into_any_element()
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "immediate-mode scene painter passing explicit glyph cache, theme, and frame"
)]
fn paint_scene(
    window: &mut Window,
    cx: &mut App,
    glyph_cache: &mut GlyphCache,
    scene: &PresentationScene,
    frame: &PresentedFrame,
    grid_font: GridFont<'_>,
    role_fallbacks: &std::collections::BTreeMap<Role, gpui::FontFallbacks>,
    hovered_tab: Option<i64>,
    overlay: Option<Rect>,
) {
    #[cfg(feature = "profiling-tracy")]
    profiling::scope!("nina::paint_scene");
    let for_role = |role| grid_font.for_role(frame, role, role_fallbacks.get(&role));
    let for_window = |win, float| {
        for_role(Role::window(
            frame.split_buffers.get(&win).and_then(|b| b.kind),
            float,
        ))
    };
    let cursor_font = frame
        .cursor
        .and_then(|cursor| frame.placements.get(&cursor.grid))
        .map_or(grid_font, |p| {
            for_window(
                p.win,
                scene
                    .floats
                    .iter()
                    .find(|f| f.grid == p.grid)
                    .map(|f| f.role),
            )
        });
    let type_scale = &scene.type_scale;

    let preedit = frame
        .ime
        .preedit
        .as_deref()
        .zip(frame.cursor)
        .zip(scene.cursor_rect);
    let mut preedit_painted = false;
    let mut paint_preedit = |window: &mut Window, cx: &mut App, grid, clip, bg| {
        if let Some(((text, _), cur)) = preedit.filter(|((_, cursor), _)| cursor.grid == grid) {
            preedit_painted = paint_ime_preedit(
                window,
                cx,
                text,
                cur,
                clip,
                cursor_font,
                (scene.default_fg, bg),
            );
        }
    };
    // 1. Editor background.
    window.paint_quad(fill(
        rect_to_bounds(scene.viewport),
        rgb_to_hsla(scene.default_bg, 1.0),
    ));

    // 2. Default grid 1 (statuslines & separators as Nvim reported them).
    if let Some(grid1) = frame.grids.get(&1) {
        paint_grid(
            window,
            glyph_cache,
            grid1,
            scene.editor_rect,
            (0, 0),
            None,
            scene.metrics,
            grid_font,
            scene.default_fg,
            scene.default_bg,
            scene
                .completion_word(1)
                .map_or(GridPaint::Opacity(1.0), GridPaint::Completing),
            &frame.hl_attrs,
        );
    }

    paint_preedit(window, cx, 1, scene.editor_rect, scene.default_bg);

    // 3. Tiled editor windows. Replace grid 1 only inside the confirmed moving region.
    if let Some(region) = scene.tile_motion_rect {
        window.paint_quad(fill(
            rect_to_bounds(region),
            rgb_to_hsla(scene.default_bg, 1.0),
        ));
    }
    if let Some(gap) = scene.inspection_gap {
        window.paint_quad(fill(
            rect_to_bounds(gap),
            rgb_to_hsla(scene.default_fg.mix(scene.default_bg, 0.045), 1.0),
        ));
    }
    for win in &scene.windows {
        let grid_font = for_window(win.win, None);
        let (style, canvas) = if win.dimmed {
            (
                GridPaint::Inactive(scene.default_bg),
                scene.default_bg.inactive(scene.default_bg),
            )
        } else {
            (GridPaint::Opacity(1.0), scene.default_bg)
        };
        if let Some(pieces) = win.motion_pieces() {
            if let Some(grid) = frame.grids.get(&win.grid) {
                for piece in pieces.iter().flatten() {
                    crate::cell_painter::paint_grid_piece(
                        window,
                        glyph_cache,
                        grid,
                        *piece,
                        win.rect,
                        win.metrics,
                        grid_font,
                        (scene.default_fg, scene.default_bg, canvas),
                        style,
                        &frame.hl_attrs,
                    );
                }
                if scene.inspection_gap.is_some() && scene.tile_motion_rect == Some(win.rect) {
                    crate::feedback::tile(window, scene, frame, win);
                }
            }
            continue;
        }
        window.paint_quad(fill(rect_to_bounds(win.rect), rgb_to_hsla(canvas, 1.0)));
        if frame.grids.contains_key(&win.grid) {
            paint_scrolling_grid(
                window,
                glyph_cache,
                frame,
                win,
                win.metrics,
                grid_font,
                (scene.default_fg, scene.default_bg),
                scene
                    .completion_word(win.grid)
                    .map_or(style, GridPaint::Completing),
            );
            crate::feedback::tile(window, scene, frame, win);
            if scene.feedback.scroll_fade && win.scroll_frac_px != 0.0 && !frame.high_contrast {
                let r = win.scroll_rect;
                let depth = (win.metrics.line_height * 0.65).min(r.height * 0.5);
                for i in 0..8_u8 {
                    let inset = depth * f32::from(i) / 8.0;
                    let band = depth / 8.0;
                    let ink = rgb_to_hsla(scene.default_bg, 0.55 * (1.0 - f32::from(i) / 8.0));
                    for y in [r.y + inset, r.y + r.height - inset - band] {
                        window.paint_quad(fill(
                            rect_to_bounds(Rect::new(r.x, y, r.width, band)),
                            ink,
                        ));
                    }
                }
            }
            paint_preedit(window, cx, win.grid, win.rect, canvas);
        }
    }

    for win in &scene.windows {
        crate::feedback::tile_seam(window, scene, win);
    }

    // A tall modal dialog or its companion prompt can extend into the sidebar.
    let float_over_sidebar = scene.floats.iter().any(|f| f.rect.x < scene.editor_rect.x);
    if float_over_sidebar {
        paint_sidebar(
            window,
            glyph_cache.chrome_sample.as_mut(),
            cx,
            scene,
            hovered_tab,
            frame.sidebar_focus.focused.as_ref(),
            for_role(Role::Sidebar),
        );
    }

    // 4. Floating & ui2 surfaces.
    for fl in &scene.floats {
        let grid_font = for_window(fl.win, Some(fl.role));
        let mut paint = |window: &mut Window| {
            if fl.dim_workspace {
                window.paint_quad(fill(
                    rect_to_bounds(scene.editor_rect),
                    rgb_to_hsla(scene.depth_ink(), 0.25 + 0.1 * fl.edge_emphasis),
                ));
            }
            if scene.feedback.elevation
                && fl.inspection_clip.is_none()
                && !(fl.role == FloatRole::Command && scene.command_area.cmdheight > 0)
            {
                paint_shadow(window, fl.rect, scene.depth_ink(), 1.0);
            }
            let panel_alpha = if !frame.high_contrast && fl.role == FloatRole::Pager && !fl.focused
            {
                0.85
            } else {
                1.0
            };
            window.paint_quad(fill(
                rect_to_bounds(fl.rect),
                rgb_to_hsla(fl.background, panel_alpha),
            ));
            if let Some(grid) = frame.grids.get(&fl.grid) {
                // Reported cells only: painting, cursor placement and hit-testing agree.
                paint_grid(
                    window,
                    glyph_cache,
                    grid,
                    fl.rect,
                    (fl.scroll_row_start, fl.scroll_col_start),
                    None,
                    fl.metrics,
                    grid_font,
                    scene.default_fg,
                    fl.background,
                    if matches!(fl.role, FloatRole::PluginFloat | FloatRole::UnknownFloat) {
                        GridPaint::Float {
                            scene,
                            frame,
                            surface: fl,
                            word: scene.completion_word(fl.grid),
                        }
                    } else {
                        scene
                            .completion_word(fl.grid)
                            .map_or(GridPaint::Opacity(panel_alpha), GridPaint::Completing)
                    },
                    &frame.hl_attrs,
                );
            }
            if fl.edge_emphasis > 0.0 {
                crate::feedback::float_edge(window, scene, frame, fl);
            }
            if fl.role == FloatRole::Pager {
                // ui2 docks the pager above the command line: its reported edge is the top.
                let r = fl.rect;
                let accent = scene.default_fg;
                let (height, weight) = if fl.focused { (2.0, 0.85) } else { (1.0, 0.3) };
                window.paint_quad(fill(
                    rect_to_bounds(Rect::new(r.x, r.y, r.width, height)),
                    rgb_to_hsla(accent, weight),
                ));
                if fl.focused
                    && !frame.high_contrast
                    && let Some(cursor) = scene.cursor_rect
                {
                    window.paint_quad(fill(
                        rect_to_bounds(Rect::new(r.x, cursor.y, r.width, cursor.height)),
                        rgb_to_hsla(accent, 0.08),
                    ));
                }
            }
            paint_preedit(window, cx, fl.grid, fl.rect, fl.background);
        };
        if let Some(clip) = fl.inspection_clip {
            if clip.height > 0.0 {
                window.with_content_mask(
                    Some(gpui::ContentMask {
                        bounds: rect_to_bounds(clip),
                    }),
                    paint,
                );
            }
        } else {
            paint(window);
        }
    }

    // 5. External popupmenu (`Pmenu`/`PmenuSel`).
    if scene.feedback.elevation
        && let Some(menu) = &scene.popupmenu
        && menu.allows_elevation()
    {
        paint_shadow(
            window,
            menu.reveal(frame.menu_alpha),
            scene.depth_ink(),
            frame.menu_alpha,
        );
    }
    paint_completion(
        window,
        cx,
        glyph_cache,
        scene.popupmenu.as_ref(),
        frame,
        for_role(Role::Completion),
        type_scale.size_px(for_role(Role::Completion).size_px, ChromeRole::Popupmenu),
    );

    // 6. Active cursor (hidden while busy or replaced by marked text).
    if let Some(cur) = scene.cursor_rect.filter(|_| !preedit_painted) {
        paint_cursor(
            window,
            glyph_cache,
            frame,
            cur,
            CellMetrics {
                line_height: cur.height,
                ..scene.grid_metrics(frame, frame.cursor.map_or(1, |c| c.grid))
            },
            cursor_font,
            (scene.default_fg, scene.default_bg),
        );
    }

    crate::feedback::busy(window, scene, frame);

    if !float_over_sidebar {
        paint_sidebar(
            window,
            glyph_cache.chrome_sample.as_mut(),
            cx,
            scene,
            hovered_tab,
            frame.sidebar_focus.focused.as_ref(),
            for_role(Role::Sidebar),
        );
    }

    // 9. Development overlay: where the selected object sat before the current overrides.
    if let Some(rect) = overlay {
        window.paint_quad(fill(rect_to_bounds(rect), gpui::hsla(0.25, 0.9, 0.6, 0.18)));
        let edge = 2.0;
        for band in [
            Rect::new(rect.x, rect.y, rect.width, edge),
            Rect::new(rect.x, rect.y + rect.height - edge, rect.width, edge),
            Rect::new(rect.x, rect.y, edge, rect.height),
            Rect::new(rect.x + rect.width - edge, rect.y, edge, rect.height),
        ] {
            window.paint_quad(fill(rect_to_bounds(band), gpui::hsla(0.25, 0.9, 0.6, 0.9)));
        }
    }

    #[cfg(feature = "profiling-tracy")]
    profiling::finish_frame!();
}

const ALERT_RED: Rgb = Rgb(0x008b_2635);
const STATUS_SLATE: Rgb = Rgb(0x0033_3b47);

fn session_panel_base(background: Rgb, font_family: SharedString, font_size: Pixels) -> gpui::Div {
    div()
        .occlude()
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .px_3()
        .py_1()
        .bg(rgb_to_hsla(background, 1.0))
        .text_color(gpui::white())
        .font_family(font_family)
        .text_size(font_size)
        .whitespace_normal()
}

fn session_detail(detail: String, height: Pixels) -> impl IntoElement {
    let value = detail.clone();
    div()
        .id("session-details")
        .role(gpui::Role::Label)
        .a11y_synthetic_children(move |builder| {
            builder.parent_node().set_value(value.as_str());
        })
        .debug_selector(|| "session-details".to_string())
        .max_h(height * 0.35)
        .overflow_y_scroll()
        .child(
            div()
                .debug_selector(|| "session-reason".to_string())
                .child(detail),
        )
}

/// Session status above the workspace while the initial attach is pending.
fn session_panel(
    heading: &'static str,
    detail: String,
    background: Rgb,
    height: Pixels,
    font_family: SharedString,
    font_size: Pixels,
) -> gpui::Div {
    session_panel_base(background, font_family, font_size)
        .child(
            div()
                .debug_selector(|| "session-status".to_string())
                .font_weight(gpui::FontWeight::BOLD)
                .child(heading),
        )
        .child(session_detail(detail, height))
}

fn paint_shadow(window: &mut Window, rect: Rect, ink: Rgb, opacity: f32) {
    if opacity > 0.0 && rect.width > 0.0 && rect.height > 0.0 {
        window.paint_drop_shadows(
            rect_to_bounds(rect),
            gpui::Corners::default(),
            &[
                gpui::BoxShadow::new(px(2.0), px(5.0), rgb_to_hsla(ink, 0.35 * opacity))
                    .blur_radius(px(8.0)),
            ],
        );
    }
}

fn cursor_rect(cell: Rect, style: CursorStyle, glyph_width: f32) -> Rect {
    // Older captures may omit the percentage. Nvim sends an explicit value for bars.
    let fraction = |default| {
        f32::from(if style.cell_percentage == 0 {
            default
        } else {
            style.cell_percentage.min(100)
        }) / 100.0
    };
    match style.cursor_shape {
        CursorShape::Vertical => Rect::new(cell.x, cell.y, cell.width * fraction(25), cell.height),
        CursorShape::Horizontal => {
            let height = cell.height * fraction(20);
            Rect::new(cell.x, cell.y + cell.height - height, glyph_width, height)
        }
        CursorShape::Block => Rect::new(cell.x, cell.y, glyph_width, cell.height),
    }
}

fn cursor_colors(
    frame: &PresentedFrame,
    cell_hl: u64,
    (default_ink, default_canvas): (Rgb, Rgb),
) -> (Rgb, Rgb, f32) {
    use crate::cell_painter::resolve_cell_colors;
    let id = frame.cursor_attr_id();
    if id != 0
        && let Some(attr) = frame.hl_attrs.get(&id)
    {
        let (fg, bg) = resolve_cell_colors(Some(attr), default_ink, default_canvas);
        let bg = bg.unwrap_or(default_canvas);
        let alpha = 1.0 - f32::from(attr.blend.unwrap_or(0)) / 100.0;
        if frame.high_contrast {
            // Substitution can map two distinct backgrounds onto the same swatch.
            // Use the more visible side of the cursor pair for the block or bar.
            let (_, canvas) =
                resolve_cell_colors(frame.hl_attrs.get(&cell_hl), default_ink, default_canvas);
            let canvas = canvas.unwrap_or(default_canvas);
            if fg.contrast_ratio(canvas) > bg.contrast_ratio(canvas) {
                return (bg, fg, alpha);
            }
        }
        (fg, bg, alpha)
    } else {
        let (fg, bg) =
            resolve_cell_colors(frame.hl_attrs.get(&cell_hl), default_ink, default_canvas);
        (bg.unwrap_or(default_canvas), fg, 1.0)
    }
}

fn paint_cursor(
    window: &mut Window,
    cache: &mut GlyphCache,
    frame: &PresentedFrame,
    cell_rect: Rect,
    metrics: CellMetrics,
    grid_font: GridFont<'_>,
    defaults: (Rgb, Rgb),
) {
    let Some(cursor) = frame.cursor.filter(|_| !frame.busy && frame.cursor_visible) else {
        return;
    };
    let row = frame
        .grids
        .get(&cursor.grid)
        .and_then(|grid| grid.row_slice(cursor.row))
        .unwrap_or_default();
    let cell_hl = row.get(cursor.col as usize).map_or(0, |cell| cell.hl_id);
    let (fg, bg, alpha) = cursor_colors(frame, cell_hl, defaults);
    if alpha == 0.0 {
        return;
    }
    let wide = row
        .get(cursor.col as usize + 1)
        .is_some_and(|cell| cell.text.is_empty());
    let width = if wide {
        cell_rect.width * 2.0
    } else {
        cell_rect.width
    };
    let bounds = rect_to_bounds(cursor_rect(cell_rect, frame.cursor_style, width));
    window.paint_quad(fill(bounds, rgb_to_hsla(bg, alpha)));
    window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
        crate::cell_painter::paint_grid_row(
            window,
            cache,
            row,
            cell_rect.x,
            cell_rect.y,
            cursor.col,
            1,
            metrics,
            grid_font,
            defaults.0,
            defaults.1,
            GridPaint::Cursor {
                foreground: fg,
                alpha,
            },
            &frame.hl_attrs,
        );
    });
}

/// Overlay one marked line without moving protocol cells or covering adjacent surfaces.
/// Returns whether it replaced the ordinary cursor.
fn paint_ime_preedit(
    window: &mut Window,
    cx: &mut App,
    text: &str,
    cursor: Rect,
    surface: Rect,
    font: GridFont<'_>,
    (fg, bg): (Rgb, Rgb),
) -> bool {
    // Marked text is a one-row overlay; the committed text still goes to Nvim unchanged.
    let text = text.split(['\r', '\n']).next().unwrap_or_default();
    let row = rect_to_bounds(Rect::new(
        cursor.x,
        cursor.y,
        surface.x + surface.width - cursor.x,
        cursor.height,
    ));
    let surface = rect_to_bounds(surface);
    if text.is_empty() || row.size.width <= px(0.0) || !row.intersects(&surface) {
        return false;
    }
    let fg = rgb_to_hsla(fg, 1.0);
    let run = gpui::TextRun {
        len: text.len(),
        font: chrome_font(font, false),
        color: fg,
        background_color: None,
        underline: Some(gpui::UnderlineStyle {
            color: Some(fg),
            thickness: px(1.0),
            wavy: false,
        }),
        strikethrough: None,
    };
    let line =
        window
            .text_system()
            .shape_line(text.to_owned().into(), px(font.size_px), &[run], None);
    window.with_content_mask(
        Some(gpui::ContentMask {
            bounds: row.intersect(&surface),
        }),
        |window| {
            window.paint_quad(fill(
                Bounds {
                    origin: row.origin,
                    size: size(line.width(), row.size.height),
                },
                rgb_to_hsla(bg, 1.0),
            ));
            let _ = line.paint(
                row.origin,
                row.size.height,
                gpui::TextAlign::Left,
                None,
                window,
                cx,
            );
        },
    );
    true
}

fn chrome_font(font: GridFont<'_>, bold: bool) -> gpui::Font {
    let mut paint = font.styled(bold);
    if let Some(extra) = font.fallbacks {
        let mut families = extra.fallback_list().to_vec();
        if let Some(defaults) = paint.fallbacks {
            families.extend_from_slice(defaults.fallback_list());
        }
        paint.fallbacks = Some(gpui::FontFallbacks::from_fonts(families));
    }
    paint
}

fn paint_completion(
    window: &mut Window,
    cx: &mut App,
    glyph_cache: &mut GlyphCache,
    layout: Option<&nina_core::presentation::scene::PopupmenuSurface>,
    frame: &PresentedFrame,
    font: GridFont<'_>,
    pum_text_px: f32,
) {
    let clip = layout
        .filter(|menu| menu.word.is_some() && frame.menu_alpha < 1.0)
        .map(|menu| {
            let mut r = menu.reveal(frame.menu_alpha);
            if let Some(info) = menu.info_rect {
                r.x = r.x.min(info.x);
                r.width += info.width;
            }
            gpui::ContentMask {
                bounds: rect_to_bounds(r),
            }
        });
    window.with_content_mask(clip, |window| {
        paint_completion_rows(window, cx, glyph_cache, layout, frame, font, pum_text_px);
        let strength = frame.feedback.completion_emphasis();
        if let Some(menu) = layout.filter(|_| strength > 0.0) {
            let r = menu.rect;
            let y = if menu.flipped_above {
                r.y + r.height - 2.0
            } else {
                r.y
            };
            window.paint_quad(fill(
                rect_to_bounds(Rect::new(r.x, y, r.width, 2.0)),
                rgb_to_hsla(menu.foreground, 0.75 * strength),
            ));
        }
    });
}

/// Opacity of the completion word, kind and menu over the row background.
/// Emphasis descends word > kind > menu, as in the presentation mockup.
const COMPLETION_FIELD_EMPHASIS: [f32; 3] = [1.0, 0.6, 0.38];

/// Budget shaped advances in priority order, positioning metadata from the right.
fn completion_field_rects(row: Rect, gap: f32, [word, kind, menu]: [f32; 3]) -> [Rect; 3] {
    let mut remaining = row.width - word.min(row.width);
    let mut fit = |width: f32| {
        if width > 0.0 && width + gap <= remaining {
            remaining -= width + gap;
            width
        } else {
            0.0
        }
    };
    let kind_width = fit(kind);
    let menu_width = if kind == 0.0 || kind_width > 0.0 {
        fit(menu)
    } else {
        0.0
    };
    let menu_x = row.x + row.width - menu_width;
    let kind_x = menu_x - kind_width - if menu_width > 0.0 { gap } else { 0.0 };
    let word_end = if kind_width > 0.0 { kind_x } else { menu_x };
    [
        Rect::new(row.x, row.y, (word_end - row.x).max(0.0), row.height),
        Rect::new(kind_x, row.y, kind_width, row.height),
        Rect::new(menu_x, row.y, menu_width, row.height),
    ]
}

/// Nvim uses a separate fill character for the left edge of a mirrored popup.
fn trunc_marker(
    options: &std::collections::BTreeMap<String, OptionValue>,
    rightleft: bool,
) -> &str {
    let (key, default) = if rightleft {
        ("truncrl:", "<")
    } else {
        ("trunc:", ">")
    };
    options
        .get("fillchars")
        .and_then(OptionValue::as_str)
        .and_then(|s| s.split(',').find_map(|part| part.strip_prefix(key)))
        .filter(|s| !s.is_empty())
        .unwrap_or(default)
}

/// Stop before a partially visible grapheme, including any combining marks.
fn fitting_prefix(text: &str, width: f32, mut measure: impl FnMut(&str) -> f32) -> &str {
    use unicode_segmentation::UnicodeSegmentation;
    let ends: Vec<_> = text
        .grapheme_indices(true)
        .map(|(i, g)| i + g.len())
        .collect();
    let count = ends.partition_point(|&end| measure(&text[..end]) <= width);
    &text[..ends[..count].last().copied().unwrap_or(0)]
}

/// Word, kind, menu and truncation-marker rects for one completion row from shaped advances.
/// Metadata yields to the word first; a word wider than its rect then ends one cell early and
/// that last cell holds the marker.
fn completion_row_rects(row: Rect, gap: f32, cell_width: f32, widths: [f32; 3]) -> [Rect; 4] {
    let [mut word, kind, menu] = completion_field_rects(row, gap, widths);
    let mut trunc = Rect::new(word.x + word.width, row.y, 0.0, row.height);
    if widths[0] > word.width {
        trunc.width = cell_width.min(word.width);
        word.width -= trunc.width;
        trunc.x -= trunc.width;
    }
    [word, kind, menu, trunc]
}

fn paint_completion_rows(
    window: &mut Window,
    cx: &mut App,
    glyph_cache: &mut GlyphCache,
    layout: Option<&nina_core::presentation::scene::PopupmenuSurface>,
    frame: &PresentedFrame,
    font: GridFont<'_>,
    pum_text_px: f32,
) {
    if let (Some(pum_surf), Some(pum_data)) = (layout, &frame.popupmenu)
        && frame.menu_alpha > 0.0
    {
        // The menu fades in over the motion duration; nothing about it waits for input.
        let fade = |color: gpui::Hsla| gpui::Hsla {
            a: color.a * frame.menu_alpha,
            ..color
        };
        let item_font = chrome_font(font, false);
        completion_border::paint(
            window,
            cx,
            pum_surf,
            font.family,
            pum_text_px,
            frame.menu_alpha,
        );
        let panel = pum_surf.panel();
        let start = pum_surf.first_row_y();
        let padding = start - panel.y;
        let normal_bg = fade(rgb_to_hsla(
            pum_surf.background,
            1.0 - f32::from(pum_surf.background_blend) / 100.0,
        ));
        let selected_bg = fade(rgb_to_hsla(
            pum_surf.selected_background,
            1.0 - f32::from(pum_surf.selected_blend) / 100.0,
        ));
        let paint_background = |window: &mut Window, rect: Rect, color: gpui::Hsla| {
            if rect.width > 0.0 && rect.height > 0.0 && color.a > 0.0 {
                window.paint_quad(fill(rect_to_bounds(rect), color));
            }
        };
        // Composite each background once against the editor. A translucent selected row
        // must not blend against an already painted Pmenu background.
        for y in [panel.y, panel.y + panel.height - padding] {
            paint_background(
                window,
                Rect::new(panel.x, y, panel.width, padding),
                normal_bg,
            );
        }
        let rtl = pum_surf.rightleft;
        let marker = trunc_marker(&frame.options, rtl);
        let inset = if pum_surf.border.is_some() {
            0.0
        } else {
            12.0_f32.min(panel.width * 0.1)
        };
        let scrollbar = pum_surf.scrollbar();
        let gutter = scrollbar.map_or(inset, |bar| {
            inset.max(if rtl {
                bar.x + bar.width - panel.x
            } else {
                panel.x + panel.width - bar.x
            })
        });
        for row_idx in 0..pum_surf.visible_rows {
            let idx = pum_surf.scroll_top + row_idx;
            let Some(item) = pum_data.items.get(idx) else {
                break;
            };
            let is_selected = i64::try_from(idx).ok() == Some(pum_data.selected);
            let row_height = pum_surf.row_height_px;
            let row_offset = f32::from(u16::try_from(row_idx).unwrap_or(0)) * row_height;
            let row_y = start + row_offset;
            if is_selected && inset >= 4.0 {
                for x in [panel.x, panel.x + panel.width - 4.0] {
                    paint_background(window, Rect::new(x, row_y, 4.0, row_height), normal_bg);
                }
                paint_background(
                    window,
                    Rect::new(panel.x + 4.0, row_y, panel.width - 8.0, row_height),
                    selected_bg,
                );
            } else {
                paint_background(
                    window,
                    Rect::new(panel.x, row_y, panel.width, row_height),
                    if is_selected { selected_bg } else { normal_bg },
                );
            }
            let fg = if is_selected {
                pum_surf.selected_foreground
            } else {
                pum_surf.foreground
            };
            let fields = [item.word.as_str(), item.kind.as_str(), item.menu.as_str()];
            let widths = fields.map(|text| {
                measure_text_width(window, glyph_cache, font.family, pum_text_px, text)
            });
            let row = Rect::new(
                panel.x + if rtl { gutter } else { inset },
                row_y,
                panel.width - inset - gutter,
                row_height,
            );
            let [word, kind, menu, trunc] =
                completion_row_rects(row, pum_surf.cell_width_px, pum_surf.cell_width_px, widths);
            let [word_emphasis, kind_emphasis, menu_emphasis] = COMPLETION_FIELD_EMPHASIS;
            for (text, mut rect, opacity, advance) in [
                (fields[0], word, word_emphasis, widths[0]),
                (fields[1], kind, kind_emphasis, widths[1]),
                (fields[2], menu, menu_emphasis, widths[2]),
                (marker, trunc, word_emphasis, trunc.width),
            ] {
                if rect.width <= 0.0 || text.is_empty() {
                    continue;
                }
                let is_word = rect == word;
                // Nvim supplies logical strings even when the anchor is already mirrored.
                // Keep combining marks with their bases and clip excess ink on the left.
                let measure =
                    |s: &str| measure_text_width(window, glyph_cache, font.family, pum_text_px, s);
                let text = if is_word && advance > rect.width {
                    fitting_prefix(text, rect.width, measure)
                } else {
                    text
                };
                let reversed;
                let (text, x) = if rtl {
                    use unicode_segmentation::UnicodeSegmentation;
                    reversed = text.graphemes(true).rev().collect::<String>();
                    let width = measure_text_width(
                        window,
                        glyph_cache,
                        font.family,
                        pum_text_px,
                        &reversed,
                    );
                    rect.x = row.x + row.width - (rect.x - row.x) - rect.width;
                    (reversed.as_str(), rect.x + rect.width - width)
                } else {
                    (text, rect.x)
                };
                let mask = gpui::ContentMask {
                    bounds: rect_to_bounds(rect),
                };
                window.with_content_mask(Some(mask), |window| {
                    let probe = glyph_cache.chrome_sample.as_mut().filter(|s| {
                        is_word
                            && s.choice == Some(idx)
                            && s.id
                                == nina_core::inspection::ObjectId::Popupmenu {
                                    occurrence: pum_data.generation,
                                }
                    });
                    let _ = paint_label_line(
                        window,
                        cx,
                        text,
                        x,
                        rect.y,
                        rect.height,
                        item_font.clone(),
                        pum_text_px,
                        fade(rgb_to_hsla(fg, opacity)),
                        probe.map(|s| {
                            (
                                s,
                                is_selected,
                                fg,
                                if is_selected {
                                    pum_surf.selected_background
                                } else {
                                    pum_surf.background
                                },
                            )
                        }),
                    );
                });
            }
        }
        // Scrollbar once entries overflow the visible rows.
        if let Some(bar) = scrollbar
            && let (Ok(total), Ok(visible)) = (
                u16::try_from(pum_data.items.len()),
                u16::try_from(pum_surf.visible_rows),
            )
            && total > visible
        {
            let track_x = bar.x + (bar.width - 2.0) * 0.5;
            window.paint_quad(fill(
                Bounds {
                    origin: point(px(track_x), px(panel.y + 4.0)),
                    size: size(px(2.0), px((panel.height - 8.0).max(0.0))),
                },
                fade(rgb_to_hsla(pum_surf.foreground, 0.15)),
            ));
            let track_h = (panel.height - 8.0).max(0.0);
            let thumb_h = (track_h * f32::from(visible) / f32::from(total)).max(8.0);
            let max_top = f32::from(total - visible);
            let top = f32::from(u16::try_from(pum_surf.scroll_top).unwrap_or(0));
            let thumb_y = panel.y + 4.0 + (track_h - thumb_h) * (top / max_top.max(1.0));
            window.paint_quad(fill(
                Bounds {
                    origin: point(px(track_x), px(thumb_y)),
                    size: size(px(2.0), px(thumb_h)),
                },
                fade(rgb_to_hsla(pum_surf.foreground, 0.5)),
            ));
        }
        // Information panel for the selected entry, when the scene reserved one.
        let selected = usize::try_from(pum_data.selected).ok();
        if let Some(info_rect) = pum_surf.info_rect
            && let Some(item) = selected.and_then(|i| pum_data.items.get(i))
            && !item.info.trim().is_empty()
        {
            window.paint_quad(fill(rect_to_bounds(info_rect), normal_bg));
            let panel = gpui::ContentMask {
                bounds: rect_to_bounds(info_rect),
            };
            window.with_content_mask(Some(panel), |window| {
                let mut y = info_rect.y + 4.0;
                for line in item.info.lines() {
                    if y + pum_surf.row_height_px > info_rect.y + info_rect.height {
                        break;
                    }
                    let _ = paint_text_line(
                        window,
                        cx,
                        line,
                        info_rect.x + 8.0,
                        y,
                        pum_surf.row_height_px,
                        item_font.clone(),
                        pum_text_px,
                        fade(rgb_to_hsla(pum_surf.foreground, 1.0)),
                    );
                    y += pum_surf.row_height_px;
                }
            });
        }
    }
}

fn pixels_to_grid_u16(pixels: f32, step: f32) -> u16 {
    if pixels <= 0.0 || step <= 0.0 {
        return 1;
    }
    let cells = (pixels / step).floor().clamp(1.0, f32::from(u16::MAX));
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to finite range [1.0, u16::MAX] above"
    )]
    let out = cells as u16;
    out
}

// The protocol-column budget cannot account for the configured sidebar face.
// Keep both ends of a terminal name visible before the fixed status column.
fn fit_terminal_label<'a>(
    system: &Arc<gpui::TextSystem>,
    text: &'a str,
    face: &gpui::Font,
    size: f32,
    width: f32,
) -> std::borrow::Cow<'a, str> {
    let mut wrapper = system.line_wrapper(face.clone(), px(size));
    let Some(cut) = wrapper.truncation_range(text, px(width), "…", gpui::TruncateFrom::Middle)
    else {
        return text.into();
    };
    format!("{}…{}", &text[..cut.start], &text[cut.end..]).into()
}

fn paint_sidebar(
    window: &mut Window,
    mut sample: Option<&mut ChromeSample>,
    cx: &mut App,
    scene: &PresentationScene,
    hovered_tab: Option<i64>,
    focus: Option<&SidebarTarget>,
    font: GridFont<'_>,
) {
    let type_scale = &scene.type_scale;
    let sb = &scene.sidebar;
    // Text and hit targets must use the same scale, including the presentation cap.
    let s = sb.font_scale;
    let font_size_px = DEFAULT_FONT_SIZE_PX * s;
    let role_px = |role| type_scale.size_px(font_size_px, role);
    let line_h = |px: f32| px * 4.0 / 3.0;
    let sb_rect = Rect::new(0.0, 0.0, sb.width_px, sb.viewport_height_px);
    window.paint_quad(fill(
        rect_to_bounds(sb_rect),
        rgb_to_hsla(sb.theme.fill_bg, 1.0),
    ));
    window.paint_quad(fill(
        Bounds {
            origin: point(px(sb.width_px - 1.0), px(0.0)),
            size: size(px(1.0), px(sb.viewport_height_px)),
        },
        rgb_to_hsla(sb.theme.border, 1.0),
    ));

    let mask = gpui::ContentMask {
        bounds: rect_to_bounds(sb_rect),
    };
    window.with_content_mask(Some(mask), |window| {
        if !sb.title.is_empty() {
            let _ = paint_text_line(
                window,
                cx,
                &sb.title,
                sb.padding_px(),
                sb.padding_px(),
                sb.title_band_height_px(),
                chrome_font(font, true),
                role_px(ChromeRole::Title),
                rgb_to_hsla(sb.theme.fill_fg, 1.0),
            );
        }

        let padding = sb.padding_px();
        let card_w = (sb.width_px - padding * 2.0).max(0.0);
        for card in &sb.tabs {
            let y = card.y - sb.scroll_offset_px;
            if y + card.height < 0.0 || y > sb.viewport_height_px {
                continue;
            }
            let pal = if card.active {
                sb.theme.active
            } else {
                sb.theme.inactive
            };
            if pal.background != sb.theme.fill_bg {
                window.paint_quad(
                    fill(
                        Bounds {
                            origin: point(px(padding - 4.0 * s), px(y - 4.0 * s)),
                            size: size(px(card_w + 8.0 * s), px(card.height + 8.0 * s)),
                        },
                        rgb_to_hsla(pal.background, 1.0),
                    )
                    .corner_radii(px(10.0 * s)),
                );
            }
            let mini_rect = Rect::new(padding, y, card_w, sb.tab_card_mini_height_px());
            window.paint_quad(
                fill(
                    rect_to_bounds(mini_rect),
                    rgb_to_hsla(
                        card.snapshot
                            .as_ref()
                            .map_or(scene.default_bg, |snap| Rgb(snap.bg_rgb)),
                        1.0,
                    ),
                )
                .corner_radii(px(6.0 * s)),
            );
            let label_px = role_px(ChromeRole::Label);
            if let Some(snap) = &card.snapshot {
                paint_tab_snapshot(window, snap, mini_rect);
            } else if let Some(status) = card.preview_status()
                && (focus == Some(&SidebarTarget::Tab(card.tab)) || hovered_tab == Some(card.tab))
            {
                let bg = scene.default_bg;
                let fg = if scene.default_fg.contrast_ratio(bg) >= 4.5 {
                    scene.default_fg
                } else if Rgb(0).contrast_ratio(bg) >= 4.5 {
                    Rgb(0)
                } else {
                    Rgb(0x00ff_ffff)
                };
                let _ = paint_text_line(
                    window,
                    cx,
                    status,
                    mini_rect.x + 8.0 * s,
                    mini_rect.y + (mini_rect.height - line_h(label_px)) / 2.0,
                    line_h(label_px),
                    chrome_font(font, false),
                    label_px,
                    rgb_to_hsla(fg, 1.0),
                );
            }
            let label_y = y + sb.tab_card_mini_height_px() + 4.0 * s;
            let idx_w = paint_text_line(
                window,
                cx,
                &card.index_label,
                padding,
                label_y,
                line_h(label_px),
                chrome_font(font, false),
                label_px,
                rgb_to_hsla(pal.remaining, 1.0),
            );
            paint_disambiguated_label(
                window,
                cx,
                &card.label,
                sample
                    .as_deref_mut()
                    .filter(|s| s.id == nina_core::inspection::ObjectId::Tab { tab: card.tab }),
                padding + idx_w + 8.0 * s,
                label_y,
                pal,
                card.active,
                font,
                type_scale,
                font_size_px,
                s,
                true,
            );
        }

        for (section, first_buf) in [
            (
                "buffers",
                sb.buffers.first().filter(|row| row.terminal.is_none()),
            ),
            (
                "terminals",
                sb.buffers.iter().find(|row| row.terminal.is_some()),
            ),
        ] {
            let Some(first_buf) = first_buf else { continue };
            let header_px = role_px(ChromeRole::Header);
            let header_y = first_buf.y - 20.0 * s - sb.scroll_offset_px;
            if header_y + line_h(header_px) >= 0.0 && header_y <= sb.viewport_height_px {
                let _ = paint_text_line(
                    window,
                    cx,
                    section,
                    padding + 2.0 * s,
                    header_y,
                    line_h(header_px),
                    chrome_font(font, false),
                    header_px,
                    rgb_to_hsla(sb.theme.fill_fg, 1.0),
                );
            }
        }

        for row in &sb.buffers {
            let y = row.y - sb.scroll_offset_px;
            if y + row.height < 0.0 || y > sb.viewport_height_px {
                continue;
            }
            let probe = sample
                .as_deref_mut()
                .filter(|s| s.id == nina_core::inspection::ObjectId::Buffer { buffer: row.buffer });
            let pal = if row.active {
                sb.theme.active
            } else {
                sb.theme.inactive
            };
            if pal.background != sb.theme.fill_bg {
                window.paint_quad(
                    fill(
                        Bounds {
                            origin: point(px(padding - 4.0 * s), px(y)),
                            size: size(px(card_w + 8.0 * s), px(row.height)),
                        },
                        rgb_to_hsla(pal.background, 1.0),
                    )
                    .corner_radii(px(6.0 * s)),
                );
            }
            let label_px = role_px(ChromeRole::Label);
            let idx_w = paint_text_line(
                window,
                cx,
                &row.index_label,
                padding,
                y + 2.0 * s,
                row.height - 4.0 * s,
                chrome_font(font, false),
                label_px,
                rgb_to_hsla(pal.remaining, 1.0),
            );
            // Use the existing gap after the number, so activity never reflows the label.
            if row
                .terminal
                .as_ref()
                .is_some_and(|terminal| terminal.unread)
            {
                let _ = paint_text_line(
                    window,
                    cx,
                    "◆",
                    padding + idx_w + s,
                    y,
                    row.height,
                    chrome_font(font, false),
                    8.0 * s,
                    rgb_to_hsla(pal.base, 1.0),
                );
            } else if row.modified == Some(true) {
                let dot = Rect::new(
                    padding + idx_w + 2.0 * s,
                    y + row.height / 2.0 - 2.0 * s,
                    4.0 * s,
                    4.0 * s,
                );
                window.paint_quad(
                    fill(rect_to_bounds(dot), rgb_to_hsla(pal.base, 1.0)).corner_radii(px(2.0 * s)),
                );
            }
            let x = padding + idx_w + 8.0 * s;
            if let Some(terminal) = &row.terminal {
                let status_x = sb.width_px - padding - 82.0 * s;
                let available = (status_x - x - 5.0 * s).max(0.0);
                let label_mask = gpui::ContentMask {
                    bounds: rect_to_bounds(Rect::new(x, y, available, row.height)),
                };
                let header_px = role_px(ChromeRole::Header);
                let half = row.height / 2.0;
                window.with_content_mask(Some(label_mask), |window| {
                    let height = if terminal.context.is_some() {
                        half
                    } else {
                        row.height
                    };
                    let face = chrome_font(font, row.active);
                    let size = label_px.min(height);
                    let title = fit_terminal_label(
                        cx.text_system(),
                        &row.label.basename,
                        &face,
                        size,
                        available,
                    );
                    let _ = paint_label_line(
                        window,
                        cx,
                        &title,
                        x,
                        y,
                        height,
                        face,
                        size,
                        rgb_to_hsla(pal.base, 1.0),
                        probe.map(|s| (s, row.active, pal.base, pal.background)),
                    );
                    if let Some(context) = &terminal.context {
                        let face = chrome_font(font, false);
                        let size = header_px.min(half);
                        let directory =
                            fit_terminal_label(cx.text_system(), context, &face, size, available);
                        let _ = paint_text_line(
                            window,
                            cx,
                            &directory,
                            x,
                            y + half,
                            half,
                            face,
                            size,
                            rgb_to_hsla(pal.distinguishing, 1.0),
                        );
                    }
                });
                let stacked = !terminal.status.is_empty() && !terminal.progress.is_empty();
                let status_height = if stacked { half } else { row.height };
                for (line, text) in [&terminal.status, &terminal.progress]
                    .into_iter()
                    .enumerate()
                {
                    let baseline = if stacked && line != 0 { y + half } else { y };
                    let _ = paint_text_line(
                        window,
                        cx,
                        text,
                        status_x,
                        baseline,
                        status_height,
                        chrome_font(font, false),
                        header_px.min(status_height),
                        rgb_to_hsla(pal.base, 1.0),
                    );
                }
            } else {
                paint_disambiguated_label(
                    window,
                    cx,
                    &row.label,
                    probe,
                    x,
                    y + 2.0 * s,
                    pal,
                    row.active,
                    font,
                    type_scale,
                    font_size_px,
                    s,
                    false,
                );
            }
        }
    });

    crate::feedback::bell_marker(window, scene);
    if let Some(thumb) = sb.scroll_thumb() {
        let alpha = if sb.theme.high_contrast { 1.0 } else { 0.15 };
        window.paint_quad(
            fill(rect_to_bounds(thumb), rgb_to_hsla(sb.theme.fill_fg, alpha)).corner_radii(px(1.5)),
        );
    }

    // Keyboard focus ring: drawn above the sidebar content so a keyboard-only user can
    // always see which tab/buffer Enter will activate. Hidden when the sidebar is not focused.
    if let Some(target) = focus
        && let Some(ring) = sb.focus_ring(target)
        && let Some((_, palette)) = sb.focused_item(target)
    {
        // The second caption line uses the full card height. Put the stroke in
        // the card's painted gutter, not across the distinguishing directory.
        let gutter = if matches!(target, SidebarTarget::Tab(_)) {
            4.0 * s
        } else {
            0.0
        };
        let (x0, y0) = (ring.x + 2.0, (ring.y - gutter).max(0.0));
        let (x1, y1) = (
            ring.x + ring.width - 2.0,
            (ring.y + ring.height + gutter).min(sb.viewport_height_px),
        );
        let stroke = 2.0;
        let color = rgb_to_hsla(palette.base, 1.0);
        for (origin, sz) in [
            (point(px(x0), px(y0)), size(px(x1 - x0), px(stroke))),
            (
                point(px(x0), px(y1 - stroke)),
                size(px(x1 - x0), px(stroke)),
            ),
            (point(px(x0), px(y0)), size(px(stroke), px(y1 - y0))),
            (
                point(px(x1 - stroke), px(y0)),
                size(px(stroke), px(y1 - y0)),
            ),
        ] {
            window.paint_quad(fill(Bounds { origin, size: sz }, color));
        }
    }
}

fn paint_tab_snapshot(window: &mut Window, snap: &TabSnapshot, rect: Rect) {
    let pad = 6.0;
    let inner_w = (rect.width - pad * 2.0).max(1.0);
    let inner_h = (rect.height - pad * 2.0).max(1.0);
    #[expect(
        clippy::cast_precision_loss,
        reason = "tab snapshot dimensions fit cleanly in exact f32 integer range"
    )]
    let cw = inner_w / (snap.total_cols.max(1) as f32);
    #[expect(
        clippy::cast_precision_loss,
        reason = "tab snapshot dimensions fit cleanly in exact f32 integer range"
    )]
    let ch = (inner_h / (snap.total_rows.max(1) as f32)).min(cw * 2.2);

    for win in &snap.windows {
        #[expect(
            clippy::cast_precision_loss,
            reason = "window grid positions fit cleanly in exact f32 integer range"
        )]
        let wx = rect.x + pad + (win.screen_col as f32) * cw;
        #[expect(
            clippy::cast_precision_loss,
            reason = "window grid positions fit cleanly in exact f32 integer range"
        )]
        let wy = rect.y + pad + (win.screen_row as f32) * ch;
        // A faint footprint keeps even empty splits distinguishable. Use only captured colors.
        if let Some(ink) = snap.fg_rgb {
            #[expect(
                clippy::cast_precision_loss,
                reason = "same grid dimensions as the snapshot scale"
            )]
            let footprint = Rect::new(
                wx,
                wy,
                (win.width as f32 * cw - 1.0).max(0.0),
                (win.height as f32 * ch - 1.0).max(0.0),
            );
            window.paint_quad(fill(rect_to_bounds(footprint), rgb_to_hsla(Rgb(ink), 0.04)));
        }
        for span in &win.spans {
            #[expect(
                clippy::cast_precision_loss,
                reason = "span coordinates fit cleanly in exact f32 integer range"
            )]
            let sx = wx + (span.col as f32) * cw;
            #[expect(
                clippy::cast_precision_loss,
                reason = "span coordinates fit cleanly in exact f32 integer range"
            )]
            let sy = wy + (span.row as f32) * ch + ch * 0.25;
            #[expect(
                clippy::cast_precision_loss,
                reason = "span length fits cleanly in exact f32 integer range"
            )]
            let sw = (span.len as f32) * cw;
            window.paint_quad(fill(
                Bounds {
                    origin: point(px(sx), px(sy)),
                    size: size(px(sw.max(1.0)), px((ch * 0.5).max(1.0))),
                },
                rgb_to_hsla(Rgb(span.fg_rgb), 0.55),
            ));
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "immediate-mode sidebar label painter passing resolved palette and coordinates"
)]
fn paint_disambiguated_label(
    window: &mut Window,
    cx: &mut App,
    label: &DisambiguatedLabel,
    sample: Option<&mut ChromeSample>,
    x: f32,
    y: f32,
    pal: RowPalette,
    bold: bool,
    font: GridFont<'_>,
    type_scale: &TypeScale,
    font_size_px: f32,
    font_scale: f32,
    dir_on_new_line: bool,
) {
    let label_px = type_scale.size_px(font_size_px, ChromeRole::Label);
    let label_line_h = label_px * 4.0 / 3.0;
    let base_w = paint_label_line(
        window,
        cx,
        &label.basename,
        x,
        y,
        label_line_h,
        chrome_font(font, bold),
        label_px,
        rgb_to_hsla(pal.base, 1.0),
        sample.map(|s| (s, bold, pal.base, pal.background)),
    );
    let mut dx = if dir_on_new_line {
        x
    } else {
        x + base_w + 6.0 * font_scale
    };
    let dy = if dir_on_new_line { y + label_line_h } else { y };
    let header_px = type_scale.size_px(font_size_px, ChromeRole::Header);
    let small_font = chrome_font(font, false);
    for seg in &label.segments {
        let color = if seg.distinguishing {
            pal.distinguishing
        } else {
            pal.remaining
        };
        let sw = paint_text_line(
            window,
            cx,
            &seg.text,
            dx,
            dy,
            header_px * 4.0 / 3.0,
            small_font.clone(),
            header_px,
            rgb_to_hsla(color, 1.0),
        );
        dx += sw;
    }
}

// Keep Ctrl-V for Nvim's block selection and literal input.
fn is_paste(event: &KeyDownEvent) -> bool {
    let ks = &event.keystroke;
    let m = ks.modifiers;
    if ks.key == "paste" {
        return m == gpui::Modifiers::default();
    }
    ks.key.eq_ignore_ascii_case("v")
        && !m.alt
        && !m.function
        && if cfg!(target_os = "macos") {
            m.platform && !m.control && !m.shift
        } else {
            m.control && m.shift && !m.platform
        }
}

fn translate_keystroke(event: &KeyDownEvent) -> Option<String> {
    let ks = &event.keystroke;
    let function;
    let special = match ks.key.as_str() {
        "enter" => Some("CR"),
        "escape" => Some("Esc"),
        "backspace" => Some("BS"),
        "tab" => Some("Tab"),
        "space" => Some("Space"),
        "up" => Some("Up"),
        "down" => Some("Down"),
        "left" => Some("Left"),
        "right" => Some("Right"),
        "pageup" => Some("PageUp"),
        "pagedown" => Some("PageDown"),
        "home" => Some("Home"),
        "end" => Some("End"),
        "delete" => Some("Del"),
        "insert" => Some("Insert"),
        key => {
            function = function_key(key);
            function.as_deref()
        }
    };

    if let Some(name) = special {
        let mods = format_modifiers(ks.modifiers);
        return if mods.is_empty() {
            Some(format!("<{name}>"))
        } else {
            Some(format!("<{mods}-{name}>"))
        };
    }

    if ks.modifiers.control || ks.modifiers.alt || ks.modifiers.platform {
        let mods = format_modifiers(ks.modifiers);
        return Some(format!("<{mods}-{}>", ks.key));
    }

    if let Some(ch) = &ks.key_char {
        return Some(ch.replace('<', "<lt>"));
    }

    if ks.key.chars().count() == 1 {
        return Some(ks.key.replace('<', "<lt>"));
    }

    // Only the length is logged: the key name could still be something the user typed.
    tracing::trace!(
        key_len = ks.key.len(),
        "key without Nvim notation; not forwarded"
    );
    None
}

/// Nvim v0.13 accepts F1 through F63, independent of the host keyboard layout.
fn function_key(key: &str) -> Option<String> {
    let digits = key.strip_prefix('f')?;
    let n = digits.parse::<u8>().ok()?;
    ((1..=63).contains(&n) && !digits.starts_with(['+', '0'])).then(|| format!("F{n}"))
}

/// Nvim button name for a GPUI mouse button, or `None` for buttons Nina does not forward.
fn mouse_button_name(button: MouseButton) -> Option<&'static str> {
    match button {
        MouseButton::Left => Some("left"),
        MouseButton::Right => Some("right"),
        MouseButton::Middle => Some("middle"),
        MouseButton::Navigate(_) => None,
    }
}

/// An in-progress editor press: the button and the last cell Nvim was told about.
struct PointerGesture {
    button: &'static str,
    last: HitTarget,
}

/// GPUI text-input bridge: the platform's input-method protocol (Wayland `text-input-v3`,
/// X11 XIM, macOS and Windows input methods) calls this, and every call becomes one of the
/// core's IME actions. Nvim owns the document, so there is no text or selection to expose.
struct NinaInputHandler {
    view: WeakEntity<NinaWorkspaceView>,
    transport_epoch: u64,
    external: Option<(i64, Bounds<Pixels>)>,
}

impl NinaInputHandler {
    fn accepts(&self, view: &NinaWorkspaceView) -> bool {
        let frame = view.session.presented_frame();
        self.transport_epoch == view.session.transport_epoch()
            && frame.editable
            && !view.recovery_visible
            && view.session.core().environment().focused
            && frame.sidebar_focus.focused.is_none()
            && frame.active_external_window() == self.external.map(|(win, _)| win)
    }

    fn apply(
        &self,
        cx: &mut App,
        f: impl FnOnce(&mut NinaWorkspaceView, &mut Context<'_, NinaWorkspaceView>),
    ) {
        let _ = self.view.update(cx, |view, cx| {
            if self.accepts(view) {
                f(view, cx);
            }
        });
    }
}

impl InputHandler for NinaInputHandler {
    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<UTF16Selection> {
        None
    }

    fn marked_text_range(&mut self, _window: &mut Window, cx: &mut App) -> Option<Range<usize>> {
        self.view
            .read_with(cx, |view, _| {
                self.accepts(view).then(|| view.marked_text_len()).flatten()
            })
            .ok()
            .flatten()
            .map(|len| 0..len)
    }

    fn text_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        _adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<String> {
        None
    }

    fn replace_text_in_range(
        &mut self,
        _range_utf16: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut App,
    ) {
        self.apply(cx, |view, cx| view.commit_ime_text(text, cx));
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range_utf16: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut App,
    ) {
        self.apply(cx, |view, cx| view.set_ime_preedit(new_text, cx));
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut App) {
        self.apply(cx, NinaWorkspaceView::cancel_ime_if_composing);
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        _window: &mut Window,
        cx: &mut App,
    ) -> Option<Bounds<Pixels>> {
        self.view
            .read_with(cx, |view, _| {
                if !self.accepts(view) {
                    return None;
                }
                self.external
                    .map(|(_, bounds)| bounds)
                    .or_else(|| view.ime_cursor_bounds())
            })
            .ok()
            .flatten()
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<usize> {
        None
    }
}

fn format_modifiers(m: gpui::Modifiers) -> String {
    let mut out = String::new();
    if m.control {
        out.push('C');
    }
    if m.alt {
        out.push('A');
    }
    if m.shift {
        out.push('S');
    }
    if m.platform {
        out.push('D');
    }
    out
}

/// Font resolution scale for logical pixels: GPUI applies the display scale itself.
const LOGICAL_SCALE_MILLI: u32 = 1000;

/// Which surface a wheel event belongs to, decided inside the scene borrow and applied after.
enum ScrollOutcome {
    /// New sidebar scroll offset in pixels.
    Sidebar(f32),
    /// Wheel actions to forward to the editor cell under the pointer.
    Editor {
        target: HitTarget,
        metrics: CellMetrics,
    },
}

/// Follow selection and picker geometry independently. Ignore scroll offsets so a
/// repaint or status change alone cannot pull the list away from a manual scroll.
#[derive(Default)]
struct SidebarReveal {
    tab: Option<(i64, f32, f32, f32)>,
    focus: Option<(SidebarTarget, f32, f32, f32)>,
}

impl SidebarReveal {
    // Never let a wheel gesture hide the handle that Enter would activate.
    // A card taller than the viewport may scroll within its own bounds.
    fn manual_scroll(&self, proposed: f32, max_scroll: f32) -> f32 {
        let offset = if let Some((_, top, height, viewport)) = self.focus {
            let bottom = top + height - viewport;
            proposed.clamp(top.min(bottom), top.max(bottom))
        } else {
            proposed
        };
        offset.clamp(0.0, max_scroll)
    }

    fn update(
        &mut self,
        frame: &PresentedFrame,
        sidebar: &nina_core::presentation::sidebar::SidebarLayout,
    ) -> Option<f32> {
        let tab = frame.tabline.current_tab;
        let height = sidebar.viewport_height_px;
        let selection = sidebar
            .tabs
            .iter()
            .find(|card| card.tab == tab)
            .map(|card| (tab, card.y, card.height, height));
        let previous = std::mem::replace(&mut self.tab, selection);
        if let Some(target) = frame.sidebar_focus.focused {
            let (index, (_, y, h)) = sidebar
                .items()
                .enumerate()
                .find(|(_, (item, _, _))| *item == target)?;
            let focus = (target, y, h, height);
            if self.focus.replace(focus) == Some(focus) {
                return None;
            }
            let scroll = sidebar.scroll_to_reveal(index);
            // Hiding cards can clamp the layout without changing the host's stored offset.
            let cards_changed = previous.is_some() != selection.is_some();
            return (cards_changed || (scroll - sidebar.scroll_offset_px).abs() > f32::EPSILON)
                .then_some(scroll);
        }
        self.focus = None;
        if previous == selection {
            return None;
        }
        Some(sidebar.scroll_to_reveal(sidebar.index_of(&SidebarTarget::Tab(tab))?))
    }
}

/// Largest sidebar scroll offset that still shows content; anything past it is blank space.
fn max_sidebar_scroll(content_height_px: f32, viewport_height_px: f32) -> f32 {
    (content_height_px - viewport_height_px).max(0.0)
}

/// Upper bound of wheel actions emitted per axis for one scroll event, so a stalled event loop
/// cannot turn into an unbounded burst of `nvim_input_mouse` calls.
const MAX_WHEEL_ACTIONS_PER_AXIS: usize = 16;

/// Folds continuous scroll deltas, measured in wheel clicks (positive = down or right), into
/// whole Nvim wheel actions while keeping the fractional remainder, so slow trackpad scrolling
/// still accumulates to a click instead of being rounded away event by event.
#[derive(Debug, Default)]
struct WheelAccumulator {
    owner: Option<(u64, Option<i64>)>,
    horizontal_rest: f32,
    vertical_rest: f32,
}

impl WheelAccumulator {
    /// Returns the wheel actions (`"up"`, `"down"`, `"left"`, `"right"`) for one delta,
    /// vertical first. Non-finite input is ignored and leaves the remainders untouched.
    fn push(&mut self, horizontal_clicks: f32, vertical_clicks: f32) -> Vec<&'static str> {
        if !horizontal_clicks.is_finite() || !vertical_clicks.is_finite() {
            return Vec::new();
        }
        self.vertical_rest += vertical_clicks;
        self.horizontal_rest += horizontal_clicks;
        let mut actions = Vec::new();
        for (rest, toward_start, toward_end) in [
            (&mut self.vertical_rest, "up", "down"),
            (&mut self.horizontal_rest, "left", "right"),
        ] {
            let whole = rest.trunc();
            *rest -= whole;
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "absolute value, bounded to at most MAX_WHEEL_ACTIONS_PER_AXIS"
            )]
            let count = (whole.abs() as usize).min(MAX_WHEEL_ACTIONS_PER_AXIS);
            let action = if whole < 0.0 {
                toward_start
            } else {
                toward_end
            };
            actions.extend(std::iter::repeat_n(action, count));
        }
        actions
    }
}

fn whole_motion_millis(last: &mut Instant, now: Instant) -> u64 {
    let elapsed =
        u64::try_from(now.saturating_duration_since(*last).as_millis()).unwrap_or(u64::MAX);
    *last += Duration::from_millis(elapsed);
    elapsed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cell_painter::make_font;
    use gpui::TestAppContext;

    #[test]
    fn motion_clock_preserves_elapsed_time_at_60_and_144_hz_after_a_render_gap() {
        use nina_core::{
            config::LaunchMode,
            protocol::RedrawEvent,
            state::{CoreInput, SessionCore},
        };
        use std::time::Duration;

        let mut initial = SessionCore::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
        );
        initial.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::GridResize {
                    grid: 2,
                    width: 80,
                    height: 23,
                },
                RedrawEvent::WinPos {
                    grid: 2,
                    win: 1000,
                    start_row: 0,
                    start_col: 0,
                    width: 80,
                    height: 23,
                },
                RedrawEvent::GridCursorGoto {
                    grid: 2,
                    row: 0,
                    col: 0,
                },
                RedrawEvent::Flush,
            ],
        });
        initial.step(CoreInput::FramePainted);
        initial.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::GridCursorGoto {
                    grid: 2,
                    row: 0,
                    col: 20,
                },
                RedrawEvent::Flush,
            ],
        });
        let caret_x = |core: &SessionCore| {
            PresentationScene::build(
                core.presented_frame(),
                &mut PresentationMemory::new(),
                SceneParams::baseline(1000.0, 700.0, CellMetrics::default()),
            )
            .cursor_rect
            .unwrap()
            .x
        };
        let origin = Instant::now();
        let compare = Duration::from_millis(72);
        let result = |rate: u64| {
            let mut last = origin;
            let mut core = initial.clone();
            let samples = (1..)
                .map(|i| Duration::from_nanos(i * 1_000_000_000 / rate))
                .take_while(|&t| t < compare)
                .filter(|&t| !(Duration::from_millis(18)..Duration::from_millis(52)).contains(&t))
                .chain([compare]);
            for sample in samples {
                core.step(CoreInput::FrameTick {
                    delta_ms: whole_motion_millis(&mut last, origin + sample),
                });
            }
            (core.virtual_time_ms(), caret_x(&core))
        };
        let at_sixty = result(60);
        assert_eq!(at_sixty.0, 72);
        assert_eq!(result(144), at_sixty);
        let start = caret_x(&initial);
        initial.step(CoreInput::FrameTick { delta_ms: 200 });
        assert!(start < at_sixty.1 && at_sixty.1 < caret_x(&initial));
    }

    #[cfg(all(target_os = "linux", debug_assertions))]
    #[test]
    fn disconnect_recovery_stays_in_view_while_long_reason_scrolls() {
        struct Banner;
        impl Render for Banner {
            fn render(
                &mut self,
                window: &mut Window,
                _: &mut Context<'_, Self>,
            ) -> impl IntoElement {
                div().size_full().child(session_panel(
                    "DISCONNECTED (read-only) · Ctrl+Shift+R: reconnect",
                    format!("{}: server state unknown: EOF", "x".repeat(4096)),
                    ALERT_RED,
                    window.viewport_size().height,
                    DEFAULT_FONT_FAMILY.into(),
                    px(DEFAULT_FONT_SIZE_PX),
                ))
            }
        }

        let mut cx = TestAppContext::build_with_text_system(
            gpui::TestDispatcher::new(0),
            None,
            Arc::new(
                gpui_renderer_wgpu::CosmicTextSystem::new_without_system_fonts(DEFAULT_FONT_FAMILY),
            ),
        );
        cx.update(|app| crate::cell_painter::install_fonts(app.text_system()));
        let (_, cx) = cx.add_window_view(|_, _| Banner);
        for width in [960.0, 360.0] {
            cx.simulate_resize(size(px(width), px(600.0)));
            cx.run_until_parked();
            let recovery = cx.debug_bounds("session-status").unwrap();
            let details = cx.debug_bounds("session-details").unwrap();
            let reason = cx.debug_bounds("session-reason").unwrap();
            assert!(recovery.origin.y >= px(0.0) && recovery.bottom() <= details.top());
            assert!(reason.right() <= px(width));
            assert!(
                reason.size.height > details.size.height,
                "detail must wrap before scrolling"
            );
            cx.simulate_event(ScrollEvent {
                position: details.center(),
                delta: ScrollDelta::Pixels(point(px(0.0), px(-180.0))),
                ..Default::default()
            });
            cx.run_until_parked();
            assert!(cx.debug_bounds("session-reason").unwrap().top() < reason.top());
            assert_eq!(cx.debug_bounds("session-status"), Some(recovery));
        }
    }

    #[cfg(all(target_os = "linux", debug_assertions))]
    #[test]
    fn window_shows_a_pending_attach_before_the_server_answers() {
        use nina::session::SpawnEnv;
        use nina_core::config::{CliConfigOverrides, resolve_launch_config_from_parts};

        // Accepts in the kernel backlog but never answers the API handshake.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap().to_string();
        let config = resolve_launch_config_from_parts(
            &CliConfigOverrides {
                server: Some(endpoint.clone()),
                ..Default::default()
            },
            &std::collections::BTreeMap::new(),
            None,
        )
        .unwrap();
        let mut cx = TestAppContext::build_with_text_system(
            gpui::TestDispatcher::new(0),
            None,
            Arc::new(
                gpui_renderer_wgpu::CosmicTextSystem::new_without_system_fonts(DEFAULT_FONT_FAMILY),
            ),
        );
        cx.update(|app| crate::cell_painter::install_fonts(app.text_system()));
        let session = LiveSession::start(config, SpawnEnv::default(), None);
        assert_eq!(session.lifecycle(), &SessionLifecycle::Starting);
        let (view, cx) = cx.add_window_view(|window, cx| test_view(session, window, cx));
        view.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("session-status").is_some(),
            "a pending attach must be visible, not a blank window"
        );
        view.update(cx, |view, _| {
            let frame = view.session.presented_frame_arc();
            // The shared panel can only be showing the pending attach.
            assert!(frame.disconnected.is_none());
            let (state, detail) = view.connecting_banner(&frame).unwrap();
            assert_eq!(state, "CONNECTING");
            assert!(detail.contains(&endpoint), "{detail}");
        });
        drop(listener);
    }
    #[test]
    fn cursor_paint_uses_cell_proportions_and_live_highlight() {
        use nina_core::{config::LaunchMode, protocol::HlAttr, state::SessionCore};

        let cell = Rect::new(12.0, 40.0, 20.0, 32.0);
        let mut style = CursorStyle {
            cursor_shape: CursorShape::Vertical,
            cell_percentage: 25,
            ..CursorStyle::default()
        };
        assert_eq!(
            cursor_rect(cell, style, 40.0),
            Rect::new(12.0, 40.0, 5.0, 32.0)
        );
        style.cell_percentage = 75;
        assert_eq!(
            cursor_rect(cell, style, 40.0),
            Rect::new(12.0, 40.0, 15.0, 32.0)
        );
        style.cursor_shape = CursorShape::Horizontal;
        assert_eq!(
            cursor_rect(cell, style, 40.0),
            Rect::new(12.0, 48.0, 40.0, 24.0)
        );

        let core = SessionCore::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
        );
        let mut frame = core.presented_frame().clone();
        Arc::make_mut(&mut frame.hl_attrs).extend([
            (
                1,
                HlAttr {
                    foreground: Some(0x00cc_0022),
                    background: Some(0x0000_22cc),
                    ..HlAttr::default()
                },
            ),
            (
                2,
                HlAttr {
                    foreground: Some(0x00ff_ff00),
                    background: Some(0x0000_6600),
                    blend: Some(50),
                    ..HlAttr::default()
                },
            ),
        ]);
        let defaults = (Rgb(0x00ff_ffff), Rgb(0));
        assert_eq!(
            cursor_colors(&frame, 1, defaults),
            (Rgb(0x0000_22cc), Rgb(0x00cc_0022), 1.0)
        );
        frame.cursor_style.attr_id = 2;
        assert_eq!(
            cursor_colors(&frame, 1, defaults),
            (Rgb(0x00ff_ff00), Rgb(0x0000_6600), 0.5)
        );
        frame.language_map = true;
        frame.cursor_style.attr_id_lm = Some(0);
        assert_eq!(
            cursor_colors(&frame, 1, defaults),
            (Rgb(0x0000_22cc), Rgb(0x00cc_0022), 1.0)
        );
        frame.cursor_style.attr_id_lm = None;
        assert_eq!(
            cursor_colors(&frame, 1, defaults),
            (Rgb(0x00ff_ff00), Rgb(0x0000_6600), 0.5)
        );
    }

    #[test]
    fn high_contrast_cursor_stands_out_on_both_normal_and_reversed_cells() {
        use nina_core::{config::LaunchMode, protocol::HlAttr, state::SessionCore};
        let core = SessionCore::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
        );
        let mut frame = core.presented_frame().clone();
        let (ink, canvas) = (Rgb(0xffff), Rgb(0x2050));
        let attr = HlAttr {
            foreground: Some(ink.0),
            background: Some(canvas.0),
            ..HlAttr::default()
        };
        Arc::make_mut(&mut frame.hl_attrs).extend([
            (1, attr.clone()),
            (
                2,
                HlAttr {
                    reverse: true,
                    ..attr
                },
            ),
        ]);
        let defaults = (Rgb(0xff_ffff), Rgb(0));
        frame.cursor_style.attr_id = 1;
        assert_eq!(cursor_colors(&frame, 1, defaults), (ink, canvas, 1.0));
        frame.high_contrast = true;
        for id in [1, 2] {
            frame.cursor_style.attr_id = id;
            assert_eq!(cursor_colors(&frame, 1, defaults), (canvas, ink, 1.0));
            assert_eq!(cursor_colors(&frame, 2, defaults), (ink, canvas, 1.0));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn terminal_label_keeps_the_identifying_suffix_before_the_status_column() {
        let platform =
            gpui_renderer_wgpu::CosmicTextSystem::new_without_system_fonts(DEFAULT_FONT_FAMILY);
        let system = Arc::new(gpui::TextSystem::new(Arc::new(platform)));
        crate::cell_painter::install_fonts(&system);
        let face = make_font(DEFAULT_FONT_FAMILY, false, false);
        let title = "workspace build";
        let narrow = fit_terminal_label(&system, title, &face, 13.8, 107.0);
        assert!(narrow.starts_with("work") && narrow.contains('…') && narrow.ends_with("ild"));
        assert_eq!(
            fit_terminal_label(&system, title, &face, 13.8, 160.0),
            title
        );
    }

    #[test]
    fn completion_emphasis_descends_from_word_to_kind_to_menu() {
        let [word, kind, menu] = COMPLETION_FIELD_EMPHASIS;
        assert!(
            word > kind && kind > menu && menu > 0.0,
            "{COMPLETION_FIELD_EMPHASIS:?}"
        );
    }

    #[test]
    fn completion_fields_keep_word_space_before_budgeting_metadata() {
        let row = Rect::new(12.0, 0.0, 100.0, 20.0);
        let [word, kind, menu] = completion_field_rects(row, 10.0, [40.0, 20.0, 20.0]);
        assert_eq!(word, Rect::new(12.0, 0.0, 50.0, 20.0));
        assert_eq!(kind, Rect::new(62.0, 0.0, 20.0, 20.0));
        assert_eq!(menu, Rect::new(92.0, 0.0, 20.0, 20.0));

        let [word, kind, menu] = completion_field_rects(row, 10.0, [65.0, 20.0, 20.0]);
        assert_eq!(word, Rect::new(12.0, 0.0, 80.0, 20.0));
        assert_eq!(kind, Rect::new(92.0, 0.0, 20.0, 20.0));
        assert!(menu.width <= 0.0);

        let [word, kind, menu] = completion_field_rects(row, 10.0, [120.0, 20.0, 20.0]);
        assert_eq!(word, row);
        assert!(kind.width <= 0.0 && menu.width <= 0.0);
    }

    #[test]
    fn clipped_completion_words_end_in_the_fillchars_marker_without_metadata() {
        let marker = |fillchars: Option<&str>| {
            let options = fillchars.map_or_else(std::collections::BTreeMap::new, |value| {
                std::collections::BTreeMap::from([(
                    "fillchars".to_string(),
                    OptionValue::String(value.into()),
                )])
            });
            trunc_marker(&options, false).to_string()
        };
        assert_eq!(marker(None), ">");
        assert_eq!(marker(Some("vert:|,fold:.,eol:\u{21b5}")), ">");
        assert_eq!(marker(Some("vert:|,trunc:\u{d7},eol:\u{21b5}")), "\u{d7}");
        assert_eq!(marker(Some("trunc:\u{2026}")), "\u{2026}");
        assert_eq!(marker(Some("trunc:")), ">");
        let options = std::collections::BTreeMap::from([(
            "fillchars".into(),
            OptionValue::String("trunc:?,truncrl:!".into()),
        )]);
        assert_eq!(trunc_marker(&options, true), "!");
        assert_eq!(trunc_marker(&std::collections::BTreeMap::new(), true), "<");
        assert_eq!(
            fitting_prefix("ae\u{301}x", 2.5, |s| if s.len() > 1 { 3.0 } else { 1.0 }),
            "a"
        );

        let row = Rect::new(12.0, 0.0, 100.0, 20.0);
        // Wider than 'pummaxwidth' allows: kind and menu go, the last cell holds the marker.
        let [word, kind, menu, trunc] = completion_row_rects(row, 10.0, 10.0, [120.0, 20.0, 20.0]);
        assert_eq!(word, Rect::new(12.0, 0.0, 90.0, 20.0));
        assert_eq!(trunc, Rect::new(102.0, 0.0, 10.0, 20.0));
        assert!(kind.width <= 0.0 && menu.width <= 0.0);
        let [word, _, _, trunc] = completion_row_rects(row, 10.0, 10.0, [100.5, 0.0, 0.0]);
        assert_eq!((word.width, trunc.x, trunc.width), (90.0, 102.0, 10.0));
        // A word that fits keeps its metadata and paints no marker.
        let [word, kind, menu, trunc] = completion_row_rects(row, 10.0, 10.0, [40.0, 20.0, 20.0]);
        assert_eq!(word, Rect::new(12.0, 0.0, 50.0, 20.0));
        assert_eq!(kind, Rect::new(62.0, 0.0, 20.0, 20.0));
        assert_eq!(menu, Rect::new(92.0, 0.0, 20.0, 20.0));
        assert!(trunc.width <= 0.0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn reported_wide_font_selects_the_first_available_candidate_and_clears_without_resize() {
        use nina::session::SpawnEnv;
        use nina_core::config::{CliConfigOverrides, resolve_launch_config_from_parts};

        let mut cx = TestAppContext::build_with_text_system(
            gpui::TestDispatcher::new(0),
            None,
            Arc::new(
                gpui_renderer_wgpu::CosmicTextSystem::new_without_system_fonts(DEFAULT_FONT_FAMILY),
            ),
        );
        cx.update(|app| crate::cell_painter::install_fonts(app.text_system()));
        let config = resolve_launch_config_from_parts(
            &CliConfigOverrides {
                nvim: Some("/".into()),
                ..Default::default()
            },
            &std::collections::BTreeMap::new(),
            None,
        )
        .unwrap();
        let session = LiveSession::start(config, SpawnEnv::default(), None);
        let mut frame = session.presented_frame().clone();
        let (view, cx) =
            cx.add_window_view(|window, cx| NinaWorkspaceView::new(session, None, window, cx));
        cx.update(|window, cx| {
            view.update(cx, |view, _| {
                let metrics = |view: &NinaWorkspaceView| {
                    let m = measure_cell_metrics(window, view.grid_font(), view.linespace_px);
                    (m.cell_width, m.line_height)
                };
                let before = metrics(view);
                assert!(view.grid_font().wide.is_none());
                for (option, height) in [
                    (
                        "Uninstalled Nina Test Family:h40,nugu_code:h30:i",
                        Some(30.0),
                    ),
                    ("", None),
                ] {
                    Arc::make_mut(&mut frame.options)
                        .insert("guifontwide".into(), OptionValue::String(option.into()));
                    view.apply_nvim_font(&frame, window);
                    assert_eq!(
                        view.grid_font().wide.and_then(|font| font.height_pt),
                        height
                    );
                    if let Some(font) = view.grid_font().wide {
                        assert_eq!(font.family, DEFAULT_FONT_FAMILY);
                        assert!(font.italic);
                    } else {
                        assert!(height.is_none());
                    }
                    assert_eq!(metrics(view), before);
                }
                assert!(view.grid_font().wide.is_none());

                Arc::make_mut(&mut frame.options).insert(
                    "guifont".into(),
                    OptionValue::String("Missing:h40,Nugu_Mono:h18:i".into()),
                );
                for padding in [0, 7, 0] {
                    Arc::make_mut(&mut frame.options)
                        .insert("linespace".into(), OptionValue::Int(padding));
                    view.apply_nvim_font(&frame, window);
                    assert_eq!(view.font_family.as_ref(), "Nugu Mono");
                    assert_eq!(view.font_size_px, 24.0);
                    assert!(view.grid_face.italic);
                    assert_eq!(view.linespace_px, if padding == 0 { 0.0 } else { 7.0 });
                }
                frame.inherited_guifont = true;
                view.apply_nvim_font(&frame, window);
                assert_eq!(view.font_family.as_ref(), DEFAULT_FONT_FAMILY);
                assert_eq!(metrics(view), before);
            });
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn spacing_only_rules_measure_terminal_and_completion_independently() {
        use nina::session::SpawnEnv;
        use nina_core::config::{CliConfigOverrides, resolve_launch_config_from_parts};

        let mut cx = TestAppContext::build_with_text_system(
            gpui::TestDispatcher::new(0),
            None,
            Arc::new(
                gpui_renderer_wgpu::CosmicTextSystem::new_without_system_fonts(DEFAULT_FONT_FAMILY),
            ),
        );
        cx.update(|app| crate::cell_painter::install_fonts(app.text_system()));
        let config = resolve_launch_config_from_parts(
            &CliConfigOverrides {
                nvim: Some("/".into()),
                typography: Some(
                    r#"[{"role":"terminal","linespace":8},
                        {"role":"completion","linespace":10},
                        {"role":"dialog","bold":false}]"#
                        .into(),
                ),
                ..Default::default()
            },
            &std::collections::BTreeMap::new(),
            None,
        )
        .unwrap();
        let session = LiveSession::start(config, SpawnEnv::default(), None);
        let (view, cx) =
            cx.add_window_view(|window, cx| NinaWorkspaceView::new(session, None, window, cx));
        cx.update(|window, cx| {
            view.update(cx, |view, _| {
                let shared = measure_cell_metrics(window, view.grid_font(), view.linespace_px);
                for (native_padding, editor_pitch) in [(0, 22.0), (5, 27.0), (0, 22.0)] {
                    // Retain the last role fonts so later iterations exercise the native
                    // spacing change, not the initial empty typography path.
                    let mut frame = view.session.presented_frame().clone();
                    Arc::make_mut(&mut frame.options)
                        .insert("linespace".into(), OptionValue::Int(native_padding));
                    view.apply_nvim_font(&frame, window);
                    let editor = measure_cell_metrics(window, view.grid_font(), view.linespace_px);
                    let fonts = &view.session.presented_frame().role_fonts;
                    let terminal = &fonts[&Role::Terminal];
                    assert_eq!(terminal.families, fonts[&Role::Editor].families);
                    assert_eq!(terminal.face, fonts[&Role::Editor].face);
                    assert_eq!(terminal.size_px, fonts[&Role::Editor].size_px);
                    assert_eq!(editor.cell_width, shared.cell_width);
                    assert_eq!(editor.line_height, editor_pitch);
                    assert_eq!(
                        terminal.grid_metrics,
                        Some(CellMetrics {
                            line_height: 30.0,
                            ..editor
                        })
                    );
                    assert_eq!(fonts[&Role::Dialog].grid_metrics, Some(editor));
                    let completion = &fonts[&Role::Completion];
                    // Default 15 px editor → 14.25 px completion → 21 px pitch + 10 px.
                    assert_eq!(completion.completion_metrics.unwrap().line_height, 31.0);
                    assert_eq!(completion.grid_metrics, None);
                }
            });
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn role_faces_measure_their_own_grids_and_only_shared_cells_clamp_larger_ink() {
        struct Painted {
            frame: Arc<PresentedFrame>,
            font: nina_core::typography::RoleFont,
            metrics: [CellMetrics; 2],
            sizes: Rc<RefCell<Vec<f32>>>,
        }
        impl Render for Painted {
            fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
                let frame = self.frame.clone();
                let font = self.font.clone();
                let metrics = self.metrics;
                let sizes = self.sizes.clone();
                canvas(
                    |_, _, _| {},
                    move |_, (), window, _| {
                        let mut cache = GlyphCache::new();
                        let ink = font.ink.clone();
                        for metrics in metrics {
                            cache.sample_row(&frame, frame.cursor.unwrap());
                            paint_grid(
                                window,
                                &mut cache,
                                &frame.grids[&1],
                                Rect::new(0.0, 0.0, 400.0, 100.0),
                                (0, 0),
                                None,
                                metrics,
                                GridFont {
                                    family: &font.families[0],
                                    ink: Some(&ink),
                                    size_px: font.size_px,
                                    face: font.face,
                                    fallbacks: None,
                                    wide: None,
                                },
                                Rgb(0xff_ffff),
                                Rgb(0),
                                GridPaint::Opacity(1.0),
                                &frame.hl_attrs,
                            );
                            let crate::cell_painter::FontEvidence::Shaped { faces, .. } =
                                &cache.take_row_sample()[0].font
                            else {
                                panic!("expected a shaped glyph");
                            };
                            sizes.borrow_mut().push(f32::from(faces[0].2));
                        }
                    },
                )
                .size_full()
            }
        }
        use nina::session::SpawnEnv;
        use nina_core::config::{CliConfigOverrides, LaunchMode, resolve_launch_config_from_parts};
        use nina_core::protocol::{GridLineCell, RedrawEvent};

        let mut cx = TestAppContext::build_with_text_system(
            gpui::TestDispatcher::new(0),
            None,
            Arc::new(
                gpui_renderer_wgpu::CosmicTextSystem::new_without_system_fonts(DEFAULT_FONT_FAMILY),
            ),
        );
        cx.update(|app| crate::cell_painter::install_fonts(app.text_system()));
        let config = resolve_launch_config_from_parts(
            &CliConfigOverrides {
                nvim: Some("/".into()),
                typography: Some(
                    r#"[{"role":"terminal","families":["Nugu Mono"],"scale":80},
                        {"role":"dialog","families":["Nugu Serif"],"scale":150}]"#
                        .into(),
                ),
                ..Default::default()
            },
            &std::collections::BTreeMap::new(),
            None,
        )
        .unwrap();
        let session = LiveSession::start(config, SpawnEnv::default(), None);
        let frame = session.presented_frame().clone();
        let (view, cx) =
            cx.add_window_view(|window, cx| NinaWorkspaceView::new(session, None, window, cx));
        let dialog = cx.update(|window, cx| {
            view.update(cx, |view, _| {
                view.apply_nvim_font(&frame, window);
                let editor = measure_cell_metrics(window, view.grid_font(), view.linespace_px);
                let fonts = &view.session.presented_frame().role_fonts;
                let terminal = fonts[&Role::Terminal].grid_metrics.unwrap();
                let dialog = fonts[&Role::Dialog].grid_metrics.unwrap();
                // A smaller terminal face is denser, not just smaller ink in the same cells
                // (NINA-SPEC-QBPHA3YR L4, L16); a larger reading face gets taller rows (L18).
                assert!(
                    (terminal.cell_width / editor.cell_width - 0.8).abs() < 0.03,
                    "{terminal:?} vs {editor:?}"
                );
                assert!(
                    (terminal.line_height / editor.line_height - 0.8).abs() < 0.08,
                    "{terminal:?} vs {editor:?}"
                );
                assert!(dialog.line_height > editor.line_height * 1.4);
                assert!(dialog.cell_width > editor.cell_width * 1.3);
                assert_eq!(fonts[&Role::Editor].grid_metrics, None);
                (
                    dialog,
                    editor,
                    view.session.presented_frame().role_fonts[&Role::Dialog].clone(),
                )
            })
        });

        // Within the shared default grid a larger style respects the existing rows (L38):
        // its ink is fitted into the editor's line. On its own grid it is not (L37).
        let mut core = nina_core::state::SessionCore::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            40,
            4,
        );
        core.step(nina_core::state::CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::GridResize {
                    grid: 1,
                    width: 40,
                    height: 4,
                },
                RedrawEvent::GridLine {
                    grid: 1,
                    row: 0,
                    col_start: 0,
                    cells: vec![GridLineCell {
                        text: "M".into(),
                        hl_id: Some(0),
                        repeat: 1,
                    }],
                    wrap: false,
                },
                RedrawEvent::GridCursorGoto {
                    grid: 1,
                    row: 0,
                    col: 0,
                },
                RedrawEvent::Flush,
            ],
        });
        let frame = core.presented_frame_arc();
        let (dialog_metrics, editor, dialog_font) = dialog;
        let size = dialog_font.size_px;
        let sizes = Rc::new(RefCell::new(Vec::new()));
        let (_, cx) = cx.add_window_view(|_, _| Painted {
            frame,
            font: dialog_font,
            metrics: [editor, dialog_metrics],
            sizes: sizes.clone(),
        });
        cx.run_until_parked();
        let sizes = sizes.borrow();
        assert_eq!(sizes.len(), 2);
        assert!(
            sizes[0] < size - 0.5,
            "shared rows clamp larger ink: {} vs {size}",
            sizes[0]
        );
        assert_eq!(sizes[1], size);
    }

    #[test]
    fn wheel_accumulator_keeps_fractions_and_respects_direction() {
        let mut wheel = WheelAccumulator::default();
        // Two half clicks down add up to one wheel-down action, not two rounded-away events.
        assert_eq!(wheel.push(0.0, 0.5), Vec::<&str>::new());
        assert_eq!(wheel.push(0.0, 0.5), vec!["down"]);
        assert_eq!(wheel.push(0.0, -3.0), vec!["up", "up", "up"]);
        // Horizontal input maps to left/right independently of the vertical remainder.
        assert_eq!(wheel.push(-2.0, 0.25), vec!["left", "left"]);
        assert_eq!(wheel.push(f32::NAN, 1.0), Vec::<&str>::new());
        assert_eq!(wheel.push(0.0, 0.75), vec!["down"]);
    }

    #[test]
    fn wheel_accumulator_caps_one_event() {
        let mut wheel = WheelAccumulator::default();
        assert_eq!(wheel.push(0.0, 1000.0).len(), MAX_WHEEL_ACTIONS_PER_AXIS);
        assert_eq!(
            wheel.push(0.0, 0.0),
            Vec::<&str>::new(),
            "the excess of a capped event must not leak into later events"
        );
    }

    #[test]
    fn current_tab_reveal_respects_manual_scroll_and_sidebar_focus() {
        use nina_core::config::LaunchMode;
        use nina_core::presentation::sidebar::SidebarLayout;
        use nina_core::protocol::TabEntry;
        use nina_core::state::SessionCore;

        let core = SessionCore::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
        );
        let mut frame = core.presented_frame().clone();
        let tabline = Arc::make_mut(&mut frame.tabline);
        tabline.tabs = (1..=14)
            .map(|tab| TabEntry {
                tab,
                name: format!("tab{tab}"),
            })
            .collect();
        tabline.current_tab = 14;
        let mut last = SidebarReveal::default();
        let initial = SidebarLayout::build(&frame, 800.0, 0.0, DEFAULT_FONT_SIZE_PX);
        let prior = last.update(&frame, &initial).unwrap();
        let layout = SidebarLayout::build(&frame, 500.0, prior, DEFAULT_FONT_SIZE_PX);
        let scroll = last.update(&frame, &layout).unwrap();
        let card = &layout.tabs[13];
        assert!(card.y >= scroll && card.y + card.height <= scroll + 500.0);
        assert!(scroll > 500.0);

        // A later repaint must not reverse the user's scroll back to the top.
        assert_eq!(last.update(&frame, &layout), None);
        Arc::make_mut(&mut frame.tabline).current_tab = 13;
        let layout = SidebarLayout::build(&frame, 500.0, 0.0, DEFAULT_FONT_SIZE_PX);
        let scroll = last.update(&frame, &layout).unwrap();
        let card = &layout.tabs[12];
        assert!(card.y >= scroll && card.y + card.height <= scroll + 500.0);

        frame.sidebar_focus.focused = Some(SidebarTarget::Tab(1));
        Arc::make_mut(&mut frame.tabline).current_tab = 12;
        assert_eq!(last.update(&frame, &layout), None);
        frame.sidebar_focus.focused = None;
        assert_eq!(last.update(&frame, &layout), None);
        Arc::make_mut(&mut frame.tabline).current_tab = 999;
        assert_eq!(last.update(&frame, &layout), None);
        Arc::make_mut(&mut frame.tabline).current_tab = 11;
        assert!(last.update(&frame, &layout).is_some());

        Arc::make_mut(&mut frame.tabline)
            .buffers
            .push(nina_core::protocol::BufferEntry {
                buffer: 7,
                name: "visible".into(),
            });
        frame.sidebar_focus.focused = Some(SidebarTarget::Buffer(7));
        Arc::make_mut(&mut frame.options).insert("showtabline".into(), OptionValue::Int(0));
        let hidden = SidebarLayout::build(&frame, 500.0, scroll, DEFAULT_FONT_SIZE_PX);
        assert_eq!(last.update(&frame, &hidden), Some(0.0));
        Arc::make_mut(&mut frame.options).remove("showtabline");
        let shown = SidebarLayout::build(&frame, 500.0, 0.0, DEFAULT_FONT_SIZE_PX);
        let scroll = last.update(&frame, &shown).unwrap();
        let row = &shown.buffers[0];
        assert!(row.y >= scroll && row.y + row.height <= scroll + 500.0);

        // The current tab stays put, but a reorder moves the focused buffer offscreen.
        let buffers = &mut Arc::make_mut(&mut frame.tabline).buffers;
        buffers.extend((8..68).map(|buffer| nina_core::protocol::BufferEntry {
            buffer,
            name: format!("item{buffer}"),
        }));
        buffers.rotate_left(1);
        let moved = SidebarLayout::build(&frame, 500.0, scroll, DEFAULT_FONT_SIZE_PX);
        let row = moved.buffers.last().unwrap();
        assert_eq!(row.buffer, 7);
        assert!(row.y > scroll + 500.0);
        let revealed = last.update(&frame, &moved).expect("follow focused handle");
        assert!(row.y >= revealed && row.y + row.height <= revealed + 500.0);
        assert_eq!(last.update(&frame, &moved), None);
        let max = max_sidebar_scroll(moved.content_height_px, moved.viewport_height_px);
        assert_eq!(last.manual_scroll(0.0, max), revealed);
        assert_eq!(last.manual_scroll(max, max), max);
        frame.sidebar_focus.focused = None;
        last.update(&frame, &moved);
        assert_eq!(last.manual_scroll(0.0, max), 0.0);
    }

    #[test]
    fn sidebar_reveal_clamps_to_content_not_viewport() {
        // Three viewports of content: revealing the last item needs two viewports of offset,
        // which a clamp against the viewport height would cut off.
        assert_eq!(max_sidebar_scroll(300.0, 100.0), 200.0);
        assert_eq!(max_sidebar_scroll(50.0, 100.0), 0.0);
        assert_eq!(max_sidebar_scroll(f32::NAN, 100.0), 0.0);
    }

    #[test]
    fn function_keys_map_to_nvim_notation_and_nothing_else_does() {
        assert_eq!(function_key("f1").as_deref(), Some("F1"));
        assert_eq!(function_key("f12").as_deref(), Some("F12"));
        assert_eq!(function_key("f63").as_deref(), Some("F63"));
        assert_eq!(function_key("f64"), None);
        assert_eq!(function_key("f0"), None);
        assert_eq!(function_key("f"), None);
        assert_eq!(function_key("tab"), None);
    }

    #[gpui::test]
    fn editor_mappings_distinguish_extended_keys_and_platform_chords(cx: &mut TestAppContext) {
        use std::time::Duration;
        let (_dir, mut session) = ui2_session(None);
        assert_eq!(
            session.wait_for_eligibility(Duration::from_secs(10)),
            SessionLifecycle::Active
        );
        session.send_user_action(UserAction::KeyInput {
            keys: concat!(
                ":inoremap <lt>F13> X<CR>:inoremap <lt>F63> Y<CR>",
                ":inoremap <lt>D-j> Z<CR>:inoremap <lt>D-Left> L<CR>ia"
            )
            .into(),
        });
        assert!(session.wait_until(Duration::from_secs(5), |session| {
            row_texts(session.presented_frame(), 0)
                .iter()
                .any(|row| row.trim() == "a")
        }));
        let (view, cx) = cx.add_window_view(|window, cx| test_view(session, window, cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("f13 f63 cmd-j cmd-left b escape");
        view.update(cx, |view, _| {
            assert!(view.session.wait_until(Duration::from_secs(5), |session| {
                let frame = session.presented_frame();
                frame.mode == "normal"
                    && row_texts(frame, 0).iter().any(|row| row.trim() == "aXYZLb")
            }));
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn desktop_reduced_motion_reaches_the_session_and_survives_render(cx: &mut TestAppContext) {
        use nina_core::presentation::scene::MotionMode;
        use std::time::Duration;

        let (_dir, session) = ui2_session(None);
        let (view, cx) = cx.add_window_view(|window, cx| test_view(session, window, cx));
        cx.run_until_parked();
        for reduce_motion in [true, false] {
            let desktop = appearance::portal::Desktop {
                background: None,
                reduce_motion,
            };
            view.update(cx, |view, cx| appearance::apply(view, desktop, cx));
            cx.run_until_parked();
            view.update(cx, |view, _| {
                assert!(view.session.wait_until(Duration::from_secs(5), |session| {
                    session.core().environment().reduce_motion == reduce_motion
                }));
            });
            // A resize forces a real render, which forwards cx.reduce_motion() again.
            cx.simulate_resize(size(px(1000.0), px(640.0)));
            cx.run_until_parked();
            view.update(cx, |view, _| {
                let frame = view.session.presented_frame();
                assert_eq!(frame.feedback.reduce_motion, reduce_motion);
                assert_eq!(
                    frame.feedback.decorative(MotionMode::Auto),
                    !reduce_motion,
                    "render must keep the observed preference"
                );
            });
        }
    }

    #[gpui::test]
    fn key_burst_preserves_order_without_per_key_invalidations(cx: &mut TestAppContext) {
        use std::{cell::Cell, time::Duration};

        let (_dir, mut session) = ui2_session(None);
        assert_eq!(
            session.wait_for_eligibility(Duration::from_secs(10)),
            SessionLifecycle::Active
        );
        session.send_user_action(UserAction::KeyInput { keys: "i".into() });
        assert!(session.wait_until(Duration::from_secs(5), |session| {
            session.presented_frame().mode == "insert"
        }));
        let (view, cx) = cx.add_window_view(|window, cx| test_view(session, window, cx));
        cx.run_until_parked();
        let invalidations = Rc::new(Cell::new(0));
        let count = Rc::clone(&invalidations);
        let _observer = view.update(cx, |_, cx| {
            cx.observe_self(move |_, _| count.set(count.get() + 1))
        });

        let expected = "abcde".repeat(100);
        for key in expected
            .chars()
            .map(|ch| ch.to_string())
            .chain(["escape".into()])
        {
            cx.update(|window, cx| {
                let keystroke =
                    gpui::Keystroke::parse_with_os(&key, cx.platform_info().os).unwrap();
                window.dispatch_keystroke(keystroke, cx);
            });
        }
        assert_eq!(
            invalidations.get(),
            0,
            "native dispatch must not request a draw per key"
        );

        view.update(cx, |view, _| {
            assert!(view.session.wait_until(Duration::from_secs(5), |session| {
                session.presented_frame().mode == "normal"
            }));
            let line = view
                .session
                .rpc_call_sync("nvim_get_current_line", vec![], Duration::from_secs(5))
                .unwrap();
            assert_eq!(line, nina::msgpack::Value::Str(expected));
        });
    }

    #[gpui::test]
    fn a_key_paint_waits_for_its_flush_then_settles_within_bounds(cx: &mut TestAppContext) {
        use std::{cell::Cell, time::Duration};
        // Pacing reads the executor's clock; advance_clock drives it.
        let clock = cx.executor();

        let (_dir, mut session) = ui2_session(None);
        assert_eq!(
            session.wait_for_eligibility(Duration::from_secs(10)),
            SessionLifecycle::Active
        );
        let (view, cx) = cx.add_window_view(|window, cx| test_view(session, window, cx));
        cx.run_until_parked();
        let invalidations = Rc::new(Cell::new(0));
        let count = Rc::clone(&invalidations);
        let _observer = view.update(cx, |_, cx| {
            cx.observe_self(move |_, _| count.set(count.get() + 1))
        });
        // `flushed`: whether Nvim has flushed since the key was forwarded.
        let publish = |cx: &mut gpui::VisualTestContext, key: bool, flushed: bool| {
            view.update(cx, |view, cx| {
                let settled = |s: &LiveSession| !s.core().awaiting_metadata();
                assert!(view.session.wait_until(Duration::from_secs(5), settled));
                let flush = view.session.presented_frame().flush_index;
                // Independent of frame-loop pacing: start from a parked loop.
                view.paced_at = None;
                view.last_key = key.then(|| clock.now());
                view.key_flush = Some(if flushed {
                    flush.wrapping_sub(1)
                } else {
                    flush
                });
                view.request_paint(cx);
            });
            cx.run_until_parked();
        };
        let mut painted = 0;
        let mut expect = |cx: &mut gpui::VisualTestContext, paint: bool, step: &str| {
            painted += usize::from(paint);
            cx.run_until_parked();
            assert_eq!(invalidations.get(), painted, "{step}");
        };

        publish(cx, false, true);
        expect(cx, true, "without a recent key, paint at once");

        assert_eq!(KEY_FLUSH_WAIT, Duration::from_millis(3));
        publish(cx, true, false);
        expect(cx, false, "hold changes that precede the key's flush");
        // Just short of KEY_FLUSH_WAIT, then past it.
        cx.executor().advance_clock(Duration::from_micros(2_900));
        expect(cx, false, "still waiting for the key's flush");
        cx.executor().advance_clock(Duration::from_micros(200));
        expect(cx, true, "a key without a flush paints after the bound");

        publish(cx, true, true);
        expect(cx, true, "the key's flush paints at once");
        cx.executor().advance_clock(KEY_FLUSH_WAIT);
        expect(cx, false, "a released hold leaves no further paint");

        // Once the key's flush is drawn, its follow-ups wait for the next key,
        // or one refresh.
        let period = Duration::from_millis(16);
        let follow_up = |cx: &mut gpui::VisualTestContext| {
            view.update(cx, |view, cx| {
                view.refresh = Some(period);
                view.request_paint(cx);
            });
            cx.run_until_parked();
        };
        view.update(cx, |view, _| view.key_drawn_at = Some(clock.now()));
        follow_up(cx);
        expect(cx, false, "a follow-up leaves the pending callback no work");
        follow_up(cx);
        expect(cx, false, "later follow-ups join it");
        cx.executor().advance_clock(Duration::from_millis(15));
        expect(cx, false, "still within one refresh");
        cx.executor().advance_clock(Duration::from_millis(2));
        expect(
            cx,
            true,
            "without a key, follow-ups land within one refresh",
        );

        view.update(cx, |view, _| view.key_drawn_at = Some(clock.now()));
        follow_up(cx);
        expect(cx, false, "deferred again after the next key's draw");
        view.update(cx, |view, _| view.key_drawn_at = None);
        publish(cx, true, true);
        expect(cx, true, "the next key's flush paints at once, with them");
        cx.executor().advance_clock(period * 2);
        expect(cx, false, "the superseded deferral paints nothing");
    }

    #[gpui::test]
    fn a_drawn_keys_follow_ups_wait_for_the_next_keys_flush(cx: &mut TestAppContext) {
        use std::{cell::Cell, time::Duration};
        // Pacing reads the executor's clock; advance_clock drives it.
        let clock = cx.executor();

        let (_dir, mut session) = ui2_session(None);
        assert_eq!(
            session.wait_for_eligibility(Duration::from_secs(10)),
            SessionLifecycle::Active
        );
        let (view, cx) = cx.add_window_view(|window, cx| test_view(session, window, cx));
        cx.run_until_parked();
        let invalidations = Rc::new(Cell::new(0));
        let count = Rc::clone(&invalidations);
        let _observer = view.update(cx, |_, cx| {
            cx.observe_self(move |_, _| count.set(count.get() + 1))
        });
        let draw = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| window.draw(cx).clear(cx));
        };
        let period = Duration::from_millis(16);

        // A real key clears the previous key's mark; drawing its flush sets it.
        view.update(cx, |view, _| view.key_drawn_at = Some(clock.now()));
        cx.update(|window, cx| {
            let key = gpui::Keystroke::parse_with_os("i", cx.platform_info().os).unwrap();
            window.dispatch_keystroke(key, cx);
        });
        view.update(cx, |view, _| {
            assert_eq!(view.key_drawn_at, None, "a key clears the last mark");
            let key_flush = view.key_flush.unwrap();
            assert!(view.session.wait_until(Duration::from_secs(5), |session| {
                session.presented_frame().flush_index != key_flush
            }));
        });
        draw(cx);
        let drawn = view.update(cx, |view, _| view.key_drawn_at);
        assert!(drawn.is_some(), "drawing the key's flush marks it");

        // An unrelated draw long after a key marks nothing.
        view.update(cx, |view, _| {
            view.key_drawn_at = None;
            view.last_key = clock.now().checked_sub(Duration::from_secs(1));
            view.key_flush = Some(view.session.presented_frame().flush_index.wrapping_sub(1));
        });
        draw(cx);
        assert_eq!(view.update(cx, |view, _| view.key_drawn_at), None);

        // A follow-up waits; the next key takes it over before the deferral
        // ends, so it draws with that key's flush or after KEY_FLUSH_WAIT,
        // never just before the flush.
        cx.run_until_parked();
        let before = invalidations.get();
        view.update(cx, |view, cx| {
            view.paced_at = None;
            view.refresh = Some(period);
            view.key_drawn_at = Some(clock.now());
            view.request_paint(cx);
        });
        cx.run_until_parked();
        assert_eq!(invalidations.get(), before, "a follow-up is deferred");
        cx.executor().advance_clock(Duration::from_millis(15));
        view.update(cx, NinaWorkspaceView::note_key);
        cx.executor().advance_clock(Duration::from_millis(2));
        cx.run_until_parked();
        assert_eq!(
            invalidations.get(),
            before,
            "the deferral no longer draws ahead of the next key's flush"
        );
        cx.executor().advance_clock(KEY_FLUSH_WAIT);
        cx.run_until_parked();
        assert_eq!(
            invalidations.get(),
            before + 1,
            "without that flush, the follow-ups draw after KEY_FLUSH_WAIT"
        );
    }

    #[gpui::test]
    fn after_a_callback_paced_draw_one_publication_waits_for_the_loop_to_park(
        cx: &mut TestAppContext,
    ) {
        use std::{cell::Cell, time::Duration};
        // Pacing reads the executor's clock; advance_clock drives it.
        let clock = cx.executor();

        let (_dir, mut session) = ui2_session(None);
        assert_eq!(
            session.wait_for_eligibility(Duration::from_secs(10)),
            SessionLifecycle::Active
        );
        let (view, cx) = cx.add_window_view(|window, cx| test_view(session, window, cx));
        cx.run_until_parked();
        let invalidations = Rc::new(Cell::new(0));
        let count = Rc::clone(&invalidations);
        let _observer = view.update(cx, |_, cx| {
            cx.observe_self(move |_, _| count.set(count.get() + 1))
        });
        let period = Duration::from_millis(16);
        // `paced`: when the last draw started long after its invalidation.
        let publish = |cx: &mut gpui::VisualTestContext, paced: Option<Option<Instant>>| {
            view.update(cx, |view, cx| {
                view.last_key = None;
                if let Some(paced) = paced {
                    view.paced_at = paced;
                }
                view.refresh = Some(period);
                view.request_paint(cx);
            });
            cx.run_until_parked();
        };
        let mut painted = 0;
        let mut expect = |cx: &mut gpui::VisualTestContext, paint: bool, step: &str| {
            painted += usize::from(paint);
            cx.run_until_parked();
            assert_eq!(invalidations.get(), painted, "{step}");
        };

        let recent = || Some(Some(clock.now()));
        publish(cx, Some(None));
        expect(cx, true, "after an unpaced draw, paint at once");

        let stale = clock.now().checked_sub(period * 2);
        assert!(stale.is_some());
        publish(cx, Some(stale));
        expect(
            cx,
            true,
            "a paced draw older than a refresh has had its callback",
        );

        publish(cx, recent());
        expect(
            cx,
            false,
            "after a paced draw, leave the pending callback no work",
        );
        publish(cx, None);
        expect(cx, false, "later publications join the deferred paint");
        cx.executor().advance_clock(Duration::from_millis(15));
        expect(cx, false, "still within one refresh");
        cx.executor().advance_clock(Duration::from_millis(2));
        expect(cx, true, "the deferred paint lands within one refresh");
        assert!(view.update(cx, |view, _| view.recovered_at.is_some()));
        // The recovery held: no paced draw followed within its window.
        view.update(cx, |view, _| {
            view.recovered_at = clock.now().checked_sub(period * (RECOVERY_WINDOW + 1));
        });
        publish(cx, None);
        expect(cx, true, "the loop is parked again: paint at once");
        assert!(view.update(cx, |view, _| view.recovered_at.is_none()));

        publish(cx, recent());
        expect(cx, false, "deferred again");
        publish(cx, Some(None));
        expect(cx, true, "an unpaced draw supersedes the deferral");
        cx.executor().advance_clock(period * 2);
        expect(cx, false, "the superseded deferral paints nothing more");

        // Motion ticks pause during a deferral and resume after it.
        view.update(cx, |view, _| {
            view.recovered_at = clock.now().checked_sub(period * (RECOVERY_WINDOW + 1));
        });
        publish(cx, recent());
        expect(cx, false, "deferred once more");
        view.update(cx, NinaWorkspaceView::motion_tick);
        expect(cx, false, "a motion tick does not draw during a deferral");
        cx.executor()
            .advance_clock(period + Duration::from_millis(1));
        expect(cx, true, "the deferred paint draws once");
        view.update(cx, NinaWorkspaceView::motion_tick);
        expect(cx, true, "after recovery a motion tick draws again");

        // A paced draw right after a recovery: Nina itself misses the
        // deadline. Stay on the callback and retry after a doubling backoff.
        let backoff = |cx: &mut gpui::VisualTestContext| {
            view.update(cx, |view, _| view.recovery_off.map(|(_, n)| n))
        };
        view.update(cx, |view, _| view.recovered_at = Some(clock.now()));
        publish(cx, recent());
        expect(cx, true, "a failed recovery draws at the callback");
        assert_eq!(backoff(cx), Some(0));
        publish(cx, recent());
        expect(cx, true, "no recovery during the backoff");
        view.update(cx, |view, _| {
            view.recovery_off = clock
                .now()
                .checked_sub(Duration::from_millis(1))
                .map(|over| (over, 0));
        });
        publish(cx, recent());
        expect(cx, false, "after the backoff, recover again");
        cx.executor()
            .advance_clock(period + Duration::from_millis(1));
        expect(cx, true, "the recovery's paint");
        publish(cx, recent());
        expect(cx, true, "failed again");
        assert_eq!(backoff(cx), Some(1), "the backoff doubles");
        view.update(cx, |view, _| {
            view.recovered_at = clock.now().checked_sub(period * (RECOVERY_WINDOW + 1));
        });
        publish(cx, Some(None));
        expect(cx, true, "an unpaced draw");
        assert_eq!(backoff(cx), None, "a recovery that held resets the backoff");

        // Under one input per refresh the next key takes a recovery over
        // before its timer fires; that ends the recovery too. If the key's
        // own paint is paced again, the recovery failed.
        publish(cx, recent());
        expect(cx, false, "a recovery");
        view.update(cx, NinaWorkspaceView::note_key);
        assert!(view.update(cx, |view, _| view.recovered_at.is_some()));
        view.update(cx, |view, _| view.paced_at = Some(clock.now()));
        cx.executor().advance_clock(KEY_FLUSH_WAIT);
        expect(cx, true, "the key's paint draws at the callback");
        assert_eq!(backoff(cx), Some(0), "the taken-over recovery failed");
    }

    fn test_view(
        session: LiveSession,
        window: &mut Window,
        cx: &mut Context<'_, NinaWorkspaceView>,
    ) -> NinaWorkspaceView {
        let mut view = NinaWorkspaceView::new(session, None, window, cx);
        // Detach before the first paint. Even an optional metadata reply can
        // otherwise wake GPUI's deterministic scheduler from the RPC thread.
        view.session.set_waker(Arc::new(|| {}));
        view
    }

    /// Starts a clean Nvim with ui2 and isolated config, state and swap files.
    fn ui2_session(
        recorder: Option<nina_core::replay::Recorder>,
    ) -> (tempfile::TempDir, LiveSession) {
        ui2_session_with_config(recorder, nina_core::config::CliConfigOverrides::default())
    }

    fn ui2_session_with_config(
        recorder: Option<nina_core::replay::Recorder>,
        mut overrides: nina_core::config::CliConfigOverrides,
    ) -> (tempfile::TempDir, LiveSession) {
        use nina_core::config::resolve_launch_config_from_parts;
        use std::collections::BTreeMap;

        let _ = nina::test_logging::init_test_logging();
        let dir = tempfile::tempdir().unwrap();
        let init = dir.path().join("init-ui2.lua");
        std::fs::write(
            &init,
            concat!(
                "vim.api.nvim_create_autocmd('UIEnter', {\n",
                "  once = true,\n",
                "  callback = function()\n",
                "    require('vim._core.ui2').enable({})\n",
                "  end,\n",
                "})\n",
            ),
        )
        .unwrap();
        overrides.nvim_args = Some(vec![
            "--clean".into(),
            "-u".into(),
            init.display().to_string(),
        ]);
        let config = resolve_launch_config_from_parts(&overrides, &BTreeMap::new(), None).unwrap();
        let env = crate::test_nvim::isolated_spawn_env(dir.path(), None);
        (dir, LiveSession::start(config, env, recorder))
    }

    /// Pumps until the painted scene matches the flushed frame; returns the first window rect.
    ///
    /// The tests replace the waker with a no-op, so a flush does not schedule a repaint by
    /// itself; asking for one and pumping is exactly what the real waker loop would do.
    fn painted_window_rect(
        view: &gpui::Entity<NinaWorkspaceView>,
        cx: &mut gpui::VisualTestContext,
    ) -> Rect {
        for _ in 0..50 {
            view.update(cx, |view, cx| {
                view.session.poll();
                cx.notify();
            });
            cx.run_until_parked();
            let rect = cx.update(|_, cx| {
                let view = view.read(cx);
                let flush = view.session.presented_frame_arc().flush_index;
                let scene = view.scene.borrow();
                scene
                    .as_ref()
                    .filter(|scene| scene.flush_index == flush && !scene.windows.is_empty())
                    .map(|scene| scene.windows[0].rect)
            });
            if let Some(rect) = rect {
                return rect;
            }
        }
        panic!("painted scene matching the flushed frame");
    }

    #[test]
    fn only_a_redundant_editor_lookup_can_skip_the_second_paint() {
        use nina_core::state::WindowKind;
        use std::time::Duration;

        let (_dir, mut session) = ui2_session(None);
        let timeout = Duration::from_secs(5);
        assert_eq!(
            session.wait_for_eligibility(timeout),
            SessionLifecycle::Active
        );
        assert!(session.wait_until(timeout, |s| {
            let frame = s.presented_frame();
            frame.cursor.is_some()
                && !frame.tabline.buffers.is_empty()
                && frame.split_buffers.len() == 1
        }));
        let mut after = session.presented_frame().clone();
        let mut before = after.clone();
        before.split_buffers = Arc::default();
        let tree = |frame: &PresentedFrame| {
            let scene = PresentationScene::build(
                frame,
                &mut PresentationMemory::new(),
                SceneParams::baseline(1000.0, 700.0, CellMetrics::default()),
            );
            nina_core::accessibility::tree(frame, &scene, None)
        };
        assert_eq!(tree(&before), tree(&after));
        assert!(confirms_editor(&before, &after));
        // A single drain can also contain a cursor change without a new flush.
        before.cursor_visible = !after.cursor_visible;
        assert!(!confirms_editor(&before, &after));
        before.cursor_visible = after.cursor_visible;
        let win = *after.split_buffers.keys().next().unwrap();
        Arc::make_mut(&mut after.split_buffers)
            .get_mut(&win)
            .unwrap()
            .kind = Some(WindowKind::Help);
        assert_ne!(tree(&before), tree(&after));
        assert!(!confirms_editor(&before, &after));
        let entry = Arc::make_mut(&mut after.split_buffers)
            .get_mut(&win)
            .unwrap();
        entry.kind = None;
        entry.name = "other.txt".into();
        assert_ne!(tree(&before), tree(&after));
        assert!(!confirms_editor(&before, &after));
    }

    #[test]
    fn clean_ui2_session_keeps_recovery_files_inside_the_fixture() {
        use nina::msgpack::Value;
        use std::time::Duration;

        let (dir, mut session) = ui2_session(None);
        let timeout = Duration::from_secs(5);
        assert_eq!(
            session.wait_for_eligibility(timeout),
            SessionLifecycle::Active
        );
        let edit = "vim.api.nvim_set_current_line('edit'); return vim.fn.swapname('%')";
        let swap = session
            .rpc_call_sync(
                "nvim_exec_lua",
                vec![Value::Str(edit.into()), Value::Array(vec![])],
                timeout,
            )
            .unwrap();
        let path = std::path::Path::new(swap.as_str().unwrap());
        assert!(
            path.is_file() && path.starts_with(dir.path().join("state")),
            "swap: {path:?}"
        );
    }

    #[gpui::test]
    fn paste_keeps_key_notation_literal_and_inserts_each_line_once(cx: &mut TestAppContext) {
        use std::time::Duration;
        let (_dir, mut session) = ui2_session(None);
        assert_eq!(
            session.wait_for_eligibility(Duration::from_secs(10)),
            SessionLifecycle::Active
        );
        session.send_user_action(UserAction::KeyInput { keys: "ia".into() });
        assert!(session.wait_until(Duration::from_secs(5), |session| {
            row_texts(session.presented_frame(), 0)
                .iter()
                .any(|row| row.trim() == "a")
        }));
        let (view, cx) = cx.add_window_view(|window, cx| test_view(session, window, cx));
        cx.run_until_parked();
        // GPUI's test platform has its own in-memory clipboard.
        // GPUI reports the dedicated XF86Paste key as "paste".
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("鍵".into()));
        cx.simulate_keystrokes("paste");
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("<Esc>界\r\nsecond".into()));
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-v"
        } else {
            "ctrl-shift-v"
        });
        view.update(cx, |view, _| {
            assert!(view.session.wait_until(Duration::from_secs(5), |session| {
                row_texts(session.presented_frame(), 1)
                    .iter()
                    .any(|row| row.trim() == "second")
            }));
            let result = view
                .session
                .rpc_call_sync(
                    "nvim_buf_get_lines",
                    vec![
                        nina::msgpack::Value::Int(0),
                        nina::msgpack::Value::Int(0),
                        nina::msgpack::Value::Int(-1),
                        nina::msgpack::Value::Bool(true),
                    ],
                    Duration::from_secs(5),
                )
                .unwrap();
            assert_eq!(
                result,
                nina::msgpack::Value::Array(vec![
                    nina::msgpack::Value::Str("a鍵<Esc>界".into()),
                    nina::msgpack::Value::Str("second".into()),
                ])
            );
        });
        view.update_in(cx, |view, window, cx| {
            let effects = view.session.send_user_action(UserAction::RequestPaste);
            let [CoreEffect::ClipboardRead { request_id }] = effects.as_slice() else {
                panic!("expected a clipboard read request");
            };
            let window_id = window.window_handle().window_id();
            for _ in 0..2 {
                view.finish_clipboard_paste(
                    *request_id,
                    window_id,
                    Err(gpui::ClipboardReadError::Denied(
                        "private test sentinel".into(),
                    )),
                    cx,
                );
            }
            assert!(view.focus_handle.is_focused(window));
        });
        cx.run_until_parked();
        #[cfg(debug_assertions)]
        assert!(cx.debug_bounds("paste-read-failed").is_some());
        cx.simulate_keystrokes("z");
        view.update(cx, |view, _| {
            assert!(view.session.wait_until(Duration::from_secs(5), |session| {
                row_texts(session.presented_frame(), 1)
                    .iter()
                    .any(|row| row.trim() == "secondz")
            }));
        });
    }

    #[gpui::test]
    fn capture_failure_keeps_report_visible_only_after_editor_exits(cx: &mut TestAppContext) {
        let recorder = nina_core::replay::Recorder::new(
            nina_core::config::LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
            "clean+ui2",
            "capture-failed-close",
        );
        let (dir, mut session) = ui2_session(Some(recorder));
        let timeout = Duration::from_secs(5);
        assert_eq!(
            session.wait_for_eligibility(timeout),
            SessionLifecycle::Active
        );
        session.send_user_action(UserAction::KeyInput {
            keys: ":set confirm<CR>idraft<Esc>".into(),
        });
        assert!(session.wait_until(timeout, |s| {
            row_texts(s.presented_frame(), 0)
                .iter()
                .any(|row| row.trim() == "draft")
        }));
        let parent = dir.path().join("blocked");
        std::fs::write(&parent, "destination is not a directory").unwrap();
        let path = parent.join("session.json");
        let (view, cx) = cx.add_window_view(|window, cx| {
            let mut view = test_view(session, window, cx);
            view.capture_path = Some(path.clone());
            view
        });
        assert!(!cx.simulate_close());
        view.update(cx, |view, cx| {
            assert!(view.session.wait_until(timeout, |s| {
                s.lifecycle() == &SessionLifecycle::QuitPending
                    && s.presented_frame().grids.values().any(|grid| {
                        grid.rows_iter().any(|row| {
                            row.iter()
                                .map(|cell| cell.text.as_str())
                                .collect::<String>()
                                .contains("ancel")
                        })
                    })
            }));
            assert!(!view.finish_ended_session(cx));
        });
        cx.simulate_keystrokes("c");
        view.update(cx, |view, cx| {
            assert!(
                view.session
                    .wait_until(timeout, |s| s.lifecycle() == &SessionLifecycle::Active)
            );
            assert!(!view.finish_ended_session(cx));
            assert!(!view.capture_failed());
            assert!(view.session.snapshot_capture().is_some());
        });
        assert!(!path.exists());

        view.update(cx, |view, _| {
            view.session.send_user_action(UserAction::KeyInput {
                keys: ":set nomodified<CR>".into(),
            });
        });
        assert!(!cx.simulate_close());
        view.update(cx, |view, cx| {
            assert!(view.session.wait_until(timeout, |s| s.lifecycle()
                == &SessionLifecycle::ExitedCleanly));
            assert!(
                !view.finish_ended_session(cx),
                "keep the workspace open for the report"
            );
            assert!(matches!(
                view.capture_failure,
                Some((CaptureSaveError::Write(_), _))
            ));
            assert!(view.session.snapshot_capture().is_none());
            assert!(
                !view.finish_ended_session(cx),
                "subsequent wakes must not dismiss the report"
            );
        });
        cx.simulate_resize(size(px(320.0), px(480.0)));
        cx.run_until_parked();
        #[cfg(debug_assertions)]
        assert!(cx.debug_bounds("capture-failure").is_some());
        view.update_in(cx, |view, window, _| {
            let (_, focus) = view.capture_failure.as_ref().unwrap();
            assert!(focus.is_focused(window));
        });
        assert!(!path.exists());
    }

    #[gpui::test]
    fn trackpad_click_uses_painted_row_and_cancel_discards_partial_input(cx: &mut TestAppContext) {
        trackpad_click(cx, QueuedChange::None);
    }

    #[gpui::test]
    fn trackpad_click_after_an_unpainted_scroll(cx: &mut TestAppContext) {
        trackpad_click(cx, QueuedChange::Scroll);
    }

    #[gpui::test]
    fn trackpad_click_after_deletion_above_the_viewport(cx: &mut TestAppContext) {
        trackpad_click(cx, QueuedChange::DeleteAbove);
    }

    #[derive(Clone, Copy)]
    enum QueuedChange {
        None,
        Scroll,
        DeleteAbove,
    }

    fn trackpad_click(cx: &mut TestAppContext, change: QueuedChange) {
        use nina::msgpack::Value;
        use std::time::Duration;
        let (_dir, mut session) = ui2_session(None);
        let timeout = Duration::from_secs(10);
        assert_eq!(
            session.wait_for_eligibility(timeout),
            SessionLifecycle::Active
        );
        let (view, cx) = cx.add_window_view(|window, cx| test_view(session, window, cx));
        let _ = painted_window_rect(&view, cx);
        view.update(cx, |view, _| {
            // First paint requests a resize. Centering before Nvim acknowledges
            // it can move the viewport again between our setup and the click.
            let (cols, rows) = view.last_grid_size;
            assert!(view.session.wait_until(timeout, |s| {
                s.presented_frame()
                    .grids
                    .get(&1)
                    .is_some_and(|g| (g.width, g.height) == (u32::from(cols), u32::from(rows)))
            }));
            view.session.send_user_action(UserAction::KeyInput {
                keys: concat!(
                    ":set mouse=a scrolloff=3<CR>",
                    ":call setline(1,map(range(1,500),'string(v:val)'))<CR>250Gzz"
                )
                .into(),
            });
            assert!(view.session.wait_until(timeout, |s| {
                s.presented_frame()
                    .viewports
                    .values()
                    .any(|v| v.curline == 249 && v.topline > 0)
            }));
            view.session.frame_tick(500);
        });
        let rect = painted_window_rect(&view, cx);
        let (grid, h) = cx.update(|_, cx| {
            let scene = view.read(cx).scene.borrow();
            let scene = scene.as_ref().unwrap();
            (scene.windows[0].grid, scene.metrics.line_height)
        });
        let pos = point(px(rect.x + 2.0), px(rect.y + 2.75 * h));
        let scroll = |phase, rows: f32| ScrollEvent {
            position: pos,
            delta: ScrollDelta::Pixels(point(px(0.0), px(-h * rows))),
            touch_phase: phase,
            ..Default::default()
        };
        let offset = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| {
                view.read(cx).scene.borrow().as_ref().unwrap().windows[0].scroll_frac_px
            })
        };
        cx.simulate_event(scroll(gpui::TouchPhase::Started, 0.5));
        assert_eq!(offset(cx), h * 0.5);
        let top = cx.update(|_, cx| {
            let paint = view.read(cx).session.core().painted_frame().unwrap();
            let top = paint.viewports[&grid].topline;
            let line = (0..3)
                .map(|col| paint.cell_text(grid, 3, col).unwrap())
                .collect::<String>();
            assert_eq!(line, (top + 4).to_string());
            top
        });
        let (command, first_line, deleted) = match change {
            QueuedChange::None => (None, top + 1, 0),
            QueuedChange::Scroll => (
                Some("vim.cmd.normal({args={vim.keycode('<C-e>')}, bang=true})"),
                top + 2,
                0,
            ),
            QueuedChange::DeleteAbove => (
                Some("vim.api.nvim_buf_set_lines(0, 0, 1, false, {})"),
                top,
                1,
            ),
        };
        let expected = top + 3 - deleted;
        if let Some(command) = command {
            view.update(cx, |view, _| {
                // Force the redraw onto the RPC queue without pumping GPUI or painting it.
                // line('w0') is one-based, win_viewport.topline is zero-based.
                let scroll = format!("{command}\nvim.cmd.redraw()\nreturn vim.fn.line('w0')");
                let first = view
                    .session
                    .rpc_call_sync(
                        "nvim_exec_lua",
                        vec![Value::Str(scroll), Value::Array(vec![])],
                        timeout,
                    )
                    .unwrap();
                assert_eq!(first.as_i64(), i64::try_from(first_line).ok());
                let paint = view.session.core().painted_frame().unwrap();
                assert_eq!(paint.viewports[&grid].topline, top);
            });
        }
        cx.simulate_mouse_down(pos, MouseButton::Left, gpui::Modifiers::default());
        view.update(cx, |view, _| {
            let hit = &view.pointer_gesture.as_ref().unwrap().last;
            assert_eq!((hit.grid, hit.row, hit.cell_text.as_str()), (grid, 3, "2"));
            // A release can correct a misdirected press. Observe the first move separately.
            assert!(
                view.session
                    .wait_until(timeout, |s| s.presented_frame().viewports[&grid].curline
                        < 249 - deleted)
            );
            assert_eq!(
                view.session.presented_frame().viewports[&grid].curline,
                expected
            );
        });
        cx.simulate_mouse_up(pos, MouseButton::Left, gpui::Modifiers::default());
        cx.simulate_event(ScrollEvent {
            position: point(px(30.0), px(60.0)),
            ..scroll(gpui::TouchPhase::Cancelled, 0.0)
        });
        assert_eq!(offset(cx), 0.0);
        cx.simulate_event(scroll(gpui::TouchPhase::Moved, 0.5));
        assert_eq!(offset(cx), h * 0.5);
        view.update(cx, |view, _| {
            assert!(
                view.session
                    .wait_until(timeout, |s| s.presented_frame().viewports[&grid].curline
                        == expected),
                "expected {expected}, got {}",
                view.session.presented_frame().viewports[&grid].curline
            );
            // Queue behind mouse-up so an earlier cursor acknowledgement cannot
            // mask a release that moved the cursor to a neighbouring line.
            view.session.send_user_action(UserAction::KeyInput {
                keys: ":let g:clicked = getline('.')<CR>G".into(),
            });
            assert!(
                view.session
                    .wait_until(timeout, |s| s.presented_frame().viewports[&grid].curline
                        == 499 - deleted)
            );
            assert_eq!(
                view.session
                    .rpc_call_sync("nvim_get_var", vec![Value::Str("clicked".into())], timeout)
                    .unwrap(),
                Value::Str((top + 4).to_string())
            );
            view.session.frame_tick(500);
        });
        let _ = painted_window_rect(&view, cx);
        cx.simulate_event(scroll(gpui::TouchPhase::Started, 0.5));
        assert_eq!(
            offset(cx),
            0.0,
            "no downward displacement past the last line"
        );
        cx.update(|_, cx| {
            let scene = view.read(cx).scene.borrow();
            let scene = scene.as_ref().unwrap();
            let cursor = scene.cursor_rect.unwrap();
            let viewport = scene.windows[0].scroll_rect;
            assert!(
                cursor.y >= viewport.y && cursor.y + cursor.height <= viewport.y + viewport.height
            );
        });
        drop(view);
    }

    #[gpui::test]
    fn pointer_options_forward_hover_and_disable_typing_hide(cx: &mut TestAppContext) {
        use std::time::Duration;
        let (_dir, mut session) = ui2_session(None);
        let timeout = Duration::from_secs(5);
        assert_eq!(
            session.wait_for_eligibility(timeout),
            SessionLifecycle::Active
        );
        let (view, cx) = cx.add_window_view(|window, cx| test_view(session, window, cx));
        let _ = painted_window_rect(&view, cx);
        cx.update(|_, cx| assert_eq!(cx.cursor_hide_mode(), gpui::CursorHideMode::OnTyping));
        view.update(cx, |view, cx| {
            use nina::msgpack::Value;
            view.session
                .rpc_call_sync(
                    "nvim_exec_lua",
                    vec![
                        Value::Str(
                            concat!(
                                "vim.keymap.set('n','<MouseMove>',function() ",
                                "vim.fn.setline(1, 'hover ' .. vim.fn.getmousepos().wincol) end); ",
                                "vim.cmd('set mouse= mousemoveevent nomousehide')"
                            )
                            .into(),
                        ),
                        Value::Array(vec![]),
                    ],
                    timeout,
                )
                .unwrap();
            assert!(view.session.wait_until(timeout, |s| {
                let f = s.presented_frame();
                !f.mouse_enabled
                    && f.reports_mouse_move()
                    && f.options.get("mousehide") == Some(&OptionValue::Bool(false))
            }));
            cx.notify();
        });
        let rect = painted_window_rect(&view, cx);
        let width = cx.update(|_, cx| {
            assert_eq!(cx.cursor_hide_mode(), gpui::CursorHideMode::Never);
            view.read(cx)
                .scene
                .borrow()
                .as_ref()
                .unwrap()
                .metrics
                .cell_width
        });
        cx.simulate_event(MouseMoveEvent {
            position: point(px(rect.x + 2.5 * width), px(rect.y + 2.0)),
            pressed_button: None,
            modifiers: gpui::Modifiers::default(),
        });
        view.update(cx, |view, _| {
            assert!(
                view.pointer_hover
                    .is_some_and(|(_, _, row, col)| (row, col) == (0, 2))
            );
            assert!(view.session.wait_until(timeout, |s| {
                row_texts(s.presented_frame(), 0)
                    .iter()
                    .any(|row| row.trim() == "hover 3")
            }));
        });
        view.update(cx, |view, cx| {
            use nina::msgpack::Value;
            view.session
                .rpc_call_sync(
                    "nvim_exec_lua",
                    vec![
                        Value::Str(
                            concat!(
                                "vim.api.nvim_open_win(vim.api.nvim_create_buf(false,true),false,",
                                "{relative='editor',row=0,col=0,width=12,height=3,",
                                "focusable=true,mouse=false})"
                            )
                            .into(),
                        ),
                        Value::Array(vec![]),
                    ],
                    timeout,
                )
                .unwrap();
            assert!(view.session.wait_until(timeout, |s| {
                s.presented_frame()
                    .placements
                    .values()
                    .any(|p| p.floating && !p.focusable && p.width == 12)
            }));
            cx.notify();
        });
        let rect = painted_window_rect(&view, cx);
        cx.simulate_event(MouseMoveEvent {
            position: point(px(rect.x + 4.5 * width), px(rect.y + 2.0)),
            pressed_button: None,
            modifiers: gpui::Modifiers::default(),
        });
        view.update(cx, |view, _| {
            assert!(
                view.pointer_hover
                    .is_some_and(|(_, _, row, col)| (row, col) == (0, 4))
            );
            assert!(view.session.wait_until(timeout, |s| {
                row_texts(s.presented_frame(), 0)
                    .iter()
                    .any(|row| row.trim() == "hover 5")
            }));
        });
        drop(view);
    }

    #[gpui::test]
    fn native_title_tracks_the_neovim_title_event(cx: &mut TestAppContext) {
        use std::time::Duration;
        let (_dir, mut session) = ui2_session(None);
        let timeout = Duration::from_secs(5);
        assert_eq!(
            session.wait_for_eligibility(timeout),
            SessionLifecycle::Active
        );
        session.send_user_action(UserAction::KeyInput {
            keys: ":set title titlestring=WorkspaceA<CR>".into(),
        });
        assert!(session.wait_until(timeout, |s| s.presented_frame().title == "WorkspaceA"));
        let (view, cx) = cx.add_window_view(|window, cx| test_view(session, window, cx));
        let _ = painted_window_rect(&view, cx);
        assert_eq!(cx.window_title().as_deref(), Some("WorkspaceA"));
        view.update(cx, |view, cx| {
            view.session.send_user_action(UserAction::KeyInput {
                keys: ":set titlestring=WorkspaceB<CR>".into(),
            });
            assert!(
                view.session
                    .wait_until(timeout, |s| s.presented_frame().title == "WorkspaceB")
            );
            cx.notify();
        });
        let _ = painted_window_rect(&view, cx);
        assert_eq!(cx.window_title().as_deref(), Some("WorkspaceB"));
        drop(view);
    }

    #[gpui::test]
    fn a_release_held_across_retry_never_reaches_the_replacement(cx: &mut TestAppContext) {
        use nina_core::{config::LaunchMode, replay, state::CoreEffect};
        let timeout = Duration::from_secs(5);
        let recorder = replay::Recorder::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
            "clean",
            "retry during drag",
        );
        let (_dir, mut session) = ui2_session(Some(recorder));
        assert_eq!(
            session.wait_for_eligibility(timeout),
            SessionLifecycle::Active
        );
        let (view, cx) = cx.add_window_view(|window, cx| test_view(session, window, cx));
        let rect = painted_window_rect(&view, cx);
        let inside = point(px(rect.x + 3.0), px(rect.y + 3.0));
        let mods = gpui::Modifiers::default();
        cx.simulate_mouse_down(inside, MouseButton::Left, mods);
        view.update(cx, |view, cx| {
            assert!(view.pointer_gesture.is_some());
            view.session.kill_owned_child().unwrap();
            assert!(view.session.wait_until(timeout, |s| matches!(
                s.lifecycle(),
                SessionLifecycle::Disconnected { .. }
            )));
            view.session.set_high_contrast(true);
            view.font_size_px = 22.0;
            cx.notify();
        });
        cx.simulate_resize(size(px(360.0), px(560.0)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("session-status").is_some());
        assert!(cx.debug_bounds("session-details").is_none());
        // Retry, close, details. Enter opens details without sending editor input.
        for index in 0..3 {
            cx.simulate_keystrokes("tab");
            assert!(
                cx.update(|window, cx| view.read(cx).recovery_focus[index].is_focused(window)),
                "Tab did not reach recovery action {index}"
            );
        }
        cx.simulate_keystrokes("enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("session-details").is_some());
        cx.simulate_keystrokes("shift-tab shift-tab");
        cx.simulate_keystrokes("enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        view.update(cx, |view, _| {
            assert_eq!(
                view.session.wait_for_eligibility(timeout),
                SessionLifecycle::Active
            );
        });
        let _ = painted_window_rect(&view, cx);
        cx.simulate_event(KeyDownEvent {
            keystroke: gpui::Keystroke::parse("i").unwrap(),
            is_held: true,
            prefer_character_input: false,
        });
        cx.update(|window, cx| {
            input_handler(&view).replace_text_in_range(None, "stale-ime", window, cx);
        });
        cx.simulate_mouse_up(inside, MouseButton::Left, mods);
        cx.simulate_mouse_down(inside, MouseButton::Left, mods);
        cx.simulate_mouse_up(inside, MouseButton::Left, mods);
        let capture = cx.update(|_, cx| view.read(cx).session.snapshot_capture().unwrap());
        let run = replay::verify_determinism_and_rebatch_invariance(&capture).unwrap();
        let actions: Vec<_> = run
            .steps
            .iter()
            .flat_map(|step| &step.effects)
            .filter_map(|effect| match effect {
                CoreEffect::SendMouse { action, .. } => Some(action.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(actions, ["press", "press", "release"]);
        assert!(
            !run.all_effects
                .iter()
                .any(|effect| matches!(effect, CoreEffect::SendInput { .. }))
        );
    }

    #[gpui::test]
    fn pointer_release_outside_and_mouse_off_return_control_to_editor(cx: &mut TestAppContext) {
        use std::time::Duration;
        let (_dir, mut session) = ui2_session(None);
        assert_eq!(
            session.wait_for_eligibility(Duration::from_secs(10)),
            SessionLifecycle::Active
        );
        let (view, cx) = cx.add_window_view(|window, cx| test_view(session, window, cx));
        let rect = painted_window_rect(&view, cx);
        let inside = point(px(rect.x + 3.0), px(rect.y + 3.0));
        let mods = gpui::Modifiers::default();
        cx.simulate_mouse_down(inside, MouseButton::Left, mods);
        assert!(cx.update(|_, cx| view.read(cx).pointer_gesture.is_some()));
        cx.simulate_mouse_up(point(px(-20.0), px(-20.0)), MouseButton::Left, mods);
        view.update(cx, |view, cx| {
            assert!(view.pointer_gesture.is_none());
            view.session.send_user_action(UserAction::KeyInput {
                keys: ":set showtabline=2 mouse=<CR>".into(),
            });
            assert!(view.session.wait_until(Duration::from_secs(5), |s| {
                !s.presented_frame().mouse_enabled
            }));
            view.session
                .send_user_action(UserAction::SidebarFocusToggle);
            view.after_sidebar_action(cx);
        });
        let _ = painted_window_rect(&view, cx);
        let tab = cx.update(|_, cx| {
            let view = view.read(cx);
            let scene = view.scene.borrow();
            point(
                px(30.0),
                px(scene.as_ref().unwrap().sidebar.tabs[0].y + 10.0),
            )
        });
        for button in [MouseButton::Right, MouseButton::Middle] {
            cx.simulate_mouse_down(tab, button, mods);
            cx.simulate_mouse_up(tab, button, mods);
            assert!(cx.update(|_, cx| {
                view.read(cx)
                    .session
                    .presented_frame()
                    .sidebar_focus
                    .focused
                    .is_some()
            }));
        }
        cx.simulate_mouse_down(inside, MouseButton::Left, mods);
        view.update(cx, |view, _| {
            assert!(
                view.session
                    .presented_frame()
                    .sidebar_focus
                    .focused
                    .is_none()
            );
            assert!(view.pointer_gesture.is_none());
        });
    }

    #[gpui::test]
    fn completion_click_uses_the_main_surfaces_painted_rows(cx: &mut TestAppContext) {
        click_painted_completion(cx, false, "");
    }

    #[gpui::test]
    fn completion_click_uses_the_external_surfaces_painted_rows(cx: &mut TestAppContext) {
        click_painted_completion(cx, true, "");
    }

    #[gpui::test]
    fn external_completion_offsets_the_inner_panel_below_the_title(cx: &mut TestAppContext) {
        click_painted_completion(cx, true, "double");
    }

    fn click_painted_completion(cx: &mut TestAppContext, external: bool, border: &str) {
        use nina_core::{
            config::LaunchMode, presentation::scene::MotionMode, replay, state::CoreEffect,
        };
        use std::time::Duration;

        let recorder = replay::Recorder::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
            "clean+ui2",
            "completion pointer routing",
        );
        let (_dir, mut session) = ui2_session(Some(recorder));
        let timeout = Duration::from_secs(10);
        assert_eq!(
            session.wait_for_eligibility(timeout),
            SessionLifecycle::Active
        );
        if external {
            session.send_user_action(UserAction::KeyInput {
                keys: concat!(
                    ":lua vim.api.nvim_open_win(vim.api.nvim_create_buf(false,true),",
                    "true,{external=true,width=42,height=16})<CR>"
                )
                .into(),
            });
            assert!(session.wait_until(timeout, |s| {
                s.presented_frame().active_external_window().is_some()
            }));
        }
        session.set_tuning(Tuning {
            motion_mode: MotionMode::None,
            ..Tuning::default()
        });
        session.send_user_action(UserAction::KeyInput {
            keys: format!(
                concat!(
                    ":set mouse=a completeopt=menuone,noselect,noinsert pumborder={}<CR>",
                    ":lua vim.keymap.set('i','<F5>',function() ",
                    "vim.fn.complete(1,vim.tbl_map(tostring,vim.fn.range(1,16))) end)<CR>",
                    "i<F5>{}"
                ),
                border,
                "<Down>".repeat(14)
            ),
        });
        assert!(session.wait_until(timeout, |s| {
            let frame = s.presented_frame();
            // The selection redraw can precede the nonblocking option reply.
            frame.options.get("pumborder").and_then(OptionValue::as_str) == Some(border)
                && frame
                    .popupmenu
                    .as_ref()
                    .is_some_and(|menu| menu.selected == 13)
        }));
        let (view, cx) = cx.add_window_view(|window, cx| test_view(session, window, cx));
        cx.run_until_parked();
        let mut target = if external {
            cx.windows()
                .into_iter()
                .map(|w| gpui::VisualTestContext::from_window(w, cx))
                .find_map(|mut c| {
                    (c.window_title().as_deref() == Some("Nina · External window")).then_some(c)
                })
                .unwrap()
        } else {
            cx.clone()
        };
        let (pos, grid) = cx.update(|_, cx| {
            let guard = view.read(cx).scene.borrow();
            let scene = guard.as_ref().unwrap();
            let (menu, grid, header) = if external {
                let (grid, menu) = scene.external_popupmenu.as_ref().unwrap();
                (menu, Some(*grid), 30.0)
            } else {
                (scene.popupmenu.as_ref().unwrap(), None, 0.0)
            };
            assert_eq!(menu.visible_rows, 10);
            assert_eq!(menu.scroll_top, 4);
            assert_eq!(menu.border.is_some(), !border.is_empty());
            // Third visible row: index 6 with painted scroll_top=4, index 2 after scrolling.
            (
                point(
                    px(menu.panel().x + 6.0),
                    px(header + menu.first_row_y() + 2.5 * menu.row_height_px),
                ),
                grid,
            )
        });
        view.update(cx, |view, _| {
            view.session.send_user_action(UserAction::KeyInput {
                keys: "<Up>".repeat(4),
            });
            assert!(view.session.wait_until(timeout, |s| {
                s.presented_frame()
                    .popupmenu
                    .as_ref()
                    .is_some_and(|menu| menu.selected == 9)
            }));
            let core = view.session.core();
            let painted = grid.map_or_else(|| core.painted_frame(), |grid| core.grid_paint(grid));
            assert_eq!(painted.unwrap().popupmenu.as_ref().unwrap().selected, 13);
        });
        let mods = gpui::Modifiers::default();
        target.simulate_mouse_down(pos, MouseButton::Left, mods);
        target.simulate_mouse_up(pos, MouseButton::Left, mods);
        view.update(cx, |view, _| {
            assert!(view.pointer_gesture.is_none());
            assert!(view.session.wait_until(timeout, |s| {
                s.presented_frame()
                    .popupmenu
                    .as_ref()
                    .is_some_and(|menu| menu.selected == 6)
            }));
            let capture = view.session.snapshot_capture().unwrap();
            let run = replay::verify_determinism_and_rebatch_invariance(&capture).unwrap();
            let pointer_effects: Vec<_> = run
                .all_effects
                .into_iter()
                .filter(|effect| {
                    matches!(
                        effect,
                        CoreEffect::SelectPopupmenuItem { .. } | CoreEffect::SendMouse { .. }
                    )
                })
                .collect();
            assert_eq!(
                pointer_effects,
                [CoreEffect::SelectPopupmenuItem {
                    item: 6,
                    accept: false,
                }]
            );
        });
        // Force a replacement onto the RPC reader queue without yielding to GPUI's waker.
        // A click on the previous paint must not redirect index 6 to the new menu.
        view.update(cx, |view, cx| {
            use nina::msgpack::Value;
            let core = view.session.core();
            let painted = grid
                .map_or_else(|| core.painted_frame(), |g| core.grid_paint(g))
                .unwrap();
            let flush = painted.flush_index;
            let generation = painted.popupmenu.as_ref().unwrap().generation;
            view.session
                .rpc_call_sync(
                    "nvim_exec_lua",
                    vec![
                        Value::Str(
                            "vim.fn.complete(1, {'a','b','c','d','e','f','g'}); vim.cmd.redraw()"
                                .into(),
                        ),
                        Value::Array(vec![]),
                    ],
                    timeout,
                )
                .unwrap();
            view.session
                .rpc_call_sync(
                    "nvim_eval",
                    vec![Value::Str("pumvisible()".into())],
                    timeout,
                )
                .unwrap();
            assert_eq!(
                view.session
                    .presented_frame()
                    .popupmenu
                    .as_ref()
                    .unwrap()
                    .generation,
                generation
            );
            let event = MouseDownEvent {
                position: pos,
                button: MouseButton::Left,
                click_count: 1,
                modifiers: mods,
                first_mouse: false,
            };
            view.press_completion(&event, Some(6), flush, grid, cx);
            assert!(view.session.wait_until(timeout, |s| {
                s.presented_frame()
                    .popupmenu
                    .as_ref()
                    .is_some_and(|menu| menu.generation != generation && menu.items.len() == 7)
            }));
            let run = replay::verify_determinism_and_rebatch_invariance(
                &view.session.snapshot_capture().unwrap(),
            )
            .unwrap();
            assert_eq!(
                run.all_effects
                    .iter()
                    .filter(|e| matches!(e, CoreEffect::SelectPopupmenuItem { .. }))
                    .count(),
                1,
                "queued replacement must veto the old click"
            );
            cx.notify();
        });
        cx.run_until_parked();
        // In the replacement menu the same screen point is now the third item, not the seventh.
        target.simulate_mouse_down(pos, MouseButton::Left, mods);
        target.simulate_mouse_up(pos, MouseButton::Left, mods);
        view.update(cx, |view, _| {
            assert!(view.session.wait_until(timeout, |s| {
                s.presented_frame()
                    .popupmenu
                    .as_ref()
                    .is_some_and(|m| m.selected == 2)
            }));
        });
        target.simulate_event(MouseDownEvent {
            position: pos,
            button: MouseButton::Left,
            modifiers: mods,
            click_count: 2,
            first_mouse: false,
        });
        target.simulate_mouse_up(pos, MouseButton::Left, mods);
        view.update(cx, |view, _| {
            assert!(
                view.session
                    .wait_until(timeout, |s| s.presented_frame().popupmenu.is_none())
            );
            let line = view
                .session
                .rpc_call_sync("nvim_get_current_line", vec![], timeout)
                .unwrap();
            assert_eq!(line.as_str(), Some("c"));
            let run = replay::verify_determinism_and_rebatch_invariance(
                &view.session.snapshot_capture().unwrap(),
            )
            .unwrap();
            assert_eq!(
                run.all_effects
                    .iter()
                    .filter(|e| matches!(e, CoreEffect::SelectPopupmenuItem { accept: true, .. }))
                    .count(),
                1
            );
        });
    }

    #[gpui::test]
    fn external_scroll_routes_input_using_the_childs_painted_viewport(cx: &mut TestAppContext) {
        use std::time::Duration;
        let (_dir, mut session) = ui2_session(None);
        let timeout = Duration::from_secs(10);
        assert_eq!(
            session.wait_for_eligibility(timeout),
            SessionLifecycle::Active
        );
        session.send_user_action(UserAction::KeyInput {
            keys: concat!(
                ":lua local b=vim.api.nvim_create_buf(false,true);",
                "vim.api.nvim_buf_set_lines(b,0,-1,false,",
                "vim.split(string.rep('row\\n',200),'\\n'));",
                "vim.api.nvim_open_win(b,true,{external=true,width=42,height=12})<CR>",
                ":set mouse=a mousescroll=ver:1,hor:1<CR>",
                ":setlocal winbar=Fixed scrolloff=0<CR>80Gzz"
            )
            .into(),
        });
        assert!(session.wait_until(timeout, |s| {
            let frame = s.presented_frame();
            frame.external_windows.keys().any(|g| {
                frame
                    .viewports
                    .get(g)
                    .is_some_and(|v| v.curline == 79 && v.topline > 0)
                    && frame.viewport_margins.get(g).is_some_and(|m| m.top == 1)
                    && frame.mouse_enabled
            })
        }));
        let grid = *session
            .presented_frame()
            .external_windows
            .keys()
            .next()
            .unwrap();
        let top = session.presented_frame().viewports[&grid].topline;
        session.frame_tick(500);
        let (view, cx) = cx.add_window_view(|window, cx| test_view(session, window, cx));
        cx.run_until_parked();
        let mut child = cx
            .windows()
            .into_iter()
            .map(|w| gpui::VisualTestContext::from_window(w, cx))
            .find_map(|mut c| {
                (c.window_title().as_deref() == Some("Nina · External window")).then_some(c)
            })
            .unwrap();
        let h = cx.update(|_, cx| {
            view.read(cx)
                .scene
                .borrow()
                .as_ref()
                .unwrap()
                .metrics
                .line_height
        });
        let pos = |row: f32| point(px(2.0), px(30.0 + row * h));
        let mods = gpui::Modifiers::default();
        let half_row = |touch_phase| ScrollEvent {
            position: pos(2.75),
            delta: ScrollDelta::Pixels(point(px(0.0), px(-h * 0.5))),
            touch_phase,
            ..Default::default()
        };
        child.simulate_event(half_row(gpui::TouchPhase::Started));
        child.simulate_mouse_down(pos(2.75), MouseButton::Left, mods);
        view.update(cx, |view, _| {
            let hit = &view.pointer_gesture.as_ref().unwrap().last;
            assert_eq!((hit.grid, hit.row), (grid, 3));
        });
        child.simulate_mouse_up(pos(2.75), MouseButton::Left, mods);
        view.update(cx, |view, _| {
            assert!(view.session.wait_until(timeout, |s| {
                let viewport = &s.presented_frame().viewports[&grid];
                viewport.topline == top && viewport.curline == top + 2
            }));
        });
        child.simulate_event(half_row(gpui::TouchPhase::Moved));
        view.update(cx, |view, cx| {
            assert!(
                view.session.wait_until(timeout, |s| {
                    s.presented_frame().viewports[&grid].topline == top + 1
                }),
                "two half rows send one wheel step to the external grid"
            );
            cx.notify();
        });
        child.run_until_parked();
        cx.update(|_, cx| {
            let painted = view.read(cx).session.core().grid_paint(grid).unwrap();
            assert_eq!(painted.viewports[&grid].topline, top + 1);
            assert!(
                painted
                    .scroll
                    .get(&grid)
                    .and_then(|motion| motion.outgoing())
                    .is_none(),
                "wheel acknowledgement must not start a glide"
            );
        });
        child.simulate_event(ScrollEvent {
            position: pos(-0.5),
            touch_phase: gpui::TouchPhase::Cancelled,
            ..Default::default()
        });
        view.update(cx, |view, cx| {
            view.session.send_user_action(UserAction::KeyInput {
                keys: "<C-E>".into(),
            });
            assert!(view.session.wait_until(timeout, |s| {
                s.presented_frame().viewports[&grid].topline == top + 2
            }));
            cx.notify();
        });
        child.run_until_parked();
        child.simulate_mouse_down(pos(1.25), MouseButton::Left, mods);
        assert!(
            cx.update(|_, cx| view.read(cx).pointer_gesture.is_none()),
            "outgoing strip rejects clicks"
        );
        child.simulate_mouse_up(pos(1.25), MouseButton::Left, mods);
        view.update(cx, |view, cx| {
            view.session.frame_tick(120);
            cx.notify();
        });
        child.run_until_parked();
        child.simulate_mouse_down(pos(1.25), MouseButton::Left, mods);
        assert!(cx.update(|_, cx| {
            view.read(cx)
                .pointer_gesture
                .as_ref()
                .is_some_and(|gesture| (gesture.last.grid, gesture.last.row) == (grid, 1))
        }));
        child.simulate_mouse_up(pos(1.25), MouseButton::Left, mods);
    }

    #[gpui::test]
    fn nvim_focus_events_coalesce_only_quick_external_handoffs(cx: &mut TestAppContext) {
        use nina::msgpack::Value;
        use std::time::Duration;

        let executor = cx.executor();
        let timeout = Duration::from_secs(5);
        let (_dir, mut session) = ui2_session(None);
        assert_eq!(
            session.wait_for_eligibility(timeout),
            SessionLifecycle::Active
        );
        let setup = r"
            _G.nina_test_focus = ''
            vim.api.nvim_create_autocmd({'FocusGained', 'FocusLost'}, {callback = function(e)
              _G.nina_test_focus = _G.nina_test_focus .. (e.event == 'FocusGained' and 'G' or 'L')
            end})
            vim.api.nvim_open_win(vim.api.nvim_create_buf(false, true), false,
              {external = true, width = 42, height = 7})
        ";
        session
            .rpc_call_sync(
                "nvim_exec_lua",
                vec![Value::Str(setup.into()), Value::Array(vec![])],
                timeout,
            )
            .unwrap();
        assert!(session.wait_until(timeout, |s| {
            !s.presented_frame().external_windows.is_empty()
        }));
        let (view, main) = cx.add_window_view(|window, cx| test_view(session, window, cx));
        main.run_until_parked();
        let mut child = main
            .windows()
            .into_iter()
            .map(|w| gpui::VisualTestContext::from_window(w, main))
            .find_map(|mut c| {
                (c.window_title().as_deref() == Some("Nina · External window")).then_some(c)
            })
            .unwrap();
        let focus_events = |view: &mut NinaWorkspaceView,
                            _: &mut Context<'_, NinaWorkspaceView>| {
            view.session
                .rpc_call_sync(
                    "nvim_exec_lua",
                    vec![
                        Value::Str("return _G.nina_test_focus".into()),
                        Value::Array(vec![]),
                    ],
                    timeout,
                )
                .unwrap()
        };
        main.update(|window, _| window.activate_window());
        main.run_until_parked();
        assert_eq!(view.update(main, focus_events), Value::Str("G".into()));

        // Separate native callbacks, 20 ms apart: the owned-window handoff stays focused.
        main.deactivate_window();
        main.run_until_parked();
        executor.advance_clock(Duration::from_millis(20));
        main.run_until_parked();
        child.update(|window, _| window.activate_window());
        main.run_until_parked();
        executor.advance_clock(Duration::from_millis(40));
        main.run_until_parked();
        assert_eq!(view.update(main, focus_events), Value::Str("G".into()));

        // With no new focus after 40 ms, blur is delivered even if the next surface is ours.
        child.deactivate_window();
        main.run_until_parked();
        executor.advance_clock(Duration::from_millis(40));
        main.run_until_parked();
        assert_eq!(view.update(main, focus_events), Value::Str("GL".into()));
        main.update(|window, _| window.activate_window());
        main.run_until_parked();
        assert_eq!(view.update(main, focus_events), Value::Str("GLG".into()));
    }

    #[gpui::test]
    fn external_activation_restores_the_editor_for_composition(cx: &mut TestAppContext) {
        use std::time::Duration;
        let (_dir, mut session) = ui2_session(None);
        assert_eq!(
            session.wait_for_eligibility(Duration::from_secs(10)),
            SessionLifecycle::Active
        );
        session.send_user_action(UserAction::KeyInput {
            keys: concat!(
                ":lua vim.api.nvim_open_win(vim.api.nvim_create_buf(false,true),",
                "false,{external=true,width=42,height=7})<CR>"
            )
            .into(),
        });
        let timeout = Duration::from_secs(20);
        assert!(session.wait_until(timeout, |s| {
            !s.presented_frame().external_windows.is_empty()
        }));
        let (&grid, &win) = session
            .presented_frame()
            .external_windows
            .iter()
            .next()
            .unwrap();
        assert_eq!(session.presented_frame().active_external_window(), None);
        let (view, cx) = cx.add_window_view(|window, cx| test_view(session, window, cx));
        cx.run_until_parked();
        let mut child = cx
            .windows()
            .into_iter()
            .map(|w| gpui::VisualTestContext::from_window(w, cx))
            .find_map(|mut c| {
                (c.window_title().as_deref() == Some("Nina · External window")).then_some(c)
            })
            .unwrap();
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        child.update(|window, _| window.activate_window());
        child.run_until_parked();
        view.update(cx, |view, cx| {
            assert!(
                view.session
                    .wait_until(timeout, |s| s.presented_frame().active_external_window()
                        == Some(win))
            );
            view.session.send_user_action(UserAction::KeyInput {
                keys: ":set cmdheight=0<CR>".into(),
            });
            cx.notify();
        });
        child.run_until_parked();
        child.simulate_input(":");
        view.update(cx, |view, cx| {
            assert!(
                view.session
                    .wait_until(timeout, |s| s.presented_frame().mode.starts_with("cmdline"))
            );
            cx.notify();
        });
        child.run_until_parked();
        child.simulate_keystrokes("escape");
        view.update(cx, |view, cx| {
            assert!(view.session.wait_until(timeout, |s| {
                !s.presented_frame().mode.starts_with("cmdline")
            }));
            view.session.send_user_action(UserAction::KeyInput {
                keys: ":set mouse=a<CR>:lua vim.api.nvim_win_set_width(0,55)<CR>".into(),
            });
            assert!(view.session.wait_until(timeout, |s| {
                s.presented_frame().grids[&grid].width == 55 && s.presented_frame().mouse_enabled
            }));
            cx.notify();
        });
        child.run_until_parked();
        let metrics = cx.update(|_, cx| view.read(cx).scene.borrow().as_ref().unwrap().metrics);
        let width = child.update(|window, _| window.bounds().size.width);
        assert!(f32::from(width) >= 55.0 * metrics.cell_width);
        let pos = point(
            px(3.5 * metrics.cell_width),
            px(30.0 + 1.5 * metrics.line_height),
        );
        child.simulate_mouse_down(pos, MouseButton::Left, gpui::Modifiers::default());
        view.update(cx, |view, _| {
            let hit = &view.pointer_gesture.as_ref().unwrap().last;
            assert_eq!(
                (hit.grid, hit.win, hit.row, hit.col),
                (grid, Some(win), 1, 3)
            );
        });
        child.simulate_mouse_up(pos, MouseButton::Left, gpui::Modifiers::default());
        view.update(cx, |view, _| {
            assert!(view.pointer_gesture.is_none());
            view.session
                .send_user_action(UserAction::KeyInput { keys: "ggi".into() });
        });
        child.run_until_parked();
        let mut handler = NinaInputHandler {
            view: view.downgrade(),
            transport_epoch: 0,
            external: Some((win, Bounds::default())),
        };
        child.update(|window, cx| {
            handler.replace_and_mark_text_in_range(None, "に", None, window, cx);
            assert_eq!(handler.marked_text_range(window, cx), Some(0..1));
            handler.replace_text_in_range(None, "に", window, cx);
            assert_eq!(handler.marked_text_range(window, cx), None);
        });
        view.update(cx, |view, _| {
            assert!(
                view.session
                    .wait_until(timeout, |s| s.presented_frame().cell_text(grid, 0, 0)
                        == Some("に"))
            );
        });
        child.update(|window, cx| {
            handler.replace_and_mark_text_in_range(None, "か", None, window, cx);
        });
        child.deactivate_window();
        assert_eq!(cx.update(|_, cx| view.read(cx).marked_text_len()), None);
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        view.update(cx, |view, _| {
            assert!(view.session.wait_until(timeout, |s| {
                let frame = s.presented_frame();
                frame
                    .cursor
                    .and_then(|c| frame.placements.get(&c.grid))
                    .is_some_and(|p| !p.floating)
            }));
        });
    }

    #[gpui::test]
    fn picker_consumes_ctrl_w_without_closing_the_external_editor(cx: &mut TestAppContext) {
        use nina::msgpack::Value;
        let timeout = Duration::from_secs(10);
        let (_dir, mut session) = ui2_session(None);
        assert_eq!(
            session.wait_for_eligibility(timeout),
            SessionLifecycle::Active
        );
        let lua = |s: &LiveSession, code: &str| {
            s.rpc_call_sync(
                "nvim_exec_lua",
                vec![Value::Str(code.into()), Value::Array(vec![])],
                timeout,
            )
            .unwrap()
        };
        lua(
            &session,
            "local api = vim.api
            draft = api.nvim_create_buf(true, false)
            editor = api.nvim_open_win(draft, true, {external=true,width=42,height=7})
            api.nvim_set_current_line('unsaved')
            vim.cmd('redrawtabline')",
        );
        assert!(session.wait_until(timeout, |s| {
            let frame = s.presented_frame();
            frame.active_external_window().is_some() && frame.tabline.buffers.len() == 2
        }));
        session.send_user_action(UserAction::SidebarFocusRequest);
        assert!(session.presented_frame().sidebar_focus.focused.is_some());
        let (view, cx) = cx.add_window_view(|window, cx| test_view(session, window, cx));
        cx.run_until_parked();
        let mut child = cx
            .windows()
            .into_iter()
            .map(|w| gpui::VisualTestContext::from_window(w, cx))
            .find_map(|mut c| {
                (c.window_title().as_deref() == Some("Nina · External window")).then_some(c)
            })
            .unwrap();
        child.simulate_keystrokes("ctrl-w escape");
        view.update(cx, |view, _| {
            assert_eq!(
                lua(
                    &view.session,
                    "local api = vim.api
                return api.nvim_win_is_valid(editor) and api.nvim_get_current_win() == editor
                    and api.nvim_get_current_buf() == draft and vim.bo.modified
                    and api.nvim_get_current_line() == 'unsaved'"
                ),
                Value::Bool(true)
            );
            assert_eq!(view.session.presented_frame().sidebar_focus.focused, None);
        });
    }

    #[gpui::test]
    fn sidebar_picker_returns_the_old_chord_to_editor_mappings(cx: &mut TestAppContext) {
        use std::time::Duration;

        let (_dir, mut session) = ui2_session(None);
        assert_eq!(
            session.wait_for_eligibility(Duration::from_secs(10)),
            SessionLifecycle::Active
        );
        session.send_user_action(UserAction::KeyInput {
            keys: concat!(
                ":nnoremap <lt>C-S-Tab> iowned<CR>",
                ":badd next.txt<CR>:badd last.txt<CR>:redrawtabline<CR>"
            )
            .into(),
        });
        assert!(session.wait_until(Duration::from_secs(5), |s| {
            s.presented_frame().tabline.buffers.len() == 3 && s.presented_frame().mode == "normal"
        }));
        let (view, cx) = cx.add_window_view(|window, cx| test_view(session, window, cx));
        cx.run_until_parked();
        view.update(cx, |view, cx| {
            view.session
                .send_user_action(UserAction::SidebarFocusRequest);
            view.after_sidebar_action(cx);
        });
        for (keys, index) in [("2 j", 2), ("g g", 0), ("shift-g", 2), ("up", 1)] {
            cx.simulate_keystrokes(keys);
            view.update(cx, |view, _| {
                let frame = view.session.presented_frame();
                assert_eq!(
                    frame.sidebar_focus.focused,
                    Some(SidebarTarget::Buffer(frame.tabline.buffers[index].buffer))
                );
                assert_eq!(
                    frame.tabline.current_buffer,
                    frame.tabline.buffers[0].buffer
                );
            });
        }
        cx.simulate_keystrokes("g q ctrl-shift-tab x escape");
        view.update(cx, |view, _| {
            assert!(view.session.wait_until(Duration::from_secs(5), |s| {
                let frame = s.presented_frame();
                frame.sidebar_focus.focused.is_none()
                    && frame.mode == "normal"
                    && row_texts(frame, 0).iter().any(|row| row.trim() == "ownedx")
            }));
        });
    }

    #[gpui::test]
    fn sidebar_focus_isolates_the_editor_from_keys_and_stale_ime(cx: &mut TestAppContext) {
        use std::time::Duration;
        let (_dir, mut session) = ui2_session(None);
        assert_eq!(
            session.wait_for_eligibility(Duration::from_secs(10)),
            SessionLifecycle::Active
        );
        session.send_user_action(UserAction::KeyInput { keys: "ia".into() });
        assert!(session.wait_until(Duration::from_secs(5), |s| {
            s.presented_frame().mode == "insert" && !s.presented_frame().tabline.tabs.is_empty()
        }));
        let (view, cx) = cx.add_window_view(|window, cx| test_view(session, window, cx));
        cx.run_until_parked();
        let mut handler = NinaInputHandler {
            view: view.downgrade(),
            transport_epoch: 0,
            external: None,
        };
        cx.update(|window, cx| {
            handler.replace_and_mark_text_in_range(None, "に", None, window, cx);
            assert_eq!(handler.marked_text_range(window, cx), Some(0..1));
        });
        view.update(cx, |view, cx| {
            view.session
                .send_user_action(UserAction::SidebarFocusRequest);
            view.after_sidebar_action(cx);
        });
        cx.simulate_keystrokes("2 g x");
        cx.update(|window, cx| {
            let frame = view.read(cx).session.presented_frame();
            assert!(frame.sidebar_focus.focused.is_some());
            assert!(frame.ime.preedit.is_none());
            assert!(handler.bounds_for_range(0..0, window, cx).is_none());
            handler.replace_text_in_range(None, "日", window, cx);
        });
        cx.simulate_keystrokes("escape b escape");
        view.update(cx, |view, _| {
            assert!(view.session.wait_until(Duration::from_secs(5), |s| {
                s.presented_frame().mode == "normal"
            }));
            assert!(
                row_texts(view.session.presented_frame(), 0)
                    .iter()
                    .any(|row| row.trim() == "ab")
            );
        });
    }

    /// Acts as the platform's auto-repeat of a held key: the same keystroke, `is_held`.
    fn repeat_held_key(cx: &mut gpui::VisualTestContext, key: &'static str) {
        cx.update(|window, cx| {
            window.dispatch_event(
                gpui::PlatformInput::KeyDown(KeyDownEvent {
                    keystroke: gpui::Keystroke::parse(key).unwrap().with_simulated_ime(),
                    is_held: true,
                    prefer_character_input: false,
                }),
                cx,
            )
        });
    }

    #[gpui::test]
    fn picker_exit_key_auto_repeat_stays_out_of_the_editor(cx: &mut TestAppContext) {
        use nina::msgpack::Value;
        let timeout = Duration::from_secs(10);
        let (_dir, mut session) = ui2_session(None);
        assert_eq!(
            session.wait_for_eligibility(timeout),
            SessionLifecycle::Active
        );
        session.send_user_action(UserAction::KeyInput {
            keys: ":call setline(1, ['a', 'b', 'c'])<CR>".into(),
        });
        assert!(session.wait_until(timeout, |s| s.presented_frame().mode == "normal"));
        let (view, cx) = cx.add_window_view(|window, cx| test_view(session, window, cx));
        cx.run_until_parked();
        let eval = |s: &LiveSession, code: &str| {
            s.rpc_call_sync("nvim_eval", vec![Value::Str(code.into())], timeout)
                .unwrap()
        };
        let row = |s: &LiveSession| s.presented_frame().cursor.map(|c| c.row);
        let focus_picker = |view: &gpui::Entity<NinaWorkspaceView>,
                            cx: &mut gpui::VisualTestContext| {
            view.update(cx, |view, cx| {
                view.session
                    .send_user_action(UserAction::SidebarFocusRequest);
                view.after_sidebar_action(cx);
                assert!(
                    view.session
                        .presented_frame()
                        .sidebar_focus
                        .focused
                        .is_some()
                );
            });
        };
        // Nvim answers requests after the input queued before them; the reply fences the keys.
        let settled = |view: &gpui::Entity<NinaWorkspaceView>, cx: &mut gpui::VisualTestContext| {
            view.update(cx, |view, _| {
                view.session
                    .rpc_call_sync("nvim_eval", vec![Value::Str("1".into())], timeout)
                    .unwrap();
                view.session.poll();
            });
        };

        // q leaves the picker; the platform's repeats of the held key belong to that press.
        focus_picker(&view, cx);
        cx.simulate_keystrokes("q");
        view.update(cx, |view, _| {
            assert_eq!(view.session.presented_frame().sidebar_focus.focused, None);
        });
        repeat_held_key(cx, "q");
        repeat_held_key(cx, "q");
        view.update(cx, |view, _| {
            assert_eq!(
                eval(&view.session, "reg_recording()"),
                Value::Str(String::new()),
                "auto-repeat of q started a macro recording"
            );
        });
        // A fresh press of the same key is the editor's again, repeats included.
        cx.simulate_keystrokes("q");
        repeat_held_key(cx, "q");
        view.update(cx, |view, _| {
            let recording = |s: &LiveSession| eval(s, "reg_recording()");
            assert!(
                view.session
                    .wait_until(timeout, |s| recording(s) == Value::Str("q".into())),
                "a held q after a fresh q must still reach Nvim"
            );
        });
        cx.simulate_keystrokes("q");
        view.update(cx, |view, _| {
            let recording = |s: &LiveSession| eval(s, "reg_recording()");
            assert!(
                view.session
                    .wait_until(timeout, |s| recording(s) == Value::Str(String::new()))
            );
        });

        // Enter activates once; its repeats must not walk the editor's cursor.
        focus_picker(&view, cx);
        cx.simulate_keystrokes("enter");
        view.update(cx, |view, _| {
            assert!(view.session.wait_until(timeout, |s| {
                s.presented_frame().sidebar_focus.focused.is_none()
                    && s.presented_frame().mode == "normal"
            }));
            assert_eq!(row(&view.session), Some(0));
        });
        repeat_held_key(cx, "enter");
        repeat_held_key(cx, "enter");
        settled(&view, cx);
        assert_eq!(
            cx.update(|_, cx| row(&view.read(cx).session)),
            Some(0),
            "auto-repeat of Enter reached Nvim"
        );
        cx.simulate_keystrokes("enter");
        view.update(cx, |view, _| {
            assert!(view.session.wait_until(timeout, |s| row(s) == Some(1)));
        });
    }

    fn rpc_lua(s: &LiveSession, code: &str, timeout: Duration) -> nina::msgpack::Value {
        s.rpc_call_sync(
            "nvim_exec_lua",
            vec![
                nina::msgpack::Value::Str(code.into()),
                nina::msgpack::Value::Array(vec![]),
            ],
            timeout,
        )
        .unwrap()
    }

    #[gpui::test]
    fn split_navigation_after_picker_exit_still_reaches_nvim(cx: &mut TestAppContext) {
        let timeout = Duration::from_secs(10);
        let (_dir, mut session) = ui2_session(None);
        assert_eq!(
            session.wait_for_eligibility(timeout),
            SessionLifecycle::Active
        );
        session.send_user_action(UserAction::KeyInput {
            keys: ":vsplit | enew<CR>".into(),
        });
        assert!(session.wait_until(timeout, |s| {
            let frame = s.presented_frame();
            frame.mode == "normal" && frame.placements.values().filter(|p| !p.floating).count() == 2
        }));
        let (view, cx) = cx.add_window_view(|window, cx| test_view(session, window, cx));
        cx.run_until_parked();
        let eval = |s: &LiveSession, code: &str| rpc_lua(s, code, timeout);
        for exit in ["q", "enter"] {
            // Each round enters the picker from the right window; Ctrl+w h must then move left.
            let left = view.update(cx, |view, cx| {
                rpc_lua(&view.session, "vim.cmd('wincmd l')", timeout);
                let right = eval(&view.session, "return vim.api.nvim_get_current_win()");
                let left = eval(
                    &view.session,
                    concat!(
                        "local left = vim.fn.win_getid(vim.fn.winnr('h')) ",
                        "return {left, vim.api.nvim_win_get_buf(left)}"
                    ),
                );
                assert_ne!(left.as_array().unwrap()[0], right, "no split to the left");
                // Enter would activate the row Nina starts on; make it the current buffer.
                let right_buffer =
                    eval(&view.session, "return vim.api.nvim_get_current_buf()").as_i64();
                assert!(
                    view.session.wait_until(timeout, |s| {
                        Some(s.presented_frame().tabline.current_buffer) == right_buffer
                    }),
                    "{exit}: tabline did not follow the right window"
                );
                view.session
                    .send_user_action(UserAction::SidebarFocusRequest);
                view.after_sidebar_action(cx);
                assert!(
                    view.session
                        .presented_frame()
                        .sidebar_focus
                        .focused
                        .is_some()
                );
                left
            });
            cx.simulate_keystrokes(&format!("{exit} ctrl-w h"));
            view.update(cx, |view, _| {
                let here =
                    "return {vim.api.nvim_get_current_win(), vim.api.nvim_get_current_buf()}";
                assert!(
                    view.session.wait_until(timeout, |s| {
                        s.presented_frame().sidebar_focus.focused.is_none() && eval(s, here) == left
                    }),
                    "{exit}: Ctrl+w h did not reach Nvim"
                );
            });
        }
    }

    #[gpui::test]
    fn picker_navigation_on_a_dirty_buffer_changes_no_editor_state(cx: &mut TestAppContext) {
        use nina::msgpack::Value;
        let timeout = Duration::from_secs(10);
        let (_dir, mut session) = ui2_session(None);
        assert_eq!(
            session.wait_for_eligibility(timeout),
            SessionLifecycle::Active
        );
        // Three lines and the cursor in the middle one, so every leaked motion would move it.
        session.send_user_action(UserAction::KeyInput {
            keys: concat!(
                ":call setline(1, ['alpha', 'beta', 'gamma'])",
                " | badd other.txt | badd third.txt<CR>",
                ":2<CR>ihello<Esc>"
            )
            .into(),
        });
        assert!(session.wait_until(timeout, |s| {
            let frame = s.presented_frame();
            frame.mode == "normal" && frame.tabline.buffers.len() == 3
        }));
        let (view, cx) = cx.add_window_view(|window, cx| test_view(session, window, cx));
        cx.run_until_parked();
        // Editor facts the picker has no business touching (frozen spec L32).
        let facts = |s: &LiveSession| {
            rpc_lua(
                s,
                "local api = vim.api
local cursor = api.nvim_win_get_cursor(0)
local flags = {}
for _, buf in ipairs(api.nvim_list_bufs()) do
  if vim.bo[buf].buflisted then flags[buf] = vim.bo[buf].modified end
end
return {api.nvim_get_current_buf(), cursor[1], cursor[2], flags,
  #api.nvim_list_wins(), api.nvim_buf_get_lines(0, 0, -1, false)}",
                timeout,
            )
        };
        let sidebar_flags = |frame: &PresentedFrame| {
            nina_core::presentation::sidebar::SidebarLayout::build(frame, 750.0, 0.0, 14.0)
                .buffers
                .iter()
                .map(|row| (row.buffer, row.modified))
                .collect::<Vec<_>>()
        };
        // Buffer metadata arrives on its own; the sidebar must show the dirty row as dirty.
        assert!(view.update(cx, |view, _| {
            view.session.wait_until(timeout, |s| {
                let flags = sidebar_flags(s.presented_frame());
                flags.len() == 3
                    && flags.iter().all(|(_, modified)| modified.is_some())
                    && flags
                        .iter()
                        .filter(|(_, modified)| *modified == Some(true))
                        .count()
                        == 1
            })
        }));
        let (dirty, flags) = view.read_with(cx, |view, _| {
            (
                facts(&view.session),
                sidebar_flags(view.session.presented_frame()),
            )
        });
        view.update(cx, |view, cx| {
            view.session
                .send_user_action(UserAction::SidebarFocusRequest);
            view.after_sidebar_action(cx);
        });
        for keys in ["2 j", "g g", "G", "home", "end", "up", "down", "k", "2 k"] {
            cx.simulate_keystrokes(keys);
            view.read_with(cx, |view, _| {
                let frame = view.session.presented_frame();
                let layout =
                    nina_core::presentation::sidebar::SidebarLayout::build(frame, 750.0, 0.0, 14.0);
                assert!(
                    frame
                        .sidebar_focus
                        .focused
                        .is_some_and(|target| layout.index_of(&target).is_some()),
                    "{keys}: focus left the sidebar"
                );
                assert_eq!(facts(&view.session), dirty, "{keys}: editor state changed");
                assert_eq!(sidebar_flags(frame), flags, "{keys}");
            });
        }
        cx.simulate_keystrokes("q");
        view.read_with(cx, |view, _| {
            assert_eq!(view.session.presented_frame().sidebar_focus.focused, None);
            assert_eq!(facts(&view.session), dirty, "q: editor state changed");
        });
        // The next editor key arrives once, without a leaked count or motion (frozen spec L43):
        // "hellobeta" loses exactly the 'o' under the cursor.
        cx.simulate_keystrokes("x");
        let erased = "return vim.api.nvim_buf_get_lines(0, 1, 2, false)[1] == 'hellbeta'";
        view.update(cx, |view, _| {
            assert!(
                view.session
                    .wait_until(timeout, |s| rpc_lua(s, erased, timeout)
                        == Value::Bool(true)),
                "x after q did not edit exactly once"
            );
        });
    }

    #[gpui::test]
    fn keyboard_and_pointer_activation_agree_for_tab_duplicate_and_terminal(
        cx: &mut TestAppContext,
    ) {
        use nina::msgpack::Value;
        let timeout = Duration::from_secs(10);
        let (_dir, mut session) = ui2_session(None);
        assert_eq!(
            session.wait_for_eligibility(timeout),
            SessionLifecycle::Active
        );
        // Tab 1: a.txt twice (left, right-top) and a live shell (right-bottom). Tab 2: b.txt.
        let handles = rpc_lua(
            &session,
            "local api = vim.api
-- Non-empty, so the terminal below cannot take this buffer over.
local a = api.nvim_get_current_buf()
api.nvim_buf_set_name(a, 'a.txt'); api.nvim_buf_set_lines(a, 0, -1, false, {'alpha'})
local b = api.nvim_create_buf(true, false); api.nvim_buf_set_name(b, 'b.txt')
vim.cmd('vsplit'); api.nvim_set_current_buf(a); local duplicate = api.nvim_get_current_win()
vim.cmd('split'); vim.cmd('enew'); vim.fn.jobstart({'/bin/sh'}, {term = true})
local terminal = api.nvim_get_current_buf(); local shell = api.nvim_get_current_win()
vim.cmd('tabnew'); local scratch = api.nvim_get_current_buf()
api.nvim_set_current_buf(b); api.nvim_buf_delete(scratch, {force = true})
local tab = api.nvim_get_current_tabpage()
vim.cmd('tabfirst'); local first = api.nvim_get_current_win()
return {a, b, terminal, first, duplicate, shell, tab}",
            timeout,
        );
        let field = |index: usize| handles.as_array().unwrap()[index].as_i64().unwrap();
        let (a, b, terminal, first, duplicate, shell, tab) = (
            field(0),
            field(1),
            field(2),
            field(3),
            field(4),
            field(5),
            field(6),
        );
        session.send_user_action(UserAction::KeyInput {
            keys: ":set showtabline=2<CR>".into(),
        });
        assert!(session.wait_until(timeout, |s| {
            let frame = s.presented_frame();
            frame.mode == "normal"
                && frame.sidebar_tabs().len() == 2
                && frame.tabline.buffers.len() == 3
                && frame.terminals.contains_key(&terminal)
        }));
        let (view, cx) = cx.add_window_view(|window, cx| test_view(session, window, cx));
        cx.run_until_parked();
        let _ = painted_window_rect(&view, cx);
        // What Nvim ended up showing and what Nina presents after an activation.
        let outcome = |s: &LiveSession| {
            (
                rpc_lua(
                    s,
                    "return {vim.api.nvim_tabpage_get_number(0), vim.api.nvim_get_current_win(),
                      vim.api.nvim_get_current_buf()}",
                    timeout,
                ),
                (
                    s.presented_frame().tabline.current_tab,
                    s.presented_frame().tabline.current_buffer,
                ),
            )
        };
        // The same starting point before each attempt of a target: tab 1, cursor in `start`.
        let reset = |cx: &mut gpui::VisualTestContext, start: i64| {
            view.update(cx, |view, _| {
                rpc_lua(
                    &view.session,
                    &format!("vim.cmd('tabfirst'); vim.api.nvim_set_current_win({start})"),
                    timeout,
                );
                let start_buffer = rpc_lua(
                    &view.session,
                    "return vim.api.nvim_get_current_buf()",
                    timeout,
                )
                .as_i64()
                .unwrap();
                assert!(view.session.wait_until(timeout, |s| {
                    s.presented_frame().tabline.current_buffer == start_buffer
                        && s.presented_frame().tabline.current_tab != tab
                }));
            });
        };
        // Nvim answers a request after the switch queued before it; then drain its redraw.
        let settle = |cx: &mut gpui::VisualTestContext| {
            view.update(cx, |view, _| {
                rpc_lua(&view.session, "return 1", timeout);
                view.session.poll();
            });
            view.read_with(cx, |view, _| outcome(&view.session))
        };
        let keyboard = |cx: &mut gpui::VisualTestContext, keys: &str| {
            view.update(cx, |view, cx| {
                view.session
                    .send_user_action(UserAction::SidebarFocusRequest);
                view.after_sidebar_action(cx);
                assert!(
                    view.session
                        .presented_frame()
                        .sidebar_focus
                        .focused
                        .is_some()
                );
            });
            cx.simulate_keystrokes(keys);
            view.update(cx, |view, _| {
                assert!(
                    view.session
                        .presented_frame()
                        .sidebar_focus
                        .focused
                        .is_none(),
                    "{keys}: Enter did not leave the picker"
                );
            });
            settle(cx)
        };
        let pointer = |cx: &mut gpui::VisualTestContext, target: SidebarTarget| {
            let at = cx.update(|_, cx| {
                let view = view.read(cx);
                let scene = view.scene.borrow();
                let sidebar = &scene.as_ref().unwrap().sidebar;
                let (_, y, height) = sidebar
                    .items()
                    .find(|(item, _, _)| *item == target)
                    .unwrap();
                point(px(30.0), px(y + height / 2.0 - sidebar.scroll_offset_px))
            });
            let modifiers = gpui::Modifiers::default();
            cx.simulate_mouse_down(at, MouseButton::Left, modifiers);
            cx.simulate_mouse_up(at, MouseButton::Left, modifiers);
            settle(cx)
        };

        // Tab card: the sidebar lists tab cards first, so gg j reaches the second tab.
        reset(cx, shell);
        let by_key = keyboard(cx, "g g j enter");
        assert_eq!(
            view.read_with(cx, |view, _| {
                rpc_lua(
                    &view.session,
                    "return {vim.api.nvim_tabpage_get_number(0), vim.api.nvim_get_current_buf()}",
                    timeout,
                )
            }),
            Value::Array(vec![Value::Uint(2), Value::Uint(u64::try_from(b).unwrap())]),
            "{by_key:?}"
        );
        reset(cx, shell);
        assert_eq!(pointer(cx, SidebarTarget::Tab(tab)), by_key);

        // Duplicate view: Enter resolves to the most recent view of a.txt, as a click does.
        reset(cx, shell);
        let by_key = keyboard(cx, "k k enter");
        assert_eq!(
            by_key.0.as_array().unwrap()[1].as_i64(),
            Some(duplicate),
            "{by_key:?}"
        );
        reset(cx, shell);
        assert_eq!(pointer(cx, SidebarTarget::Buffer(a)), by_key);

        // Terminal: G moves to the terminal row; Enter visits it in its own window, in
        // Normal mode (NINA-SPEC-XDZTGSKY: no automatic terminal-mode entry).
        reset(cx, first);
        let by_key = keyboard(cx, "G enter");
        assert_eq!(
            by_key.0.as_array().unwrap()[1].as_i64(),
            Some(shell),
            "terminal must open in its own window: {by_key:?}"
        );
        assert_eq!(
            view.read_with(cx, |view, _| {
                rpc_lua(
                    &view.session,
                    "return vim.api.nvim_get_mode().mode",
                    timeout,
                )
            }),
            Value::Str("nt".into()),
            "visiting a terminal must not enter Terminal mode"
        );
        reset(cx, first);
        assert_eq!(pointer(cx, SidebarTarget::Buffer(terminal)), by_key);
    }

    #[gpui::test]
    fn window_deactivation_ends_drag_and_composition(cx: &mut TestAppContext) {
        let (_dir, mut session) = ui2_session(None);
        assert_eq!(
            session.wait_for_eligibility(Duration::from_secs(10)),
            SessionLifecycle::Active
        );
        let (view, cx) = cx.add_window_view(|window, cx| test_view(session, window, cx));
        cx.update(|window, _| window.activate_window());
        let rect = painted_window_rect(&view, cx);
        let pos = point(px(rect.x + 2.0), px(rect.y + 2.0));
        cx.simulate_mouse_down(pos, MouseButton::Left, gpui::Modifiers::default());
        cx.simulate_mouse_up(pos, MouseButton::Right, gpui::Modifiers::default());
        view.update(cx, |view, cx| {
            assert!(view.pointer_gesture.is_some());
            view.set_ime_preedit("に", cx);
            assert!(view.marked_text_len().is_some());
        });
        cx.simulate_modifiers_change(gpui::Modifiers {
            control: true,
            ..Default::default()
        });
        cx.deactivate_window();
        view.update(cx, |view, _| {
            assert!(view.pointer_gesture.is_none());
            assert!(view.marked_text_len().is_none());
            assert!(!view.session.core().environment().focused);
        });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        assert!(cx.update(|_, cx| view.read(cx).session.core().environment().focused));
        // Ctrl went up outside the window. No matching release arrives here.
        cx.simulate_keystrokes("i x escape");
        view.update(cx, |view, _| {
            assert!(view.session.wait_until(Duration::from_secs(5), |session| {
                let frame = session.presented_frame();
                frame.mode == "normal" && row_texts(frame, 0).iter().any(|row| row.trim() == "x")
            }));
        });
    }

    #[gpui::test]
    fn armed_pick_consumes_the_click_without_touching_nvim(cx: &mut TestAppContext) {
        use nina::msgpack::Value;
        use nina_core::inspection::ObjectId;
        use std::time::Duration;

        let (_dir, mut session) = ui2_session(None);
        let lifecycle = session.wait_for_eligibility(Duration::from_secs(10));
        assert!(
            matches!(lifecycle, SessionLifecycle::Active),
            "{lifecycle:?}"
        );
        let timeout = Duration::from_secs(5);
        let exec = |session: &LiveSession, code: &str| {
            session
                .rpc_call_sync(
                    "nvim_exec_lua",
                    vec![Value::Str(code.into()), Value::Array(vec![])],
                    timeout,
                )
                .unwrap()
        };
        exec(&session, "vim.o.mouse = 'a'");
        session.send_user_action(UserAction::KeyInput {
            keys: "ihello<Esc>".into(),
        });

        let (view, cx) = cx.add_window_view(|window, cx| test_view(session, window, cx));
        view.update(cx, |view, cx| {
            assert!(
                view.session.wait_until(timeout, |session| {
                    let frame = session.presented_frame();
                    frame.mouse_enabled
                        && frame.mode == "normal"
                        && frame.cursor.is_some_and(|cursor| {
                            frame
                                .placements
                                .get(&cursor.grid)
                                .is_some_and(|p| !p.floating)
                                && frame
                                    .grids
                                    .get(&cursor.grid)
                                    .and_then(|grid| grid.row_slice(0))
                                    .is_some_and(|row| {
                                        row.iter()
                                            .map(|cell| cell.text.as_str())
                                            .collect::<String>()
                                            .trim()
                                            == "hello"
                                    })
                        })
                }),
                "fixture text must reach the active tiled editor"
            );
            view.set_pick_armed(true, cx);
        });
        let _ = painted_window_rect(&view, cx);
        let (grid, win, flush, inside) = cx.update(|_, cx| {
            let view = view.read(cx);
            let painted = view.session.core().painted_frame().unwrap();
            let grid = painted.cursor.unwrap().grid;
            let scene = view.scene.borrow();
            let scene = scene.as_ref().unwrap();
            assert_eq!(painted.flush_index, scene.flush_index);
            let rect = scene
                .windows
                .iter()
                .find(|tile| tile.grid == grid)
                .unwrap()
                .rect;
            (
                grid,
                painted.placements[&grid].win,
                scene.flush_index,
                point(
                    px(rect.x + scene.metrics.cell_width * 1.5),
                    px(rect.y + scene.metrics.line_height * 2.5),
                ),
            )
        });

        // Publish a split under the click location without letting GPUI paint it. The fixture
        // waker is disabled, so the click must still use the original full-width tile.
        let editor_position =
            "return {vim.api.nvim_get_current_win(), vim.api.nvim_win_get_cursor(0)}";
        let (cursor, before_click) = view.update(cx, |view, _| {
            exec(&view.session, "vim.cmd('leftabove vnew'); vim.cmd.redraw()");
            assert!(
                view.session.wait_until(timeout, |session| {
                    let frame = session.presented_frame();
                    frame.flush_index > flush
                        && frame.cursor.is_some_and(|cursor| {
                            cursor.grid != grid
                                && frame.placements.get(&cursor.grid).is_some_and(|p| {
                                    !p.floating
                                        && p.screen_col == 0
                                        && p.screen_row == 0
                                        && p.width >= 2
                                        && p.height >= 3
                                })
                        })
                }),
                "new left split must be published before the click"
            );
            assert_eq!(
                view.session.core().painted_frame().unwrap().flush_index,
                flush
            );
            assert_eq!(view.scene.borrow().as_ref().unwrap().flush_index, flush);
            assert!(view.pick_armed());
            (
                view.session.presented_frame().cursor,
                exec(&view.session, editor_position),
            )
        });
        cx.simulate_mouse_down(inside, MouseButton::Left, gpui::Modifiers::default());
        cx.simulate_mouse_up(inside, MouseButton::Left, gpui::Modifiers::default());
        cx.run_until_parked();

        view.update(cx, |view, _| {
            assert!(!view.pick_armed(), "picking disarms after one click");
            assert_eq!(
                view.selected(),
                Some(ObjectId::Window { grid, win }),
                "the click selects the painted editor window, not the new split"
            );
            assert!(view.pointer_gesture.is_none());
            assert_eq!(
                exec(&view.session, editor_position),
                before_click,
                "the pick click must not reach Nvim or change its cursor"
            );
            view.session.poll();
            assert_eq!(view.session.presented_frame().cursor, cursor);
        });
    }

    #[gpui::test]
    fn a_pick_reaches_the_lab_and_the_overlay_shows_the_baseline(cx: &mut TestAppContext) {
        use nina_core::inspection::ObjectId;
        use std::time::Duration;

        let (_dir, mut session) = ui2_session_with_config(
            None,
            nina_core::config::CliConfigOverrides {
                motion: Some("reduced".into()),
                compact_sidebar: Some("true".into()),
                interline: Some("false".into()),
                ..Default::default()
            },
        );
        assert!(
            matches!(
                session.wait_for_eligibility(Duration::from_secs(10)),
                SessionLifecycle::Active
            ),
            "the fixture session must become active"
        );
        session
            .rpc_call_sync(
                "nvim_exec_lua",
                vec![
                nina::msgpack::Value::Str(concat!(
                    "vim.o.mouse = 'a'\n",
                    "vim.bo.swapfile = false\n",
                    "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'plain', 'first', 'second'})\n",
                    "local ns = vim.api.nvim_create_namespace('nina-pick')\n",
                    "vim.api.nvim_set_hl(0, 'NinaPickA', {fg = '#ff0000'})\n",
                    "vim.api.nvim_set_hl(0, 'NinaPickB', {fg = '#00ff00'})\n",
                    "local mark = vim.api.nvim_buf_set_extmark\n",
                    "mark(0, ns, 1, 0, {end_col=5, hl_group='NinaPickA'})\n",
                    "mark(0, ns, 2, 0, {end_col=6, hl_group='NinaPickB'})\n",
                    "vim.cmd.redraw()\n",
                ).into()),
                nina::msgpack::Value::Array(vec![]),
            ],
                Duration::from_secs(5),
            )
            .unwrap();
        assert!(session.wait_until(Duration::from_secs(5), |session| {
            row_texts(session.presented_frame(), 2)
                .iter()
                .any(|row| row.trim() == "second")
        }));
        let (view, cx) = cx.add_window_view(|window, cx| test_view(session, window, cx));
        cx.run_until_parked();
        let rect = painted_window_rect(&view, cx);

        let inspector = view.update(cx, |view, cx| {
            let inspector = crate::inspector::attach(
                cx.entity().downgrade(),
                view.session.presented_frame().tuning,
                view.session.config().launch_tuning(),
                cx,
            );
            view.inspector = Some(inspector.downgrade());
            inspector
        });
        inspector.update(cx, crate::inspector::Inspector::toggle_pick);
        cx.run_until_parked();
        assert!(
            cx.update(|_, cx| view.read(cx).pick_armed()),
            "the lab arms the workspace"
        );

        let inside = point(
            px(rect.x + rect.width * 0.5),
            px(rect.y + rect.height * 0.5),
        );
        cx.simulate_mouse_down(inside, MouseButton::Left, gpui::Modifiers::default());
        cx.simulate_mouse_up(inside, MouseButton::Left, gpui::Modifiers::default());
        cx.run_until_parked();

        let (grid, win) = cx.update(|_, cx| {
            let frame = view.read(cx).session.presented_frame_arc();
            let grid = frame.cursor.expect("cursor").grid;
            (grid, frame.placements[&grid].win)
        });
        let (selected, armed) = inspector.update(cx, |inspector, _| {
            (inspector.selected(), inspector.pick_armed())
        });
        assert_eq!(
            selected,
            Some(ObjectId::Window { grid, win }),
            "the lab shows what the click picked"
        );
        assert!(!armed, "the lab disarms when the click is consumed");

        let (win, metrics, cursor, highlights) = cx.update(|_, cx| {
            let view = view.read(cx);
            let frame = view.session.core().painted_frame().unwrap();
            let scene = view.scene.borrow();
            let scene = scene.as_ref().unwrap();
            let tile = scene.windows.iter().find(|tile| tile.grid == grid).unwrap();
            let cells = frame.grids.get(&grid).unwrap();
            let highlights = [0, 1, 2].map(|row| cells.cell(row, 1).unwrap().hl_id);
            (tile.win, scene.metrics, frame.cursor.unwrap(), highlights)
        });
        assert_eq!(cursor.row, 0);
        assert_ne!(highlights[0], highlights[1]);
        assert_ne!(highlights[1], highlights[2]);
        for (scroll, row, col) in [(-0.75, 1, 1_u16), (0.0, 2, 2)] {
            inspector.update(cx, crate::inspector::Inspector::toggle_pick);
            view.update(cx, |view, cx| {
                view.session.wheel_offset(grid, win, scroll);
                cx.notify();
            });
            cx.run_until_parked();
            // Fixed screen y just into row 2. The negative fractional displacement
            // makes it hit row 1 while the wheel remainder is held.
            let click = point(
                px(rect.x + (f32::from(col) + 0.5) * metrics.cell_width),
                px(rect.y + 2.1 * metrics.line_height),
            );
            cx.simulate_mouse_down(click, MouseButton::Left, gpui::Modifiers::default());
            cx.simulate_mouse_up(click, MouseButton::Left, gpui::Modifiers::default());
            cx.run_until_parked();
            inspector.update(cx, |lab, _| {
                assert_eq!(lab.selected(), selected);
                let (cell, hl) = lab.picked_style().expect("picked style");
                assert_eq!((cell.grid, cell.row, cell.col), (grid, row, u32::from(col)));
                assert_eq!(hl, highlights[row as usize]);
            });
        }
        view.update(cx, |view, _| {
            let position = view
                .session
                .rpc_call_sync(
                    "nvim_win_get_cursor",
                    vec![nina::msgpack::Value::Int(0)],
                    Duration::from_secs(5),
                )
                .unwrap();
            let position = position.as_array().unwrap();
            assert_eq!(position.len(), 2);
            assert_eq!(
                (position[0].as_u64(), position[1].as_u64()),
                (Some(1), Some(0))
            );
        });

        // The overlay needs a baseline laid out with launch values. With the frame's own
        // overrides it would coincide with the displayed rectangle and never be drawn.
        let (frame, scene) = cx.update(|_, cx| {
            let view = view.read(cx);
            (
                view.session.presented_frame_arc(),
                view.scene.borrow().clone().expect("painted scene"),
            )
        });
        let row = scene.sidebar.buffers.first().unwrap();
        let click = point(
            px(scene.sidebar.width_px * 0.5),
            px(row.y - scene.sidebar.scroll_offset_px + row.height * 0.5),
        );
        inspector.update(cx, crate::inspector::Inspector::toggle_pick);
        cx.run_until_parked();
        cx.simulate_mouse_down(click, MouseButton::Left, gpui::Modifiers::default());
        cx.simulate_mouse_up(click, MouseButton::Left, gpui::Modifiers::default());
        cx.run_until_parked();
        inspector.update(cx, |lab, _| {
            let sample = lab
                .label_sample()
                .expect("sidebar pick must not sample editor cursor");
            assert_eq!(sample.id, ObjectId::Buffer { buffer: row.buffer });
            let ink = sample.ink.as_ref().expect("painted buffer label");
            assert!(ink.active);
            let palette = scene.sidebar.theme.active;
            assert_eq!(ink.colors, (palette.base, palette.background));
        });
        assert!(frame.tuning.compact_sidebar);
        assert!(!frame.tuning.effects.interline);
        assert!(!scene.feedback.decorative_motion);
        let mut overridden = (*frame).clone();
        overridden.tuning = Tuning::default().with_sidebar_scale(1.6);
        let mut memory = PresentationMemory::new();
        let params = |view: &NinaWorkspaceView, frame: &PresentedFrame| {
            view.scene_params(
                frame,
                scene.viewport.width,
                scene.viewport.height,
                scene.metrics,
            )
        };
        let tuned = {
            let params = cx.update(|_, cx| params(view.read(cx), &overridden));
            PresentationScene::build(&overridden, &mut memory, params)
        };
        let baseline = cx.update(|_, cx| {
            view.update(cx, |view, _| {
                view.baseline_scene(
                    &overridden,
                    scene.viewport.width,
                    scene.viewport.height,
                    scene.metrics,
                )
            })
        });
        assert!(tuned.feedback.decorative_motion);
        assert!(!baseline.feedback.decorative_motion);
        assert_eq!(
            baseline_overlay(&overridden, &tuned, &baseline, selected),
            nina_core::inspection::Inspection::build(&overridden, &baseline)
                .get(selected.expect("selected"))
                .and_then(|object| object.rect),
            "the overlay is where the object sat before the override"
        );
        assert!(
            baseline_overlay(&overridden, &tuned, &tuned, selected).is_none(),
            "identical geometry draws no overlay"
        );

        // A lab that goes away while picking is armed must not leave the workspace eating
        // the next ordinary click.
        inspector.update(cx, crate::inspector::Inspector::toggle_pick);
        cx.run_until_parked();
        assert!(cx.update(|_, cx| view.read(cx).pick_armed()));
        drop(inspector);
        // Dropped entities are released while effects flush, which an update triggers.
        view.update(cx, |_, _| {});
        cx.run_until_parked();
        assert!(
            !cx.update(|_, cx| view.read(cx).pick_armed()),
            "closing the lab disarms picking"
        );
    }

    fn input_handler(view: &gpui::Entity<NinaWorkspaceView>) -> NinaInputHandler {
        NinaInputHandler {
            view: view.downgrade(),
            transport_epoch: 0,
            external: None,
        }
    }

    /// Text of one grid row per grid, with wide-glyph continuation cells joined.
    fn row_texts(frame: &PresentedFrame, row: u32) -> Vec<String> {
        frame
            .grids
            .values()
            .map(|grid| {
                (0..grid.width)
                    .filter_map(|col| grid.cell(row, col).map(|cell| cell.text.to_string()))
                    .collect::<String>()
            })
            .filter(|text| !text.trim().is_empty())
            .collect()
    }

    #[gpui::test]
    fn ime_handler_routes_composition_to_the_core_and_nvim(cx: &mut TestAppContext) {
        use std::time::Duration;

        let (_dir, mut session) = ui2_session(None);
        let lifecycle = session.wait_for_eligibility(Duration::from_secs(10));
        assert!(
            matches!(lifecycle, SessionLifecycle::Active),
            "{lifecycle:?}"
        );
        session.send_user_action(UserAction::KeyInput { keys: "i".into() });

        let (view, cx) = cx.add_window_view(|window, cx| test_view(session, window, cx));
        cx.run_until_parked();

        // Typed keys reach Nvim exactly once: the key listener forwards them and stops
        // propagation, so GPUI does not also feed the printable `key_char` to the IME handler.
        cx.simulate_input("ab");
        view.update(cx, |view, _| {
            let typed = view.session.wait_until(Duration::from_secs(20), |session| {
                row_texts(session.presented_frame(), 0)
                    .iter()
                    .any(|t| t.trim() == "ab")
            });
            let rows = row_texts(view.session.presented_frame(), 0);
            assert!(typed, "typed text must reach Nvim exactly once: {rows:?}");
        });
        // `'linespace'` changes on its own, without a different `'guifont'`: it must still reach
        // the cell metrics while the installed-family cache stays untouched.
        view.update(cx, |view, _| {
            view.session.send_user_action(UserAction::KeyInput {
                keys: "<Esc>:set linespace=3<CR>A".into(),
            });
            let applied = view.session.wait_until(Duration::from_secs(20), |session| {
                session
                    .presented_frame()
                    .options
                    .get("linespace")
                    .is_some_and(|v| v.as_int() == Some(3))
            });
            assert!(applied, "Neovim must report the new 'linespace'");
        });
        let frame = cx.update(|_, cx| view.read(cx).session.presented_frame_arc());
        cx.update(|window, cx| {
            view.update(cx, |view, _| view.apply_nvim_font(&frame, window));
        });
        assert_eq!(
            cx.update(|_, cx| view.read(cx).linespace_px),
            3.0,
            "a linespace-only change must update the cell metrics"
        );

        // Marked text becomes the visible preedit; nothing reaches Nvim yet.
        cx.update(|window, cx| {
            input_handler(&view).replace_and_mark_text_in_range(None, "に", None, window, cx);
        });
        assert_eq!(
            cx.update(|_, cx| view.read(cx).marked_text_len()),
            Some(1),
            "one UTF-16 unit of marked text"
        );
        assert_eq!(
            cx.update(|_, cx| view.read(cx).session.presented_frame().ime.preedit.clone()),
            Some("に".into())
        );
        assert_eq!(
            cx.update(|window, cx| input_handler(&view).marked_text_range(window, cx)),
            Some(0..1)
        );

        // Committing sends the composed text to Nvim exactly once and clears the preedit.
        cx.update(|window, cx| {
            input_handler(&view).replace_text_in_range(None, "にほん", window, cx);
        });
        view.update(cx, |view, _| {
            assert!(view.session.presented_frame().ime.preedit.is_none());
            let inserted = view.session.wait_until(Duration::from_secs(20), |session| {
                row_texts(session.presented_frame(), 0)
                    .iter()
                    .any(|t| t.trim() == "abにほん")
            });
            let frame = view.session.presented_frame();
            assert!(
                inserted,
                "committed text must reach Nvim's buffer once; mode={} rows={:?} lifecycle={:?}",
                frame.mode,
                row_texts(frame, 0),
                view.session.lifecycle()
            );
        });

        // Unmarking while a preedit is still up cancels: cleared, nothing inserted.
        cx.update(|window, cx| {
            input_handler(&view).replace_and_mark_text_in_range(None, "か", None, window, cx);
        });
        assert_eq!(cx.update(|_, cx| view.read(cx).marked_text_len()), Some(1));
        cx.update(|window, cx| input_handler(&view).unmark_text(window, cx));
        assert_eq!(cx.update(|_, cx| view.read(cx).marked_text_len()), None);
        std::thread::sleep(Duration::from_millis(200));
        view.update(cx, |view, _| {
            view.session.poll();
            let rows = row_texts(view.session.presented_frame(), 0);
            assert!(
                rows.iter().any(|t| t.trim() == "abにほん"),
                "a cancelled composition must not disturb the buffer: {rows:?}"
            );
            assert!(
                !rows.iter().any(|t| t.contains('か')),
                "a cancelled composition inserts nothing: {rows:?}"
            );
            view.session.send_user_action(UserAction::KeyInput {
                keys: "<Esc>:set nomodified<CR>".into(),
            });
            assert!(view.session.wait_until(Duration::from_secs(20), |session| {
                !session
                    .presented_frame()
                    .buffer_metadata
                    .values()
                    .any(|m| m.modified)
            }));
            view.session.send_user_action(UserAction::RequestClose);
            let exited = view.session.wait_until(Duration::from_secs(20), |session| {
                matches!(session.lifecycle(), SessionLifecycle::ExitedCleanly)
            });
            let frame = view.session.presented_frame();
            assert!(
                exited,
                "owned Nvim must quit on request; mode={} rows={:?} lifecycle={:?}",
                frame.mode,
                row_texts(frame, 23),
                view.session.lifecycle()
            );
        });
        drop(view);
    }
}
