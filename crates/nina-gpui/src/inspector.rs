//! Development-only inspection and presentation experiments for live and recorded frames.

use std::sync::Arc;

use gpui::{
    AnyElement, App, AppContext, Bounds, Context, FocusHandle, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement, Render, Role, SharedString, StatefulInteractiveElement, Styled,
    Task, TitlebarOptions, WeakEntity, Window, WindowBounds, WindowOptions, accesskit, div, px,
    rgb, size,
};
use nina_core::inspection::{Inspection, Object, ObjectId, Provenance};
use nina_core::presentation::ChromeRole;
use nina_core::presentation::scene::{EffectsConfig, MotionMode, PresentationScene, Rect, Tuning};
use nina_core::presentation::sidebar::Rgb;
use nina_core::replay::{
    Capture, CompletionReveal, PopupmenuReceipt, ReplayRun, replay_with_tuning, scene_at_step,
};
use nina_core::state::{CoreInput, CursorPosition, HitTarget, PresentedFrame};
use nina_core::typography::Reason;

use crate::cell_painter::{
    CellEvidence, ChromeSample, FontEvidence, GridFont, resolve_cell_colors,
};
use crate::workspace_view::NinaWorkspaceView;

const LIME: u32 = 0x00c8_f487;
const MUTED: u32 = 0x00a4_b1a7;
const PANEL: u32 = 0x001c_211f;

/// Stable accessible ID, visible title and setting, in panel order.
#[derive(Clone, Copy)]
struct Control(&'static str, &'static str, Value);

const COMPLETION_FADE: Control =
    Control("motion-duration", "Completion fade", Value::MotionDuration);
const POPUP_SCALE: Control = Control(
    "popupmenu-scale",
    "Popup scale",
    Value::Scale(ChromeRole::Popupmenu),
);
const MOTION: Control = Control("motion", "Motion", Value::Motion);
const REPLAY_CONTROLS: &[Control] = &[POPUP_SCALE, MOTION, COMPLETION_FADE];
const CONTROLS: &[Control] = {
    use self::Contrast::{Base, Distinguishing, Remaining};
    use self::Effect::{
        BellRipple, BusyShimmer, ChangeGlow, CursorTrail, Elevation, FocusDim, Interline, ModeTint,
        ScrollFade, TypingGhost,
    };
    use self::Response::{CursorGlide, GlowLimit, ScrollHold, ScrollSettle};
    use ChromeRole::{Header, Label, Status, Title};
    use Value::{Contrast, Effect, Response, Scale, SidebarScale};

    &[
        Control("title-scale", "Title scale", Scale(Title)),
        Control("label-scale", "Label scale", Scale(Label)),
        Control("header-scale", "Header scale", Scale(Header)),
        Control("status-scale", "Status scale", Scale(Status)),
        POPUP_SCALE,
        Control("sidebar-scale", "Sidebar scale", SidebarScale),
        Control("contrast-base", "Contrast floor · base", Contrast(Base)),
        Control(
            "contrast-distinguishing",
            "Contrast floor · distinguishing",
            Contrast(Distinguishing),
        ),
        Control(
            "contrast-remaining",
            "Contrast floor · remaining",
            Contrast(Remaining),
        ),
        MOTION,
        COMPLETION_FADE,
        Control("scroll-hold", "Wheel hold", Response(ScrollHold)),
        Control("scroll-settle", "Scroll settle", Response(ScrollSettle)),
        Control("cursor-glide", "Cursor glide", Response(CursorGlide)),
        Control("glow-cell-limit", "Change glow cutoff", Response(GlowLimit)),
        Control("cursor-trail", "Cursor trail", Effect(CursorTrail)),
        Control("focus-dim", "Focus dim", Effect(FocusDim)),
        Control("mode-tint", "Mode tint", Effect(ModeTint)),
        Control("elevation", "Elevation", Effect(Elevation)),
        Control("interline", "Interline inspection", Effect(Interline)),
        Control("scroll-fade", "Scroll fade", Effect(ScrollFade)),
        Control("busy-shimmer", "Busy shimmer", Effect(BusyShimmer)),
        Control("bell-ripple", "Bell ripple", Effect(BellRipple)),
        Control("change-glow", "Change glow", Effect(ChangeGlow)),
        Control("typing-ghost", "Typing ghost", Effect(TypingGhost)),
    ]
};

#[derive(Clone, Copy)]
enum Value {
    Scale(ChromeRole),
    SidebarScale,
    Contrast(Contrast),
    Motion,
    MotionDuration,
    Response(Response),
    Effect(Effect),
}

#[derive(Clone, Copy)]
enum Effect {
    CursorTrail,
    FocusDim,
    ModeTint,
    Elevation,
    Interline,
    ScrollFade,
    BusyShimmer,
    BellRipple,
    ChangeGlow,
    TypingGhost,
}

impl Effect {
    fn field(self, effects: &mut EffectsConfig) -> &mut bool {
        match self {
            Self::CursorTrail => &mut effects.cursor_trail,
            Self::FocusDim => &mut effects.focus_dim,
            Self::ModeTint => &mut effects.mode_tint,
            Self::Elevation => &mut effects.elevation,
            Self::Interline => &mut effects.interline,
            Self::ScrollFade => &mut effects.scroll_fade,
            Self::BusyShimmer => &mut effects.busy_shimmer,
            Self::BellRipple => &mut effects.bell_ripple,
            Self::ChangeGlow => &mut effects.change_glow,
            Self::TypingGhost => &mut effects.typing_ghost,
        }
    }

    fn get(self, mut effects: EffectsConfig) -> bool {
        *self.field(&mut effects)
    }
}

#[derive(Clone, Copy)]
enum Contrast {
    Base,
    Distinguishing,
    Remaining,
}

impl Contrast {
    fn field(self, tuning: &mut Tuning) -> &mut f64 {
        match self {
            Self::Base => &mut tuning.contrast_base,
            Self::Distinguishing => &mut tuning.contrast_distinguishing,
            Self::Remaining => &mut tuning.contrast_remaining,
        }
    }

    fn get(self, mut tuning: Tuning) -> f64 {
        *self.field(&mut tuning)
    }
}

/// Independently tunable motion timings and the local-change cutoff.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Response {
    ScrollHold,
    ScrollSettle,
    CursorGlide,
    GlowLimit,
}

impl Response {
    fn field(self, tuning: &mut Tuning) -> &mut u16 {
        match self {
            Self::ScrollHold => &mut tuning.scroll_hold_ms,
            Self::ScrollSettle => &mut tuning.scroll_settle_ms,
            Self::CursorGlide => &mut tuning.cursor_glide_ms,
            Self::GlowLimit => &mut tuning.glow_cell_limit,
        }
    }

    fn get(self, mut tuning: Tuning) -> u16 {
        *self.field(&mut tuning)
    }
}

impl Value {
    /// `true` when the value differs from its launch baseline.
    fn overridden(self, tuning: &Tuning, base: Tuning) -> bool {
        match self {
            Self::Scale(role) => differs(
                f64::from(tuning.type_scale().factor(role)),
                f64::from(base.type_scale().factor(role)),
                0.05,
            ),
            Self::SidebarScale => differs(
                f64::from(tuning.sidebar_scale),
                f64::from(base.sidebar_scale),
                0.05,
            ),
            Self::Contrast(contrast) => differs(contrast.get(*tuning), contrast.get(base), 0.5),
            Self::Motion => tuning.motion_mode != base.motion_mode,
            Self::MotionDuration => tuning.motion_duration_ms != base.motion_duration_ms,
            Self::Response(response) => response.get(*tuning) != response.get(base),
            Self::Effect(effect) => effect.get(tuning.effects) != effect.get(base.effects),
        }
    }

    /// Current and baseline values rendered as text.
    fn describe(self, tuning: &Tuning, base: Tuning) -> String {
        match self {
            Self::Scale(role) => format!(
                "{:.2} · baseline {:.2}",
                tuning.type_scale().factor(role),
                base.type_scale().factor(role)
            ),
            Self::SidebarScale => format!(
                "{:.2} · baseline {:.2}",
                tuning.sidebar_scale, base.sidebar_scale
            ),
            Self::Contrast(contrast) => format!(
                "{:.1}:1 · baseline {:.1}:1",
                contrast.get(*tuning),
                contrast.get(base)
            ),
            Self::Motion => format!("{:?} · baseline {:?}", tuning.motion_mode, base.motion_mode),
            Self::MotionDuration => format!(
                "{} ms · baseline {} ms",
                tuning.motion_duration_ms, base.motion_duration_ms
            ),
            Self::Response(response) => {
                let unit = if response == Response::GlowLimit {
                    "cells"
                } else {
                    "ms"
                };
                format!(
                    "{} {unit} · baseline {} {unit}",
                    response.get(*tuning),
                    response.get(base)
                )
            }
            Self::Effect(effect) => format!(
                "{} · baseline {}",
                on_off(effect.get(tuning.effects)),
                on_off(effect.get(base.effects))
            ),
        }
    }

    /// Restores only this value.
    fn reset(self, tuning: &mut Tuning, base: Tuning) {
        match self {
            Self::SidebarScale => tuning.sidebar_scale = base.sidebar_scale,
            Self::Scale(role) => {
                *tuning = tuning.with_role_scale(role, base.type_scale().factor(role));
            }
            Self::Contrast(contrast) => *contrast.field(tuning) = contrast.get(base),
            Self::Motion => tuning.motion_mode = base.motion_mode,
            Self::MotionDuration => tuning.motion_duration_ms = base.motion_duration_ms,
            Self::Response(response) => *response.field(tuning) = response.get(base),
            Self::Effect(effect) => *effect.field(&mut tuning.effects) = effect.get(base.effects),
        }
    }

    /// One step of the experiment: `delta` is `-1`, `0` or `1`.
    fn step(self, tuning: &mut Tuning, delta: i16) {
        match self {
            Self::SidebarScale => tuning.sidebar_scale = step_scale(tuning.sidebar_scale, delta),
            Self::Scale(role) => {
                let next = step_scale(tuning.type_scale().factor(role), delta);
                *tuning = tuning.with_role_scale(role, next);
            }
            Self::Contrast(contrast) => {
                let current = contrast.field(tuning);
                *current = (*current + f64::from(delta) * 0.5).max(1.0);
            }
            Self::Motion => {
                tuning.motion_mode = match (delta, tuning.motion_mode) {
                    (1 | 0, MotionMode::Auto) => MotionMode::Full,
                    (1 | 0, MotionMode::Full) => MotionMode::Reduced,
                    (1 | 0, MotionMode::Reduced) => MotionMode::None,
                    (_, MotionMode::Auto) if delta < 0 => MotionMode::None,
                    (_, MotionMode::None) if delta < 0 => MotionMode::Reduced,
                    (_, MotionMode::Reduced) if delta < 0 => MotionMode::Full,
                    _ => MotionMode::Auto,
                };
            }
            Self::MotionDuration => {
                let step = i32::from(delta) * 40;
                tuning.motion_duration_ms = i32::try_from(tuning.motion_duration_ms)
                    .unwrap_or(0)
                    .saturating_add(step)
                    .clamp(0, 1000)
                    .cast_unsigned();
            }
            Self::Response(response) => {
                let (step, max) = if response == Response::GlowLimit {
                    (16, 256)
                } else {
                    (20, 1000)
                };
                let current = response.field(tuning);
                *current =
                    u16::try_from((i32::from(*current) + i32::from(delta) * step).clamp(0, max))
                        .unwrap_or_default();
            }
            Self::Effect(effect) => {
                let enabled = effect.field(&mut tuning.effects);
                *enabled = !*enabled;
            }
        }
    }
}

fn step_scale(current: f32, delta: i16) -> f32 {
    (current + f32::from(delta) * 0.05).clamp(0.5, 2.0)
}

/// `true` when `current` is more than half of one `step` away from `baseline`.
///
/// Stepping accumulates float error, so an exact comparison would report a value that was
/// stepped back to its baseline as still overridden.
fn differs(current: f64, baseline: f64, step: f64) -> bool {
    (current - baseline).abs() > step * 0.5
}

fn on_off(value: bool) -> &'static str {
    if value { "on" } else { "off" }
}

