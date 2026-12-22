//! Deterministic capture, offline replay, rebatching invariance checks, and
//! first-divergence diagnostics.
//!
//! Captures store inputs strictly in observed order (never timestamp-sorted) and replay
//! through the exact same [`SessionCore`] used by live sessions, without Nvim, a native
//! window, GPU, or live OS queries.

use std::fmt;

use miette::Diagnostic;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::config::LaunchMode;
use crate::protocol::{GridLineCell, NvimVersion, RedrawEvent};
use crate::state::{
    BufferMetadata, CoreEffect, CoreInput, HitTarget, PresentedFrame, SessionCore,
    SessionLifecycleKind,
};

/// Current capture schema version.
pub const CAPTURE_SCHEMA_VERSION: u32 = 1;

/// Versioned, self-contained trace recorded from a development session or fixture.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Capture {
    /// Trace schema version (`1`).
    pub schema_version: u32,
    /// Producer Nina version string.
    pub nina_version: String,
    /// Neovim version observed when the capture was recorded, if known.
    #[serde(default)]
    pub nvim_version: Option<NvimVersion>,
    /// Short identity describing the config profile used (e.g., `"clean+ui2"`).
    pub config_identity: String,
    /// Fixture provenance or origin description.
    pub fixture_provenance: String,
    /// Launch ownership mode for this session.
    pub launch_mode: LaunchMode,
    /// Initial viewport width in columns.
    pub initial_columns: u16,
    /// Initial viewport height in lines.
    pub initial_lines: u16,
    /// Whether `SessionCore::begin_launch` was invoked before stepping `inputs`.
    #[serde(default)]
    pub emit_initial_attach: bool,
    /// Ordered external inputs in exact observed order (never timestamp-sorted).
    pub inputs: Vec<CoreInput>,
}

impl Capture {
    /// Writes a replayable, pretty-printed JSON capture to `path`, replacing an existing file.
    ///
    /// # Errors
    /// Serialization failure leaves the destination untouched. An I/O failure may leave
    /// a partial file; the error contains only the OS error kind, not capture data or paths.
    pub fn write_json(&self, path: &std::path::Path) -> Result<(), CaptureSaveError> {
        let json = serde_json::to_vec_pretty(self).map_err(|_| CaptureSaveError::Serialize)?;
        std::fs::write(path, json).map_err(|err| CaptureSaveError::Write(err.kind()))
    }
}

/// Why a requested development capture was not saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error, Diagnostic)]
pub enum CaptureSaveError {
    /// Capture requested but the session had no recorder to finalize.
    #[error("No recording was available")]
    #[diagnostic(code(nina::capture::missing_recorder))]
    MissingRecorder,
    /// The capture could not be encoded as JSON. No file was opened.
    #[error("Could not encode the recording as JSON")]
    #[diagnostic(code(nina::capture::serialize))]
    Serialize,
    /// Writing failed; the destination may contain incomplete data.
    #[error("Could not write the recording: {0}")]
    #[diagnostic(
        code(nina::capture::write),
        help("Choose a writable file path with --capture for a new recording.")
    )]
    Write(std::io::ErrorKind),
}

/// Opt-in development recorder that appends observed [`CoreInput`] values in order.
///
/// Production launches never instantiate or persist a [`Recorder`] unless explicitly requested.
#[derive(Debug, Clone)]
pub struct Recorder {
    capture: Capture,
}

impl Recorder {
    /// Creates a new opt-in [`Recorder`] with the given metadata.
    pub fn new(
        launch_mode: LaunchMode,
        initial_columns: u16,
        initial_lines: u16,
        config_identity: impl Into<String>,
        fixture_provenance: impl Into<String>,
    ) -> Self {
        Self {
            capture: Capture {
                schema_version: CAPTURE_SCHEMA_VERSION,
                nina_version: crate::VERSION.to_string(),
                nvim_version: None,
                config_identity: config_identity.into(),
                fixture_provenance: fixture_provenance.into(),
                launch_mode,
                initial_columns,
                initial_lines,
                emit_initial_attach: true,
                inputs: Vec::new(),
            },
        }
    }

    /// Record attachment only in response to an explicit transport-ready observation.
    /// Live hosts use this before connecting, since a launch may fail before any UI request.
    #[must_use]
    pub fn with_recorded_transport(mut self) -> Self {
        self.capture.emit_initial_attach = false;
        self
    }

    /// Sets the observed Neovim version once known.
    pub fn set_nvim_version(&mut self, version: NvimVersion) {
        self.capture.nvim_version = Some(version);
    }

    /// Appends one observed input in exact arrival order.
    pub fn record(&mut self, input: CoreInput) {
        self.capture.inputs.push(input);
    }

    /// Borrows the underlying [`Capture`].
    pub fn capture(&self) -> &Capture {
        &self.capture
    }

    /// Consumes the recorder and returns the finalized [`Capture`].
    pub fn finish(self) -> Capture {
        self.capture
    }
}

/// Observation recorded for one executed [`CoreInput`] step during replay.
// Not `Eq`: a retained tuning carries the effective floating-point scales.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepObservation {
    /// Zero-based index into `capture.inputs`.
    pub step_index: usize,
    /// Lifecycle kind immediately after this step.
    pub lifecycle: SessionLifecycleKind,
    /// Published flush index after this step.
    pub flush_index: usize,
    /// Outbound effects emitted by this step.
    pub effects: Vec<CoreEffect>,
    /// Redraw event kinds received in this step, in wire order, as `snake_case` names.
    ///
    /// A received event is evidence, not a presented object: it becomes visible only at the
    /// flush this step or a later one publishes. `flush` itself is not listed.
    #[serde(default)]
    pub received: Vec<String>,
    /// Anchor reported for the pending menu opening, if it has not yet reached a flush.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unpublished_popupmenu: Option<PopupmenuReceipt>,
    /// For redraw batches, (published flush index, cumulative effect count in this
    /// step) after each event. None for other inputs. Empty redraws have no observations.
    #[serde(default)]
    pub redraw_boundaries: Option<Vec<(usize, usize)>>,
    /// Whether this step published at least one frame at a `flush`.
    pub flushed: bool,
    /// Tuning in effect on the retained frame after this step, when it differs from the newest
    /// published frame's.
    ///
    /// Presentation overrides take effect on the retained frame at once; the frame carrying
    /// them is published only at the next flush. Recording this lets a replay show an
    /// experiment that no flush ever published, instead of stopping at the last flush.
    #[serde(default)]
    pub retained_tuning: Option<crate::presentation::scene::Tuning>,
    /// Logical frame after a non-redraw step. Redraw batches are compared at each flush instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retained_frame: Option<std::sync::Arc<PresentedFrame>>,
    /// Measured layout after a non-redraw step, including changes between flushes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<crate::presentation::scene::LayoutParams>,
    /// Pointer or click hit target computed during this step, if any.
    pub hit_target: Option<HitTarget>,
    /// Virtual clock after this step.
    pub virtual_time_ms: u64,
    /// Effective display scale in thousandths and window focus after this input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_environment: Option<(u32, bool)>,
    /// Resource name and resolved identifier after a resource observation, including absence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_resource: Option<(String, Option<String>)>,
}

/// Protocol evidence for a menu opening that is not yet a presented object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PopupmenuReceipt {
    /// Session-local opening number, matching the eventual published menu.
    pub occurrence: u64,
    /// Reported grid, or `-1` for the external command line.
    pub grid: i64,
    /// Reported anchor row.
    pub row: i64,
    /// Reported anchor column.
    pub col: i64,
}

/// Complete deterministic output of replaying a [`Capture`] through [`SessionCore`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReplayRun {
    /// Effective launch tuning, absent for default launches without an override.
    /// Later tuning inputs are experiments, even before the first flush.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_tuning: Option<crate::presentation::scene::Tuning>,
    /// Initial effects from [`SessionCore::begin_launch`] when `emit_initial_attach` is `true`.
    pub initial_effects: Vec<CoreEffect>,
    /// Per-input step observations in exact order.
    pub steps: Vec<StepObservation>,
    /// Every [`PresentedFrame`] published at each `RedrawEvent::Flush` (1-indexed by `flush_index`).
    pub published_frames: Vec<PresentedFrame>,
    /// Layout inputs each published frame was last painted with, in the same order. The host
    /// paints a retained frame again whenever its layout changes, so this is the layout in
    /// effect just before the next flush, or the final one for the last frame. Empty for a
    /// capture that predates recorded layout, which then lays out at the default viewport.
    #[serde(default)]
    pub published_layout: Vec<crate::presentation::scene::LayoutParams>,
    /// Tuning values applied to the retained frame after each published frame and before the
    /// next flush, in order. Live rendering lays the retained frame out again for each, which
    /// leaves marks in presentation memory; replay applies them so its memory matches.
    #[serde(default)]
    pub tuning_transitions: Vec<Vec<crate::presentation::scene::Tuning>>,
    /// All outbound effects flattened in exact emission order.
    pub all_effects: Vec<CoreEffect>,
    /// Final presented frame at the end of the trace.
    pub final_frame: PresentedFrame,
    /// Final lifecycle kind at the end of the trace.
    pub final_lifecycle: SessionLifecycleKind,
    /// Last clipboard read observation delivered through replay, if any.
    pub last_clipboard_read: Option<Result<String, String>>,
    /// Last refused quit error observation, if any.
    pub last_quit_error: Option<String>,
}

/// Logical completion reveal at a replay observation, before any native painting.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompletionReveal {
    /// Tuning duration in milliseconds, before application of the recorded motion policy.
    pub duration_ms: u32,
    /// Opacity from 0 (invisible) to 1 (settled), also used to grow an attached insert menu.
    pub opacity: f32,
}

impl ReplayRun {
    /// One completion reveal per input step, in order. `None` means no published menu is open.
    /// An independent frame tick updates the reveal even without a new redraw or flush.
    pub fn completion_reveals(&self) -> impl Iterator<Item = Option<CompletionReveal>> + '_ {
        self.steps.iter().scan(None, |frame, step| {
            if let Some(retained) = step.retained_frame.as_deref() {
                *frame = Some(retained);
            } else if step.flushed {
                *frame = step
                    .flush_index
                    .checked_sub(1)
                    .and_then(|i| self.published_frames.get(i));
            }
            Some(
                frame
                    .filter(|f| f.popupmenu.is_some())
                    .map(|f| CompletionReveal {
                        duration_ms: f.tuning.motion_duration_ms,
                        opacity: f.menu_alpha,
                    }),
            )
        })
    }
}

/// Independent expectation verified against a [`ReplayRun`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "expect")]
pub enum Expectation {
    /// Assert exact number of published flush frames.
    FlushCount {
        /// Expected flush count.
        expected: usize,
    },
    /// Assert a node in presentation order, using a fixed headless viewport.
    AccessibleNode {
        /// One-based published frame number.
        flush: usize,
        /// Child indices starting at the application root (empty for root).
        path: Vec<usize>,
        /// Expected role, identity, state and complete subtree.
        expected: Box<crate::accessibility::Node>,
    },
    /// Like [`Expectation::AccessibleNode`], after a one-based input step. Includes observations
    /// applied to the retained frame between flushes, such as buffer metadata or a disconnect,
    /// exactly as the live view projects them.
    AccessibleNodeAfterStep {
        /// One-based input step.
        step: usize,
        /// Child indices starting at the application root (empty for root).
        path: Vec<usize>,
        /// Expected role, identity, state and complete subtree.
        expected: Box<crate::accessibility::Node>,
    },
    /// Assert cell text at a specific 1-based flush index, grid, row, and column.
    CellEquals {
        /// 1-based flush number.
        flush: usize,
        /// Grid handle.
        grid: u64,
        /// Zero-based row.
        row: u32,
        /// Zero-based column.
        col: u32,
        /// Expected UTF-8 cell text.
        expected: String,
    },
    /// Assert that `grid` is absent (e.g., destroyed) at `flush`.
    GridAbsent {
        /// 1-based flush number.
        flush: usize,
        /// Grid handle expected to be absent.
        grid: u64,
    },
    /// Assert hit-test target at a 1-based flush and screen cell coordinate.
    HitTargetAtFlush {
        /// 1-based flush number.
        flush: usize,
        /// Screen column to hit-test.
        screen_col: u32,
        /// Screen row to hit-test.
        screen_row: u32,
        /// Expected grid handle.
        expected_grid: u64,
        /// Expected grid-local row.
        expected_row: u32,
        /// Expected grid-local column.
        expected_col: u32,
        /// Expected cell text at target.
        expected_text: String,
    },
    /// Assert the target actually chosen by a pointer input, not a new hit test.
    HitTargetAtStep {
        /// Zero-based index of the pointer input in the original capture.
        step: usize,
        /// Expected target, or `None` if the input must miss.
        expected: Option<HitTarget>,
    },
    /// Assert exact lifecycle kind after a specific 0-based input step.
    LifecycleAtStep {
        /// Zero-based step index.
        step: usize,
        /// Expected lifecycle kind.
        expected: SessionLifecycleKind,
    },
    /// Assert that a specific effect was emitted at a 0-based input step.
    EffectEmittedAtStep {
        /// Zero-based step index.
        step: usize,
        /// Expected effect.
        expected: CoreEffect,
    },
    /// Assert the exact ordered sequence of all emitted effects across the replay.
    EffectSequence {
        /// Expected ordered effects.
        expected: Vec<CoreEffect>,
    },
    /// Assert optional buffer metadata present (or absent) at the end of replay.
    FinalBufferMetadata {
        /// Neovim buffer handle.
        buffer: i64,
        /// Expected metadata (`None` asserts the buffer has no metadata entry).
        expected: Option<BufferMetadata>,
    },
}

/// First divergence found when verifying a replay against expectations or another replay run.
///
/// The exact comparison fields and serialized form can contain private session data.
/// Display and Debug report the location and size of the difference, not the payload.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, Diagnostic)]
#[diagnostic(
    code(nina::replay::divergence),
    help("inspect the step or flush index above against the recorded capture and expectation")
)]
pub struct FirstDivergence {
    /// Zero-based input step index if applicable.
    pub step_index: Option<usize>,
    /// One-based flush index if applicable.
    pub flush_index: Option<usize>,
    /// Short category describing what diverged.
    pub subject: String,
    /// Expected state, cell, hit target, or effect.
    pub expected: String,
    /// Actual observed state, cell, hit target, or effect.
    pub actual: String,
}

impl fmt::Debug for FirstDivergence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl fmt::Display for FirstDivergence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("first divergence")?;
        match (self.step_index, self.flush_index) {
            (Some(step), Some(flush)) => write!(f, " at step {step}, flush {flush}")?,
            (Some(step), None) => write!(f, " at step {step}")?,
            (None, Some(flush)) => write!(f, " at flush {flush}")?,
            (None, None) => {}
        }
        // Values include arbitrary editor content, even for effects and accessibility trees.
        let offset = self
            .expected
            .bytes()
            .zip(self.actual.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        write!(
            f,
            " ({}): compared representations differ at byte {offset} \
             (expected {} bytes, got {} bytes); values hidden",
            self.subject,
            self.expected.len(),
            self.actual.len()
        )
    }
}

impl std::error::Error for FirstDivergence {}