fn button(
    name: &'static str,
    id: &'static str,
    cx: &mut Context<'_, Inspector>,
    action: impl Fn(&mut Inspector, &mut Context<'_, Inspector>) + Clone + 'static,
) -> impl IntoElement {
    // Native activation dispatches the action directly. A synthesized mouse click would miss
    // any control that a scroll container clips, which is exactly what an inspector list does.
    let weak = cx.entity().downgrade();
    let native = action.clone();
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(name)
        .bg(rgb(0x0037_423d))
        .px_2()
        .py_1()
        .cursor_pointer()
        .hover(|s| s.bg(rgb(0x0045_514c)))
        .on_click(cx.listener(move |this, _, _, cx| action(this, cx)))
        .on_a11y_action(accesskit::Action::Click, move |_, _, cx| {
            let _ = weak.update(cx, |this, cx| native(this, cx));
        })
        .child(name)
}

#[derive(PartialEq)]
struct Run {
    first: usize,
    last: usize,
    highlight: u64,
    requested: Option<(Rgb, Rgb)>,
    resolved: Option<(Rgb, Rgb)>,
    font_request: String,
    font_evidence: FontEvidence,
    /// Resolution reasons of the role's ink plus the painted ink's own notes.
    reasons: Vec<String>,
    styles: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct PickedCell {
    position: CursorPosition,
    win: Option<i64>,
    flush: usize,
}

impl From<HitTarget> for PickedCell {
    fn from(hit: HitTarget) -> Self {
        Self {
            position: CursorPosition {
                grid: hit.grid,
                row: hit.row,
                col: hit.col,
            },
            win: hit.win,
            flush: hit.flush_index,
        }
    }
}

/// The row the painter should observe for the current style sample.
pub(crate) fn sample_cell(
    frame: &PresentedFrame,
    picked: Option<PickedCell>,
) -> Option<CursorPosition> {
    let Some(pick) = picked else {
        return frame.cursor;
    };
    let position = pick.position;
    let owner = frame.placements.get(&position.grid).map(|p| p.win);
    (owner == pick.win).then_some(position)
}

#[derive(PartialEq)]
struct Sample {
    flush: usize,
    high_contrast: bool,
    target: Option<CursorPosition>,
    picked: Option<PickedCell>,
    runs: Vec<Run>,
    chrome: Option<ChromeSample>,
    substitutions: usize,
}

impl Sample {
    fn painted(
        frame: &PresentedFrame,
        scene: &PresentationScene,
        font: GridFont<'_>,
        evidence: &[CellEvidence],
        picked: Option<PickedCell>,
    ) -> Self {
        let mut sample = Self {
            flush: frame.flush_index,
            high_contrast: frame.high_contrast,
            target: None,
            picked,
            runs: Vec::new(),
            chrome: None,
            substitutions: scene.sidebar.theme.substitutions.len(),
        };
        let Some(target) = sample_cell(frame, picked) else {
            return sample;
        };
        let Some(grid) = frame.grids.get(&target.grid) else {
            return sample;
        };
        let Some(row) = grid
            .row_slice(target.row)
            .filter(|row| (target.col as usize) < row.len())
        else {
            return sample;
        };
        let (win, canvas) = if let Some(float) = scene.floats.iter().find(|f| f.grid == target.grid)
        {
            (Some(float.win), float.background)
        } else if let Some(tile) = scene.windows.iter().find(|w| w.grid == target.grid) {
            (Some(tile.win), scene.default_bg)
        } else if target.grid == 1 {
            (None, scene.default_bg)
        } else {
            return sample;
        };
        if picked.is_some_and(|pick| pick.win != win) {
            return sample;
        }
        sample.target = Some(target);
        let role = nina_core::typography::Role::window(
            win.and_then(|id| frame.split_buffers.get(&id)?.kind),
            scene
                .floats
                .iter()
                .find(|f| f.grid == target.grid)
                .map(|f| f.role),
        );
        let font = font.for_role(frame, role, None);
        let role_reasons: Vec<String> = font
            .ink
            .iter()
            .flat_map(|ink| ink.reasons.iter().map(Reason::describe))
            .collect();
        let request_at = |col: usize| {
            let is_wide = if row[col].text.is_empty() {
                col > 0 && !row[col - 1].text.is_empty()
            } else {
                row.get(col + 1).is_some_and(|next| next.text.is_empty())
            };
            let (family, size, face) = font.for_span(is_wide, frame.hl_attrs.get(&row[col].hl_id));
            let requested = font
                .ink
                .filter(|_| !is_wide || font.wide.is_none())
                .and_then(|ink| {
                    ink.requested_faces
                        .get(&face.into())
                        .or_else(|| ink.requested_families.first())
                });
            (requested.map_or(family, String::as_str), size, face)
        };
        let unknown = CellEvidence::default();
        let evidence_at = |col| evidence.get(col).unwrap_or(&unknown);
        let mut first = 0;
        while first < row.len() {
            let highlight = row[first].hl_id;
            let (family, size, base_face) = request_at(first);
            let seen = evidence_at(first);
            let end = (first + 1..row.len())
                .find(|&col| {
                    row[col].hl_id != highlight
                        || evidence_at(col) != seen
                        || request_at(col) != (family, size, base_face)
                })
                .unwrap_or(row.len());
            let attr = frame.hl_attrs.get(&highlight);
            let (ink, bg) = resolve_cell_colors(attr, scene.default_fg, canvas);
            let resolved = (ink, bg.unwrap_or(canvas));
            let requested = if let Some(source) = &frame.source_palette {
                source.defaults.map(|(fg, bg, _)| {
                    let (ink, paper) =
                        resolve_cell_colors(source.attrs.get(&highlight), Rgb(fg), Rgb(bg));
                    (ink, paper.unwrap_or(Rgb(bg)))
                })
            } else {
                Some(resolved)
            };
            let mut styles = Vec::new();
            let face = base_face;
            if face.bold {
                styles.push("Bold");
            }
            if face.italic {
                styles.push("Italic");
            }
            if let Some(a) = attr {
                if a.underline {
                    styles.push("Underline");
                }
                if a.undercurl {
                    styles.push("Undercurl");
                }
                if a.strikethrough {
                    styles.push("Strike");
                }
                if a.reverse {
                    styles.push("Reverse");
                }
            }
            let font = attr.and_then(|a| a.font.as_deref()).unwrap_or(family);
            let mut reasons = role_reasons.clone();
            if let FontEvidence::Shaped {
                reasons: painted, ..
            } = &seen.font
            {
                reasons.extend(painted.iter().map(Reason::describe));
            }
            reasons.sort();
            reasons.dedup();
            sample.runs.push(Run {
                first,
                last: end - 1,
                highlight,
                requested,
                resolved: seen.colors,
                font_request: format!("{font} · {size:.1} px"),
                font_evidence: seen.font.clone(),
                reasons,
                styles: if styles.is_empty() {
                    "Regular".into()
                } else {
                    styles.join(" · ")
                },
            });
            first = end;
        }
        sample
    }
}

pub(crate) struct Inspector {
    focus: FocusHandle,
    sample: Option<Sample>,
    index: usize,
    tuning: Tuning,
    baseline: Tuning,
    objects: Option<Inspection>,
    baseline_objects: Option<Inspection>,
    selected: Option<ObjectId>,
    pick_armed: bool,
    owner: Option<WeakEntity<NinaWorkspaceView>>,
    /// Recorded frames and their scenes when the lab scrubs a capture instead of a live session.
    replay: Option<Replay>,
    flush: usize,
    /// Tuning the current step applied to the retained frame without a flush publishing it.
    unpublished_tuning: Option<Tuning>,
}

/// A recorded capture opened for scrubbing.
struct Replay {
    run: ReplayRun,
    capture: Arc<Capture>,
    recorded_completion: Option<ReplayCompletion>,
    comparison: Option<ReplayRun>,
    compared_frame: Option<ReplayFrame>,
    // Dropping this task cancels a stale or closed window's pending comparison.
    comparison_task: Option<Task<()>>,
    tuning_inputs: Vec<usize>,
    tracks: [Vec<usize>; 3],
}

struct ReplayFrame {
    objects: Inspection,
    completion: Option<ReplayCompletion>,
}

#[derive(Clone, Copy)]
struct ReplayCompletion {
    reveal: CompletionReveal,
    bounds: Option<Rect>,
}

impl ReplayFrame {
    fn at_step(run: &ReplayRun, step: usize) -> Option<Self> {
        let (frame, scene) = scene_at_step(run, step)?;
        Some(Self {
            objects: Inspection::build(frame, &scene),
            completion: frame.popupmenu.as_ref().map(|_| ReplayCompletion {
                reveal: CompletionReveal {
                    duration_ms: frame.tuning.motion_duration_ms,
                    opacity: frame.menu_alpha,
                },
                // The shared layout shrinks only insert-menu entrances; other menus fade
                // without changing their bounds. This is a logical envelope, not sampled ink.
                bounds: scene
                    .popupmenu
                    .as_ref()
                    .filter(|_| frame.menu_alpha > 0.0)
                    .map(|menu| menu.reveal(frame.menu_alpha)),
            }),
        })
    }
}

fn override_fields(mut recorded: Tuning, requested: Tuning, launch: Tuning) -> Tuning {
    for &Control(_, _, value) in REPLAY_CONTROLS {
        if value.overridden(&requested, launch) {
            value.reset(&mut recorded, requested);
        }
    }
    recorded
}

// One-based step numbers, not flush numbers. Index once so scrubbing through
// long runs of paint acknowledgements never scans the entire recording.
fn event_tracks(inputs: &[CoreInput]) -> [Vec<usize>; 3] {
    let mut tracks = [Vec::new(), Vec::new(), Vec::new()];
    for (i, input) in inputs.iter().enumerate() {
        let lane = match input {
            CoreInput::UserAction { .. } => 0,
            CoreInput::RedrawBatch { .. } => 1,
            CoreInput::FrameTick { .. } | CoreInput::WheelOffset { .. } => 2,
            _ => continue,
        };
        tracks[lane].push(i + 1);
    }
    tracks
}

/// Creates the lab without a window, so an owner can attach to it.
pub(crate) fn attach(
    owner: WeakEntity<NinaWorkspaceView>,
    tuning: Tuning,
    baseline: Tuning,
    cx: &mut App,
) -> gpui::Entity<Inspector> {
    cx.new(|cx| {
        // A lab that is closed while picking is armed must not leave the workspace swallowing
        // the next ordinary click.
        cx.on_release(|inspector: &mut Inspector, cx| {
            if let Some(owner) = inspector.owner.clone() {
                let _ = owner.update(cx, |view, cx| view.set_pick_armed(false, cx));
            }
        })
        .detach();
        Inspector {
            focus: cx.focus_handle(),
            sample: None,
            index: 0,
            tuning,
            baseline,
            objects: None,
            baseline_objects: None,
            selected: None,
            pick_armed: false,
            owner: Some(owner),
            replay: None,
            flush: 0,
            unpublished_tuning: None,
        }
    })
}

pub(crate) fn open(
    owner: WeakEntity<NinaWorkspaceView>,
    tuning: Tuning,
    baseline: Tuning,
    cx: &mut Context<'_, NinaWorkspaceView>,
) -> WeakEntity<Inspector> {
    let workspace = cx.entity();
    let inspector = attach(owner, tuning, baseline, cx);
    let weak = inspector.downgrade();
    let bounds = Bounds::centered(None, size(px(640.), px(980.)), cx);
    let opening = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("Nina · Frame lab".into()),
                ..Default::default()
            }),
            focus: false,
            ..Default::default()
        },
        move |window, cx| {
            cx.observe_release_in(&workspace, window, |_, window, _| window.remove_window())
                .detach();
            window.focus(&inspector.read(cx).focus.clone(), cx);
            inspector
        },
    );
    cx.spawn(async move |_, _| {
        if let Err(error) = opening.await {
            tracing::error!(%error,"failed to open frame inspector");
        }
    })
    .detach();
    weak
}

fn attach_replay(capture: &Capture, cx: &mut App) -> gpui::Entity<Inspector> {
    let run = nina_core::replay::replay_capture(capture);
    // Recorded steps that changed tuning, to mark them on the timeline. A step, not a flush:
    // an override that no flush published still belongs to the step that made it.
    let tuning_inputs: Vec<usize> = run
        .steps
        .iter()
        .skip(usize::from(run.launch_tuning.is_some()))
        .filter(|step| {
            matches!(
                capture.inputs.get(step.step_index),
                Some(CoreInput::Tuning { .. })
            )
        })
        .map(|step| step.step_index + 1)
        .collect();
    cx.new(|cx| Inspector {
        focus: cx.focus_handle(),
        sample: None,
        index: 0,
        tuning: run.launch_tuning.unwrap_or_default(),
        baseline: run.launch_tuning.unwrap_or_default(),
        objects: None,
        baseline_objects: None,
        selected: None,
        pick_armed: false,
        owner: None,
        replay: Some(Replay {
            capture: Arc::new(capture.clone()),
            recorded_completion: None,
            comparison: None,
            compared_frame: None,
            comparison_task: None,
            run,
            tuning_inputs,
            tracks: event_tracks(&capture.inputs),
        }),
        unpublished_tuning: None,
        flush: 0,
    })
}

/// Opens the lab on a recorded capture: no Nvim, no session, only scrubbing.
///
/// # Errors
/// The compatibility entry point schedules the window and returns before platform completion.
/// Use [`open_replay_window`] to observe a failure to open it.
pub fn open_replay(capture: &Capture, cx: &mut App) -> Result<(), String> {
    let opening = open_replay_window(capture, cx);
    cx.spawn(async move |_| {
        if opening.await.is_err() {
            tracing::warn!(
                code = "nina::desktop::open_window",
                "could not open Frame lab"
            );
        }
    })
    .detach();
    Ok(())
}

/// Schedules the Frame lab window and returns its platform completion.
///
/// No session is created and capture contents are not printed on failure.
///
/// # Errors
/// The future resolves to an error if the platform could not open the window.
pub fn open_replay_window(
    capture: &Capture,
    cx: &mut App,
) -> impl Future<Output = gpui::Result<()>> + use<> {
    let inspector = attach_replay(capture, cx);
    inspector.update(cx, |view, cx| {
        let last = view.replay.as_ref().map_or(0, |r| r.run.steps.len());
        view.scrub(last, cx);
    });
    let bounds = Bounds::centered(None, size(px(640.), px(980.)), cx);
    let opening = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("Nina · Frame lab · replay".into()),
                ..Default::default()
            }),
            ..Default::default()
        },
        move |window, cx| {
            window.focus(&inspector.read(cx).focus.clone(), cx);
            inspector
        },
    );
    async move { opening.await.map(|_| ()) }
}

pub(crate) fn publish(
    view: &WeakEntity<Inspector>,
    frame: &PresentedFrame,
    scene: &PresentationScene,
    baseline: &PresentationScene,
    (font, evidence, chrome): (GridFont<'_>, &[CellEvidence], Option<ChromeSample>),
    picked: Option<PickedCell>,
    cx: &mut App,
) {
    let Some(view) = view.upgrade() else { return };
    let sample = if chrome.is_some() {
        Sample {
            flush: frame.flush_index,
            high_contrast: frame.high_contrast,
            target: None,
            picked: None,
            runs: Vec::new(),
            chrome,
            substitutions: scene.sidebar.theme.substitutions.len(),
        }
    } else {
        Sample::painted(frame, scene, font, evidence, picked)
    };
    let objects = Inspection::build(frame, scene);
    let baseline_objects = Inspection::build(frame, baseline);
    cx.defer(move |cx| {
        view.update(cx, |view, cx| {
            // Geometry can change without a new cursor row (an idle tuning change moves the
            // sidebar), so the painted sample alone is not enough to skip a publication.
            let sample_changed = view.sample.as_ref() != Some(&sample);
            let objects_changed = view.objects.as_ref() != Some(&objects)
                || view.baseline_objects.as_ref() != Some(&baseline_objects);
            if !sample_changed && !objects_changed {
                return;
            }
            if view
                .sample
                .as_ref()
                .is_none_or(|old| old.target != sample.target || old.runs != sample.runs)
            {
                view.index = sample
                    .target
                    .and_then(|target| {
                        sample
                            .runs
                            .iter()
                            .position(|run| run.last >= target.col as usize)
                    })
                    .unwrap_or(0);
            }
            view.objects = Some(objects);
            view.baseline_objects = Some(baseline_objects);
            view.sample = Some(sample);
            cx.notify();
        });
    });
}

fn label(id: &'static str, text: impl Into<SharedString>) -> impl IntoElement {
    let text = text.into();
    div()
        .id(id)
        .role(Role::Label)
        .aria_value(text.clone())
        .child(text)
}

fn font_evidence_text(evidence: &FontEvidence) -> String {
    match evidence {
        FontEvidence::Unknown => "Resolved font · unknown (no shaped glyph observed)".into(),
        FontEvidence::MissingGlyph => "Resolved font · none (missing-glyph marker)".into(),
        FontEvidence::Shaped { faces, reasons } => {
            let faces = faces
                .iter()
                .map(|(id, family, size, percent)| {
                    let family = family.as_deref().unwrap_or("unknown family");
                    format!(
                        "{family} (face #{}) · {percent}% → {:.1} px",
                        id.0,
                        f32::from(*size)
                    )
                })
                .collect::<Vec<_>>()
                .join(" + ");
            let reasons = reasons
                .iter()
                .map(Reason::describe)
                .collect::<Vec<_>>()
                .join("; ");
            if reasons.is_empty() {
                format!("Resolved font · {faces}")
            } else {
                format!("Resolved font · {faces} · {reasons}")
            }
        }
    }
}

fn colors(title: &'static str, pair: Option<(Rgb, Rgb)>) -> impl IntoElement {
    let mut row = div().flex().gap_3().items_center();
    if let Some((fg, bg)) = pair {
        row = row
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(px(52.))
                    .h(px(36.))
                    .border_1()
                    .border_color(rgb(MUTED))
                    .bg(rgb(bg.0))
                    .text_color(rgb(fg.0))
                    .child("Aa"),
            )
            .child(label(
                title,
                format!(
                    "{title}   #{:06X} / #{:06X}   {:.1}:1",
                    fg.0,
                    bg.0,
                    fg.contrast_ratio(bg)
                ),
            ));
    } else {
        row = row.child(label(title, format!("{title}   Unknown")));
    }
    row
}

impl Inspector {
    /// Applies one experiment step and forwards the effective values to the workspace.
    fn step_value(&mut self, value: Value, delta: i16, cx: &mut Context<'_, Self>) {
        let before = self.tuning;
        value.step(&mut self.tuning, delta);
        if self.tuning != before {
            self.push(cx);
        }
    }

    fn reset_value(&mut self, value: Option<Value>, cx: &mut Context<'_, Self>) {
        match value {
            None => self.tuning = self.baseline,
            Some(value) => value.reset(&mut self.tuning, self.baseline),
        }
        self.push(cx);
    }

    fn push(&mut self, cx: &mut Context<'_, Self>) {
        if self.replay.is_some() {
            self.compare_replay(cx);
            return;
        }
        let tuning = self.tuning;
        let owner = self.owner.clone();
        cx.notify();
        cx.defer(move |cx| {
            if let Some(owner) = owner {
                let _ = owner.update(cx, |view, cx| view.tune(tuning, cx));
            }
        });
    }

    fn compare_replay(&mut self, cx: &mut Context<'_, Self>) {
        let Some(replay) = &mut self.replay else {
            return;
        };
        replay.comparison_task = None;
        replay.comparison = None;
        replay.compared_frame = None;
        let requested = self.tuning;
        let launch = self.baseline;
        cx.notify();
        if override_fields(launch, requested, launch) == launch {
            // No override: use the original branch, including all its recorded tuning.
            return;
        }
        let capture = Arc::clone(&replay.capture);
        let comparison = cx.background_executor().spawn(async move {
            replay_with_tuning(&capture, |recorded| {
                override_fields(recorded, requested, launch)
            })
        });
        replay.comparison_task = Some(cx.spawn(async move |this, cx| {
            let run = comparison.await;
            let _ = this.update(cx, |view, cx| view.finish_comparison(requested, run, cx));
        }));
    }

    fn finish_comparison(&mut self, requested: Tuning, run: ReplayRun, cx: &mut Context<'_, Self>) {
        if self.tuning == requested
            && let Some(replay) = &mut self.replay
        {
            // Scrubbing can continue while replay runs; resolve at the current step.
            replay.compared_frame = ReplayFrame::at_step(&run, self.flush);
            replay.comparison = Some(run);
            replay.comparison_task = None;
            cx.notify();
        }
    }

    /// Takes the outcome of a click in the editor while picking was armed.
    pub(crate) fn adopt_pick(&mut self, id: Option<ObjectId>, cx: &mut Context<'_, Self>) {
        self.selected = id;
        self.pick_armed = false;
        cx.notify();
    }

    /// Object currently shown in the detail panel.
    #[cfg(test)]
    pub(crate) fn selected(&self) -> Option<ObjectId> {
        self.selected
    }

    /// Cell and highlight shown by the style panel after a pick.
    #[cfg(test)]
    pub(crate) fn picked_style(&self) -> Option<(CursorPosition, u64)> {
        let sample = self.sample.as_ref()?;
        sample.picked?;
        Some((sample.target?, sample.runs.get(self.index)?.highlight))
    }

    #[cfg(test)]
    pub(crate) fn label_sample(&self) -> Option<&ChromeSample> {
        let sample = self.sample.as_ref()?;
        assert!(sample.runs.is_empty() && sample.target.is_none());
        sample.chrome.as_ref()
    }

    /// Whether the lab still waits for a click in the editor.
    #[cfg(test)]
    pub(crate) fn pick_armed(&self) -> bool {
        self.pick_armed
    }

    /// Selects an object for inspection; the workspace only repaints its overlay.
    fn select_object(&mut self, id: Option<ObjectId>, cx: &mut Context<'_, Self>) {
        self.selected = id;
        let owner = self.owner.clone();
        cx.notify();
        cx.defer(move |cx| {
            if let Some(owner) = owner {
                let _ = owner.update(cx, |view, cx| view.select(id, cx));
            }
        });
    }

    /// Arms or disarms picking in the editor window.
    /// Ends the live session cleanly so a development capture is written.
    fn end_session(&mut self, cx: &mut Context<'_, Self>) {
        let Some(owner) = self.owner.clone() else {
            return;
        };
        cx.defer(move |cx| {
            let _ = owner.update(cx, NinaWorkspaceView::request_close);
        });
    }

    pub(crate) fn toggle_pick(&mut self, cx: &mut Context<'_, Self>) {
        let Some(owner) = self.owner.clone() else {
            return;
        };
        self.pick_armed = !self.pick_armed;
        let armed = self.pick_armed;
        cx.notify();
        cx.defer(move |cx| {
            let _ = owner.update(cx, |view, cx| view.set_pick_armed(armed, cx));
        });
    }

    /// Resolves both replay branches at the same step. Step `0` precedes input.
    fn scrub(&mut self, step: usize, cx: &mut Context<'_, Self>) {
        let Some(replay) = &mut self.replay else {
            return;
        };
        self.flush = step.min(replay.run.steps.len());
        self.unpublished_tuning = self
            .flush
            .checked_sub(1)
            .and_then(|i| replay.run.steps[i].retained_tuning);
        let recorded = ReplayFrame::at_step(&replay.run, self.flush);
        replay.recorded_completion = recorded.as_ref().and_then(|frame| frame.completion);
        self.objects = recorded.map(|frame| frame.objects);
        replay.compared_frame = replay
            .comparison
            .as_ref()
            .and_then(|run| ReplayFrame::at_step(run, self.flush));
        cx.notify();
    }

    fn step_row(&mut self, delta: isize, cx: &mut Context<'_, Self>) {
        if let Some(sample) = &self.sample
            && !sample.runs.is_empty()
        {
            self.index = self
                .index
                .saturating_add_signed(delta)
                .min(sample.runs.len() - 1);
            cx.notify();
        }
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<'_, Self>) {
        match event.keystroke.key.as_str() {
            "left" if self.replay.is_some() => self.scrub(self.flush.saturating_sub(1), cx),
            "right" if self.replay.is_some() => self.scrub(self.flush + 1, cx),
            "home" if self.replay.is_some() => self.scrub(0, cx),
            "end" if self.replay.is_some() => self.scrub(usize::MAX, cx),
            "left" => self.step_row(-1, cx),
            "right" => self.step_row(1, cx),
            "escape" => window.remove_window(),
            _ => {}
        }
    }
}