/// Error returned when decoding a research redraw JSON fixture into a [`Capture`].
#[derive(Debug, Error, Diagnostic)]
pub enum CaptureError {
    /// Input text was not valid redraw JSON.
    #[error("invalid redraw JSON: {0}")]
    #[diagnostic(code(nina::replay::invalid_json))]
    InvalidJson(#[from] serde_json::Error),
    /// A redraw block or event had an unexpected shape.
    #[error("malformed redraw fixture: {0}")]
    #[diagnostic(code(nina::replay::malformed_fixture))]
    MalformedFixture(String),
}

/// Snake-case name of a redraw event's kind, as Nvim spells it (`popupmenu_show`, `grid_line`).
fn event_kind(event: &RedrawEvent) -> String {
    // A grid line or completion list can contain a large private payload.
    // Never format that payload just to find the event's name.
    match event {
        RedrawEvent::GridResize { .. } => "grid_resize",
        RedrawEvent::GridClear { .. } => "grid_clear",
        RedrawEvent::GridDestroy { .. } => "grid_destroy",
        RedrawEvent::GridLine { .. } => "grid_line",
        RedrawEvent::GridScroll { .. } => "grid_scroll",
        RedrawEvent::GridCursorGoto { .. } => "grid_cursor_goto",
        RedrawEvent::WinPos { .. } => "win_pos",
        RedrawEvent::WinFloatPos { .. } => "win_float_pos",
        RedrawEvent::WinHide { .. } => "win_hide",
        RedrawEvent::WinClose { .. } => "win_close",
        RedrawEvent::WinViewport { .. } => "win_viewport",
        RedrawEvent::WinViewportMargins { .. } => "win_viewport_margins",
        RedrawEvent::OptionSet { .. } => "option_set",
        RedrawEvent::DefaultColorsSet { .. } => "default_colors_set",
        RedrawEvent::HlAttrDefine { .. } => "hl_attr_define",
        RedrawEvent::HlGroupSet { .. } => "hl_group_set",
        RedrawEvent::ModeInfoSet { .. } => "mode_info_set",
        RedrawEvent::ModeChange { .. } => "mode_change",
        RedrawEvent::WinExternalPos { .. } => "win_external_pos",
        RedrawEvent::SetTitle { .. } => "set_title",
        RedrawEvent::MouseOn => "mouse_on",
        RedrawEvent::MouseOff => "mouse_off",
        RedrawEvent::Bell => "bell",
        RedrawEvent::VisualBell => "visual_bell",
        RedrawEvent::TablineUpdate { .. } => "tabline_update",
        RedrawEvent::PopupmenuShow { .. } => "popupmenu_show",
        RedrawEvent::PopupmenuSelect { .. } => "popupmenu_select",
        RedrawEvent::PopupmenuHide => "popupmenu_hide",
        RedrawEvent::BusyStart => "busy_start",
        RedrawEvent::BusyStop => "busy_stop",
        RedrawEvent::Flush => "flush",
        RedrawEvent::Unknown { name } => name.as_str(),
    }
    .to_owned()
}

/// Replays `capture` from a fresh [`SessionCore`] with zero Nvim, window, GPU, or OS queries.
pub fn replay_capture(capture: &Capture) -> ReplayRun {
    replay_with_tuning(capture, |tuning| tuning)
}

/// Replays a comparison branch without changing the capture. `override_tuning` receives
/// each recorded effective tuning in order, or the default before input for captures without
/// an explicit launch tuning. Replace only the fields under experiment so the other recorded
/// changes still take effect. Recorded host observations and ticks are consumed unchanged.
#[must_use]
pub fn replay_with_tuning<F>(capture: &Capture, override_tuning: F) -> ReplayRun
where
    F: Fn(crate::presentation::scene::Tuning) -> crate::presentation::scene::Tuning,
{
    use crate::presentation::scene::Tuning;

    let mut core = SessionCore::new(
        capture.launch_mode.clone(),
        capture.initial_columns,
        capture.initial_lines,
    );
    let mut launch_tuning = None;
    if !matches!(capture.inputs.first(), Some(CoreInput::Tuning { .. })) {
        let value = override_tuning(Tuning::default());
        if value != Tuning::default() {
            core.step(CoreInput::Tuning { value });
            launch_tuning = Some(value);
        }
    }
    let initial_effects = if capture.emit_initial_attach {
        core.begin_launch()
    } else {
        Vec::new()
    };
    let mut all_effects = initial_effects.clone();
    let mut steps = Vec::with_capacity(capture.inputs.len());
    let mut published_frames = Vec::new();
    let mut published_layout = Vec::new();
    let mut tuning_transitions: Vec<Vec<Tuning>> = Vec::new();

    for (step_index, mut input) in capture.inputs.iter().cloned().enumerate() {
        if let CoreInput::Tuning { value } = &mut input {
            *value = override_tuning(*value);
            if step_index == 0 {
                launch_tuning = Some(*value);
            }
        }
        let received = match &input {
            CoreInput::RedrawBatch { events } => events
                .iter()
                .filter(|event| !matches!(event, RedrawEvent::Flush))
                .map(event_kind)
                .collect(),
            _ => Vec::new(),
        };
        if let CoreInput::Tuning { value } = &input
            && let Some(last) = tuning_transitions.last_mut()
        {
            last.push(*value);
        }
        let mut redraw_boundaries = match &input {
            CoreInput::RedrawBatch { events } => Some(Vec::with_capacity(events.len())),
            _ => None,
        };
        let resource_name = match &input {
            CoreInput::ResourceResolution { name, .. } => Some(name.clone()),
            _ => None,
        };
        let (effects, published) = core.step_with_boundaries(input, |flush, count| {
            if let Some(boundaries) = &mut redraw_boundaries {
                boundaries.push((flush, count));
            }
        });
        all_effects.extend(effects.iter().cloned());
        let flushed = !published.is_empty();
        published_layout.extend(std::iter::repeat_n(core.layout(), published.len()));
        tuning_transitions.extend(std::iter::repeat_n(Vec::new(), published.len()));
        published_frames.extend(published);
        // Only the retained frame can still be repainted, so only its layout keeps following
        // the host. The host measures a change only after it has processed the batch, which is
        // why the layout a frame was replaced with is the one in effect before this step.
        if let Some(retained) = published_layout.last_mut() {
            *retained = core.layout();
        }
        let retained_tuning = published_frames
            .last()
            .filter(|published| published.tuning != core.presented_frame().tuning)
            .map(|_| core.presented_frame().tuning);
        let non_redraw = redraw_boundaries.is_none();
        steps.push(StepObservation {
            step_index,
            lifecycle: core.lifecycle().kind(),
            flush_index: core.presented_frame().flush_index,
            effects,
            received,
            unpublished_popupmenu: core.unpublished_popupmenu().map(|menu| PopupmenuReceipt {
                occurrence: menu.generation,
                grid: menu.grid,
                row: menu.row,
                col: menu.col,
            }),
            redraw_boundaries,
            flushed,
            retained_tuning,
            retained_frame: non_redraw.then(|| core.presented_frame_arc()),
            layout: non_redraw.then(|| core.layout()),
            hit_target: core.last_hit_target().cloned(),
            virtual_time_ms: core.virtual_time_ms(),
            window_environment: Some((
                core.environment().scale_factor_milli,
                core.environment().focused,
            )),
            observed_resource: resource_name.and_then(|name| {
                core.resources()
                    .get(&name)
                    .cloned()
                    .map(|value| (name, value))
            }),
        });
    }

    ReplayRun {
        launch_tuning,
        initial_effects,
        steps,
        published_frames,
        published_layout,
        tuning_transitions,
        all_effects,
        final_frame: core.presented_frame().clone(),
        final_lifecycle: core.lifecycle().kind(),
        last_clipboard_read: core.last_clipboard_read().cloned(),
        last_quit_error: core.last_quit_error().map(str::to_string),
    }
}

/// Checks independent [`Expectation`] items against a [`ReplayRun`], returning the first mismatch.
///
/// # Errors
/// Returns [`FirstDivergence`] for the first expectation that does not match `run`.
pub fn verify_expectations(
    run: &ReplayRun,
    expectations: &[Expectation],
) -> Result<(), FirstDivergence> {
    for exp in expectations {
        match exp {
            Expectation::FlushCount { expected } => {
                if run.published_frames.len() != *expected {
                    return Err(FirstDivergence {
                        step_index: None,
                        flush_index: Some(run.published_frames.len()),
                        subject: "flush count".to_string(),
                        expected: expected.to_string(),
                        actual: run.published_frames.len().to_string(),
                    });
                }
            }
            Expectation::AccessibleNode {
                flush,
                path,
                expected,
            } => {
                let root = accessible_tree(run, *flush)?;
                let actual = path
                    .iter()
                    .try_fold(&root, |parent, &index| parent.children.get(index));
                compare_node(*flush, &mut path.clone(), Some(expected), actual)?;
            }
            Expectation::AccessibleNodeAfterStep {
                step,
                path,
                expected,
            } => {
                let missing = || FirstDivergence {
                    step_index: step.checked_sub(1),
                    flush_index: None,
                    subject: "published frame after step".to_string(),
                    expected: format!("a frame after step {step}"),
                    actual: format!("{} steps, first publication later", run.steps.len()),
                };
                let (frame, scene, _) = scenes_at_step(run, *step).ok_or_else(missing)?;
                let root = crate::accessibility::tree(frame, &scene, None);
                let actual = path
                    .iter()
                    .try_fold(&root, |parent, &index| parent.children.get(index));
                compare_node(frame.flush_index, &mut path.clone(), Some(expected), actual)
                    .map_err(|err| FirstDivergence {
                        step_index: step.checked_sub(1),
                        ..err
                    })?;
            }
            Expectation::CellEquals {
                flush,
                grid,
                row,
                col,
                expected,
            } => {
                let frame = get_flush(run, *flush)?;
                let actual = frame.cell_text(*grid, *row, *col);
                if actual != Some(expected.as_str()) {
                    return Err(FirstDivergence {
                        step_index: None,
                        flush_index: Some(*flush),
                        subject: format!("grid {grid}, row {row}, col {col}"),
                        expected: format!("{expected:?}"),
                        actual: actual.map_or_else(|| "absent".into(), |text| format!("{text:?}")),
                    });
                }
            }
            Expectation::GridAbsent { flush, grid } => {
                let frame = get_flush(run, *flush)?;
                if frame.grids.contains_key(grid) {
                    return Err(FirstDivergence {
                        step_index: None,
                        flush_index: Some(*flush),
                        subject: format!("grid {grid} presence"),
                        expected: "absent".to_string(),
                        actual: "present".to_string(),
                    });
                }
            }
            Expectation::HitTargetAtFlush {
                flush,
                screen_col,
                screen_row,
                expected_grid,
                expected_row,
                expected_col,
                expected_text,
            } => {
                let frame = get_flush(run, *flush)?;
                let actual = frame.hit_test(*screen_col, *screen_row);
                let matches = actual.as_ref().is_some_and(|h| {
                    h.grid == *expected_grid
                        && h.row == *expected_row
                        && h.col == *expected_col
                        && h.cell_text == *expected_text
                });
                if !matches {
                    return Err(FirstDivergence {
                        step_index: None,
                        flush_index: Some(*flush),
                        subject: format!("hit_test(col={screen_col}, row={screen_row})"),
                        expected: format!(
                            "grid={expected_grid} row={expected_row} \
                             col={expected_col} text={expected_text:?}"
                        ),
                        actual: match actual {
                            Some(h) => format!(
                                "grid={} row={} col={} text={:?}",
                                h.grid, h.row, h.col, h.cell_text
                            ),
                            None => "<none>".to_string(),
                        },
                    });
                }
            }
            Expectation::HitTargetAtStep { step, expected } => {
                let observation = run.steps.get(*step);
                if observation.is_none_or(|obs| obs.hit_target != *expected) {
                    return Err(FirstDivergence {
                        step_index: Some(*step),
                        flush_index: observation
                            .map(|obs| {
                                obs.hit_target
                                    .as_ref()
                                    .map_or(obs.flush_index, |hit| hit.flush_index)
                            })
                            .filter(|f| *f > 0),
                        subject: "recorded pointer hit target".into(),
                        expected: format!("{expected:?}"),
                        actual: observation.map_or_else(
                            || "<missing step>".into(),
                            |obs| format!("{:?}", obs.hit_target),
                        ),
                    });
                }
            }
            Expectation::LifecycleAtStep { step, expected } => {
                let obs = run.steps.get(*step).ok_or_else(|| FirstDivergence {
                    step_index: Some(*step),
                    flush_index: None,
                    subject: "step index".to_string(),
                    expected: format!("step {step} present"),
                    actual: format!("only {} steps", run.steps.len()),
                })?;
                if obs.lifecycle != *expected {
                    return Err(FirstDivergence {
                        step_index: Some(*step),
                        flush_index: Some(obs.flush_index),
                        subject: "lifecycle".to_string(),
                        expected: format!("{expected:?}"),
                        actual: format!("{:?}", obs.lifecycle),
                    });
                }
            }
            Expectation::EffectEmittedAtStep { step, expected } => {
                let obs = run.steps.get(*step).ok_or_else(|| FirstDivergence {
                    step_index: Some(*step),
                    flush_index: None,
                    subject: "step index".to_string(),
                    expected: format!("step {step} present"),
                    actual: format!("only {} steps", run.steps.len()),
                })?;
                if !obs.effects.contains(expected) {
                    return Err(FirstDivergence {
                        step_index: Some(*step),
                        flush_index: Some(obs.flush_index),
                        subject: "emitted effect".to_string(),
                        expected: format!("{expected:?}"),
                        actual: format!("{:?}", obs.effects),
                    });
                }
            }
            Expectation::EffectSequence { expected } => {
                let len = expected.len().max(run.all_effects.len());
                for idx in 0..len {
                    if expected.get(idx) != run.all_effects.get(idx) {
                        return Err(FirstDivergence {
                            step_index: None,
                            flush_index: None,
                            subject: format!("effect sequence index {idx}"),
                            expected: format!("{:?}", expected.get(idx)),
                            actual: format!("{:?}", run.all_effects.get(idx)),
                        });
                    }
                }
            }
            Expectation::FinalBufferMetadata { buffer, expected } => {
                let actual = run.final_frame.buffer_metadata.get(buffer).cloned();
                if actual != *expected {
                    return Err(FirstDivergence {
                        step_index: None,
                        flush_index: Some(run.final_frame.flush_index),
                        subject: format!("buffer {buffer} metadata"),
                        expected: format!("{expected:?}"),
                        actual: format!("{actual:?}"),
                    });
                }
            }
        }
    }
    Ok(())
}

fn compare_node(
    flush: usize,
    path: &mut Vec<usize>,
    expected: Option<&crate::accessibility::Node>,
    actual: Option<&crate::accessibility::Node>,
) -> Result<(), FirstDivergence> {
    let id = expected.or(actual).map(|node| node.id);
    let mismatch = |field: &str, expected: String, actual: String| FirstDivergence {
        step_index: None,
        flush_index: Some(flush),
        subject: format!("accessibility node {path:?} {id:?}: {field}"),
        expected,
        actual,
    };
    let (Some(left), Some(right)) = (expected, actual) else {
        return Err(mismatch(
            "presence",
            expected.is_some().to_string(),
            actual.is_some().to_string(),
        ));
    };
    macro_rules! fields {
        ($($field:ident),+) => {$(
            if left.$field != right.$field {
                return Err(mismatch(
                    stringify!($field),
                    format!("{:?}", left.$field),
                    format!("{:?}", right.$field),
                ));
            }
        )+};
    }
    fields!(
        id,
        role,
        name,
        description,
        selected,
        modified,
        count,
        active,
        omitted_cells
    );
    if left.value != right.value {
        let offset = left
            .value
            .bytes()
            .zip(right.value.bytes())
            .position(|(a, b)| a != b)
            .unwrap_or(left.value.len().min(right.value.len()));
        return Err(mismatch(
            &format!("text at byte {offset}"),
            "matching text".into(),
            "different text".into(),
        ));
    }
    if left.styles != right.styles {
        return Err(mismatch(
            "styles",
            "matching ranges".into(),
            "different ranges".into(),
        ));
    }
    for i in 0..left.children.len().max(right.children.len()) {
        path.push(i);
        compare_node(flush, path, left.children.get(i), right.children.get(i))?;
        path.pop();
    }
    Ok(())
}

/// Rebuilds the displayed scene at a one-based input step with this run's own presentation
/// history. Returns `None` before the first publication or for a step outside the run.
#[must_use]
pub fn scene_at_step(
    run: &ReplayRun,
    step: usize,
) -> Option<(
    &PresentedFrame,
    crate::presentation::scene::PresentationScene,
)> {
    let (frame, scene, _, _) = rebuild_scene_at_step(run, step)?;
    Some((frame, scene))
}

/// Rebuilds the displayed and launch-baseline scenes at a one-based input step.
/// The launch baseline relays out the displayed frame, not an independent replay branch.
///
/// Applies measured layouts and retained frame changes in observation order, without
/// using the final layout of a flush or exposing redraw data that has not been published.
/// Returns `None` before the first publication or for a step outside the run.
#[must_use]
pub fn scenes_at_step(
    run: &ReplayRun,
    step: usize,
) -> Option<(
    &PresentedFrame,
    crate::presentation::scene::PresentationScene,
    crate::presentation::scene::PresentationScene,
)> {
    use crate::presentation::scene::PresentationScene;

    let (frame, scene, mut memory, layout) = rebuild_scene_at_step(run, step)?;
    let mut baseline = scene.clone();
    PresentationScene::build_into(
        frame,
        &mut memory,
        observed_scene_params(frame, layout).with_tuning(run.launch_tuning.unwrap_or_default()),
        &mut baseline,
    );
    Some((frame, scene, baseline))
}

fn observed_scene_params(
    frame: &PresentedFrame,
    layout: crate::presentation::scene::LayoutParams,
) -> crate::presentation::scene::SceneParams {
    let mut params = layout.scene_params(None);
    params.os_reduce_motion = frame.feedback.reduce_motion;
    params.pending_redraw_backlog = frame.feedback.backlog;
    params
}

fn rebuild_scene_at_step(
    run: &ReplayRun,
    step: usize,
) -> Option<(
    &PresentedFrame,
    crate::presentation::scene::PresentationScene,
    crate::presentation::scene::PresentationMemory,
    crate::presentation::scene::LayoutParams,
)> {
    use crate::presentation::scene::{LayoutParams, PresentationMemory, PresentationScene};

    let mut memory = PresentationMemory::new();
    let mut layout = LayoutParams::default();
    let mut shown = None;
    let mut scene = None;
    let mut published = 0;
    let mut show = |frame: &PresentedFrame, layout| {
        let params = observed_scene_params(frame, layout);
        if let Some(scene) = &mut scene {
            PresentationScene::build_into(frame, &mut memory, params, scene);
        } else {
            scene = Some(PresentationScene::build(frame, &mut memory, params));
        }
    };
    for observation in run.steps.get(..step)? {
        let previous_layout = layout;
        layout = observation.layout.unwrap_or(layout);
        for frame in run
            .published_frames
            .get(published..observation.flush_index)?
        {
            show(frame, layout);
            shown = Some(frame);
        }
        published = observation.flush_index;
        if let Some(frame) = observation
            .retained_frame
            .as_deref()
            .filter(|f| f.flush_index > 0)
        {
            if shown.is_none_or(|old| !std::ptr::eq(old, frame)) || layout != previous_layout {
                show(frame, layout);
            }
            shown = Some(frame);
        }
    }
    Some((shown?, scene?, memory, layout))
}

/// Scenes for every published flush of `run`, each built with the tuning recorded on that
/// frame and the presentation memory carried across flushes exactly as a live session does.
///
/// Live inspection and the development replay view resolve identical geometry from this.
pub fn scenes_for(run: &ReplayRun) -> Vec<crate::presentation::scene::PresentationScene> {
    use crate::presentation::scene::{PresentationMemory, PresentationScene};
    let mut memory = PresentationMemory::new();
    let mut scenes = Vec::with_capacity(run.published_frames.len());
    let Some(first) = run.published_frames.first() else {
        return scenes;
    };
    let mut scratch =
        PresentationScene::build(first, &mut memory, params_for(&run.published_layout, 0));
    scenes.push(scratch.clone());
    apply_transitions(
        first,
        &run.tuning_transitions,
        0,
        &run.published_layout,
        &mut memory,
        &mut scratch,
    );
    for (index, frame) in run.published_frames[1..].iter().enumerate() {
        let params = params_for(&run.published_layout, index + 1);
        PresentationScene::build_into(frame, &mut memory, params, &mut scratch);
        scenes.push(scratch.clone());
        apply_transitions(
            frame,
            &run.tuning_transitions,
            index + 1,
            &run.published_layout,
            &mut memory,
            &mut scratch,
        );
    }
    scenes
}

/// Lays the retained frame out again for each tuning change made before the next flush, as the
/// live view does, so presentation memory carries the same marks.
fn apply_transitions(
    frame: &PresentedFrame,
    transitions: &[Vec<crate::presentation::scene::Tuning>],
    index: usize,
    layout: &[crate::presentation::scene::LayoutParams],
    memory: &mut crate::presentation::scene::PresentationMemory,
    scratch: &mut crate::presentation::scene::PresentationScene,
) {
    use crate::presentation::scene::PresentationScene;
    let params = params_for(layout, index);
    for tuning in transitions.get(index).into_iter().flatten() {
        PresentationScene::build_into(frame, memory, params.with_tuning(*tuning), scratch);
    }
}

/// Scene parameters for the frame at `index`: its recorded layout, or the default viewport when
/// the capture did not record one.
fn params_for(
    layout: &[crate::presentation::scene::LayoutParams],
    index: usize,
) -> crate::presentation::scene::SceneParams {
    layout
        .get(index)
        .copied()
        .unwrap_or_default()
        .scene_params(None)
}

/// Lays the frame published at `flush` (1-based) out again with `tuning`, carrying the
/// presentation memory that produced the recorded scene.
///
/// Replay keeps presentation memory across frames: float roles pinned by handle history, the
/// widest popupmenu, scroll offsets. A fresh layout could differ from what the session showed
/// for reasons other than `tuning`; this differs only by it. `frames` is
/// [`ReplayRun::published_frames`] in order, `layout` its [`ReplayRun::published_layout`] and
/// `transitions` its [`ReplayRun::tuning_transitions`]; a `flush` beyond them lays out the last
/// frame, and `None` means nothing was published.
#[must_use]
pub fn scene_with_tuning(
    frames: &[PresentedFrame],
    layout: &[crate::presentation::scene::LayoutParams],
    transitions: &[Vec<crate::presentation::scene::Tuning>],
    flush: usize,
    tuning: crate::presentation::scene::Tuning,
) -> Option<crate::presentation::scene::PresentationScene> {
    let count = flush.max(1).min(frames.len());
    let (last, earlier) = frames.get(..count)?.split_last()?;
    Some(scene_for_last(
        earlier,
        last,
        layout,
        transitions,
        Some(tuning),
    ))
}

fn scene_for_last(
    earlier: &[PresentedFrame],
    last: &PresentedFrame,
    layout: &[crate::presentation::scene::LayoutParams],
    transitions: &[Vec<crate::presentation::scene::Tuning>],
    tuning: Option<crate::presentation::scene::Tuning>,
) -> crate::presentation::scene::PresentationScene {
    use crate::presentation::scene::{PresentationMemory, PresentationScene};
    let mut memory = PresentationMemory::new();
    let mut params = params_for(layout, earlier.len());
    params.tuning = tuning;
    let Some((first, rest)) = earlier.split_first() else {
        return PresentationScene::build(last, &mut memory, params);
    };
    let mut scratch = PresentationScene::build(first, &mut memory, params_for(layout, 0));
    apply_transitions(first, transitions, 0, layout, &mut memory, &mut scratch);
    for (index, frame) in rest.iter().enumerate() {
        let params = params_for(layout, index + 1);
        PresentationScene::build_into(frame, &mut memory, params, &mut scratch);
        apply_transitions(
            frame,
            transitions,
            index + 1,
            layout,
            &mut memory,
            &mut scratch,
        );
    }
    PresentationScene::build_into(last, &mut memory, params, &mut scratch);
    scratch
}

/// Rebuilds the semantic tree at a one-based flush using its recorded layout and presentation
/// history. Captures without layout use the default 1200 × 700 viewport and cell metrics.
///
/// # Errors
/// Returns a divergence for a missing flush.
pub fn accessible_tree(
    run: &ReplayRun,
    flush: usize,
) -> Result<crate::accessibility::Node, FirstDivergence> {
    let frame = get_flush(run, flush)?;
    let scene = scene_for_last(
        &run.published_frames[..flush - 1],
        frame,
        &run.published_layout,
        &run.tuning_transitions,
        None,
    );
    Ok(crate::accessibility::tree(frame, &scene, None))
}

/// Rebuilds the semantic tree the live view projects after a one-based input step.
///
/// Unlike [`accessible_tree`], this includes observations that repaint the retained frame
/// without a flush, such as buffer metadata, split buffers or a disconnect. Returns `None`
/// before the first publication or for a step outside the run.
#[must_use]
pub fn accessible_tree_after_step(
    run: &ReplayRun,
    step: usize,
) -> Option<crate::accessibility::Node> {
    let (frame, scene, _) = scenes_at_step(run, step)?;
    Some(crate::accessibility::tree(frame, &scene, None))
}

fn get_flush(run: &ReplayRun, flush: usize) -> Result<&PresentedFrame, FirstDivergence> {
    if flush == 0 || flush > run.published_frames.len() {
        return Err(FirstDivergence {
            step_index: None,
            flush_index: Some(flush),
            subject: "flush index".to_string(),
            expected: format!("flush {flush} present"),
            actual: format!("only {} flushes", run.published_frames.len()),
        });
    }
    Ok(&run.published_frames[flush - 1])
}

/// Splits every [`CoreInput::RedrawBatch`] into single-event batches while preserving
/// exact event order, flush boundaries, and all non-redraw inputs.
pub fn rebatch_redraws_single_event(capture: &Capture) -> Capture {
    let mut inputs = Vec::new();
    for input in &capture.inputs {
        match input {
            CoreInput::RedrawBatch { events } => {
                for ev in events {
                    inputs.push(CoreInput::RedrawBatch {
                        events: vec![ev.clone()],
                    });
                }
            }
            other => inputs.push(other.clone()),
        }
    }
    let mut out = capture.clone();
    out.inputs = inputs;
    out
}

/// Coalesces consecutive [`CoreInput::RedrawBatch`] inputs up to each `Flush` boundary
/// without reordering across user actions, ticks, or async completions.
pub fn rebatch_redraws_by_flush(capture: &Capture) -> Capture {
    let mut inputs = Vec::new();
    let mut acc: Vec<RedrawEvent> = Vec::new();

    for input in &capture.inputs {
        match input {
            CoreInput::RedrawBatch { events } => {
                for ev in events {
                    let is_flush = matches!(ev, RedrawEvent::Flush);
                    acc.push(ev.clone());
                    if is_flush {
                        inputs.push(CoreInput::RedrawBatch {
                            events: std::mem::take(&mut acc),
                        });
                    }
                }
            }
            other => {
                if !acc.is_empty() {
                    inputs.push(CoreInput::RedrawBatch {
                        events: std::mem::take(&mut acc),
                    });
                }
                inputs.push(other.clone());
            }
        }
    }
    if !acc.is_empty() {
        inputs.push(CoreInput::RedrawBatch { events: acc });
    }

    let mut out = capture.clone();
    out.inputs = inputs;
    out
}

// A transport batch is not an observation point. Align individual redraw events
// and other inputs, retaining the original step for diagnostics.
fn observations(
    run: &ReplayRun,
) -> impl Iterator<Item = (&StepObservation, usize, Option<&[CoreEffect]>)> {
    run.steps.iter().flat_map(|step| {
        let mut start = 0;
        let boundaries = step.redraw_boundaries.as_deref();
        (0..boundaries.map_or(1, <[_]>::len)).map(move |i| {
            let (flush, end) = boundaries.map_or((step.flush_index, step.effects.len()), |b| b[i]);
            let effects = step.effects.get(start..end);
            start = end;
            (step, flush, effects)
        })
    })
}

/// Compare observable results in event order, independent of redraw batch boundaries.
/// Diagnostics refer to the original capture's input step and the published flush.
///
/// # Errors
/// Returns [`FirstDivergence`] on the first frame, effect, or lifecycle difference.
pub fn compare_observable_runs(
    expected: &ReplayRun,
    actual: &ReplayRun,
) -> Result<(), FirstDivergence> {
    if expected.initial_effects != actual.initial_effects {
        return Err(FirstDivergence {
            step_index: None,
            flush_index: None,
            subject: "initial effects".into(),
            expected: format!("{:?}", expected.initial_effects),
            actual: format!("{:?}", actual.initial_effects),
        });
    }
    let mut left = observations(expected);
    let mut right = observations(actual);
    let mut compared_flush = 0;
    for event in 0.. {
        let (a, b) = (left.next(), right.next());
        let (Some((before, flush, effects)), Some((after, other_flush, other_effects))) = (a, b)
        else {
            if a.is_none() && b.is_none() {
                break;
            }
            return Err(FirstDivergence {
                step_index: a.or(b).map(|(step, _, _)| step.step_index),
                flush_index: None,
                subject: format!("event {event}"),
                expected: format!("present={}", a.is_some()),
                actual: format!("present={}", b.is_some()),
            });
        };
        let mismatch = |subject: &str, expected: String, actual: String| FirstDivergence {
            step_index: Some(before.step_index),
            flush_index: (flush > 0).then_some(flush),
            subject: format!("{subject} at event {event}"),
            expected,
            actual,
        };
        if flush != other_flush {
            return Err(mismatch(
                "flush",
                flush.to_string(),
                other_flush.to_string(),
            ));
        }
        if flush != compared_flush
            && let Some(idx) = flush.checked_sub(1)
        {
            let ef = expected.published_frames.get(idx);
            let af = actual.published_frames.get(idx);
            if ef != af {
                return Err(mismatch(
                    "published frame",
                    format!("{ef:?}"),
                    format!("{af:?}"),
                ));
            }
            compared_flush = flush;
        }
        if before.hit_target != after.hit_target {
            return Err(mismatch(
                "hit target",
                format!("{:?}", before.hit_target),
                format!("{:?}", after.hit_target),
            ));
        }
        if effects.is_none() || effects != other_effects {
            return Err(mismatch(
                "emitted effects",
                format!("{effects:?}"),
                format!("{other_effects:?}"),
            ));
        }
        if before.layout != after.layout {
            return Err(mismatch(
                "layout",
                format!("{:?}", before.layout),
                format!("{:?}", after.layout),
            ));
        }
        if before.retained_frame != after.retained_frame {
            return Err(mismatch(
                "retained frame",
                format!("{:?}", before.retained_frame),
                format!("{:?}", after.retained_frame),
            ));
        }
        if before.window_environment != after.window_environment {
            return Err(mismatch(
                "window environment",
                format!("{:?}", before.window_environment),
                format!("{:?}", after.window_environment),
            ));
        }
        if before.observed_resource != after.observed_resource {
            return Err(mismatch(
                "resource resolution",
                format!("{:?}", before.observed_resource),
                format!("{:?}", after.observed_resource),
            ));
        }
        let state = |s: &StepObservation| (s.lifecycle, s.virtual_time_ms);
        if state(before) != state(after) {
            return Err(mismatch(
                "lifecycle or clock",
                format!("{:?}", state(before)),
                format!("{:?}", state(after)),
            ));
        }
    }

    if expected.published_frames.len() != actual.published_frames.len() {
        return Err(FirstDivergence {
            step_index: None,
            flush_index: Some(
                expected
                    .published_frames
                    .len()
                    .min(actual.published_frames.len())
                    + 1,
            ),
            subject: "published frame count".into(),
            expected: expected.published_frames.len().to_string(),
            actual: actual.published_frames.len().to_string(),
        });
    }
    let effect_count = expected.all_effects.len().max(actual.all_effects.len());
    for i in 0..effect_count {
        if expected.all_effects.get(i) != actual.all_effects.get(i) {
            return Err(FirstDivergence {
                step_index: None,
                flush_index: None,
                subject: format!("emitted effect index {i}"),
                expected: format!("{:?}", expected.all_effects.get(i)),
                actual: format!("{:?}", actual.all_effects.get(i)),
            });
        }
    }

    if expected.final_lifecycle != actual.final_lifecycle {
        return Err(FirstDivergence {
            step_index: None,
            flush_index: Some(actual.final_frame.flush_index),
            subject: "final lifecycle".to_string(),
            expected: format!("{:?}", expected.final_lifecycle),
            actual: format!("{:?}", actual.final_lifecycle),
        });
    }

    if expected.final_frame != actual.final_frame {
        return Err(FirstDivergence {
            step_index: None,
            flush_index: Some(actual.final_frame.flush_index),
            subject: "final frame".to_string(),
            expected: format!("{:?}", expected.final_frame),
            actual: format!("{:?}", actual.final_frame),
        });
    }

    Ok(())
}

/// Verifies that replaying `capture` twice, as single-event redraw chunks, and as
/// flush-coalesced chunks all produce identical published frames and outbound effects.
///
/// # Errors
/// Returns [`FirstDivergence`] if repeated replay or redraw rebatching changes any observable frame or effect.
pub fn verify_determinism_and_rebatch_invariance(
    capture: &Capture,
) -> Result<ReplayRun, FirstDivergence> {
    let run1 = replay_capture(capture);
    let run2 = replay_capture(capture);
    compare_observable_runs(&run1, &run2)?;

    let single = rebatch_redraws_single_event(capture);
    let run_single = replay_capture(&single);
    compare_observable_runs(&run1, &run_single)?;

    let coalesced = rebatch_redraws_by_flush(capture);
    let run_coalesced = replay_capture(&coalesced);
    compare_observable_runs(&run1, &run_coalesced)?;

    Ok(run1)
}

/// Converts the canonical research text-grid JSON fixture (`split-wide-grid.json`) into a
/// [`Capture`] so it can be replayed through [`SessionCore`].
///
/// # Errors
/// Returns [`CaptureError`] if `json_text` is invalid JSON or any redraw entry is malformed.
pub fn capture_from_research_redraw_json(
    json_text: &str,
    provenance: impl Into<String>,
) -> Result<Capture, CaptureError> {
    let blocks: Vec<Vec<serde_json::Value>> = serde_json::from_str(json_text)?;

    let mut events = Vec::new();
    for block in blocks {
        let name = block
            .first()
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| {
                CaptureError::MalformedFixture("redraw block missing event name".into())
            })?;
        for args in block.iter().skip(1) {
            let arr = args.as_array().ok_or_else(|| {
                CaptureError::MalformedFixture(format!("event `{name}` arguments must be an array"))
            })?;
            match name {
                "grid_resize" => {
                    let grid = req_u64(arr, 0, name)?;
                    let width = req_u32(arr, 1, name)?;
                    let height = req_u32(arr, 2, name)?;
                    events.push(RedrawEvent::GridResize {
                        grid,
                        width,
                        height,
                    });
                }
                "grid_clear" => {
                    let grid = req_u64(arr, 0, name)?;
                    events.push(RedrawEvent::GridClear { grid });
                }
                "grid_destroy" => {
                    let grid = req_u64(arr, 0, name)?;
                    events.push(RedrawEvent::GridDestroy { grid });
                }
                "grid_line" => {
                    let grid = req_u64(arr, 0, name)?;
                    let row = req_u32(arr, 1, name)?;
                    let col_start = req_u32(arr, 2, name)?;
                    let raw_cells = arr
                        .get(3)
                        .and_then(serde_json::Value::as_array)
                        .ok_or_else(|| {
                            CaptureError::MalformedFixture("grid_line missing cells array".into())
                        })?;
                    let mut cells = Vec::with_capacity(raw_cells.len());
                    for cell in raw_cells {
                        let c = cell.as_array().ok_or_else(|| {
                            CaptureError::MalformedFixture("grid_line cell must be array".into())
                        })?;
                        let text = c
                            .first()
                            .and_then(serde_json::Value::as_str)
                            .ok_or_else(|| {
                                CaptureError::MalformedFixture("grid_line cell missing text".into())
                            })?
                            .to_string();
                        let hl_id = c.get(1).and_then(serde_json::Value::as_u64);
                        let repeat = match c.get(2).and_then(serde_json::Value::as_u64) {
                            Some(n) => u32::try_from(n).map_err(|_| {
                                CaptureError::MalformedFixture(format!(
                                    "grid_line repeat {n} exceeds u32"
                                ))
                            })?,
                            None => 1,
                        };
                        cells.push(GridLineCell {
                            text,
                            hl_id,
                            repeat,
                        });
                    }
                    let wrap = arr
                        .get(4)
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false);
                    events.push(RedrawEvent::GridLine {
                        grid,
                        row,
                        col_start,
                        cells,
                        wrap,
                    });
                }
                "flush" => events.push(RedrawEvent::Flush),
                other => events.push(RedrawEvent::Unknown {
                    name: other.to_string(),
                }),
            }
        }
    }

    Ok(Capture {
        schema_version: CAPTURE_SCHEMA_VERSION,
        nina_version: crate::VERSION.to_string(),
        nvim_version: Some(NvimVersion::new(0, 13, 0, false)),
        config_identity: "clean+ui2".to_string(),
        fixture_provenance: provenance.into(),
        launch_mode: LaunchMode::Owned {
            executable: None,
            args: vec!["--clean".to_string()],
        },
        initial_columns: 80,
        initial_lines: 24,
        emit_initial_attach: false,
        inputs: vec![CoreInput::RedrawBatch { events }],
    })
}