fn completion_comparison(
    replay: &Replay,
    step: usize,
    inspector: &Inspector,
    cx: &mut Context<'_, Inspector>,
) -> impl IntoElement {
    let at = step.checked_sub(1);
    let reveal_text = |reveal: Option<CompletionReveal>| {
        reveal.map_or_else(
            || "No menu at this step".into(),
            |r| format!("{} ms · {:.1}% opacity", r.duration_ms, 100.0 * r.opacity),
        )
    };
    let recorded = reveal_text(
        replay
            .recorded_completion
            .map(|completion| completion.reveal),
    );
    let comparison = if replay.comparison_task.is_some() {
        "Replaying recorded inputs…".into()
    } else if replay.comparison.is_none() {
        recorded.clone()
    } else {
        reveal_text(
            replay
                .compared_frame
                .as_ref()
                .and_then(|frame| frame.completion)
                .map(|completion| completion.reveal),
        )
    };
    let tick = at.map_or(0, |i| replay.run.steps[i].virtual_time_ms);
    div()
        .id("completion-comparison")
        .role(Role::Group)
        .aria_label("Completion reveal comparison")
        .flex()
        .flex_col()
        .gap_2()
        .p_4()
        .bg(rgb(PANEL))
        .child(
            div()
                .text_base()
                .child(format!("Completion reveal · {tick} ms")),
        )
        .child(
            div()
                .flex()
                .gap_4()
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .child("Recorded")
                        .child(label("recorded-reveal", recorded)),
                )
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .child("Comparison")
                        .child(label("compared-reveal", comparison)),
                ),
        )
        .children(
            REPLAY_CONTROLS
                .iter()
                .copied()
                .map(|control| experiment_row(control, inspector, cx)),
        )
        .child(div().child(button("Reset all", "reset-all", cx, |lab, cx| {
            lab.reset_value(None, cx);
        })))
}

/// Builds one experiment row: title, current vs baseline, step controls and per-value reset.
fn experiment_row(
    Control(id, name, value): Control,
    inspector: &Inspector,
    cx: &mut Context<'_, Inspector>,
) -> AnyElement {
    let tuning = &inspector.tuning;
    let changed = value.overridden(tuning, inspector.baseline);
    let step = |delta: i16| {
        move |this: &mut Inspector, cx: &mut Context<'_, Inspector>| {
            this.step_value(value, delta, cx);
        }
    };
    let controls = div().flex().items_center().gap_1();
    let controls = match value {
        Value::Scale(_)
        | Value::SidebarScale
        | Value::Contrast(_)
        | Value::MotionDuration
        | Value::Response(_) => controls
            .child(button("−", "decrement", cx, step(-1)))
            .child(button("+", "increment", cx, step(1))),
        Value::Effect(effect) => controls.child(button(
            if effect.get(tuning.effects) {
                "Off"
            } else {
                "On"
            },
            "toggle",
            cx,
            step(0),
        )),
        Value::Motion => controls
            .child(button("◀", "decrement", cx, step(-1)))
            .child(button("▶", "increment", cx, step(1))),
    };
    let controls = if changed {
        controls.child(button("Reset", "reset", cx, {
            move |this, cx| this.reset_value(Some(value), cx)
        }))
    } else {
        controls
    };
    div()
        .id(id)
        .role(Role::Group)
        .aria_label(name)
        .flex()
        .flex_col()
        .gap_1()
        .py_1()
        .border_b_1()
        .border_color(rgb(0x0037_423d))
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(div().w(px(140.)).child(name))
                .child(label("value", value.describe(tuning, inspector.baseline)))
                .child(label(
                    "status",
                    if changed { "overridden" } else { "baseline" },
                )),
        )
        .child(div().pl(px(140.)).child(controls))
        .into_any_element()
}

#[cfg(test)]
#[test]
fn response_controls_reset_only_the_selected_value() {
    let base = Tuning::default();
    let mut tuning = base;
    for &Control(_, _, value) in CONTROLS {
        if let Value::Response(_) = value {
            value.step(&mut tuning, 1);
        }
    }
    let stepped = tuning;
    assert_eq!(
        (
            stepped.scroll_hold_ms,
            stepped.scroll_settle_ms,
            stepped.cursor_glide_ms,
            stepped.glow_cell_limit
        ),
        (100, 140, 105, 80),
    );
    Value::Response(Response::CursorGlide).reset(&mut tuning, base);
    assert_eq!(
        tuning,
        Tuning {
            cursor_glide_ms: 85,
            ..stepped
        }
    );
    assert!(!Value::Response(Response::CursorGlide).overridden(&tuning, base));
    assert!(Value::Response(Response::ScrollSettle).overridden(&tuning, base));
}

fn event_mark(
    name: &str,
    target: usize,
    selected: bool,
    glyph: &'static str,
    cx: &mut Context<'_, Inspector>,
) -> AnyElement {
    let weak = cx.entity().downgrade();
    let title = format!("{name} · step {target}");
    div()
        .id(SharedString::from(title.clone()))
        .role(Role::Button)
        .aria_label(title)
        .aria_selected(selected)
        .flex_1()
        .text_center()
        .bg(rgb(if selected { LIME } else { 0x0037_423d }))
        .text_color(rgb(if selected { PANEL } else { LIME }))
        .cursor_pointer()
        .hover(|style| style.bg(rgb(0x008c_ccf1)).text_color(rgb(PANEL)))
        .on_click(cx.listener(move |lab, _, _, cx| lab.scrub(target, cx)))
        .on_a11y_action(accesskit::Action::Click, move |_, _, cx| {
            let _ = weak.update(cx, |lab, cx| lab.scrub(target, cx));
        })
        .child(glyph)
        .into_any_element()
}

fn timeline(replay: &Replay, step: usize, cx: &mut Context<'_, Inspector>) -> impl IntoElement {
    const WIDTH: usize = 12;
    let total = replay.capture.inputs.len();
    let start = step
        .saturating_sub(WIDTH / 2)
        .min(total.saturating_sub(WIDTH))
        + 1;
    let end = (start + WIDTH).min(total + 1);
    let mut panel = div().flex_none().flex().flex_col().gap_1();
    if total == 0 {
        return panel;
    }
    let tick = step
        .checked_sub(1)
        .map_or(0, |i| replay.run.steps[i].virtual_time_ms);
    let event = match step.checked_sub(1).map(|i| &replay.capture.inputs[i]) {
        None => "Start".into(),
        Some(CoreInput::FrameTick { delta_ms }) => format!("Motion tick +{delta_ms} ms"),
        Some(CoreInput::WheelOffset { grid, .. }) => format!("Wheel · grid {grid}"),
        Some(CoreInput::UserAction { .. }) => "User input".into(),
        Some(CoreInput::RedrawBatch { .. }) => "Redraw batch".into(),
        Some(CoreInput::Tuning { .. }) => "Presentation settings".into(),
        Some(CoreInput::AsyncCompletion { .. }) => "Async observation".into(),
        Some(_) => "Host observation".into(),
    };
    panel = panel.child(label(
        "track-range",
        format!("Steps {start}–{} · {tick} ms · {event}", end - 1),
    ));
    for (name, marks) in ["Input", "Redraw", "Motion"]
        .into_iter()
        .zip(&replay.tracks)
    {
        let earlier = marks.partition_point(|&mark| mark < start);
        let later = marks.partition_point(|&mark| mark < end);
        let mut row = div()
            .flex()
            .items_center()
            .gap_1()
            .child(div().w(px(66.)).child(name));
        let blank = || {
            div()
                .flex_1()
                .h(px(3.))
                .bg(rgb(0x0037_423d))
                .into_any_element()
        };
        row = row.child(
            earlier
                .checked_sub(1)
                .map_or_else(blank, |i| event_mark(name, marks[i], false, "‹", cx)),
        );
        for target in start..end {
            row = row.child(if marks[earlier..later].contains(&target) {
                event_mark(name, target, step == target, "●", cx)
            } else {
                blank()
            });
        }
        panel = panel.child(
            row.child(
                marks
                    .get(later)
                    .map_or_else(blank, |&next| event_mark(name, next, false, "›", cx)),
            ),
        );
    }
    panel
}

/// Compact evidence: how many events, which kinds once each, newest last.
fn summarize(received: &[String]) -> String {
    let mut kinds: Vec<&str> = Vec::new();
    for kind in received {
        if !kinds.contains(&kind.as_str()) {
            kinds.push(kind);
        }
    }
    let tail: Vec<&str> = kinds.iter().rev().take(4).rev().copied().collect();
    format!("Received {} events · {}", received.len(), tail.join(", "))
}

fn provenance_text(source: Provenance) -> &'static str {
    match source {
        Provenance::Reported => "reported by Nvim",
        Provenance::Layout => "Nina layout",
        Provenance::Inferred => "inferred by Nina",
    }
}

fn object_name(object: &Object) -> String {
    format!(
        "{} · {}",
        object.role,
        match object.id {
            ObjectId::Window { grid, .. } | ObjectId::Float { grid, .. } => format!("grid {grid}"),
            ObjectId::Tab { tab } => format!("tab {tab}"),
            ObjectId::Buffer { buffer } => format!("buffer {buffer}"),
            ObjectId::Popupmenu { occurrence } => format!("popupmenu {occurrence}"),
            ObjectId::Cursor => "cursor".into(),
        }
    )
}

fn object_row(object: &Object, selected: bool, cx: &mut Context<'_, Inspector>) -> AnyElement {
    let id = object.id;
    let name = object_name(object);
    let weak = cx.entity().downgrade();
    div()
        .id(SharedString::from(format!("object-{name}")))
        .role(Role::Button)
        .aria_label(name.clone())
        .aria_selected(selected)
        .px_2()
        .py_1()
        .cursor_pointer()
        .bg(rgb(if selected { 0x0037_423d } else { PANEL }))
        .hover(|s| s.bg(rgb(0x0045_514c)))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.select_object(Some(id), cx);
        }))
        .on_a11y_action(accesskit::Action::Click, move |_, _, cx| {
            let _ = weak.update(cx, |this, cx| this.select_object(Some(id), cx));
        })
        .child(name)
        .into_any_element()
}

/// Uniform transform for the replay layout diagram and its inverse pointer mapping.
#[derive(Clone, Copy)]
struct SceneMap {
    left: f32,
    top: f32,
    scale: f32,
}

impl SceneMap {
    fn fit(bounds: Bounds<gpui::Pixels>, scene: &Inspection) -> Option<Self> {
        let viewport = scene.viewport;
        let width = f32::from(bounds.size.width);
        let height = f32::from(bounds.size.height);
        if viewport.width <= 0.0 || viewport.height <= 0.0 {
            return None;
        }
        let scale = (width / viewport.width).min(height / viewport.height);
        (scale.is_finite() && scale > 0.0).then_some(Self {
            left: f32::from(bounds.origin.x) + (width - viewport.width * scale) / 2.0
                - viewport.x * scale,
            top: f32::from(bounds.origin.y) + (height - viewport.height * scale) / 2.0
                - viewport.y * scale,
            scale,
        })
    }

    fn bounds(self, rect: Rect) -> Bounds<gpui::Pixels> {
        Bounds::new(
            gpui::point(
                px(self.left + self.scale * rect.x),
                px(self.top + self.scale * rect.y),
            ),
            size(px(self.scale * rect.width), px(self.scale * rect.height)),
        )
    }

    fn pick(self, scene: &Inspection, point: gpui::Point<gpui::Pixels>) -> Option<ObjectId> {
        scene
            .pick(
                (f32::from(point.x) - self.left) / self.scale,
                (f32::from(point.y) - self.top) / self.scale,
            )
            .map(|object| object.id)
    }
    fn paint(
        self,
        window: &mut Window,
        scene: &Inspection,
        [recorded, compared]: [Option<Rect>; 2],
    ) {
        let viewport = self.bounds(scene.viewport);
        window.with_content_mask(Some(gpui::ContentMask { bounds: viewport }), |window| {
            window.paint_quad(gpui::fill(viewport, rgb(0x0010_1312)));
            for object in &scene.objects {
                let color = match object.id {
                    ObjectId::Window { .. } => 0x0027_3335,
                    ObjectId::Float { .. } => 0x0052_506e,
                    ObjectId::Popupmenu { .. } => 0x0045_6382,
                    ObjectId::Cursor => 0x00ff_ffff,
                    ObjectId::Buffer { .. } | ObjectId::Tab { .. } => 0x0040_4942,
                };
                let clips = object.motion_clips.unwrap_or([object.rect, None, None]);
                for rect in clips.into_iter().chain([object.panel_rect]).flatten() {
                    let b = self.bounds(rect);
                    window.paint_quad(gpui::fill(b, rgb(color)));
                    window.paint_quad(gpui::outline(
                        b,
                        rgb(0x0080_948b),
                        gpui::BorderStyle::default(),
                    ));
                }
            }
            for (bounds, color) in [
                (recorded, 0x00b5_f694),
                (compared.filter(|rect| Some(*rect) != recorded), 0x00ff_c675),
            ] {
                if let Some(rect) = bounds {
                    window.paint_quad(gpui::outline(
                        self.bounds(rect),
                        rgb(color),
                        gpui::BorderStyle::default(),
                    ));
                }
            }
        });
    }
}

impl Inspector {
    /// Both outlines use the selected recorded identity at the current step. The map's
    /// selectable objects stay on the recorded branch, including a published menu at 0% reveal.
    fn comparison_bounds(&self, id: ObjectId) -> [Option<Rect>; 2] {
        let Some(replay) = &self.replay else {
            return [None, None];
        };
        let bounds = |scene: Option<&Inspection>, completion: Option<ReplayCompletion>| {
            let object = scene?.get(id)?;
            if matches!(id, ObjectId::Popupmenu { .. }) {
                completion?.bounds
            } else {
                object.rect
            }
        };
        let recorded = bounds(self.objects.as_ref(), replay.recorded_completion);
        let compared = if replay.comparison_task.is_some() {
            None
        } else if replay.comparison.is_none() {
            recorded
        } else {
            replay
                .compared_frame
                .as_ref()
                .and_then(|frame| bounds(Some(&frame.objects), frame.completion))
        };
        [recorded, compared]
    }
}

fn replay_map(
    lab: &Inspector,
    objects: &Inspection,
    cx: &mut Context<'_, Inspector>,
) -> impl IntoElement {
    let transform = std::rc::Rc::new(std::cell::Cell::new(None::<SceneMap>));
    let painted = transform.clone();
    let selected = lab.selected;
    let outlines = selected.map_or([None, None], |id| lab.comparison_bounds(id));
    let scene = objects.clone();
    let step = lab.flush;
    div()
        .flex_none()
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .bg(rgb(PANEL))
        .child(label(
            "layout-key",
            match selected.and_then(|id| objects.get(id)) {
                Some(object) => {
                    format!(
                        "{} · green recorded · amber comparison",
                        object_name(object)
                    )
                }
                None => "Pick recorded geometry to compare bounds".into(),
            },
        ))
        .child(
            div()
                .id("scene-map")
                .w_full()
                .h(px(208.))
                .cursor_crosshair()
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |lab, event: &gpui::MouseDownEvent, _, cx| {
                        if lab.flush == step
                            && let (Some(map), Some(objects)) = (transform.get(), &lab.objects)
                        {
                            lab.select_object(map.pick(objects, event.position), cx);
                        }
                    }),
                )
                .child(
                    gpui::canvas(
                        |_, _, _| (),
                        move |bounds, (), window, _| {
                            let map = SceneMap::fit(bounds, &scene);
                            painted.set(map);
                            let Some(map) = map else { return };
                            map.paint(window, &scene, outlines);
                        },
                    )
                    .size_full(),
                ),
        )
}

fn rect_text(rect: Option<Rect>) -> String {
    rect.map_or("no geometry".into(), |r| {
        format!(
            "x {:.0} · y {:.0} · {:.0}×{:.0} px",
            r.x, r.y, r.width, r.height
        )
    })
}

enum SelectionDetail<'a> {
    Unselected,
    Absent(ObjectId),
    Received(PopupmenuReceipt),
    Presented(&'a Object),
}

impl Inspector {
    fn selection_detail(&self) -> SelectionDetail<'_> {
        let Some(id) = self.selected else {
            return SelectionDetail::Unselected;
        };
        if let Some(object) = self.objects.as_ref().and_then(|objects| objects.get(id)) {
            return SelectionDetail::Presented(object);
        }
        if let ObjectId::Popupmenu { occurrence } = id
            && let Some(replay) = &self.replay
            && let Some(i) = self.flush.checked_sub(1)
            && let Some(receipt) = replay.run.steps[i].unpublished_popupmenu
            && receipt.occurrence == occurrence
        {
            return SelectionDetail::Received(receipt);
        }
        SelectionDetail::Absent(id)
    }
}

fn objects_panel(lab: &Inspector, cx: &mut Context<'_, Inspector>) -> AnyElement {
    let pick_armed = lab.owner.as_ref().map(|_| lab.pick_armed);
    let mut panel = div()
        .flex()
        .flex_col()
        .gap_2()
        .p_4()
        .bg(rgb(PANEL))
        .border_1()
        .border_color(rgb(0x0037_423d))
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(div().text_base().child("Objects"))
                .children(pick_armed.map(|armed| {
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(button(
                            if armed {
                                "Cancel pick"
                            } else {
                                "Pick in editor"
                            },
                            "pick",
                            cx,
                            Inspector::toggle_pick,
                        ))
                        .child(label(
                            "pick-state",
                            if armed {
                                "armed · next click selects, nothing reaches Nvim"
                            } else {
                                "idle"
                            },
                        ))
                })),
        );
    if let Some(objects) = &lab.objects {
        panel = panel.child(
            div()
                .id("object-rows")
                .role(Role::Group)
                .aria_label("Presented objects")
                .max_h(px(150.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .children(
                    objects
                        .objects
                        .iter()
                        .map(|object| object_row(object, lab.selected == Some(object.id), cx)),
                ),
        );
    }
    match lab.selection_detail() {
        SelectionDetail::Presented(object) => {
            let (displayed, other) = if let Some(replay) = &lab.replay {
                let [recorded, compared] = lab.comparison_bounds(object.id);
                let comparison = if replay.comparison_task.is_some() {
                    "Replaying recorded inputs…".into()
                } else {
                    rect_text(compared)
                };
                (
                    format!("Recorded bounds   {}", rect_text(recorded)),
                    format!("Comparison bounds   {comparison}"),
                )
            } else {
                let baseline = lab
                    .baseline_objects
                    .as_ref()
                    .and_then(|b| b.get(object.id)?.rect);
                (
                    format!("Displayed   {}", rect_text(object.rect)),
                    format!("Baseline    {}", rect_text(baseline)),
                )
            };
            panel = panel
                .child(label(
                    "detail-role",
                    format!("{} · {}", object.role, provenance_text(object.role_source)),
                ))
                .child(label("detail-rect", displayed))
                .child(label("detail-baseline", other))
                .child(label(
                    "detail-source",
                    format!("Geometry · {}", provenance_text(object.rect_source)),
                ))
                .child(label(
                    "detail-cells",
                    match object.cells_source {
                        Some(source) => format!("Cells · {}", provenance_text(source)),
                        None if matches!(object.id, ObjectId::Popupmenu { .. }) => {
                            "Cells · unknown".into()
                        }
                        None => "Cells · none reported".to_string(),
                    },
                ))
                .child(label(
                    "detail-grid",
                    match (object.grid, object.win) {
                        (Some(grid), Some(win)) => format!("Grid {grid} · window {win}"),
                        (Some(grid), None) => format!("Grid {grid}"),
                        _ => "No grid".into(),
                    },
                ))
                .child(label(
                    "detail-anchor",
                    match object.anchor_cell {
                        Some((row, col)) => format!("Anchor cell row {row} · column {col}"),
                        None if matches!(object.id, ObjectId::Popupmenu { .. }) => {
                            "Anchor unknown".into()
                        }
                        None => "No anchor reported".into(),
                    },
                ))
                .child(label("detail-reason", object.reason.clone()));
        }
        SelectionDetail::Absent(id) => {
            let name = match id {
                ObjectId::Popupmenu { occurrence } => format!("Completion menu {occurrence}"),
                _ => "Selected object".into(),
            };
            panel = panel.child(label(
                "detail-role",
                format!("{name} · not present at this frame"),
            ));
        }
        SelectionDetail::Received(receipt) => {
            panel = panel
                .child(label(
                    "detail-role",
                    format!(
                        "Completion menu {} · received, awaiting flush",
                        receipt.occurrence
                    ),
                ))
                .child(label(
                    "detail-anchor",
                    format!(
                        "popupmenu_show · grid {} · row {} · column {}",
                        receipt.grid, receipt.row, receipt.col
                    ),
                ));
        }
        SelectionDetail::Unselected => {
            panel = panel.child(label(
                "detail-role",
                if pick_armed.is_some() {
                    "Select an object or pick one in the editor"
                } else {
                    "Select an object"
                },
            ));
        }
    }
    panel.into_any_element()
}

impl Render for Inspector {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        if self.replay.is_some() {
            return self.render_replay(cx).into_any_element();
        }
        self.render_live(cx).into_any_element()
    }
}