fn req_u64(arr: &[serde_json::Value], idx: usize, event: &str) -> Result<u64, CaptureError> {
    arr.get(idx)
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| {
            CaptureError::MalformedFixture(format!(
                "event `{event}` missing integer at index {idx}"
            ))
        })
}

fn req_u32(arr: &[serde_json::Value], idx: usize, event: &str) -> Result<u32, CaptureError> {
    let val = req_u64(arr, idx, event)?;
    u32::try_from(val).map_err(|_| {
        CaptureError::MalformedFixture(format!(
            "event `{event}` integer {val} at index {idx} exceeds u32"
        ))
    })
}

#[cfg(test)]
mod interline_cases;
#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{BufferEntry, TabEntry};
    use crate::state::{
        AsyncCompletion, BufferMetadata, DisconnectCause, MetadataTarget, RetryOffer,
        SystemBackground, UserAction,
    };

    pub(super) fn active_owned_prefix() -> Vec<CoreInput> {
        vec![
            CoreInput::AsyncCompletion {
                completion: AsyncCompletion::UiAttached,
            },
            CoreInput::AsyncCompletion {
                completion: AsyncCompletion::EligibilityChecked {
                    version: NvimVersion::new(0, 13, 0, false),
                    ui2: crate::protocol::Ui2ProbeStatus::Active,
                },
            },
        ]
    }

    #[test]
    fn repeated_line_shares_storage_until_text_or_inherited_highlights_change() {
        let mut core = SessionCore::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
        );
        for input in active_owned_prefix() {
            core.step(input);
        }
        let line = |hl, text: &str| RedrawEvent::GridLine {
            grid: 3,
            row: 0,
            col_start: 1,
            wrap: false,
            cells: vec![
                GridLineCell {
                    text: "界".into(),
                    hl_id: Some(5),
                    repeat: 1,
                },
                GridLineCell {
                    text: String::new(),
                    hl_id: None,
                    repeat: 1,
                },
                GridLineCell {
                    text: "ignored".into(),
                    hl_id: Some(hl),
                    repeat: 0,
                },
                GridLineCell {
                    text: text.into(),
                    hl_id: None,
                    repeat: u32::MAX,
                },
            ],
        };
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::GridResize {
                    grid: 3,
                    width: 5,
                    height: 1,
                },
                line(7, "x"),
                RedrawEvent::Flush,
            ],
        });
        let first = core.presented_frame_arc();
        core.step(CoreInput::RedrawBatch {
            events: vec![line(7, "x"), RedrawEvent::Flush],
        });
        let second = core.presented_frame_arc();
        assert_eq!(second.flush_index, first.flush_index + 1);
        assert!(std::sync::Arc::ptr_eq(&first.grids[&3], &second.grids[&3]));
        core.step(CoreInput::RedrawBatch {
            events: vec![line(9, "x"), RedrawEvent::Flush],
        });
        let third = core.presented_frame_arc();
        assert_eq!(first.grids[&3].cell(0, 4).unwrap().hl_id, 7);
        assert_eq!(third.grids[&3].cell(0, 4).unwrap().hl_id, 9);
        core.step(CoreInput::RedrawBatch {
            events: vec![line(9, "y"), RedrawEvent::Flush],
        });
        assert_eq!(third.cell_text(3, 0, 4), Some("x"));
        assert_eq!(core.presented_frame().cell_text(3, 0, 4), Some("y"));
    }

    #[test]
    fn startup_observes_new_floats_once_per_flush_across_redraw_chunks() {
        let mut recorder = Recorder::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
            "startup",
            "floats",
        );
        recorder.record(CoreInput::AsyncCompletion {
            completion: AsyncCompletion::UiAttached,
        });
        let float = |grid, win| RedrawEvent::WinFloatPos {
            grid,
            win,
            anchor: "NW".into(),
            anchor_grid: 1,
            anchor_row: 2.0,
            anchor_col: 4.0,
            focusable: true,
            zindex: 50,
            compindex: None,
            screen_row: None,
            screen_col: None,
        };
        recorder.record(CoreInput::RedrawBatch {
            events: vec![
                float(3, 1001),
                float(4, 1002),
                RedrawEvent::Flush,
                float(5, 1003),
                RedrawEvent::Flush,
            ],
        });
        let run = verify_determinism_and_rebatch_invariance(&recorder.finish()).unwrap();
        assert_eq!(
            run.all_effects
                .iter()
                .filter(|e| matches!(e, CoreEffect::ObserveUi2 { subscribe: false }))
                .count(),
            2
        );
    }

    #[test]
    fn desktop_appearance_respects_session_ownership_and_high_contrast() {
        let modes = [
            (
                LaunchMode::Owned {
                    executable: None,
                    args: vec![],
                },
                true,
            ),
            (
                LaunchMode::Attach {
                    endpoint: "shared.sock".into(),
                },
                false,
            ),
        ];
        for (mode, owned) in modes {
            let mut recorder = Recorder::new(mode, 80, 24, "contrast", "test");
            recorder.record(CoreInput::HighContrast { enabled: true });
            recorder.record(CoreInput::SystemBackground {
                background: Some(SystemBackground::Light),
            });
            for input in active_owned_prefix() {
                recorder.record(input);
            }
            recorder.record(CoreInput::SystemBackground {
                background: Some(SystemBackground::Dark),
            });
            recorder.record(CoreInput::HighContrast { enabled: false });
            let replay = replay_capture(&recorder.finish());
            let requests: Vec<_> = replay
                .steps
                .iter()
                .flat_map(|step| {
                    step.effects.iter().filter_map(|effect| match effect {
                        CoreEffect::SyncBackground { background } => {
                            Some((step.step_index, *background))
                        }
                        _ => None,
                    })
                })
                .collect();
            if owned {
                assert_eq!(requests, [(5, SystemBackground::Dark)]);
            } else {
                assert_eq!(requests, []);
            }
        }
    }

    #[test]
    fn reports_transient_frame_and_layout_divergences_between_flushes() {
        use crate::presentation::scene::LayoutParams;

        let mut recorder = Recorder::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
            "clean",
            "transient host observations",
        );
        recorder.record(CoreInput::RedrawBatch {
            events: vec![RedrawEvent::Flush],
        });
        for (reduce_motion, width) in [(true, 321.0), (false, 640.0)] {
            recorder.record(CoreInput::EnvironmentChange {
                scale_factor_milli: 1000,
                focused: true,
                reduce_motion,
            });
            recorder.record(CoreInput::Presentation {
                layout: LayoutParams {
                    viewport_width_px: width,
                    ..LayoutParams::default()
                },
            });
        }
        let capture = recorder.finish();
        let expected = verify_determinism_and_rebatch_invariance(&capture).unwrap();
        assert!(
            expected.steps[1]
                .retained_frame
                .as_ref()
                .unwrap()
                .feedback
                .reduce_motion
        );
        assert_eq!(expected.steps[2].layout.unwrap().viewport_width_px, 321.0);
        let mut altered = capture.clone();
        let CoreInput::EnvironmentChange { reduce_motion, .. } = &mut altered.inputs[1] else {
            panic!("expected a host environment observation");
        };
        *reduce_motion = false;
        let actual = replay_capture(&altered);
        assert_eq!(expected.published_frames, actual.published_frames);
        assert_eq!(expected.final_frame, actual.final_frame);
        let divergence = compare_observable_runs(&expected, &actual).unwrap_err();
        assert_eq!(divergence.step_index, Some(1));
        assert!(divergence.subject.starts_with("retained frame"));

        let mut altered = capture.clone();
        let CoreInput::EnvironmentChange {
            scale_factor_milli, ..
        } = &mut altered.inputs[1]
        else {
            panic!("expected a host environment observation");
        };
        *scale_factor_milli = 1500;
        let actual = replay_capture(&altered);
        assert_eq!(actual.steps[1].window_environment, Some((1500, true)));
        let divergence = compare_observable_runs(&expected, &actual).unwrap_err();
        assert_eq!(divergence.step_index, Some(1));
        assert!(divergence.subject.starts_with("window environment"));

        let mut altered = capture;
        let CoreInput::Presentation { layout } = &mut altered.inputs[2] else {
            panic!("expected a host layout observation");
        };
        layout.viewport_width_px = 999.0;
        let actual = replay_capture(&altered);
        assert_eq!(expected.published_layout, actual.published_layout);
        let divergence = compare_observable_runs(&expected, &actual).unwrap_err();
        assert_eq!(divergence.step_index, Some(2));
        assert!(divergence.subject.starts_with("layout"));
    }

    #[test]
    fn reports_transient_resource_divergence_without_resolving_local_fonts() {
        let mut recorder = Recorder::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
            "clean",
            "font observations",
        );
        for resolved in [Some("Synthetic Font".into()), None] {
            recorder.record(CoreInput::ResourceResolution {
                name: "guifontwide".into(),
                resolved,
            });
        }
        let mut capture = recorder.finish();
        let expected = verify_determinism_and_rebatch_invariance(&capture).unwrap();
        assert_eq!(
            expected.steps[0].observed_resource,
            Some(("guifontwide".into(), Some("Synthetic Font".into())))
        );
        assert_eq!(
            expected.steps[1].observed_resource,
            Some(("guifontwide".into(), None))
        );
        let CoreInput::ResourceResolution { resolved, .. } = &mut capture.inputs[0] else {
            unreachable!()
        };
        *resolved = None;
        let actual = replay_capture(&capture);
        let divergence = compare_observable_runs(&expected, &actual).unwrap_err();
        assert_eq!(divergence.step_index, Some(0));
        assert!(divergence.subject.starts_with("resource resolution"));
    }

    #[test]
    fn accessible_completion_matches_the_recorded_viewport() {
        use crate::accessibility::{Id, Node, Role};
        use crate::presentation::scene::{CellMetrics, LayoutParams};
        use crate::protocol::PopupmenuItem;

        let mut recorder = Recorder::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
            "clean",
            "completion viewport regression",
        );
        for input in active_owned_prefix() {
            recorder.record(input);
        }
        recorder.record(CoreInput::RedrawBatch {
            events: vec![RedrawEvent::Flush],
        });
        recorder.record(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::PopupmenuShow {
                    items: (0..10)
                        .map(|index| PopupmenuItem {
                            word: format!("choice {index}"),
                            kind: String::new(),
                            menu: String::new(),
                            info: String::new(),
                        })
                        .collect(),
                    selected: 8,
                    row: 0,
                    col: 0,
                    grid: 1,
                },
                RedrawEvent::Flush,
            ],
        });
        let without_layout = recorder.finish();
        let expect_options = |visible: std::ops::Range<usize>| Expectation::AccessibleNode {
            flush: 2,
            // No tab cards: only the buffer list precedes completion.
            path: vec![1],
            expected: Box::new(Node {
                id: Id::Completion,
                role: Role::ListBox,
                name: "Completion, 10 items".into(),
                description: None,
                value: String::new(),
                styles: vec![],
                omitted_cells: 0,
                selected: None,
                modified: None,
                count: Some(10),
                active: Some(Id::Item(8)),
                children: visible
                    .map(|index| Node {
                        id: Id::Item(index),
                        role: Role::Option,
                        name: format!("choice {index}"),
                        description: None,
                        value: String::new(),
                        styles: vec![],
                        omitted_cells: 0,
                        selected: Some(index == 8),
                        modified: None,
                        count: None,
                        active: None,
                        children: vec![],
                    })
                    .collect(),
            }),
        };
        let fallback = replay_capture(&without_layout);
        verify_expectations(&fallback, &[expect_options(0..10)]).unwrap();

        for (height, visible) in [(106.0, 6..9), (300.0, 0..10)] {
            let mut capture = without_layout.clone();
            let popup_step = capture.inputs.len() - 1;
            capture.inputs.insert(
                popup_step,
                CoreInput::Presentation {
                    layout: LayoutParams {
                        viewport_height_px: height,
                        metrics: CellMetrics {
                            cell_width: 12.0,
                            line_height: 24.0,
                        },
                        ..LayoutParams::default()
                    },
                },
            );
            let run = replay_capture(&capture);
            verify_expectations(&run, &[expect_options(visible)]).unwrap();
        }
    }

    #[test]
    fn captured_contrast_overrides_colors_only_until_disabled() {
        use crate::presentation::sidebar::SidebarTheme;
        use crate::protocol::OptionValue;
        let mut recorder = Recorder::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
            "contrast",
            "palette roundtrip",
        );
        for input in active_owned_prefix() {
            recorder.record(input);
        }
        recorder.record(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::DefaultColorsSet {
                    fg: 23,
                    bg: 24,
                    sp: 25,
                },
                RedrawEvent::HlAttrDefine {
                    sign_column: false,
                    id: 1,
                    rgb_attr: [
                        ("foreground".into(), OptionValue::Int(31)),
                        ("background".into(), OptionValue::Int(32)),
                        ("bold".into(), OptionValue::Bool(true)),
                        ("italic".into(), OptionValue::Bool(true)),
                        ("underline".into(), OptionValue::Bool(true)),
                        ("strikethrough".into(), OptionValue::Bool(true)),
                    ]
                    .into(),
                },
                RedrawEvent::Flush,
            ],
        });
        for enabled in [true, false] {
            recorder.record(CoreInput::HighContrast { enabled });
            recorder.record(CoreInput::RedrawBatch {
                events: vec![RedrawEvent::Flush],
            });
        }
        let bytes = serde_json::to_vec(recorder.capture()).unwrap();
        let run =
            verify_determinism_and_rebatch_invariance(&serde_json::from_slice(&bytes).unwrap())
                .unwrap();
        let frames = &run.published_frames;
        assert_eq!(frames[0].default_colors, Some((23, 24, 25)));
        assert_eq!(frames[0].hl_attrs, frames[2].hl_attrs);
        assert_eq!(frames[0].default_colors, frames[2].default_colors);
        assert_eq!(
            frames[1].default_colors,
            Some((0x00ff_ffff, 0, 0x00ff_ff00))
        );
        let attr = &frames[1].hl_attrs[&1];
        assert_eq!(
            (attr.foreground, attr.background),
            (Some(0x0000_ffff), Some(0x0000_2050))
        );
        assert!(attr.bold && attr.italic && attr.underline && attr.strikethrough);
        for (i, frame) in frames.iter().enumerate() {
            let theme = SidebarTheme::resolve(frame);
            assert_eq!(theme.high_contrast, i == 1);
            let floors = if i == 1 {
                [7.0, 4.5, 3.0]
            } else {
                [4.5, 3.0, 1.8]
            };
            for row in [theme.active, theme.inactive] {
                for (color, floor) in [row.base, row.distinguishing, row.remaining]
                    .into_iter()
                    .zip(floors)
                {
                    assert!(color.contrast_ratio(row.background) >= floor);
                }
            }
        }
    }

    /// A tuning change after the last flush is retained by the step that made it.
    #[test]
    fn replay_retains_tuning_that_no_flush_published() {
        use crate::config::LaunchMode;
        use crate::protocol::RedrawEvent;

        let mut recorder = Recorder::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
            "retained-tuning-test",
            "unit",
        );
        recorder.record(CoreInput::AsyncCompletion {
            completion: AsyncCompletion::EligibilityChecked {
                version: NvimVersion::new(0, 13, 0, false),
                ui2: crate::protocol::Ui2ProbeStatus::Active,
            },
        });
        recorder.record(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::GridResize {
                    grid: 1,
                    width: 80,
                    height: 24,
                },
                RedrawEvent::Flush,
            ],
        });
        let tuning = crate::presentation::scene::Tuning::default().with_sidebar_scale(1.5);
        recorder.record(CoreInput::Tuning { value: tuning });

        let run = replay_capture(&recorder.finish());
        assert_eq!(
            run.published_frames.len(),
            1,
            "the tuning step publishes nothing"
        );
        assert_eq!(
            run.steps[1].retained_tuning, None,
            "a flush step retains nothing"
        );
        assert_eq!(
            run.steps[2].retained_tuning,
            Some(tuning),
            "the step that changed tuning keeps it even though no flush published it"
        );
        assert_eq!(
            run.published_frames[0].tuning,
            crate::presentation::scene::Tuning::default(),
            "the published frame is untouched by an unpublished override"
        );

        // The lab shows the retained state by laying the newest published frame out again.
        let scene = scene_with_tuning(
            &run.published_frames,
            &run.published_layout,
            &run.tuning_transitions,
            1,
            tuning,
        )
        .expect("published");
        assert_eq!(
            scene_with_tuning(
                &run.published_frames,
                &run.published_layout,
                &run.tuning_transitions,
                1,
                crate::presentation::scene::Tuning::default()
            )
            .expect("published"),
            scenes_for(&run)[0],
            "with the published tuning the re-layout is the recorded scene"
        );
        assert_ne!(
            scene,
            scenes_for(&run)[0],
            "the retained override changes the layout"
        );
    }

    #[test]
    fn replay_applies_independent_scroll_cursor_and_glow_experiments() {
        use crate::presentation::scene::{PresentationMemory, PresentationScene, Tuning};

        let mut recorder = Recorder::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            100,
            24,
            "clean",
            "motion experiments",
        );
        let tuned = Tuning {
            scroll_hold_ms: 20,
            scroll_settle_ms: 80,
            cursor_glide_ms: 600,
            glow_cell_limit: 80,
            ..Tuning::default()
        };
        for input in active_owned_prefix() {
            recorder.record(input);
        }
        let tuning_step = recorder.capture().inputs.len();
        recorder.record(CoreInput::Tuning { value: tuned });
        let redraw = |events| CoreInput::RedrawBatch { events };
        let cursor = |col| RedrawEvent::GridCursorGoto {
            grid: 3,
            row: 1,
            col,
        };
        recorder.record(redraw(vec![
            RedrawEvent::GridResize {
                grid: 3,
                width: 80,
                height: 6,
            },
            RedrawEvent::WinPos {
                grid: 3,
                win: 31,
                start_row: 0,
                start_col: 0,
                width: 80,
                height: 6,
            },
            RedrawEvent::MouseOn,
            cursor(0),
            RedrawEvent::Flush,
        ]));
        recorder.record(redraw(vec![
            cursor(8),
            RedrawEvent::GridLine {
                grid: 3,
                row: 1,
                col_start: 0,
                wrap: false,
                cells: vec![GridLineCell {
                    text: "x".into(),
                    hl_id: Some(0),
                    repeat: 72,
                }],
            },
            RedrawEvent::Flush,
        ]));
        let glide_tick = recorder.capture().inputs.len();
        recorder.record(CoreInput::FrameTick { delta_ms: 300 });
        recorder.record(CoreInput::FrameTick { delta_ms: 300 });
        recorder.record(CoreInput::WheelOffset {
            grid: 3,
            win: 31,
            rows: 0.5,
        });
        let wheel_tick = recorder.capture().inputs.len();
        recorder.record(CoreInput::FrameTick { delta_ms: 60 });
        recorder.record(CoreInput::FrameTick { delta_ms: 40 });

        let captured: Capture =
            serde_json::from_slice(&serde_json::to_vec(&recorder.finish()).unwrap()).unwrap();
        let run = replay_capture(&captured);
        let mut default_capture = captured.clone();
        default_capture.inputs[tuning_step] = CoreInput::Tuning {
            value: Tuning::default(),
        };
        let baseline = replay_capture(&default_capture);
        assert_eq!(run.published_frames[1].feedback.cells.len(), 72);
        assert_eq!(baseline.published_frames[1].feedback.cells, []);

        let scene = |run: &ReplayRun, at: usize| {
            let step = &run.steps[at];
            PresentationScene::build(
                step.retained_frame.as_deref().unwrap(),
                &mut PresentationMemory::new(),
                step.layout.unwrap().scene_params(None),
            )
        };
        let gliding = scene(&run, glide_tick);
        let cursor_x = |scene: &PresentationScene| scene.cursor_rect.unwrap().x;
        assert_eq!(
            cursor_x(&gliding),
            gliding.editor_rect.x + 7.0 * gliding.metrics.cell_width
        );
        let settled = scene(&run, glide_tick + 1);
        assert_eq!(
            cursor_x(&settled),
            settled.editor_rect.x + 8.0 * settled.metrics.cell_width
        );
        assert_eq!(cursor_x(&scene(&baseline, glide_tick)), cursor_x(&settled));

        let wheel = scene(&run, wheel_tick);
        assert_eq!(
            wheel.windows[0].scroll_frac_px,
            wheel.metrics.line_height / 16.0
        );
        let held = scene(&baseline, wheel_tick);
        assert_eq!(
            held.windows[0].scroll_frac_px,
            held.metrics.line_height / 2.0
        );
        assert_eq!(scene(&run, wheel_tick + 1).windows[0].scroll_frac_px, 0.0);
        assert_eq!(run.final_frame.tuning, tuned);
    }

    /// The completion menu fades in over the motion duration on the virtual clock. The built-in
    /// duration is zero, so nothing waits for it unless a developer asks for a transition.
    #[test]
    fn the_completion_menu_fades_in_over_the_motion_duration() {
        use crate::config::LaunchMode;
        use crate::presentation::scene::Tuning;
        use crate::protocol::{PopupmenuItem, RedrawEvent};

        fn core_with(duration: u32) -> SessionCore {
            let mut core = SessionCore::new(
                LaunchMode::Owned {
                    executable: None,
                    args: vec![],
                },
                80,
                24,
            );
            core.step(CoreInput::AsyncCompletion {
                completion: AsyncCompletion::EligibilityChecked {
                    version: NvimVersion::new(0, 13, 0, false),
                    ui2: crate::protocol::Ui2ProbeStatus::Active,
                },
            });
            core.step(CoreInput::Tuning {
                value: Tuning {
                    motion_duration_ms: duration,
                    ..Tuning::default()
                },
            });
            core.step(CoreInput::RedrawBatch {
                events: vec![
                    RedrawEvent::PopupmenuShow {
                        items: vec![PopupmenuItem {
                            word: "read".into(),
                            kind: "f".into(),
                            menu: String::new(),
                            info: String::new(),
                        }],
                        selected: 0,
                        row: 1,
                        col: 1,
                        grid: 1,
                    },
                    RedrawEvent::Flush,
                ],
            });
            core
        }

        let mut burst = core_with(120);
        burst.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::Flush;
                crate::presentation::scene::LOAD_SHED_BACKLOG_THRESHOLD
            ],
        });
        assert_eq!(burst.presented_frame().menu_alpha, 1.0);
        burst.step(CoreInput::FramePainted);
        burst.step(CoreInput::RedrawBatch {
            events: vec![RedrawEvent::Flush],
        });
        assert_eq!(burst.presented_frame().menu_alpha, 1.0);
        assert!(burst.presented_frame().popupmenu.is_some());

        let mut core = core_with(120);
        assert_eq!(core.menu_alpha(), 0.0, "the menu starts invisible");
        assert!(core.motion_active(), "a transition needs frame ticks");
        core.step(CoreInput::FrameTick { delta_ms: 60 });
        assert!((core.menu_alpha() - 0.5).abs() < f32::EPSILON);
        assert_eq!(core.presented_frame().menu_alpha, core.menu_alpha());
        core.step(CoreInput::FrameTick { delta_ms: 60 });
        assert_eq!(core.menu_alpha(), 1.0);
        assert!(!core.motion_active(), "a finished transition stops ticking");
        // A second menu appearing later fades again; time does not accumulate.
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::PopupmenuHide,
                RedrawEvent::PopupmenuShow {
                    items: vec![PopupmenuItem {
                        word: "write".into(),
                        kind: "f".into(),
                        menu: String::new(),
                        info: String::new(),
                    }],
                    selected: 0,
                    row: 1,
                    col: 1,
                    grid: 1,
                },
                RedrawEvent::Flush,
            ],
        });
        assert_eq!(core.menu_alpha(), 0.0);

        // An unflushed refresh must not change the published menu; publishing the
        // replacement list still must not restart its settled entrance.
        let mut pending = core_with(120);
        pending.step(CoreInput::FrameTick { delta_ms: 120 });
        assert_eq!(pending.menu_alpha(), 1.0);
        pending.step(CoreInput::RedrawBatch {
            events: vec![RedrawEvent::PopupmenuShow {
                items: vec![PopupmenuItem {
                    word: "write".into(),
                    kind: "f".into(),
                    menu: String::new(),
                    info: String::new(),
                }],
                selected: 0,
                row: 1,
                col: 1,
                grid: 1,
            }],
        });
        assert_eq!(
            pending.presented_frame().menu_alpha,
            1.0,
            "an unflushed event must not leak into presentation"
        );
        assert!(!pending.motion_active());
        pending.step(CoreInput::RedrawBatch {
            events: vec![RedrawEvent::Flush],
        });
        assert_eq!(
            pending.presented_frame().popupmenu.as_ref().unwrap().items[0].word,
            "write"
        );
        assert_eq!(pending.menu_alpha(), 1.0, "refresh keeps the settled pose");
        assert!(!pending.motion_active());

        // Built-in values and reduced motion are instant.
        assert_eq!(core_with(0).menu_alpha(), 1.0);
        assert!(!core_with(0).motion_active());
        let mut reduced = core_with(120);
        reduced.step(CoreInput::EnvironmentChange {
            scale_factor_milli: 1000,
            focused: true,
            reduce_motion: true,
        });
        assert_eq!(
            reduced.menu_alpha(),
            1.0,
            "the host asked for reduced motion"
        );
        // Resetting the duration mid-fade finishes it at once.
        let mut reset = core_with(120);
        reset.step(CoreInput::Tuning {
            value: Tuning::default(),
        });
        assert_eq!(reset.menu_alpha(), 1.0);
        assert!(!reset.motion_active());
    }

    /// Recorded frame ticks reproduce the fade, so a capture shows the same opacities the
    /// session painted.
    #[test]
    fn replay_reproduces_the_menu_fade_from_recorded_ticks() {
        use crate::config::LaunchMode;
        use crate::presentation::scene::Tuning;
        use crate::protocol::{PopupmenuItem, RedrawEvent};

        let mut recorder = Recorder::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
            "fade-test",
            "unit",
        );
        recorder.record(CoreInput::AsyncCompletion {
            completion: AsyncCompletion::EligibilityChecked {
                version: NvimVersion::new(0, 13, 0, false),
                ui2: crate::protocol::Ui2ProbeStatus::Active,
            },
        });
        recorder.record(CoreInput::Tuning {
            value: Tuning {
                motion_duration_ms: 100,
                ..Tuning::default()
            },
        });
        let show = RedrawEvent::PopupmenuShow {
            items: vec![PopupmenuItem {
                word: "read".into(),
                kind: "f".into(),
                menu: String::new(),
                info: String::new(),
            }],
            selected: 0,
            row: 1,
            col: 1,
            grid: 1,
        };
        recorder.record(CoreInput::RedrawBatch {
            events: vec![show, RedrawEvent::Flush],
        });
        recorder.record(CoreInput::FrameTick { delta_ms: 50 });
        recorder.record(CoreInput::RedrawBatch {
            events: vec![RedrawEvent::Flush],
        });
        recorder.record(CoreInput::FrameTick { delta_ms: 50 });
        recorder.record(CoreInput::RedrawBatch {
            events: vec![RedrawEvent::Flush],
        });

        let run = replay_capture(&recorder.finish());
        let alphas: Vec<f32> = run.published_frames.iter().map(|f| f.menu_alpha).collect();
        assert_eq!(alphas, [0.0, 0.5, 1.0]);
        assert_eq!(run.final_frame.menu_alpha, 1.0);
    }

    #[test]
    fn compares_completion_reveal_at_retained_ticks_without_mutating_the_capture() {
        use crate::presentation::scene::Tuning;
        use crate::protocol::PopupmenuItem;

        let mut recorder = Recorder::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
            "clean",
            "same-tick completion comparison",
        );
        let recorded_tuning = Tuning {
            motion_duration_ms: 100,
            sidebar_scale: 1.25,
            ..Tuning::default()
        };
        for input in active_owned_prefix() {
            recorder.record(input);
        }
        recorder.record(CoreInput::Tuning {
            value: recorded_tuning,
        });
        recorder.record(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::PopupmenuShow {
                    items: vec![PopupmenuItem {
                        word: "read".into(),
                        kind: String::new(),
                        menu: String::new(),
                        info: String::new(),
                    }],
                    selected: 0,
                    row: 1,
                    col: 1,
                    grid: 1,
                },
                RedrawEvent::Flush,
            ],
        });
        let opening_tick = recorder.capture().inputs.len();
        recorder.record(CoreInput::FrameTick { delta_ms: 50 });
        recorder.record(CoreInput::Tuning {
            value: Tuning {
                cursor_glide_ms: 150,
                ..recorded_tuning
            },
        });
        recorder.record(CoreInput::FrameTick { delta_ms: 50 });
        let capture = recorder.finish();
        let original = replay_capture(&capture);
        let compare = |motion_duration_ms| {
            replay_with_tuning(&capture, |recorded| Tuning {
                motion_duration_ms,
                ..recorded
            })
        };
        let default = compare(Tuning::default().motion_duration_ms);
        let slower = compare(200);

        for (run, intermediate, settled) in [
            (&original, 0.5, 1.0),
            (&default, 1.0, 1.0),
            (&slower, 0.25, 0.5),
        ] {
            assert_eq!(run.published_frames.len(), 1);
            let reveals = run.completion_reveals().collect::<Vec<_>>();
            assert!(reveals[..opening_tick - 1].iter().all(Option::is_none));
            for (step, time, expected) in [
                (opening_tick, 50, intermediate),
                (opening_tick + 2, 100, settled),
            ] {
                let obs = &run.steps[step];
                assert_eq!(obs.virtual_time_ms, time);
                assert_eq!(obs.flush_index, 1);
                assert!(!obs.flushed);
                assert_eq!(reveals[step].unwrap().opacity, expected);
            }
            assert_eq!(run.final_frame.tuning.sidebar_scale, 1.25);
            assert_eq!(run.final_frame.tuning.cursor_glide_ms, 150);
        }
        assert_eq!(default.final_frame.tuning.motion_duration_ms, 0);
        assert_eq!(slower.final_frame.tuning.motion_duration_ms, 200);
        assert_eq!(replay_capture(&capture), original);
    }

    /// Live rendering lays the retained frame out again for every tuning change, which leaves
    /// marks in presentation memory (a popup scale change forgets the remembered menu width).
    /// Replay applies the same transitions between flushes.
    #[test]
    fn replay_applies_tuning_changes_made_between_flushes() {
        use crate::config::LaunchMode;
        use crate::presentation::scene::{
            PresentationMemory, PresentationScene, SceneParams, Tuning,
        };
        use crate::protocol::{PopupmenuItem, RedrawEvent};

        fn item(word: &str) -> PopupmenuItem {
            PopupmenuItem {
                word: word.into(),
                kind: "f".into(),
                menu: String::new(),
                info: String::new(),
            }
        }
        let mut recorder = Recorder::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
            "transition-test",
            "unit",
        );
        recorder.record(CoreInput::AsyncCompletion {
            completion: AsyncCompletion::EligibilityChecked {
                version: NvimVersion::new(0, 13, 0, false),
                ui2: crate::protocol::Ui2ProbeStatus::Active,
            },
        });
        let show = |word: &str| CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::PopupmenuShow {
                    items: vec![item(word)],
                    selected: 0,
                    row: 1,
                    col: 1,
                    grid: 1,
                },
                RedrawEvent::Flush,
            ],
        };
        recorder.record(show("a-very-wide-completion-word"));
        recorder.record(show("narrow"));
        let scale = |factor: f32| CoreInput::Tuning {
            value: Tuning {
                popupmenu_scale: factor,
                ..Tuning::default()
            },
        };
        let base = Tuning::default().popupmenu_scale;
        recorder.record(scale(base * 2.0));
        recorder.record(scale(base));
        recorder.record(show("narrow"));

        let run = replay_capture(&recorder.finish());
        assert_eq!(run.tuning_transitions.len(), 3);
        assert_eq!(run.tuning_transitions[1].len(), 2);
        assert!(run.tuning_transitions[0].is_empty() && run.tuning_transitions[2].is_empty());
        let params = SceneParams::baseline(
            1200.0,
            700.0,
            crate::presentation::scene::CellMetrics::default(),
        );
        let build = |with_transitions: bool| {
            let mut memory = PresentationMemory::new();
            let mut scratch =
                PresentationScene::build(&run.published_frames[0], &mut memory, params);
            for (index, frame) in run.published_frames[1..].iter().enumerate() {
                if with_transitions {
                    for tuning in &run.tuning_transitions[index] {
                        PresentationScene::build_into(
                            &run.published_frames[index],
                            &mut memory,
                            params.with_tuning(*tuning),
                            &mut scratch,
                        );
                    }
                }
                PresentationScene::build_into(frame, &mut memory, params, &mut scratch);
            }
            scratch.popupmenu.expect("menu").rect.width
        };
        let scenes = scenes_for(&run);
        assert!(
            (scenes[2].popupmenu.as_ref().expect("menu").rect.width - build(true)).abs()
                < f32::EPSILON,
            "replay carries the same memory as live"
        );
        assert!(
            build(false) > build(true),
            "without the transitions the wide word would still be remembered"
        );
    }

    /// A capture records the viewport, cell geometry, font size and sidebar scroll the host
    /// measured, and replay lays every frame out with them instead of a normalized viewport.
    #[test]
    fn replay_lays_frames_out_with_the_recorded_layout() {
        use crate::config::LaunchMode;
        use crate::presentation::scene::{
            CellMetrics, LayoutParams, PresentationMemory, PresentationScene,
        };
        use crate::protocol::RedrawEvent;

        let mut recorder = Recorder::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
            "layout-test",
            "unit",
        );
        recorder.record(CoreInput::AsyncCompletion {
            completion: AsyncCompletion::EligibilityChecked {
                version: NvimVersion::new(0, 13, 0, false),
                ui2: crate::protocol::Ui2ProbeStatus::Active,
            },
        });
        let wide = LayoutParams {
            viewport_width_px: 1600.0,
            viewport_height_px: 900.0,
            metrics: CellMetrics {
                cell_width: 9.0,
                line_height: 22.0,
            },
            font_size_px: 14.0,
            grid_face: crate::font::GridFace::default(),
            sidebar_scroll_px: 0.0,
        };
        let narrow = LayoutParams {
            viewport_width_px: 800.0,
            viewport_height_px: 400.0,
            metrics: CellMetrics {
                cell_width: 12.0,
                line_height: 28.0,
            },
            font_size_px: 20.0,
            grid_face: crate::font::GridFace {
                bold: true,
                italic: true,
            },
            sidebar_scroll_px: 30.0,
        };
        recorder.record(CoreInput::Presentation { layout: wide });
        recorder.record(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::GridResize {
                    grid: 1,
                    width: 80,
                    height: 24,
                },
                RedrawEvent::WinPos {
                    grid: 2,
                    win: 1000,
                    start_row: 0,
                    start_col: 0,
                    width: 40,
                    height: 10,
                },
                RedrawEvent::Flush,
            ],
        });
        for _ in 0..3 {
            recorder.record(CoreInput::RedrawBatch {
                events: vec![RedrawEvent::Flush],
            });
        }
        recorder.record(CoreInput::Presentation { layout: narrow });
        recorder.record(CoreInput::RedrawBatch {
            events: vec![RedrawEvent::Flush],
        });

        let run = replay_capture(&recorder.finish());
        // The host repaints the retained frame when its layout changes, and only that frame:
        // the first three were already replaced when the viewport changed, and the fourth was
        // the one on screen, so both it and its successor were painted at the new size.
        assert_eq!(run.published_layout, [wide, wide, wide, narrow, narrow]);
        let scenes = scenes_for(&run);
        for scene in &scenes[..3] {
            assert_eq!(scene.viewport.width, 1600.0);
        }
        assert_eq!(scenes[3].viewport.width, 800.0);
        assert_eq!(scenes[4].viewport.width, 800.0);
        assert_eq!(scenes[4].metrics, narrow.metrics);
        assert!(!scenes[2].grid_face.bold);
        assert!(scenes[3].grid_face.bold && scenes[4].grid_face.italic);

        let built = |index: usize| {
            PresentationScene::build(
                &run.published_frames[index],
                &mut PresentationMemory::new(),
                run.published_layout[index].scene_params(None),
            )
        };
        assert_eq!(scenes[4], built(4), "the last frame uses the last layout");
        // The window is 40 cells wide in every frame; its pixels follow the recorded cell width.
        let rect =
            |scene: &PresentationScene| scene.windows.iter().find(|w| w.grid == 2).map(|w| w.rect);
        assert_eq!(rect(&scenes[0]).map(|r| r.width), Some(40.0 * 9.0));
        assert_eq!(rect(&scenes[1]).map(|r| r.width), Some(40.0 * 9.0));
        assert_eq!(rect(&scenes[2]).map(|r| r.width), Some(40.0 * 9.0));
        assert_eq!(rect(&scenes[3]).map(|r| r.width), Some(40.0 * 12.0));
        assert_eq!(rect(&scenes[4]).map(|r| r.width), Some(40.0 * 12.0));
        // Without a recorded layout a capture still lays out at the default viewport.
        let mut without = run.clone();
        without.published_layout.clear();
        assert_eq!(scenes_for(&without)[0].viewport.width, 1200.0);
        // Re-laying for an override keeps each frame's own layout.
        assert_eq!(
            scene_with_tuning(
                &run.published_frames,
                &run.published_layout,
                &run.tuning_transitions,
                5,
                run.published_frames[4].tuning
            )
            .expect("published"),
            scenes[4]
        );
    }

    /// Re-laying a later frame with its own tuning reproduces the recorded scene, floats and
    /// completion menu included. A fresh layout per frame would not: float roles are pinned by
    /// handle history that only exists in the memory carried from earlier frames.
    #[test]
    fn relaying_a_later_frame_carries_its_presentation_memory() {
        use crate::config::LaunchMode;
        use crate::presentation::scene::Tuning;
        use crate::protocol::{PopupmenuItem, RedrawEvent};

        let mut recorder = Recorder::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
            "memory-test",
            "unit",
        );
        recorder.record(CoreInput::AsyncCompletion {
            completion: AsyncCompletion::EligibilityChecked {
                version: NvimVersion::new(0, 13, 0, false),
                ui2: crate::protocol::Ui2ProbeStatus::Active,
            },
        });
        for events in [
            vec![
                RedrawEvent::GridResize {
                    grid: 1,
                    width: 80,
                    height: 24,
                },
                RedrawEvent::Flush,
            ],
            vec![
                RedrawEvent::WinFloatPos {
                    grid: 3,
                    win: 1001,
                    anchor: "NW".into(),
                    anchor_grid: 1,
                    anchor_row: 2.0,
                    anchor_col: 4.0,
                    focusable: true,
                    zindex: 50,
                    compindex: None,
                    screen_row: None,
                    screen_col: None,
                },
                RedrawEvent::PopupmenuShow {
                    items: vec![PopupmenuItem {
                        word: "read".into(),
                        kind: "f".into(),
                        menu: String::new(),
                        info: String::new(),
                    }],
                    selected: 0,
                    row: 3,
                    col: 5,
                    grid: 1,
                },
                RedrawEvent::Flush,
            ],
            vec![RedrawEvent::Flush],
        ] {
            recorder.record(CoreInput::RedrawBatch { events });
        }
        let run = replay_capture(&recorder.finish());
        let scenes = scenes_for(&run);
        assert_eq!(run.published_frames.len(), 3);
        for (index, (frame, scene)) in run.published_frames.iter().zip(&scenes).enumerate() {
            assert_eq!(
                scene_with_tuning(
                    &run.published_frames,
                    &run.published_layout,
                    &run.tuning_transitions,
                    index + 1,
                    frame.tuning
                )
                .expect("published"),
                *scene,
                "flush {} must reproduce the recorded scene",
                index + 1
            );
        }
        assert_ne!(
            scene_with_tuning(
                &run.published_frames,
                &run.published_layout,
                &run.tuning_transitions,
                3,
                Tuning::default().with_sidebar_scale(1.5)
            )
            .expect("published"),
            scenes[2],
            "the override is what changes the layout"
        );
    }

    #[test]
    fn canonical_research_fixture_replays_deterministically_and_detects_first_divergence() {
        let fixture_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/split-wide-grid.json");
        let raw = std::fs::read_to_string(&fixture_path).expect("canonical fixture exists");
        let capture = capture_from_research_redraw_json(&raw, "canonical split-wide-grid.json")
            .expect("parses research fixture");

        let run = verify_determinism_and_rebatch_invariance(&capture).unwrap();
        let expectations = vec![
            Expectation::FlushCount { expected: 8 },
            Expectation::GridAbsent { flush: 2, grid: 3 },
            Expectation::CellEquals {
                flush: 5,
                grid: 1,
                row: 0,
                col: 40,
                expected: "│".to_string(),
            },
            Expectation::CellEquals {
                flush: 7,
                grid: 4,
                row: 0,
                col: 4,
                expected: "界".to_string(),
            },
            Expectation::CellEquals {
                flush: 7,
                grid: 4,
                row: 0,
                col: 5,
                expected: String::new(),
            },
            Expectation::CellEquals {
                flush: 7,
                grid: 4,
                row: 0,
                col: 6,
                expected: "Z".to_string(),
            },
            Expectation::CellEquals {
                flush: 8,
                grid: 2,
                row: 0,
                col: 6,
                expected: "Z".to_string(),
            },
        ];
        verify_expectations(&run, &expectations).unwrap();

        // Deliberately wrong expectation must report the first divergence accurately.
        let wrong = vec![Expectation::CellEquals {
            flush: 7,
            grid: 4,
            row: 0,
            col: 6,
            expected: "WRONG".to_string(),
        }];
        let div = verify_expectations(&run, &wrong).unwrap_err();
        assert_eq!(div.flush_index, Some(7));
        assert!(div.subject.contains("grid 4, row 0, col 6"));
        assert!(div.expected.contains("WRONG"));
        assert!(div.actual.contains('Z'));
    }

    #[test]
    fn rebatching_preserves_repeated_keys_click_between_moves_and_wide_hit_target() {
        let mut inputs = active_owned_prefix();
        inputs.extend([
            CoreInput::RedrawBatch {
                events: vec![
                    RedrawEvent::GridResize {
                        grid: 1,
                        width: 80,
                        height: 24,
                    },
                    RedrawEvent::GridResize {
                        grid: 2,
                        width: 40,
                        height: 22,
                    },
                    RedrawEvent::GridResize {
                        grid: 4,
                        width: 39,
                        height: 22,
                    },
                    RedrawEvent::WinPos {
                        grid: 2,
                        win: 1000,
                        start_row: 0,
                        start_col: 0,
                        width: 40,
                        height: 22,
                    },
                    RedrawEvent::WinPos {
                        grid: 4,
                        win: 1001,
                        start_row: 0,
                        start_col: 41,
                        width: 39,
                        height: 22,
                    },
                    RedrawEvent::GridLine {
                        grid: 4,
                        row: 0,
                        col_start: 0,
                        cells: vec![
                            GridLineCell {
                                text: "n".into(),
                                hl_id: Some(0),
                                repeat: 1,
                            },
                            GridLineCell {
                                text: "界".into(),
                                hl_id: None,
                                repeat: 1,
                            },
                            GridLineCell {
                                text: String::new(),
                                hl_id: None,
                                repeat: 1,
                            },
                            GridLineCell {
                                text: "Z".into(),
                                hl_id: None,
                                repeat: 1,
                            },
                        ],
                        wrap: false,
                    },
                    RedrawEvent::Flush,
                ],
            },
            // Repeated identical keys must never be coalesced away.
            CoreInput::UserAction {
                action: UserAction::KeyInput {
                    keys: "x".to_string(),
                },
            },
            CoreInput::UserAction {
                action: UserAction::KeyInput {
                    keys: "x".to_string(),
                },
            },
            // Pointer move -> click on the cell AFTER wide glyph `界` in right split (col 41 + 3 = 44) -> pointer move away.
            CoreInput::UserAction {
                action: UserAction::PointerMove {
                    screen_col: 2,
                    screen_row: 0,
                },
            },
            CoreInput::UserAction {
                action: UserAction::PointerClick {
                    button: "left".to_string(),
                    action: "press".to_string(),
                    modifier: String::new(),
                    screen_col: 44,
                    screen_row: 0,
                },
            },
            CoreInput::UserAction {
                action: UserAction::PointerMove {
                    screen_col: 10,
                    screen_row: 5,
                },
            },
        ]);

        let capture = Capture {
            schema_version: CAPTURE_SCHEMA_VERSION,
            nina_version: crate::VERSION.to_string(),
            nvim_version: Some(NvimVersion::new(0, 13, 0, false)),
            config_identity: "clean+ui2".to_string(),
            fixture_provenance: "unit:split-wide-click-and-keys".to_string(),
            launch_mode: LaunchMode::Owned {
                executable: None,
                args: vec!["--clean".to_string()],
            },
            initial_columns: 80,
            initial_lines: 24,
            emit_initial_attach: true,
            inputs,
        };

        let run = verify_determinism_and_rebatch_invariance(&capture).unwrap();

        let click = capture.inputs.len() - 2;
        let mut wrong = run.clone();
        wrong.steps[click].hit_target.as_mut().unwrap().col = 2;
        let divergence = compare_observable_runs(&run, &wrong).unwrap_err();
        assert_eq!(divergence.step_index, Some(click));
        assert_eq!(divergence.flush_index, Some(1));
        assert!(divergence.subject.contains("hit target"));

        // An identical flattened effect stream is insufficient: moving the click
        // request to the next pointer move is observable.
        let mut late = run.clone();
        late.steps[click + 1].effects = std::mem::take(&mut late.steps[click].effects);
        let divergence = compare_observable_runs(&run, &late).unwrap_err();
        assert_eq!(divergence.step_index, Some(click));

        let root = accessible_tree(&run, 1).unwrap();
        let right = &root.children[2];
        assert_eq!(right.id, crate::accessibility::Id::Window(1001));
        assert_eq!(right.role, crate::accessibility::Role::MultilineText);
        assert_eq!(right.value.lines().next().unwrap().trim_end(), "n界Z");
        // Both repeated 'x' keys and the click on grid 4, row 0, col 3 ('Z') must appear in exact order.
        let key_and_mouse: Vec<&CoreEffect> = run
            .all_effects
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    CoreEffect::SendInput { .. } | CoreEffect::SendMouse { .. }
                )
            })
            .collect();
        assert_eq!(
            key_and_mouse,
            vec![
                &CoreEffect::SendInput {
                    keys: "x".to_string()
                },
                &CoreEffect::SendInput {
                    keys: "x".to_string()
                },
                &CoreEffect::SendMouse {
                    button: "left".to_string(),
                    action: "press".to_string(),
                    modifier: String::new(),
                    grid: 4,
                    row: 0,
                    col: 3,
                },
            ]
        );

        verify_expectations(
            &run,
            &[Expectation::HitTargetAtFlush {
                flush: 1,
                screen_col: 44,
                screen_row: 0,
                expected_grid: 4,
                expected_row: 0,
                expected_col: 3,
                expected_text: "Z".to_string(),
            }],
        )
        .unwrap();
    }

    #[test]
    fn redraw_load_sheds_feedback_but_keeps_skipped_updates_and_input_order() {
        use crate::presentation::scene::{BusyIndicator, LOAD_SHED_BACKLOG_THRESHOLD};

        let mut recorder = Recorder::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
            "clean+ui2",
            "unit:unpainted-redraw-bursts",
        );
        let redraw = |events| CoreInput::RedrawBatch { events };
        let line = |row, col_start, text: &str| RedrawEvent::GridLine {
            grid: 2,
            row,
            col_start,
            cells: vec![GridLineCell {
                text: text.into(),
                hl_id: Some(0),
                repeat: 1,
            }],
            wrap: false,
        };
        let key = CoreInput::UserAction {
            action: UserAction::KeyInput { keys: "x".into() },
        };
        let click = CoreInput::UserAction {
            action: UserAction::PointerCellClick {
                button: "left".into(),
                action: "press".into(),
                modifier: String::new(),
                grid: 2,
                row: 0,
                col: 0,
            },
        };
        let limit = LOAD_SHED_BACKLOG_THRESHOLD;
        for input in active_owned_prefix().into_iter().chain([
            redraw(vec![
                RedrawEvent::GridResize {
                    grid: 2,
                    width: 10,
                    height: 2,
                },
                RedrawEvent::WinPos {
                    grid: 2,
                    win: 41,
                    start_row: 0,
                    start_col: 0,
                    width: 10,
                    height: 2,
                },
                RedrawEvent::GridCursorGoto {
                    grid: 2,
                    row: 0,
                    col: 0,
                },
                line(0, 0, "A"),
                RedrawEvent::BusyStart,
                RedrawEvent::Flush,
            ]),
            redraw(vec![RedrawEvent::Flush; limit]),
            CoreInput::FramePainted,
            redraw(vec![line(1, 0, "B"), RedrawEvent::Flush]),
            key.clone(),
            redraw(vec![
                RedrawEvent::GridScroll {
                    grid: 2,
                    top: 0,
                    bot: 2,
                    left: 0,
                    right: 10,
                    rows: 1,
                    cols: 0,
                },
                line(1, 0, "C"),
                RedrawEvent::Flush,
            ]),
            click.clone(),
            redraw(vec![RedrawEvent::Flush; limit - 2]),
            key,
            redraw(vec![
                line(1, 1, "D"),
                RedrawEvent::VisualBell,
                RedrawEvent::Flush,
            ]),
            CoreInput::FramePainted,
            click,
            redraw(vec![RedrawEvent::BusyStop, RedrawEvent::Flush]),
            redraw(vec![RedrawEvent::Flush; limit]),
            redraw(vec![RedrawEvent::Bell, RedrawEvent::Flush]),
            CoreInput::FramePainted,
            redraw(vec![RedrawEvent::Flush]),
            CoreInput::FrameTick { delta_ms: 599 },
            CoreInput::FrameTick { delta_ms: 1 },
        ]) {
            recorder.record(input);
        }
        let run = verify_determinism_and_rebatch_invariance(&recorder.finish()).unwrap();
        let scenes = scenes_for(&run);
        assert_eq!(
            scenes[limit - 1].feedback.busy_indicator,
            BusyIndicator::Shimmer
        );
        assert_eq!(
            scenes[limit].feedback.busy_indicator,
            BusyIndicator::StaticBar
        );
        assert!(
            scenes[limit].feedback.effects_shed,
            "even before the first paint"
        );
        assert_eq!(
            scenes[limit + 1].feedback.busy_indicator,
            BusyIndicator::Shimmer
        );
        let under_load = &scenes[2 * limit + 1].feedback;
        assert!(under_load.effects_shed);
        assert!(under_load.interactive_motion);
        assert_eq!(under_load.busy_indicator, BusyIndicator::StaticBar);
        assert!(!under_load.bell_ripple);
        assert!(!under_load.bell_marker, "silent visually while busy");
        let (_, bell, _) = scenes_at_step(&run, run.steps.len() - 4).unwrap();
        assert!(bell.feedback.effects_shed);
        assert!(bell.feedback.bell_marker);
        assert!(!bell.feedback.bell_ripple);
        assert_eq!(bell.feedback.busy_indicator, BusyIndicator::Hidden);
        let (_, held, _) = scenes_at_step(&run, run.steps.len() - 1).unwrap();
        let (_, expired, _) = scenes_at_step(&run, run.steps.len()).unwrap();
        assert!(!held.feedback.effects_shed);
        assert!(
            held.feedback.bell_marker,
            "held after recovery without a ripple"
        );
        assert!(!held.feedback.bell_ripple);
        assert!(!expired.feedback.bell_marker);
        assert!(!expired.feedback.bell_ripple);

        let click_targets: Vec<_> = run
            .steps
            .iter()
            .filter_map(|s| s.hit_target.as_ref())
            .map(|hit| (hit.flush_index, hit.cell_text.as_str()))
            .collect();
        assert_eq!(click_targets, [(limit + 1, "A"), (2 * limit + 2, "B")]);
        let mouse = CoreEffect::SendMouse {
            button: "left".into(),
            action: "press".into(),
            modifier: String::new(),
            grid: 2,
            row: 0,
            col: 0,
        };
        let key = CoreEffect::SendInput { keys: "x".into() };
        let input_effects: Vec<_> = run
            .all_effects
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    CoreEffect::SendInput { .. } | CoreEffect::SendMouse { .. }
                )
            })
            .collect();
        assert_eq!(input_effects, [&key, &mouse, &key, &mouse]);
        assert_eq!(run.final_frame.cell_text(2, 0, 0), Some("B"));
        assert_eq!(run.final_frame.cell_text(2, 1, 0), Some("C"));
        assert_eq!(run.final_frame.cell_text(2, 1, 1), Some("D"));
        assert_eq!(run.final_frame.visual_bell_count, 1);
    }

    #[test]
    fn paste_consumes_only_its_recorded_clipboard_result_once() {
        let mut recorder = Recorder::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
            "clean",
            "paste",
        );
        for input in active_owned_prefix() {
            recorder.record(input);
        }
        let read = |request_id, result| CoreInput::AsyncCompletion {
            completion: AsyncCompletion::ClipboardRead { request_id, result },
        };
        let request = CoreInput::UserAction {
            action: UserAction::RequestPaste,
        };
        recorder.record(request.clone());
        recorder.record(read(1, Ok("<Esc>界".into())));
        recorder.record(read(1, Ok("duplicate".into())));
        recorder.record(request);
        recorder.record(read(2, Err("no text".into())));
        recorder.record(CoreInput::UserAction {
            action: UserAction::KeyInput {
                keys: "<C-v>".into(),
            },
        });
        let mut capture = recorder.finish();
        let run = verify_determinism_and_rebatch_invariance(&capture).unwrap();
        for input in &mut capture.inputs {
            if let CoreInput::AsyncCompletion {
                completion:
                    AsyncCompletion::ClipboardRead {
                        result: Err(detail),
                        ..
                    },
            } = input
            {
                *detail = "clipboard access denied".into();
            }
        }
        let reworded = verify_determinism_and_rebatch_invariance(&capture).unwrap();
        assert_eq!(run.all_effects, reworded.all_effects);
        let relevant: Vec<_> = run
            .all_effects
            .into_iter()
            .filter(|e| {
                matches!(
                    e,
                    CoreEffect::ClipboardRead { .. }
                        | CoreEffect::Paste { .. }
                        | CoreEffect::PasteClipboardReadFailed { .. }
                        | CoreEffect::SendInput { .. }
                )
            })
            .collect();
        assert_eq!(
            relevant,
            [
                CoreEffect::ClipboardRead { request_id: 1 },
                CoreEffect::Paste {
                    text: "<Esc>界".into()
                },
                CoreEffect::ClipboardRead { request_id: 2 },
                CoreEffect::SendInput {
                    keys: "<C-v>".into()
                },
            ]
        );
    }

    #[test]
    fn painted_completion_click_never_redirects_an_index_to_a_replacement_menu() {
        let mut recorder = Recorder::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
            "clean",
            "completion replacement",
        );
        let menu = RedrawEvent::PopupmenuShow {
            items: vec![crate::protocol::PopupmenuItem {
                word: "same display label".into(),
                kind: String::new(),
                menu: String::new(),
                info: String::new(),
            }],
            selected: -1,
            row: 1,
            col: 0,
            grid: 1,
        };
        let click = CoreInput::UserAction {
            action: UserAction::SelectCompletion {
                item: 0,
                flush_index: 1,
                external_grid: None,
            },
        };
        let redraw = |events| CoreInput::RedrawBatch { events };
        let mut inputs = active_owned_prefix();
        inputs.extend([
            redraw(vec![menu.clone(), RedrawEvent::Flush]),
            CoreInput::FramePainted,
            click.clone(),
            // Even the same rendered labels need not refer to the same completion.
            redraw(vec![menu]),
            click.clone(),
            redraw(vec![RedrawEvent::Flush]),
            click,
            redraw(vec![
                RedrawEvent::PopupmenuSelect { selected: 0 },
                RedrawEvent::Flush,
            ]),
            CoreInput::FramePainted,
            // Same label, position and selection, but the first press was on opening 1.
            CoreInput::UserAction {
                action: UserAction::AcceptCompletion {
                    item: 0,
                    flush_index: 3,
                    generation: 1,
                    external_grid: None,
                },
            },
            CoreInput::UserAction {
                action: UserAction::AcceptCompletion {
                    item: 0,
                    flush_index: 3,
                    generation: 2,
                    external_grid: None,
                },
            },
        ]);
        for input in inputs {
            recorder.record(input);
        }
        let run = verify_determinism_and_rebatch_invariance(&recorder.finish()).unwrap();
        assert_eq!(
            run.steps[4].effects,
            [CoreEffect::SelectPopupmenuItem {
                item: 0,
                accept: false,
            }]
        );
        assert_eq!(run.steps[6].effects, []);
        assert_eq!(run.steps[8].effects, []);
        assert_eq!(run.steps[11].effects, []);
        assert_eq!(
            run.steps[12].effects,
            [CoreEffect::SelectPopupmenuItem {
                item: 0,
                accept: true
            }]
        );
    }

    #[test]
    fn accessible_completion_keeps_selection_acceptance_and_menu_identity_distinct() {
        let mut recorder = Recorder::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
            "clean",
            "accessible completion actions",
        );
        let menu = RedrawEvent::PopupmenuShow {
            items: vec![
                crate::protocol::PopupmenuItem {
                    word: "same".into(),
                    kind: "F".into(),
                    menu: "same source".into(),
                    info: String::new(),
                };
                2
            ],
            selected: -1,
            row: 1,
            col: 0,
            grid: 3,
        };
        let redraw = |events| CoreInput::RedrawBatch { events };
        let action = |generation, external_grid, accept| CoreInput::UserAction {
            action: UserAction::AccessibleCompletion {
                item: 1,
                generation,
                external_grid,
                accept,
            },
        };
        let no = vec![];
        let select = vec![CoreEffect::SelectPopupmenuItem {
            item: 1,
            accept: false,
        }];
        let accept = vec![CoreEffect::SelectPopupmenuItem {
            item: 1,
            accept: true,
        }];
        let cases = [
            (redraw(vec![menu.clone(), RedrawEvent::Flush]), None),
            (action(1, None, false), Some(select.clone())),
            (action(1, None, true), Some(no.clone())),
            (
                redraw(vec![
                    RedrawEvent::PopupmenuSelect { selected: 1 },
                    RedrawEvent::Flush,
                ]),
                None,
            ),
            (action(1, None, true), Some(accept.clone())),
            // Even before flush, a new show with identical items invalidates the old handles.
            (redraw(vec![menu]), None),
            (action(1, None, false), Some(no.clone())),
            (
                redraw(vec![
                    RedrawEvent::WinExternalPos { grid: 3, win: 1003 },
                    RedrawEvent::Flush,
                ]),
                None,
            ),
            (action(1, Some(3), false), Some(no.clone())),
            (action(2, None, false), Some(no.clone())),
            (action(2, Some(3), false), Some(select)),
            (
                redraw(vec![
                    RedrawEvent::PopupmenuSelect { selected: 1 },
                    RedrawEvent::Flush,
                ]),
                None,
            ),
            (action(2, Some(3), true), Some(accept)),
            (
                redraw(vec![RedrawEvent::PopupmenuSelect { selected: 0 }]),
                None,
            ),
            (action(2, Some(3), true), Some(no.clone())),
            (redraw(vec![RedrawEvent::PopupmenuHide]), None),
            (action(2, Some(3), false), Some(no)),
        ];
        let prefix = active_owned_prefix();
        let start = prefix.len();
        for input in prefix
            .into_iter()
            .chain(cases.iter().map(|(input, _)| input.clone()))
        {
            recorder.record(input);
        }
        let run = verify_determinism_and_rebatch_invariance(&recorder.finish()).unwrap();
        for (index, (_, expected)) in cases.into_iter().enumerate() {
            if let Some(expected) = expected {
                assert_eq!(run.steps[start + index].effects, expected, "case {index}");
            }
        }
    }

    #[test]
    fn mousefocus_replays_only_eligible_painted_split_entries_without_clicks() {
        use crate::protocol::OptionValue;

        let mut recorder = Recorder::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
            "clean",
            "hover",
        );
        for input in active_owned_prefix() {
            recorder.record(input);
        }
        let place = |grid, win, start_col| RedrawEvent::WinPos {
            grid,
            win,
            start_row: 0,
            start_col,
            width: 10,
            height: 2,
        };
        let option = |enabled| RedrawEvent::OptionSet {
            name: "mousefocus".into(),
            value: OptionValue::Bool(enabled),
        };
        let mode = |name: &str| RedrawEvent::ModeChange {
            mode: name.into(),
            mode_idx: 0,
        };
        let hover = CoreInput::UserAction {
            action: UserAction::HoverSplit { grid: 4, win: 41 },
        };
        let redraw = |events| CoreInput::RedrawBatch { events };
        for input in [
            redraw(vec![
                RedrawEvent::GridResize {
                    grid: 3,
                    width: 10,
                    height: 2,
                },
                RedrawEvent::GridResize {
                    grid: 4,
                    width: 10,
                    height: 2,
                },
                place(3, 31, 0),
                place(4, 41, 11),
                RedrawEvent::GridCursorGoto {
                    grid: 3,
                    row: 0,
                    col: 0,
                },
                RedrawEvent::MouseOff,
                RedrawEvent::Flush,
            ]),
            CoreInput::FramePainted,
            hover.clone(),
            redraw(vec![option(true), RedrawEvent::Flush]),
            CoreInput::FramePainted,
            hover.clone(),
            redraw(vec![mode("visual"), RedrawEvent::Flush]),
            hover.clone(),
            redraw(vec![mode("normal"), place(4, 42, 11), RedrawEvent::Flush]),
            hover.clone(),
            redraw(vec![place(4, 41, 11), option(false), RedrawEvent::Flush]),
            hover,
        ] {
            recorder.record(input);
        }
        let capture = recorder.finish();
        let run = verify_determinism_and_rebatch_invariance(&capture).unwrap();
        let entries: Vec<_> = capture
            .inputs
            .iter()
            .zip(&run.steps)
            .filter_map(|(input, step)| {
                matches!(input, CoreInput::UserAction { .. }).then_some(step.effects.as_slice())
            })
            .collect();
        assert_eq!(
            entries,
            [
                &[][..],
                &[CoreEffect::FocusHoveredSplit { win: 41 }],
                &[],
                &[],
                &[],
            ]
        );
    }

    #[test]
    fn pointer_replays_display_rows_between_paints_without_scrolling_the_winbar() {
        let mut recorder = Recorder::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
            "clean",
            "viewport",
        );
        let update = |topline, delta, added: u64| RedrawEvent::WinViewport {
            grid: 4,
            win: 41,
            topline,
            botline: 40 + added,
            curline: 33 + added,
            curcol: 0,
            line_count: Some(100 + added),
            scroll_delta: Some(delta),
        };
        let viewport = |topline, delta| update(topline, delta, 0);
        let press = |row| CoreInput::UserAction {
            action: UserAction::PointerCellClick {
                grid: 4,
                row,
                col: 0,
                button: "left".into(),
                action: "press".into(),
                modifier: String::new(),
            },
        };
        let redraw = |events| CoreInput::RedrawBatch { events };
        for input in active_owned_prefix().into_iter().chain([
            redraw(vec![
                RedrawEvent::GridResize {
                    grid: 4,
                    width: 10,
                    height: 10,
                },
                RedrawEvent::WinPos {
                    grid: 4,
                    win: 41,
                    start_row: 0,
                    start_col: 0,
                    width: 10,
                    height: 10,
                },
                RedrawEvent::WinViewportMargins {
                    grid: 4,
                    win: 41,
                    top: 1,
                    bottom: 0,
                    left: 0,
                    right: 0,
                },
                viewport(10, 0),
                RedrawEvent::Flush,
            ]),
            CoreInput::FramePainted,
            // A fold spans many buffer lines but occupies one displayed row.
            redraw(vec![
                viewport(30, 1),
                RedrawEvent::Flush,
                viewport(31, 1),
                RedrawEvent::Flush,
            ]),
            press(0),
            press(2),
            press(4),
            CoreInput::FramePainted,
            press(4),
            redraw(vec![viewport(30, -1), RedrawEvent::Flush]),
            press(4),
            press(9),
            // Inserting above the viewport preserves the prior one-row scroll.
            redraw(vec![update(31, 1, 1), RedrawEvent::Flush]),
            press(4),
            // A mixed edit and scroll makes the stale row ambiguous until repaint.
            redraw(vec![
                update(33, 2, 2),
                RedrawEvent::Flush,
                update(34, 1, 2),
                RedrawEvent::Flush,
            ]),
            press(4),
            CoreInput::FramePainted,
            press(4),
        ]) {
            recorder.record(input);
        }
        let run = verify_determinism_and_rebatch_invariance(&recorder.finish()).unwrap();
        let rows: Vec<_> = run
            .steps
            .iter()
            .filter_map(|step| {
                let hit = step.hit_target.as_ref()?;
                let sent = step.effects.iter().find_map(|effect| match effect {
                    CoreEffect::SendMouse { row, .. } => Some(*row),
                    _ => None,
                });
                Some((hit.row, sent))
            })
            .collect();
        assert_eq!(
            rows,
            [
                (0, Some(0)),
                (2, None),
                (4, Some(2)),
                (4, Some(4)),
                (4, Some(5)),
                (9, None),
                (4, Some(5)),
                (4, None),
                (4, Some(4)),
            ]
        );
    }

    #[test]
    fn pointer_tracks_paint_not_the_latest_flush_and_never_redirects_to_a_reused_grid() {
        let mut inputs = active_owned_prefix();
        let redraw = |events| CoreInput::RedrawBatch { events };
        let place = |win| RedrawEvent::WinPos {
            grid: 4,
            win,
            start_row: 0,
            start_col: 0,
            width: 10,
            height: 2,
        };
        let line = |text: &str| RedrawEvent::GridLine {
            grid: 4,
            row: 0,
            col_start: 0,
            cells: vec![GridLineCell {
                text: text.into(),
                hl_id: Some(0),
                repeat: 1,
            }],
            wrap: false,
        };
        let click = CoreInput::UserAction {
            action: UserAction::PointerCellClick {
                button: "left".into(),
                action: "press".into(),
                modifier: String::new(),
                grid: 4,
                row: 0,
                col: 0,
            },
        };
        inputs.extend([
            redraw(vec![
                RedrawEvent::GridResize {
                    grid: 4,
                    width: 10,
                    height: 2,
                },
                place(41),
                line("A"),
                RedrawEvent::Flush,
            ]),
            CoreInput::FramePainted,
            redraw(vec![line("B"), RedrawEvent::Flush]),
            click.clone(),
            CoreInput::FramePainted,
            click.clone(),
            redraw(vec![place(42), RedrawEvent::Flush]),
            click.clone(),
            redraw(vec![
                RedrawEvent::WinExternalPos { grid: 4, win: 42 },
                line("C"),
                RedrawEvent::Flush,
            ]),
            CoreInput::ExternalFramePainted { grid: 4 },
            redraw(vec![line("D"), RedrawEvent::Flush]),
            CoreInput::FramePainted,
            click.clone(),
            CoreInput::ExternalFramePainted { grid: 4 },
            click,
        ]);
        let mut recorder = Recorder::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
            "clean",
            "paint",
        );
        for input in inputs {
            recorder.record(input);
        }
        let run = verify_determinism_and_rebatch_invariance(&recorder.finish()).unwrap();
        let clicks: Vec<_> = run
            .steps
            .iter()
            .filter_map(|s| {
                s.hit_target
                    .as_ref()
                    .map(|h| (h.flush_index, h.cell_text.as_str(), h.win, s.effects.len()))
            })
            .collect();
        assert_eq!(
            clicks,
            [
                (1, "A", Some(41), 1),
                (2, "B", Some(41), 1),
                (2, "B", Some(41), 0),
                (4, "C", Some(42), 1),
                (5, "D", Some(42), 1)
            ]
        );
    }

    #[test]
    fn split_buffer_replay_rejects_an_old_association_after_inactive_replacement() {
        use crate::accessibility::Id;
        use crate::state::SplitBuffer;

        let tabline = RedrawEvent::TablineUpdate {
            current_tab: 1,
            tabs: vec![TabEntry {
                tab: 1,
                name: "right.txt".into(),
            }],
            current_buffer: 1,
            buffers: vec![
                BufferEntry {
                    buffer: 1,
                    name: "right.txt".into(),
                },
                BufferEntry {
                    buffer: 2,
                    name: "old.txt".into(),
                },
                BufferEntry {
                    buffer: 3,
                    name: "new.txt".into(),
                },
            ],
        };
        let mut initial = vec![tabline.clone()];
        for (grid, win, start_col) in [(2, 1000, 0), (3, 1001, 21)] {
            initial.push(RedrawEvent::GridResize {
                grid,
                width: 20,
                height: 8,
            });
            initial.push(RedrawEvent::WinPos {
                grid,
                win,
                start_row: 0,
                start_col,
                width: 20,
                height: 8,
            });
        }
        initial.push(RedrawEvent::GridCursorGoto {
            grid: 3,
            row: 0,
            col: 0,
        });
        initial.push(RedrawEvent::Flush);
        let lookup = |epoch, left_buffer, left_name: &str| CoreInput::AsyncCompletion {
            completion: AsyncCompletion::SplitBuffers {
                epoch,
                result: Some(vec![
                    (
                        1000,
                        SplitBuffer {
                            inspection: None,
                            kind: None,
                            buffer: left_buffer,
                            name: left_name.into(),
                        },
                    ),
                    (
                        1001,
                        SplitBuffer {
                            inspection: None,
                            buffer: 1,
                            name: "right.txt".into(),
                            kind: None,
                        },
                    ),
                ]),
            },
        };
        let flush = || CoreInput::RedrawBatch {
            events: vec![RedrawEvent::Flush],
        };
        let mut inputs = active_owned_prefix();
        inputs.extend([
            CoreInput::RedrawBatch { events: initial },
            // Lookup 1 is still pending. Nvim replaces an inactive buffer; tabline
            // is redrawn but its current buffer and listed buffer names do not change.
            CoreInput::RedrawBatch {
                events: vec![tabline, RedrawEvent::Flush],
            },
            lookup(1, 2, "old.txt"),
            flush(),
            lookup(2, 3, "new.txt"),
            flush(),
            flush(),
        ]);
        let capture = Capture {
            schema_version: CAPTURE_SCHEMA_VERSION,
            nina_version: crate::VERSION.to_string(),
            nvim_version: Some(NvimVersion::new(0, 13, 0, false)),
            config_identity: "clean+ui2".into(),
            fixture_provenance: "unit:split-buffer-replacement".into(),
            launch_mode: LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            initial_columns: 80,
            initial_lines: 24,
            emit_initial_attach: true,
            inputs,
        };
        let run = verify_determinism_and_rebatch_invariance(&capture).unwrap();
        // A metadata reply can repaint the retained frame without publishing
        // another flush. The original flush must not be rewritten retroactively.
        let retained = run.steps[run.steps.len() - 3]
            .retained_frame
            .as_deref()
            .unwrap();
        assert_eq!(retained.flush_index, 3);
        assert_eq!(retained.split_buffers[&1000].name, "new.txt");
        for (flush, names) in [
            (3, ["", "right.txt"]),
            (4, ["new.txt", "right.txt"]),
            (5, ["new.txt", "right.txt"]),
        ] {
            let root = accessible_tree(&run, flush).unwrap();
            for (win, name) in [(1000, names[0]), (1001, names[1])] {
                let split = root
                    .children
                    .iter()
                    .find(|node| node.id == Id::Window(win))
                    .unwrap();
                assert_eq!(split.name, name, "window {win} at flush {flush}");
            }
        }
        // The live view projects the retained frame as soon as the reply repaints it.
        let after_reply = run.steps.len() - 2;
        let live = accessible_tree_after_step(&run, after_reply).unwrap();
        let left = live.children.iter().position(|n| n.id == Id::Window(1000));
        let left = left.unwrap();
        assert_eq!(live.children[left].name, "new.txt");
        let mut wrong = live.children[left].clone();
        wrong.name = "old.txt".into();
        let err = verify_expectations(
            &run,
            &[Expectation::AccessibleNodeAfterStep {
                step: after_reply,
                path: vec![left],
                expected: Box::new(wrong),
            }],
        )
        .unwrap_err();
        assert_eq!(
            (err.step_index, err.flush_index),
            (Some(after_reply - 1), Some(3))
        );
        assert!(
            err.subject.ends_with("Window(1000)): name"),
            "{}",
            err.subject
        );
        assert_eq!(
            run.all_effects
                .iter()
                .filter(|e| matches!(e, CoreEffect::QuerySplitBuffers { .. }))
                .count(),
            2,
            "one initial lookup, one replacement lookup, no queries on unchanged flushes"
        );
    }

    #[test]
    fn metadata_never_blocks_modal_prompt_and_late_or_failed_reply_cannot_corrupt_other_rows() {
        use crate::accessibility::{Id, Node, Role};
        let mut inputs = active_owned_prefix();
        inputs.extend([
            // Tabline lists buffers 1 and 2 -> core emits QueryMetadata (request_id 1 for buf 1, 2 for buf 2).
            CoreInput::RedrawBatch {
                events: vec![
                    RedrawEvent::TablineUpdate {
                        current_tab: 1,
                        tabs: vec![TabEntry {
                            tab: 1,
                            name: "a.rs".into(),
                        }],
                        current_buffer: 1,
                        buffers: vec![
                            BufferEntry {
                                buffer: 1,
                                name: "a.rs".into(),
                            },
                            BufferEntry {
                                buffer: 2,
                                name: "b.rs".into(),
                            },
                        ],
                    },
                    RedrawEvent::Flush,
                ],
            },
            CoreInput::AsyncCompletion {
                completion: AsyncCompletion::Ui2Windows {
                    windows: crate::state::Ui2Windows {
                        dialog: Some(1010),
                        ..Default::default()
                    },
                },
            },
            // While both metadata replies are still pending, a modal prompt float renders and user answers 'y'.
            CoreInput::RedrawBatch {
                events: vec![
                    RedrawEvent::GridResize {
                        grid: 10,
                        width: 20,
                        height: 1,
                    },
                    RedrawEvent::WinFloatPos {
                        grid: 10,
                        win: 1010,
                        anchor: "NW".into(),
                        anchor_grid: 1,
                        anchor_row: 10.0,
                        anchor_col: 5.0,
                        focusable: true,
                        zindex: 61,
                        compindex: Some(1),
                        screen_row: Some(10),
                        screen_col: Some(5),
                    },
                    RedrawEvent::GridLine {
                        grid: 10,
                        row: 0,
                        col_start: 0,
                        cells: vec![GridLineCell {
                            text: "?".into(),
                            hl_id: Some(1),
                            repeat: 1,
                        }],
                        wrap: false,
                    },
                    RedrawEvent::Flush,
                ],
            },
            CoreInput::UserAction {
                action: UserAction::KeyInput {
                    keys: "y".to_string(),
                },
            },
            // Buffer 2 is closed and replaced by buffer 3 before the old replies arrive.
            CoreInput::RedrawBatch {
                events: vec![
                    RedrawEvent::TablineUpdate {
                        current_tab: 1,
                        tabs: vec![TabEntry {
                            tab: 1,
                            name: "a.rs".into(),
                        }],
                        current_buffer: 1,
                        buffers: vec![
                            BufferEntry {
                                buffer: 1,
                                name: "a.rs".into(),
                            },
                            BufferEntry {
                                buffer: 3,
                                name: "c.rs".into(),
                            },
                        ],
                    },
                    RedrawEvent::Flush,
                ],
            },
            // Late reply for removed buffer 2 (request_id 2) -> must be ignored!
            CoreInput::AsyncCompletion {
                completion: AsyncCompletion::Metadata {
                    request_id: 2,
                    result: Ok(BufferMetadata {
                        modified: true,
                        full_name: "/old/b.rs".into(),
                    }),
                },
            },
            // Failed read for current buffer 3 (request_id 3) must not decorate any buffer.
            CoreInput::AsyncCompletion {
                completion: AsyncCompletion::Metadata {
                    request_id: 3,
                    result: Err("Invalid buffer id: 3".into()),
                },
            },
            // Buffer 1 is still listed, so completing its stale read triggers a fresh request.
            CoreInput::AsyncCompletion {
                completion: AsyncCompletion::Metadata {
                    request_id: 1,
                    result: Ok(BufferMetadata {
                        modified: false,
                        full_name: "/old/a.rs".into(),
                    }),
                },
            },
            // Current reply for buffer 1 (request_id 4, epoch 2) is accepted.
            CoreInput::AsyncCompletion {
                completion: AsyncCompletion::Metadata {
                    request_id: 4,
                    result: Ok(BufferMetadata {
                        modified: true,
                        full_name: "/work/a.rs".into(),
                    }),
                },
            },
        ]);

        let capture = Capture {
            schema_version: CAPTURE_SCHEMA_VERSION,
            nina_version: crate::VERSION.to_string(),
            nvim_version: Some(NvimVersion::new(0, 13, 0, false)),
            config_identity: "clean+ui2".to_string(),
            fixture_provenance: "unit:metadata-nonblocking".to_string(),
            launch_mode: LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            initial_columns: 80,
            initial_lines: 24,
            emit_initial_attach: true,
            inputs,
        };

        let run = replay_capture(&capture);

        let check = |name: &str| Expectation::AccessibleNode {
            flush: 1,
            path: vec![0, 0],
            expected: Box::new(Node {
                id: Id::Buffer(1),
                role: Role::Option,
                name: name.into(),
                description: None,
                selected: Some(true),
                modified: None,
                active: None,
                count: None,
                value: String::new(),
                styles: vec![],
                omitted_cells: 0,
                children: vec![],
            }),
        };
        verify_expectations(&run, &[check("a.rs")]).unwrap();
        let err = verify_expectations(&run, &[check("wrong")]).unwrap_err();
        assert_eq!(err.flush_index, Some(1));
        assert!(err.subject.contains("Buffer(1)"));
        let mut subtree = accessible_tree(&run, 1).unwrap();
        subtree.children[0].children[1].id = Id::Buffer(999);
        let wrong = Expectation::AccessibleNode {
            flush: 1,
            path: vec![],
            expected: Box::new(subtree),
        };
        let err = verify_expectations(&run, &[wrong]).unwrap_err();
        assert!(err.subject.contains("[0, 1]"));
        assert_eq!(err.actual, "Buffer(2)");
        // The dialog is identified before either buffer lookup completes.
        assert_eq!(
            run.published_frames[1].ui2_windows.role(1010),
            Some(crate::presentation::scene::FloatRole::Dialog)
        );
        verify_expectations(
            &run,
            &[
                Expectation::CellEquals {
                    flush: 2,
                    grid: 10,
                    row: 0,
                    col: 0,
                    expected: "?".into(),
                },
                Expectation::EffectEmittedAtStep {
                    step: 5,
                    expected: CoreEffect::SendInput { keys: "y".into() },
                },
                Expectation::FinalBufferMetadata {
                    buffer: 1,
                    expected: Some(BufferMetadata {
                        modified: true,
                        full_name: "/work/a.rs".into(),
                    }),
                },
                Expectation::FinalBufferMetadata {
                    buffer: 2,
                    expected: None,
                },
                Expectation::FinalBufferMetadata {
                    buffer: 3,
                    expected: None,
                },
            ],
        )
        .unwrap();

        // Confirm metadata queries targeted buffer handles directly.
        assert!(run.all_effects.contains(&CoreEffect::QueryMetadata {
            request_id: 2,
            target: MetadataTarget::Buffer { buffer: 2 },
            epoch: 1,
        }));
    }

    #[test]
    fn delayed_buffer_metadata_coalesces_and_converges_without_warning() {
        use std::sync::{Arc, Mutex};
        #[derive(Clone, Default)]
        struct Log(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Log {
            fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().write(data)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let log = Log::default();
        let writer = log.clone();
        let _guard = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .without_time()
                .with_ansi(false)
                .with_max_level(tracing::Level::DEBUG)
                .with_writer(move || writer.clone())
                .finish(),
        );
        let mut core = SessionCore::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
        );
        for input in active_owned_prefix() {
            core.step(input);
        }
        let redraw = |revision: i32| CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::TablineUpdate {
                    current_tab: 1,
                    tabs: vec![],
                    current_buffer: 1,
                    buffers: (1..=3)
                        .map(|buffer| BufferEntry {
                            buffer,
                            name: format!("revision-{revision}-{buffer}.rs"),
                        })
                        .collect(),
                },
                RedrawEvent::Flush,
            ],
        };
        let queries = |effects: Vec<CoreEffect>| {
            effects
                .into_iter()
                .filter_map(|effect| match effect {
                    CoreEffect::QueryMetadata {
                        request_id,
                        target: MetadataTarget::Buffer { buffer },
                        epoch,
                    } => Some((buffer, request_id, epoch)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let reply = |request_id, result| CoreInput::AsyncCompletion {
            completion: AsyncCompletion::Metadata { request_id, result },
        };
        let initial = queries(core.step(redraw(1)));
        assert_eq!(
            initial.iter().map(|query| query.0).collect::<Vec<_>>(),
            [1, 2, 3]
        );
        for revision in 2..=8 {
            assert_eq!(queries(core.step(redraw(revision))), []);
        }
        let stale_metadata = BufferMetadata {
            modified: true,
            full_name: "/stale-name.rs".into(),
        };
        let mut latest = Vec::new();
        for (buffer, request, _) in initial {
            let result = if buffer == 2 {
                Err("read failed".into())
            } else {
                Ok(stale_metadata.clone())
            };
            let refresh = queries(core.step(reply(request, result)));
            let [(target, replacement, epoch)] = refresh[..] else {
                panic!("expected one refresh: {refresh:?}")
            };
            assert_eq!((target, epoch), (buffer, 8));
            latest.push((buffer, replacement, request));
        }
        assert!(core.presented_frame().buffer_metadata.is_empty());
        for (buffer, request, stale_request) in latest {
            let current = BufferMetadata {
                modified: buffer == 2,
                full_name: format!("/work/revision-8-{buffer}.rs"),
            };
            assert_eq!(queries(core.step(reply(request, Ok(current.clone())))), []);
            assert_eq!(
                queries(core.step(reply(stale_request, Ok(stale_metadata.clone())))),
                []
            );
            assert_eq!(
                core.presented_frame().buffer_metadata.get(&buffer),
                Some(&current)
            );
        }
        let last_good = Arc::clone(&core.presented_frame().buffer_metadata);
        let fresh = queries(core.step(redraw(9)));
        assert_eq!(fresh.len(), 3);
        for (_, request, _) in fresh {
            assert_eq!(
                queries(core.step(reply(request, Err("private API error text".into())))),
                []
            );
        }
        assert_eq!(core.presented_frame().buffer_metadata, last_good);
        let retry = queries(core.step(redraw(10)));
        assert_eq!(retry.len(), 3, "a failure must release its slot");
        let version = core.presented_frame().buffer_metadata_version;
        for (buffer, request, _) in retry {
            core.step(reply(request, Ok(last_good[&buffer].clone())));
        }
        assert_eq!(core.presented_frame().buffer_metadata_version, version);
        assert!(Arc::ptr_eq(
            &core.presented_frame().buffer_metadata,
            &last_good
        ));

        // A reply for an unflushed rename must not change the old row's modified marker.
        let CoreInput::RedrawBatch { mut events } = redraw(11) else {
            unreachable!()
        };
        let flush = events.pop().unwrap();
        let requests = queries(core.step(CoreInput::RedrawBatch { events }));
        let (buffer, request, _) = requests[0];
        let mut changed = last_good[&buffer].clone();
        changed.modified = !changed.modified;
        changed.full_name = "/work/revision-11-1.rs".into();
        core.step(reply(request, Ok(changed.clone())));
        assert_eq!(core.presented_frame().buffer_metadata, last_good);
        core.step(CoreInput::RedrawBatch {
            events: vec![flush],
        });
        assert_eq!(core.presented_frame().buffer_metadata[&buffer], changed);
        assert_eq!(core.presented_frame().buffer_metadata_version, version + 1);

        let log = log.0.lock().unwrap();
        let log = String::from_utf8_lossy(&log);
        assert!(!log.contains("WARN") && !log.contains("ERROR"), "{log}");
        assert!(log.contains("discarded stale optional buffer metadata reply"));
        assert!(log.contains("optional buffer metadata read failed"));
        assert!(!log.contains("private API error text") && !log.contains("/stale-name.rs"));
    }

    #[test]
    fn disconnect_stops_input_distinguishes_cause_and_retry_never_replays_stale_input() {
        let mut inputs = active_owned_prefix();
        inputs.extend([
            CoreInput::RedrawBatch {
                events: vec![
                    RedrawEvent::GridResize {
                        grid: 1,
                        width: 40,
                        height: 10,
                    },
                    RedrawEvent::Flush,
                ],
            },
            // Clipboard read is recorded as effect and completed from trace without touching OS.
            CoreInput::UserAction {
                action: UserAction::RequestClipboardRead,
            },
            CoreInput::AsyncCompletion {
                completion: AsyncCompletion::ClipboardRead {
                    request_id: 1,
                    result: Ok("recorded-clipboard-text".into()),
                },
            },
            // Unexpected child exit with input arriving right after.
            CoreInput::AsyncCompletion {
                completion: AsyncCompletion::TransportLost {
                    cause: DisconnectCause::ChildExited {
                        executable: "nvim".into(),
                        exit_code: Some(137),
                        signal: Some(9),
                    },
                },
            },
            CoreInput::UserAction {
                action: UserAction::KeyInput {
                    keys: "STALE_EDIT".into(),
                },
            },
            // A late eligibility result must not reopen the disconnected session.
            CoreInput::AsyncCompletion {
                completion: AsyncCompletion::EligibilityChecked {
                    version: NvimVersion::new(0, 13, 0, false),
                    ui2: crate::protocol::Ui2ProbeStatus::Active,
                },
            },
            CoreInput::RedrawBatch {
                events: vec![RedrawEvent::Flush],
            },
            // User clicks explicit retry -> emits RetrySession, never sends STALE_EDIT.
            CoreInput::UserAction {
                action: UserAction::RequestRetry,
            },
        ]);

        let capture = Capture {
            schema_version: CAPTURE_SCHEMA_VERSION,
            nina_version: crate::VERSION.to_string(),
            nvim_version: Some(NvimVersion::new(0, 13, 0, false)),
            config_identity: "clean+ui2".to_string(),
            fixture_provenance: "unit:disconnect-clipboard-retry".to_string(),
            launch_mode: LaunchMode::Owned {
                executable: None,
                args: vec!["--clean".into()],
            },
            initial_columns: 40,
            initial_lines: 10,
            emit_initial_attach: true,
            inputs,
        };

        let run = replay_capture(&capture);

        assert_eq!(
            run.last_clipboard_read,
            Some(Ok("recorded-clipboard-text".to_string()))
        );
        assert!(
            run.all_effects
                .contains(&CoreEffect::ClipboardRead { request_id: 1 })
        );
        assert!(
            !run.all_effects
                .iter()
                .any(|e| matches!(e, CoreEffect::SendInput { keys } if keys == "STALE_EDIT"))
        );
        assert!(run.all_effects.contains(&CoreEffect::RetrySession {
            offer: RetryOffer::NewOwnedLaunch {
                executable: None,
                args: vec!["--clean".into()],
            },
        }));
        assert_eq!(run.steps[5].lifecycle, SessionLifecycleKind::Disconnected);
        assert_eq!(run.steps[7].lifecycle, SessionLifecycleKind::Disconnected);
        assert!(!run.steps[8].flushed);
        assert_eq!(run.published_frames.len(), 1);
        assert_eq!(run.steps[9].lifecycle, SessionLifecycleKind::Starting);
        assert_eq!(run.final_frame.grids[&1].width, 40);
        assert!(!run.final_frame.editable);
        assert!(
            run.final_frame
                .disconnected
                .as_ref()
                .unwrap()
                .dispatch
                .is_none()
        );
    }

    #[test]
    fn a_failed_retry_keeps_the_lost_session_explained_and_retry_offered() {
        use crate::state::{
            DisconnectInfo, DispatchOutcome, InterruptedDispatch, RetryStatus, SessionLifecycle,
        };

        let endpoint = "/tmp/lost.sock".to_string();
        let mut core = SessionCore::new(
            LaunchMode::Attach {
                endpoint: endpoint.clone(),
            },
            80,
            24,
        );
        let complete = |core: &mut SessionCore, completion| {
            core.step(CoreInput::AsyncCompletion { completion })
        };
        let retry = |core: &mut SessionCore| {
            core.step(CoreInput::UserAction {
                action: UserAction::RequestRetry,
            })
        };
        let disconnected = |core: &SessionCore| -> DisconnectInfo {
            let SessionLifecycle::Disconnected { info } = core.lifecycle() else {
                panic!("expected Disconnected, got {:?}", core.lifecycle());
            };
            assert_eq!(core.presented_frame().disconnected.as_ref(), Some(info));
            assert!(!core.presented_frame().editable);
            info.clone()
        };
        for input in active_owned_prefix() {
            core.step(input);
        }
        let cause = DisconnectCause::ServerStateUnknown {
            endpoint: endpoint.clone(),
            detail: "EOF".into(),
        };
        let dispatch = InterruptedDispatch {
            outcome: Some(DispatchOutcome::PossiblyApplied),
            earlier_action_unconfirmed: false,
        };
        complete(
            &mut core,
            AsyncCompletion::TransportInterrupted {
                cause: cause.clone(),
                dispatch,
            },
        );
        let lost = disconnected(&core);
        assert_eq!(lost.dispatch, Some(dispatch));
        assert_eq!(lost.retry_status, RetryStatus::Offered);

        // While pending, the window still names the lost session.
        let offer = RetryOffer::RetryServer {
            endpoint: endpoint.clone(),
        };
        assert_eq!(
            retry(&mut core),
            vec![CoreEffect::RetrySession {
                offer: offer.clone()
            }]
        );
        assert_eq!(core.lifecycle(), &SessionLifecycle::Starting);
        let pending = core.presented_frame().disconnected.clone().unwrap();
        assert_eq!(pending.cause, cause);
        assert_eq!(pending.retry_status, RetryStatus::Pending);

        // Unreachable replacement: still disconnected from the original session.
        complete(
            &mut core,
            AsyncCompletion::StartupFailed {
                reason: crate::protocol::RefusalReason::UnreachableEndpoint {
                    endpoint: endpoint.clone(),
                    reason: "connection refused".into(),
                },
            },
        );
        let failed = disconnected(&core);
        assert_eq!(failed.cause, cause);
        assert_eq!(failed.dispatch, Some(dispatch));
        assert!(matches!(&failed.retry_status,
            RetryStatus::Failed { detail } if detail.contains("connection refused")));

        // Ineligible replacement: refused, detached, and recovery is offered again.
        assert_eq!(
            retry(&mut core),
            vec![CoreEffect::RetrySession {
                offer: offer.clone()
            }]
        );
        complete(&mut core, AsyncCompletion::TransportReady);
        complete(&mut core, AsyncCompletion::UiAttached);
        assert_eq!(
            core.presented_frame()
                .disconnected
                .as_ref()
                .unwrap()
                .dispatch,
            Some(dispatch)
        );
        let effects = complete(
            &mut core,
            AsyncCompletion::EligibilityChecked {
                version: NvimVersion::new(0, 13, 0, false),
                ui2: crate::protocol::Ui2ProbeStatus::Inactive {
                    module_loaded: false,
                    reason: "not loaded".into(),
                },
            },
        );
        assert!(matches!(
            effects.as_slice(),
            [CoreEffect::RefuseAndClose {
                detach_only: true,
                ..
            }]
        ));
        let refused = disconnected(&core);
        assert_eq!(refused.cause, cause);
        assert!(matches!(&refused.retry_status,
            RetryStatus::Failed { detail } if detail.contains("ui2 is inactive")));

        // A replacement lost before eligibility is another failed retry.
        retry(&mut core);
        complete(&mut core, AsyncCompletion::TransportReady);
        complete(
            &mut core,
            AsyncCompletion::TransportLost {
                cause: DisconnectCause::ServerStateUnknown {
                    endpoint: endpoint.clone(),
                    detail: "reset".into(),
                },
            },
        );
        let dropped = disconnected(&core);
        assert_eq!(dropped.cause, cause);
        assert!(matches!(&dropped.retry_status,
            RetryStatus::Failed { detail } if detail.contains("reset")));

        // Eligibility without a fresh target cannot release the old frame or input.
        retry(&mut core);
        for input in active_owned_prefix() {
            core.step(input);
        }
        let key = |keys: &str| CoreInput::UserAction {
            action: UserAction::KeyInput { keys: keys.into() },
        };
        assert_eq!(core.lifecycle(), &SessionLifecycle::Starting);
        assert_eq!(core.step(key("stale")), Vec::new());
        core.step(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::GridResize {
                    grid: 1,
                    width: 40,
                    height: 10,
                },
                RedrawEvent::GridCursorGoto {
                    grid: 1,
                    row: 0,
                    col: 0,
                },
                RedrawEvent::Flush,
            ],
        });
        assert_eq!(core.lifecycle(), &SessionLifecycle::Active);
        assert_eq!(core.presented_frame().disconnected, None);
        assert_eq!(
            core.step(key("fresh")),
            vec![CoreEffect::SendInput {
                keys: "fresh".into()
            }]
        );
        complete(
            &mut core,
            AsyncCompletion::TransportLost {
                cause: cause.clone(),
            },
        );
        assert_eq!(disconnected(&core).retry_status, RetryStatus::Offered);
    }

    #[test]
    fn attach_uses_the_servers_size_until_eligible_and_without_it_nina_size() {
        let attach = |server_size: Option<(u16, u16)>, ui2| {
            let mut inputs = Vec::new();
            if let Some((columns, lines)) = server_size {
                inputs.push(CoreInput::AsyncCompletion {
                    completion: AsyncCompletion::ServerSize { columns, lines },
                });
            }
            inputs.extend([
                CoreInput::AsyncCompletion {
                    completion: AsyncCompletion::TransportReady,
                },
                CoreInput::AsyncCompletion {
                    completion: AsyncCompletion::UiAttached,
                },
                CoreInput::AsyncCompletion {
                    completion: AsyncCompletion::EligibilityChecked {
                        version: NvimVersion::new(0, 13, 0, false),
                        ui2,
                    },
                },
            ]);
            let capture = Capture {
                schema_version: CAPTURE_SCHEMA_VERSION,
                nina_version: crate::VERSION.to_string(),
                nvim_version: Some(NvimVersion::new(0, 13, 0, false)),
                config_identity: "attach-size".to_string(),
                fixture_provenance: "unit:attach-size".to_string(),
                launch_mode: LaunchMode::Attach {
                    endpoint: "/tmp/size.sock".into(),
                },
                initial_columns: 132,
                initial_lines: 40,
                emit_initial_attach: false,
                inputs,
            };
            // Through JSON, as a recorded capture would be.
            let json = serde_json::to_string(&capture).unwrap();
            let run = replay_capture(&serde_json::from_str(&json).unwrap());
            run.all_effects
                .into_iter()
                .filter_map(|effect| match effect {
                    CoreEffect::AttachUi { width, height, .. } => Some(("attach", width, height)),
                    CoreEffect::ResizeUi { width, height } => Some(("resize", width, height)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let inactive = || crate::protocol::Ui2ProbeStatus::Inactive {
            module_loaded: false,
            reason: "not loaded".into(),
        };
        let active = || crate::protocol::Ui2ProbeStatus::Active;

        assert_eq!(
            attach(Some((80, 24)), active()),
            [("attach", 80, 24), ("resize", 132, 40)]
        );
        assert_eq!(attach(Some((80, 24)), inactive()), [("attach", 80, 24)]);
        assert_eq!(attach(Some((132, 40)), active()), [("attach", 132, 40)]);
        // Captures recorded before the server size was observed replay as before.
        assert_eq!(attach(None, active()), [("attach", 132, 40)]);
    }

    #[test]
    fn recorded_startup_refusal_does_not_dispatch_input_or_choose_another_target() {
        let endpoint = "/tmp/unavailable.sock".to_string();
        for wording in ["connection refused", "replacement diagnostic wording"] {
            let reason = crate::protocol::RefusalReason::UnreachableEndpoint {
                endpoint: endpoint.clone(),
                reason: wording.into(),
            };
            let capture = Capture {
                schema_version: CAPTURE_SCHEMA_VERSION,
                nina_version: crate::VERSION.into(),
                nvim_version: None,
                config_identity: "startup-refusal".into(),
                fixture_provenance: "unit:startup-refusal".into(),
                launch_mode: LaunchMode::Attach {
                    endpoint: endpoint.clone(),
                },
                initial_columns: 80,
                initial_lines: 24,
                emit_initial_attach: false,
                inputs: vec![
                    CoreInput::AsyncCompletion {
                        completion: AsyncCompletion::StartupFailed {
                            reason: reason.clone(),
                        },
                    },
                    CoreInput::RedrawBatch {
                        events: vec![RedrawEvent::Flush, RedrawEvent::Flush],
                    },
                    CoreInput::UserAction {
                        action: UserAction::KeyInput { keys: "x".into() },
                    },
                ],
            };
            let record = serde_json::to_string(&capture).unwrap();
            let run =
                verify_determinism_and_rebatch_invariance(&serde_json::from_str(&record).unwrap())
                    .unwrap();
            assert_eq!(run.final_lifecycle, SessionLifecycleKind::Refused);
            assert!(!run.final_frame.editable);
            assert_eq!(
                run.all_effects,
                [CoreEffect::RefuseAndClose {
                    reason,
                    detach_only: true
                }]
            );
        }
    }

    #[test]
    fn unsupported_version_refuses_and_marks_attach_detach_only() {
        let capture = Capture {
            schema_version: CAPTURE_SCHEMA_VERSION,
            nina_version: crate::VERSION.to_string(),
            nvim_version: Some(NvimVersion::new(0, 12, 9, false)),
            config_identity: "old-nvim".to_string(),
            fixture_provenance: "unit:unsupported-version".to_string(),
            launch_mode: LaunchMode::Attach {
                endpoint: "/tmp/old.sock".into(),
            },
            initial_columns: 80,
            initial_lines: 24,
            emit_initial_attach: false,
            inputs: vec![CoreInput::AsyncCompletion {
                completion: AsyncCompletion::EligibilityChecked {
                    version: NvimVersion::new(0, 12, 9, false),
                    ui2: crate::protocol::Ui2ProbeStatus::Unverifiable {
                        reason: "skipped".into(),
                    },
                },
            }],
        };

        let run = replay_capture(&capture);
        assert_eq!(run.final_lifecycle, SessionLifecycleKind::Refused);
        assert!(!run.final_frame.editable);
        assert_eq!(
            run.all_effects,
            vec![CoreEffect::RefuseAndClose {
                reason: crate::protocol::RefusalReason::UnsupportedVersion {
                    session: "/tmp/old.sock".into(),
                    observed: NvimVersion::new(0, 12, 9, false),
                    minimum: "0.13.0".into(),
                },
                detach_only: true,
            }]
        );
    }
}