impl Inspector {
    /// Recorded capture: scrub flushes, inspect objects, compare with the launch baseline.
    fn render_replay(&mut self, cx: &mut Context<'_, Self>) -> AnyElement {
        let Some(replay) = self.replay.as_ref() else {
            return div().child("Not in replay mode").into_any_element();
        };
        let total = replay.run.steps.len();
        let step = self.flush;
        let marks = &replay.tuning_inputs;
        let earlier = marks.partition_point(|&mark| mark < step);
        let tuned_here = marks.get(earlier) == Some(&step);
        let previous = earlier.checked_sub(1).map(|i| marks[i]);
        let next = marks.get(earlier + usize::from(tuned_here)).copied();
        let (received, flushed, frame_index) = if step == 0 {
            (Vec::new(), false, 0)
        } else {
            let s = &replay.run.steps[step - 1];
            (s.received.clone(), s.flushed, s.flush_index)
        };
        let root = div()
            .id("frame-lab")
            .role(Role::Group)
            .aria_label("Frame lab")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .size_full()
            .overflow_y_scroll()
            .bg(rgb(0x0014_1716))
            .text_color(rgb(0x00e4_ebe4))
            .text_sm()
            .p_5()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .gap_3()
                    .items_center()
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .bg(rgb(LIME))
                            .text_color(rgb(PANEL))
                            .child("NINA / DEV"),
                    )
                    .child(div().flex_1().text_xl().child("Frame lab · replay"))
                    .child(label("mode", format!("{total} recorded steps"))),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .flex_none()
                    .items_center()
                    .gap_3()
                    .p_4()
                    .bg(rgb(PANEL))
                    .border_1()
                    .border_color(rgb(0x0037_423d))
                    .child(button("◀", "step-previous", cx, |this, cx| {
                        let target = this.flush.saturating_sub(1);
                        this.scrub(target, cx);
                    }))
                    .child(label(
                        "step",
                        format!(
                            "Step {step} / {total} · frame {frame_index}{}",
                            if tuned_here { " · tuning changed" } else { "" }
                        ),
                    ))
                    .child(button("▶", "step-next", cx, |this, cx| {
                        let target = this.flush + 1;
                        this.scrub(target, cx);
                    }))
                    .children(previous.map(|target| {
                        button("Previous change", "tuning-previous", cx, move |this, cx| {
                            this.scrub(target, cx);
                        })
                    }))
                    .children(next.map(|target| {
                        button("Next change", "tuning-next", cx, move |this, cx| {
                            this.scrub(target, cx);
                        })
                    }))
                    .child(div().w_full().child(label(
                        "tuning-marks",
                        format!("Tuning changes at steps {marks:?}"),
                    ))),
            )
            .child(timeline(replay, step, cx))
            .child(label(
                "evidence",
                if step > 0 && self.unpublished_tuning.is_some() {
                    let what = if received.is_empty() {
                        "No redraw events".to_string()
                    } else {
                        summarize(&received)
                    };
                    format!("{what} · tuning applied to the retained frame, not yet published")
                } else {
                    match (received.is_empty(), flushed, frame_index) {
                        (true, _, 0) if step == 0 => "No input yet".to_string(),
                        (true, false, _) => "No redraw events".to_string(),
                        (true, true, _) => format!("Flush · published frame {frame_index}"),
                        (false, false, _) => {
                            format!("{} · awaiting flush", summarize(&received))
                        }
                        (false, true, _) => {
                            format!(
                                "{} · flush published frame {frame_index}",
                                summarize(&received)
                            )
                        }
                    }
                },
            ));
        let root = root.child(completion_comparison(replay, step, self, cx));
        let Some(objects) = self.objects.as_ref() else {
            return root
                .child(label("state", "Before the first flush"))
                .children(self.selected.map(|_| objects_panel(self, cx)))
                .into_any_element();
        };
        let shown = &replay.run.published_frames[objects.flush_index - 1];
        let tuning = self.unpublished_tuning.unwrap_or(shown.tuning);
        root.child(replay_map(self, objects, cx))
            .child(label(
                "state",
                format!(
                    "Recorded frame {} · tuning sidebar {} · motion {:?}{}",
                    objects.flush_index,
                    tuning.sidebar_scale,
                    tuning.motion_mode,
                    if self.unpublished_tuning.is_some() {
                        " · not yet published"
                    } else {
                        ""
                    }
                ),
            ))
            .child(objects_panel(self, cx))
            .into_any_element()
    }

    fn render_live(&mut self, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let tuning = self.tuning;
        let mut rows = Vec::new();
        let any_override = CONTROLS
            .iter()
            .any(|Control(_, _, value)| value.overridden(&tuning, self.baseline));
        let root = div()
            .id("frame-lab")
            .role(Role::Group)
            .aria_label("Frame lab")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .size_full()
            .overflow_y_scroll()
            .bg(rgb(0x0014_1716))
            .text_color(rgb(0x00e4_ebe4))
            .text_sm()
            .p_5()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .gap_3()
                    .items_center()
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .bg(rgb(LIME))
                            .text_color(rgb(PANEL))
                            .child("NINA / DEV"),
                    )
                    .child(div().flex_1().text_xl().child("Frame lab"))
                    .child(button("End session", "end-session", cx, |this, cx| {
                        this.end_session(cx);
                    }))
                    .child(
                        div()
                            .id("close")
                            .role(Role::Button)
                            .aria_label("Close inspector")
                            .cursor_pointer()
                            .px_2()
                            .py_1()
                            .hover(|s| s.bg(rgb(PANEL)))
                            .on_click(|_, window, _| window.remove_window())
                            .child("Close"),
                    ),
            );
        let Some(sample) = &self.sample else {
            return root.child("Waiting for a painted frame");
        };
        let mut panel = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(0x0037_423d));
        if let Some(PickedCell {
            position,
            win,
            flush,
        }) = sample.picked
        {
            let CursorPosition { grid, row, col } = position;
            let window = win.map_or_else(String::new, |win| format!(" · window {win}"));
            panel = panel.child(label(
                "picked-cell",
                format!("Input · frame {flush} · grid {grid}{window} · row {row} · col {col}"),
            ));
        }
        if let Some(chrome) = &sample.chrome {
            let target = match chrome.id {
                ObjectId::Tab { tab } => format!("Tab {tab}"),
                ObjectId::Buffer { buffer } => format!("Buffer {buffer}"),
                ObjectId::Popupmenu { occurrence } => match chrome.choice {
                    Some(index) => format!("Completion {occurrence} · item {index}"),
                    None => format!("Completion {occurrence} · no item selected for inspection"),
                },
                _ => unreachable!("only chrome objects request a label sample"),
            };
            panel = panel.child(label(
                "chrome-target",
                format!("Input · frame {} · {target}", sample.flush),
            ));
            if let Some(ink) = &chrome.ink {
                let highlight = match (chrome.id, ink.active) {
                    (ObjectId::Popupmenu { .. }, true) => "PmenuSel",
                    (ObjectId::Popupmenu { .. }, false) => "Pmenu",
                    (_, true) => "TabLineSel",
                    (_, false) => "TabLine",
                };
                panel = panel
                    .child(label("chrome-highlight", format!("Label · {highlight}")))
                    .child(label(
                        "font-request",
                        format!("Submitted font · {} · {:.1} px", ink.submitted, ink.size),
                    ))
                    .child(label("font", font_evidence_text(&ink.font)))
                    .child(colors("Label palette · before blending", Some(ink.colors)));
            } else {
                panel = panel.child("No label observed for this target in this frame");
            }
        } else if let (Some(CursorPosition { grid, row, col }), Some(run)) =
            (sample.target, sample.runs.get(self.index))
        {
            if sample.picked.is_none() {
                panel = panel.child(label(
                    "cursor-cell",
                    format!("Cursor · grid {grid} · row {row} · column {col}"),
                ));
            }
            panel = panel
                .child(label(
                    "target",
                    format!(
                        "Grid {grid} · row {row} · columns {}–{} · hl {}",
                        run.first, run.last, run.highlight
                    ),
                ))
                .child(label("styles", run.styles.clone()))
                .child(label(
                    "font-request",
                    format!("Requested font · {}", run.font_request),
                ))
                .child(label("font", font_evidence_text(&run.font_evidence)))
                .child(label(
                    "fallback-reasons",
                    if run.reasons.is_empty() {
                        "Fallback reasons · none".to_owned()
                    } else {
                        format!("Fallback reasons · {}", run.reasons.join("; "))
                    },
                ))
                .child(
                    div()
                        .text_color(rgb(MUTED))
                        .child("Cell ink / paper · before overlays"),
                )
                .child(colors("Requested", run.requested))
                .child(colors("Grid palette", run.resolved));
            panel = panel.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(button("Previous style", "previous", cx, |this, cx| {
                        this.step_row(-1, cx);
                    }))
                    .child(format!("{} / {}", self.index + 1, sample.runs.len()))
                    .child(button("Next style", "next", cx, |this, cx| {
                        this.step_row(1, cx);
                    })),
            );
        } else {
            panel = panel.child(if sample.picked.is_some() {
                "Picked cell is not available in this frame"
            } else {
                "No cursor row in this frame"
            });
        }
        for &control in CONTROLS {
            rows.push(experiment_row(control, self, cx));
        }
        let experiment = div()
            .flex()
            .flex_col()
            .gap_1()
            .p_4()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(0x0037_423d))
            .child(div().text_base().child("Experiment"))
            .child(
                div()
                    .text_color(rgb(MUTED))
                    .child("Session only · never written to Nvim or launch settings"),
            )
            .child(
                div()
                    .id("experiment-rows")
                    .role(Role::Group)
                    .aria_label("Experiment values")
                    .max_h(px(460.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .children(rows),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .py_2()
                    .child(button("Reset experiment", "reset-all", cx, |this, cx| {
                        this.reset_value(None, cx);
                    }))
                    .child(label(
                        "experiment-state",
                        if any_override {
                            "Overrides active"
                        } else {
                            "Baseline"
                        },
                    )),
            );
        root.child(label(
            "flush",
            format!(
                "Live · flush {} · {}",
                sample.flush,
                if sample.high_contrast {
                    "High contrast · override"
                } else {
                    "Editor palette · no override"
                }
            ),
        ))
        .child(label(
            "fallbacks",
            format!(
                "Sidebar · {} automatic color substitutions",
                sample.substitutions
            ),
        ))
        .child(panel)
        .child(objects_panel(self, cx))
        .child(experiment)
        .child(
            div()
                .text_color(rgb(MUTED))
                .child("Zero-based cells · ← → inspect styles · Esc close"),
        )
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn style_runs_use_painted_faces_even_with_one_highlight() {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::Arc;

    use crate::cell_painter::{
        DEFAULT_FONT_FAMILY, GlyphCache, GridPaint, UI_FONT_FAMILY, install_fonts, make_font,
        paint_grid,
    };
    use nina_core::config::LaunchMode;
    use nina_core::presentation::scene::{CellMetrics, PresentationMemory, SceneParams};
    use nina_core::protocol::{GridLineCell, OptionValue, RedrawEvent};
    use nina_core::state::{CoreInput, SessionCore};

    const UNAVAILABLE: &str = "Uninstalled Nina Test Family";
    const ICON: &str = "\u{f09d1}";
    struct Fixture {
        frame: Arc<PresentedFrame>,
        checked: Rc<Cell<bool>>,
    }
    impl Render for Fixture {
        fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
            let frame = self.frame.clone();
            let checked = self.checked.clone();
            gpui::canvas(
                |_, _, _| {},
                move |_, (), window, _| {
                    let font = GridFont {
                        ink: None,
                        fallbacks: None,
                        family: UI_FONT_FAMILY,
                        size_px: 15.0,
                        face: nina_core::font::GridFace::default(),
                        wide: None,
                    };
                    let metrics = CellMetrics {
                        cell_width: 20.0,
                        line_height: 24.0,
                    };
                    let scene = PresentationScene::build(
                        &frame,
                        &mut PresentationMemory::new(),
                        SceneParams::baseline(1000.0, 400.0, metrics),
                    );
                    let mut cache = GlyphCache::new();
                    cache.sample_row(&frame, frame.cursor.unwrap());
                    paint_grid(
                        window,
                        &mut cache,
                        &frame.grids[&1],
                        scene.editor_rect,
                        (0, 0),
                        None,
                        metrics,
                        font,
                        scene.default_fg,
                        scene.default_bg,
                        GridPaint::Opacity(1.0),
                        &frame.hl_attrs,
                    );
                    let sample =
                        Sample::painted(&frame, &scene, font, &cache.take_row_sample(), None);
                    assert_eq!(
                        sample
                            .runs
                            .iter()
                            .map(|run| (run.first, run.last, run.highlight))
                            .collect::<Vec<_>>(),
                        [(0, 1, 7), (2, 2, 7), (3, 3, 7), (4, 4, 7)]
                    );
                    assert!(
                        sample
                            .runs
                            .iter()
                            .all(|run| run.font_request.starts_with(UNAVAILABLE))
                    );

                    // Independently ask the platform to shape these glyphs with the available cascade.
                    let text = concat!("A", "\u{f09d1}");
                    let line = window.text_system().shape_line(
                        text.into(),
                        px(15.0),
                        &[gpui::TextRun {
                            len: text.len(),
                            font: make_font(UI_FONT_FAMILY, false, false),
                            color: gpui::white(),
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        }],
                        None,
                    );
                    assert_eq!(line.runs.len(), 2);
                    for (run, shaped) in sample.runs.iter().zip(&line.runs) {
                        let FontEvidence::Shaped { faces, .. } = &run.font_evidence else {
                            panic!("expected a shaped glyph for column {}", run.first);
                        };
                        assert_eq!(faces.len(), 1);
                        assert_eq!(faces[0].0, shaped.font_id);
                        assert_ne!(faces[0].1.as_deref(), Some(UNAVAILABLE));
                    }
                    assert_ne!(line.runs[0].font_id, line.runs[1].font_id);
                    assert_eq!(sample.runs[2].font_evidence, FontEvidence::Unknown);
                    assert_eq!(sample.runs[3].font_evidence, FontEvidence::MissingGlyph);
                    let off_white = Rgb(0xf0_f0_f0);
                    let black = Rgb(0);
                    cache.sample_row(&frame, frame.cursor.unwrap());
                    paint_grid(
                        window,
                        &mut cache,
                        &frame.grids[&1],
                        scene.editor_rect,
                        (0, 0),
                        None,
                        metrics,
                        font,
                        off_white,
                        black,
                        GridPaint::Inactive(black),
                        &frame.hl_attrs,
                    );
                    let inactive =
                        Sample::painted(&frame, &scene, font, &cache.take_row_sample(), None);
                    // Inactive gray on black retains (1 + 0.65)/2 of 240 = 198.
                    assert_eq!(inactive.runs[0].resolved, Some((Rgb(0xc6_c6_c6), black)));
                    assert_eq!(inactive.runs[2].resolved, inactive.runs[0].resolved);
                    checked.set(true);
                },
            )
            .size_full()
        }
    }
    let mut core = SessionCore::new(
        LaunchMode::Owned {
            executable: None,
            args: vec![],
        },
        5,
        1,
    );
    core.step(CoreInput::RedrawBatch {
        events: vec![
            RedrawEvent::HlAttrDefine {
                id: 7,
                sign_column: false,
                rgb_attr: [("font".into(), OptionValue::String(UNAVAILABLE.into()))].into(),
            },
            RedrawEvent::GridResize {
                grid: 1,
                width: 5,
                height: 1,
            },
            RedrawEvent::GridLine {
                grid: 1,
                row: 0,
                col_start: 0,
                wrap: false,
                cells: ["A", "A", ICON, " ", "\u{10ffff}"]
                    .map(|text| GridLineCell {
                        text: text.into(),
                        hl_id: Some(7),
                        repeat: 1,
                    })
                    .into(),
            },
            RedrawEvent::GridCursorGoto {
                grid: 1,
                row: 0,
                col: 2,
            },
            RedrawEvent::Flush,
        ],
    });

    let backend =
        gpui_renderer_wgpu::CosmicTextSystem::new_without_system_fonts(DEFAULT_FONT_FAMILY);
    let mut cx = gpui::TestAppContext::build_with_text_system(
        gpui::TestDispatcher::new(0),
        None,
        Arc::new(backend),
    );
    install_fonts(cx.text_system());
    let checked = Rc::new(Cell::new(false));
    let (_, cx) = cx.add_window_view(|_, _| Fixture {
        frame: core.presented_frame_arc(),
        checked: checked.clone(),
    });
    cx.run_until_parked();
    assert!(checked.get(), "the sampled row must have been painted");
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn inspector_lists_fallback_reasons_from_resolution_and_paint() {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::sync::Arc;

    use crate::cell_painter::{
        DEFAULT_FONT_FAMILY, GlyphCache, GridPaint, install_fonts, paint_grid,
    };
    use nina_core::config::LaunchMode;
    use nina_core::presentation::scene::{CellMetrics, PresentationMemory, SceneParams};
    use nina_core::protocol::{GridLineCell, OptionValue, RedrawEvent};
    use nina_core::state::{CoreInput, SessionCore};
    use nina_core::typography::{Ink, Reason};

    struct Checked(Rc<Cell<bool>>);
    impl Render for Checked {
        fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
            let checked = self.0.clone();
            let ink = INK.with(Arc::clone);
            gpui::canvas(
                |_, _, _| {},
                move |_, (), window, _| {
                    let frame = FRAME
                        .with(|frame| frame.borrow().clone())
                        .expect("the frame is set before the view exists");
                    let font = GridFont {
                        ink: Some(&ink),
                        fallbacks: None,
                        family: DEFAULT_FONT_FAMILY,
                        size_px: 15.0,
                        face: nina_core::font::GridFace::default(),
                        wide: None,
                    };
                    // Rows of 12 px cannot hold 15 px ink: the shared grid clamps it.
                    let metrics = CellMetrics {
                        cell_width: 20.0,
                        line_height: 12.0,
                    };
                    let scene = PresentationScene::build(
                        &frame,
                        &mut PresentationMemory::new(),
                        SceneParams::baseline(400.0, 100.0, metrics),
                    );
                    let mut cache = GlyphCache::new();
                    cache.sample_row(&frame, frame.cursor.unwrap());
                    paint_grid(
                        window,
                        &mut cache,
                        &frame.grids[&1],
                        scene.editor_rect,
                        (0, 0),
                        None,
                        metrics,
                        font,
                        scene.default_fg,
                        scene.default_bg,
                        GridPaint::Opacity(1.0),
                        &frame.hl_attrs,
                    );
                    let sample =
                        Sample::painted(&frame, &scene, font, &cache.take_row_sample(), None);
                    let run = |col: usize| {
                        sample
                            .runs
                            .iter()
                            .find(|run| run.first == col)
                            .unwrap_or_else(|| panic!("no run at {col}"))
                    };
                    // Bold: the requested weight is ignored; the ink is still fitted.
                    assert!(
                        run(0)
                            .reasons
                            .iter()
                            .any(|r| r.starts_with("wght ignored under bold")),
                        "{:?}",
                        run(0).reasons
                    );
                    assert!(
                        run(0).reasons.iter().any(|r| r.starts_with("ink fitted to")
                            && r.ends_with("taller than the row")),
                        "{:?}",
                        run(0).reasons
                    );
                    // Regular text keeps its weight request: only the fitting note applies,
                    // and the role's resolution reasons travel with every run.
                    assert_eq!(run(1).last, 2);
                    assert_eq!(
                        run(1).reasons,
                        [
                            "axis wdth=75 is not supported by the text backend",
                            "ink fitted to 62%: taller than the row"
                        ]
                    );
                    checked.set(true);
                },
            )
            .size_full()
        }
    }
    thread_local! {
        static FRAME: RefCell<Option<Arc<PresentedFrame>>> = const { RefCell::new(None) };
        static INK: Arc<Ink> = Arc::new(Ink {
            axes: [("wght".to_string(), 550), ("wdth".to_string(), 75)]
                .into_iter()
                .collect(),
            reasons: vec![Reason::AxisUnsupported {
                axis: "wdth".into(),
                value: 75,
            }],
            ..Ink::default()
        });
    }
    let mut core = SessionCore::new(
        LaunchMode::Owned {
            executable: None,
            args: vec![],
        },
        3,
        1,
    );
    core.step(CoreInput::RedrawBatch {
        events: vec![
            RedrawEvent::HlAttrDefine {
                id: 7,
                sign_column: false,
                rgb_attr: [("bold".into(), OptionValue::Bool(true))].into(),
            },
            RedrawEvent::GridResize {
                grid: 1,
                width: 3,
                height: 1,
            },
            RedrawEvent::GridLine {
                grid: 1,
                row: 0,
                col_start: 0,
                wrap: false,
                cells: [(Some(7), "A"), (None, "B"), (None, "C")]
                    .map(|(hl_id, text)| GridLineCell {
                        text: text.into(),
                        hl_id: hl_id.or(Some(0)),
                        repeat: 1,
                    })
                    .into(),
            },
            RedrawEvent::GridCursorGoto {
                grid: 1,
                row: 0,
                col: 1,
            },
            RedrawEvent::Flush,
        ],
    });
    FRAME.with(|frame| *frame.borrow_mut() = Some(core.presented_frame_arc()));

    let backend =
        gpui_renderer_wgpu::CosmicTextSystem::new_without_system_fonts(DEFAULT_FONT_FAMILY);
    let mut cx = gpui::TestAppContext::build_with_text_system(
        gpui::TestDispatcher::new(0),
        None,
        Arc::new(backend),
    );
    install_fonts(cx.text_system());
    let checked = Rc::new(Cell::new(false));
    let (_, cx) = cx.add_window_view(|_, _| Checked(checked.clone()));
    cx.run_until_parked();
    assert!(checked.get(), "the sampled row must have been painted");
}

#[cfg(test)]
mod replay_tests {
    use super::*;
    use gpui::TestAppContext;
    use nina_core::config::LaunchMode;
    use nina_core::presentation::scene::{CellMetrics, LayoutParams, Rect};
    use nina_core::protocol::RedrawEvent;
    use nina_core::replay::Recorder;
    use nina_core::state::CoreInput;

    #[gpui::test]
    fn scrub_resolves_only_placed_anchors_and_keeps_window_owners(cx: &mut TestAppContext) {
        use nina_core::protocol::PopupmenuItem;

        let mut recorder = Recorder::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
            "clean",
            "late placement and reused grids",
        );
        recorder.record(CoreInput::RedrawBatch {
            events: vec![
                RedrawEvent::GridResize {
                    grid: 2,
                    width: 40,
                    height: 10,
                },
                RedrawEvent::GridResize {
                    grid: 3,
                    width: 8,
                    height: 2,
                },
                RedrawEvent::PopupmenuShow {
                    items: vec![PopupmenuItem {
                        word: "read".into(),
                        kind: String::new(),
                        menu: String::new(),
                        info: String::new(),
                    }],
                    selected: 0,
                    row: 2,
                    col: 4,
                    grid: 2,
                },
                RedrawEvent::Flush,
            ],
        });
        for win in [1000, 2000] {
            recorder.record(CoreInput::RedrawBatch {
                events: vec![
                    RedrawEvent::WinPos {
                        grid: 2,
                        win,
                        start_row: 3,
                        start_col: 7,
                        width: 40,
                        height: 10,
                    },
                    RedrawEvent::WinFloatPos {
                        grid: 3,
                        win: win + 1,
                        anchor: "NW".into(),
                        anchor_grid: 1,
                        anchor_row: 1.0,
                        anchor_col: 1.0,
                        focusable: true,
                        zindex: 50,
                        compindex: Some(1),
                        screen_row: Some(1),
                        screen_col: Some(1),
                    },
                    RedrawEvent::Flush,
                ],
            });
        }
        let lab = cx.update(|cx| attach_replay(&recorder.finish(), cx));
        lab.update(cx, |lab, cx| {
            lab.scrub(1, cx);
            let menu = ObjectId::Popupmenu { occurrence: 1 };
            lab.select_object(Some(menu), cx);
            let SelectionDetail::Presented(unplaced) = lab.selection_detail() else {
                panic!("missing menu")
            };
            assert!(unplaced.rect.is_some());
            assert_eq!(unplaced.anchor_cell, None);
            assert_eq!(unplaced.anchor_point, None);
            assert_eq!(unplaced.cells_source, None);
            lab.scrub(2, cx);
            let SelectionDetail::Presented(placed) = lab.selection_detail() else {
                panic!("missing menu")
            };
            assert_eq!(placed.anchor_cell, Some((5, 11)));
            assert!(placed.anchor_point.is_some());

            for (id, replacement) in [
                (
                    ObjectId::Window { grid: 2, win: 1000 },
                    ObjectId::Window { grid: 2, win: 2000 },
                ),
                (
                    ObjectId::Float { grid: 3, win: 1001 },
                    ObjectId::Float { grid: 3, win: 2001 },
                ),
            ] {
                lab.select_object(Some(id), cx);
                lab.scrub(3, cx);
                assert!(lab.objects.as_ref().unwrap().get(replacement).is_some());
                assert!(matches!(
                    lab.selection_detail(),
                    SelectionDetail::Absent(old) if old == id
                ));
                lab.scrub(2, cx);
                assert!(matches!(
                    lab.selection_detail(),
                    SelectionDetail::Presented(object) if object.id == id
                ));
            }
        });
    }

    #[gpui::test]
    fn scrub_keeps_completion_selection_on_its_opening(cx: &mut TestAppContext) {
        use nina_core::protocol::PopupmenuItem;

        let mut recorder = Recorder::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
            "clean",
            "repeated completion openings",
        );
        let show = |row, col| RedrawEvent::PopupmenuShow {
            items: vec![PopupmenuItem {
                word: "read".into(),
                kind: String::new(),
                menu: String::new(),
                info: String::new(),
            }],
            selected: -1,
            row,
            col,
            grid: 1,
        };
        let flush = RedrawEvent::Flush;
        for events in [
            vec![show(2, 4), flush.clone()],
            vec![RedrawEvent::PopupmenuHide, flush.clone()],
            vec![show(5, 6)],
            vec![flush.clone()],
            vec![RedrawEvent::PopupmenuSelect { selected: 0 }, flush.clone()],
            vec![RedrawEvent::PopupmenuHide, show(5, 6), flush],
        ] {
            recorder.record(CoreInput::RedrawBatch { events });
        }
        let lab = cx.update(|cx| attach_replay(&recorder.finish(), cx));
        lab.update(cx, |lab, cx| {
            lab.scrub(4, cx);
            let id = lab
                .objects
                .as_ref()
                .unwrap()
                .objects
                .iter()
                .find(|obj| matches!(obj.id, ObjectId::Popupmenu { .. }))
                .unwrap()
                .id;
            let objects = lab.objects.as_ref().unwrap();
            let menu = objects.get(id).unwrap().rect.unwrap();
            let host = Bounds::new(gpui::point(px(20.), px(130.)), size(px(740.), px(200.)));
            let map = SceneMap::fit(host, objects).unwrap();
            assert_eq!(map.pick(objects, host.origin), None, "letterbox margin");
            let hit = map.pick(objects, map.bounds(menu).center());
            assert_eq!(hit, Some(id));
            lab.select_object(hit, cx);
            for step in [2, 1, 0, 3, 4, 5, 6, 4] {
                lab.scrub(step, cx);
                match (step, lab.selection_detail()) {
                    (0 | 1 | 2 | 6, SelectionDetail::Absent(selected)) => assert_eq!(selected, id),
                    (3, SelectionDetail::Received(receipt)) => {
                        assert_eq!((receipt.grid, receipt.row, receipt.col), (1, 5, 6));
                    }
                    (4 | 5, SelectionDetail::Presented(menu)) => {
                        assert_eq!(menu.id, id);
                        assert_eq!(menu.anchor_cell, Some((5, 6)));
                    }
                    _ => panic!("wrong evidence for selected menu at step {step}"),
                }
            }
        });
    }

    #[gpui::test]
    fn launch_settings_survive_overrides_resets_and_scrubbing(cx: &mut TestAppContext) {
        let launch = Tuning {
            motion_mode: MotionMode::None,
            compact_sidebar: true,
            effects: EffectsConfig {
                interline: false,
                ..EffectsConfig::default()
            },
            ..Tuning::default()
        };
        let mut recorder = Recorder::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
            "configured",
            "compact sidebar at double font size",
        );
        for input in [
            CoreInput::Tuning { value: launch },
            CoreInput::Presentation {
                layout: LayoutParams {
                    font_size_px: 30.0,
                    ..LayoutParams::default()
                },
            },
            CoreInput::RedrawBatch {
                events: vec![RedrawEvent::Flush],
            },
            CoreInput::FrameTick { delta_ms: 17 },
            CoreInput::Tuning {
                value: Tuning::default(),
            },
            CoreInput::FrameTick { delta_ms: 23 },
            CoreInput::Tuning { value: launch },
        ] {
            recorder.record(input);
        }
        let lab = cx.update(|cx| attach_replay(&recorder.finish(), cx));
        lab.update(cx, |lab, cx| {
            let replay = lab.replay.as_ref().unwrap();
            assert_eq!(replay.tuning_inputs, [5, 7]);
            for step in [4, 5, 6, 7, 4] {
                let (_, shown, baseline) =
                    nina_core::replay::scenes_at_step(&replay.run, step).unwrap();
                assert_eq!(baseline.editor_rect.x, 260.0);
                assert!(!baseline.feedback.interactive_motion);
                if matches!(step, 5 | 6) {
                    assert_eq!(shown.editor_rect.x, 520.0);
                    assert!(shown.feedback.interactive_motion);
                } else {
                    assert_eq!(shown, baseline);
                }
            }

            let motion = Value::Motion;
            let interline = Value::Effect(Effect::Interline);
            assert!(!motion.overridden(&lab.tuning, lab.baseline));
            assert_eq!(
                interline.describe(&lab.tuning, lab.baseline),
                "off · baseline off"
            );
            lab.step_value(motion, 1, cx);
            lab.step_value(interline, 0, cx);
            assert!(motion.overridden(&lab.tuning, lab.baseline));
            lab.reset_value(Some(motion), cx);
            assert_eq!(lab.tuning.motion_mode, MotionMode::None);
            assert!(lab.tuning.effects.interline);
            lab.reset_value(None, cx);
            assert_eq!(lab.tuning, launch);
        });
    }

    #[gpui::test]
    fn comparison_map_tracks_scale_and_motion_on_the_recorded_ticks(cx: &mut TestAppContext) {
        use nina_core::protocol::PopupmenuItem;

        let launch = Tuning {
            motion_duration_ms: 100,
            ..Tuning::default()
        };
        let later = Tuning {
            popupmenu_scale: launch.popupmenu_scale * 0.75,
            sidebar_scale: 1.25,
            ..launch
        };
        let mut recorder = Recorder::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
            "clean",
            "completion comparison map",
        );
        let show = |word: &str| RedrawEvent::PopupmenuShow {
            items: vec![PopupmenuItem {
                word: word.into(),
                kind: String::new(),
                menu: String::new(),
                info: String::new(),
            }],
            selected: 0,
            row: 1,
            col: 1,
            grid: 1,
        };
        let redraw = |events| CoreInput::RedrawBatch { events };
        for input in [
            CoreInput::Tuning { value: launch },
            CoreInput::Presentation {
                layout: LayoutParams {
                    metrics: CellMetrics {
                        cell_width: 10.0,
                        line_height: 20.0,
                    },
                    ..LayoutParams::default()
                },
            },
            redraw(vec![
                RedrawEvent::ModeChange {
                    mode: "insert".into(),
                    mode_idx: 0,
                },
                RedrawEvent::GridCursorGoto {
                    grid: 1,
                    row: 1,
                    col: 2,
                },
                show("read_exact"),
            ]),
            redraw(vec![RedrawEvent::Flush]),
            CoreInput::FrameTick { delta_ms: 50 },
            redraw(vec![show("read"), RedrawEvent::Flush]),
            CoreInput::Tuning { value: later },
            redraw(vec![RedrawEvent::Flush]),
        ] {
            recorder.record(input);
        }
        let capture = recorder.finish();
        let original = nina_core::replay::replay_capture(&capture);
        let lab = cx.update(|cx| attach_replay(&capture, cx));
        let scale = Value::Scale(ChromeRole::Popupmenu);
        let popup_id = |lab: &Inspector| {
            lab.objects
                .as_ref()
                .unwrap()
                .objects
                .iter()
                .find(|obj| matches!(obj.id, ObjectId::Popupmenu { .. }))
                .unwrap()
                .id
        };
        let (id, first) = lab.update(cx, |lab, cx| {
            lab.scrub(5, cx);
            let id = popup_id(lab);
            lab.select_object(Some(id), cx);
            let half = Some(Rect::new(270.0, 40.0, 168.0, 14.0));
            assert_eq!(lab.comparison_bounds(id), [half, half]);
            lab.step_value(scale, 1, cx);
            let first = lab.tuning;
            lab.step_value(scale, 1, cx);
            assert_eq!(lab.tuning.motion_duration_ms, first.motion_duration_ms);
            assert_eq!(
                lab.comparison_bounds(id),
                [half, None],
                "never show a stale outline while pending"
            );
            (id, first)
        });
        cx.run_until_parked();
        let (larger, refreshed_id) = lab.update(cx, |lab, cx| {
            let [before, compared] = lab.comparison_bounds(id).map(Option::unwrap);
            assert!(compared.width > before.width && compared.height > before.height);
            // Deliver the older result after the newer one. Same duration, different geometry.
            let older_run = replay_with_tuning(&capture, |t| override_fields(t, first, launch));
            lab.finish_comparison(first, older_run, cx);
            assert_eq!(lab.comparison_bounds(id), [Some(before), Some(compared)]);
            lab.scrub(3, cx);
            assert_eq!(
                lab.comparison_bounds(id),
                [None, None],
                "received, not published"
            );
            lab.scrub(7, cx);
            let refreshed_id = popup_id(lab);
            assert_ne!(refreshed_id, id);
            assert_eq!(lab.comparison_bounds(id), [None, None]);
            lab.select_object(Some(refreshed_id), cx);
            let [recorded_after, compared_after] =
                lab.comparison_bounds(refreshed_id).map(Option::unwrap);
            assert_eq!(recorded_after.x, 335.0);
            assert_eq!(
                compared_after.x, recorded_after.x,
                "unrelated recorded sidebar tuning survives"
            );
            assert!(
                recorded_after.width < before.width,
                "recorded scale change forgets the wide word"
            );
            assert_eq!(
                compared_after.width, compared.width,
                "comparison kept its own remembered width"
            );
            lab.scrub(8, cx);
            assert_eq!(
                lab.comparison_bounds(refreshed_id),
                [Some(recorded_after), Some(compared_after)]
            );
            lab.scrub(5, cx);
            lab.select_object(Some(id), cx);
            lab.step_value(Value::Motion, -1, cx);
            (compared, refreshed_id)
        });
        cx.run_until_parked();
        lab.update(cx, |lab, cx| {
            let [_, compared] = lab.comparison_bounds(id);
            assert_eq!(
                compared,
                Some(Rect::new(
                    larger.x,
                    larger.y,
                    larger.width,
                    2.0 * larger.height
                ))
            );
            let replay = lab.replay.as_ref().unwrap();
            assert_eq!(
                replay
                    .compared_frame
                    .as_ref()
                    .unwrap()
                    .completion
                    .unwrap()
                    .reveal
                    .opacity,
                1.0
            );
            lab.reset_value(Some(scale), cx);
        });
        cx.run_until_parked();
        lab.update(cx, |lab, cx| {
            lab.scrub(7, cx);
            lab.select_object(Some(refreshed_id), cx);
            let [before, compared] = lab.comparison_bounds(refreshed_id).map(Option::unwrap);
            assert_eq!(
                compared.width, before.width,
                "reset restores the recorded scale changes"
            );
            assert_eq!(
                compared.height,
                2.0 * before.height,
                "motion override remains"
            );
            lab.reset_value(None, cx);
            assert_eq!(
                lab.comparison_bounds(refreshed_id),
                [Some(before), Some(before)]
            );
            let replay = lab.replay.as_ref().unwrap();
            assert!(replay.comparison.is_none());
            assert_eq!(replay.recorded_completion.unwrap().reveal.opacity, 0.5);
            assert_eq!(replay.run, original);
            assert_eq!(replay.capture.as_ref(), &capture);
        });
    }

    #[gpui::test]
    fn scrub_uses_observed_cursor_ticks_and_layout(cx: &mut TestAppContext) {
        let mut recorder = Recorder::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
            "clean",
            "cursor glide in a tiled split",
        );
        let metrics = |cell_width, line_height| CellMetrics {
            cell_width,
            line_height,
        };
        let layout = LayoutParams {
            metrics: metrics(10.0, 20.0),
            ..LayoutParams::default()
        };
        let redraw = |events| CoreInput::RedrawBatch { events };
        let cursor = |col| RedrawEvent::GridCursorGoto {
            grid: 3,
            row: 1,
            col,
        };
        for input in [
            CoreInput::Presentation { layout },
            CoreInput::Tuning {
                value: Tuning::default().with_sidebar_scale(1.5),
            },
            redraw(vec![
                RedrawEvent::GridResize {
                    grid: 3,
                    width: 20,
                    height: 5,
                },
                RedrawEvent::WinPos {
                    grid: 3,
                    win: 31,
                    start_row: 2,
                    start_col: 2,
                    width: 20,
                    height: 5,
                },
                cursor(0),
                RedrawEvent::Flush,
            ]),
            redraw(vec![cursor(10), RedrawEvent::Flush]),
            CoreInput::FrameTick { delta_ms: 17 },
            CoreInput::FrameTick { delta_ms: 68 },
            redraw(vec![cursor(18)]),
            CoreInput::Presentation {
                layout: LayoutParams {
                    viewport_width_px: 900.0,
                    metrics: metrics(12.0, 24.0),
                    ..layout
                },
            },
            CoreInput::UserAction {
                action: nina_core::state::UserAction::SidebarFocusRequest,
            },
        ] {
            recorder.record(input);
        }
        let lab = cx.update(|cx| attach_replay(&recorder.finish(), cx));
        lab.read_with(cx, |lab, _| {
            let tracks = &lab.replay.as_ref().unwrap().tracks;
            assert_eq!(tracks[0], [9]);
            assert_eq!(tracks[1], [3, 4, 7]); // Includes the unpublished cursor move.
            assert_eq!(tracks[2], [5, 6]);
        });
        // Recorded sidebar origin: 390. Split starts 2 columns and 2 rows in.
        // The 100px jump advances 48.8px after 17 of 85ms (cubic ease-out).
        for (step, x, y, w, h) in [
            (4, 410.0, 60.0, 10.0, 20.0),
            (5, 458.8, 60.0, 10.0, 20.0),
            (6, 510.0, 60.0, 10.0, 20.0),
            (7, 510.0, 60.0, 10.0, 20.0),
            (8, 534.0, 72.0, 12.0, 24.0),
            (5, 458.8, 60.0, 10.0, 20.0),
            (4, 410.0, 60.0, 10.0, 20.0),
        ] {
            lab.update(cx, |lab, cx| {
                lab.scrub(step, cx);
                let cursor = lab.objects.as_ref().unwrap().get(ObjectId::Cursor).unwrap();
                let [bounds, compared] =
                    lab.comparison_bounds(ObjectId::Cursor).map(Option::unwrap);
                assert!((bounds.x - x).abs() < 0.001, "step {step}: {bounds:?}");
                assert_eq!(bounds, Rect::new(bounds.x, y, w, h), "step {step}");
                assert_eq!(compared, bounds, "no override uses the recorded branch");
                assert_eq!(cursor.anchor_cell, Some((1, 10)), "step {step}");
            });
        }
    }
}
