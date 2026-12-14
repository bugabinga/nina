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
use nina_core::presentation::scene::{MotionMode, PresentationScene, Tuning};
use nina_core::presentation::sidebar::Rgb;
use nina_core::replay::{Capture, CompletionReveal, replay_with_completion_duration};
use nina_core::state::PresentedFrame;

use crate::cell_painter::{DEFAULT_FONT_FAMILY, DEFAULT_FONT_SIZE_PX, resolve_cell_colors};
use crate::workspace_view::NinaWorkspaceView;

const LIME: u32 = 0x00c8_f487;
const MUTED: u32 = 0x00a4_b1a7;
const PANEL: u32 = 0x001c_211f;

/// One tunable value in the experiment panel.
///
/// Each variant has a stable accessible id so the UI driver can address it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Value {
    Scale(ChromeRole),
    SidebarScale,
    ContrastBase,
    ContrastDistinguishing,
    ContrastRemaining,
    Motion,
    MotionDuration,
    Response(Response),
    Effect(Effect),
}

/// Independently tunable motion timings and the local-change cutoff.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Response {
    ScrollHold,
    ScrollSettle,
    CursorGlide,
    GlowLimit,
}

const RESPONSES: [Response; 4] = [
    Response::ScrollHold,
    Response::ScrollSettle,
    Response::CursorGlide,
    Response::GlowLimit,
];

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

/// Toggleable feedback effects, addressable one at a time.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Effect {
    CursorTrail,
    FocusDim,
    ModeTint,
    Elevation,
    ScrollFade,
    BusyShimmer,
    BellRipple,
    ChangeGlow,
    TypingGhost,
}

const EFFECTS: [Effect; 9] = [
    Effect::CursorTrail,
    Effect::FocusDim,
    Effect::ModeTint,
    Effect::Elevation,
    Effect::ScrollFade,
    Effect::BusyShimmer,
    Effect::BellRipple,
    Effect::ChangeGlow,
    Effect::TypingGhost,
];

const SCALES: [ChromeRole; 5] = [
    ChromeRole::Title,
    ChromeRole::Label,
    ChromeRole::Header,
    ChromeRole::Status,
    ChromeRole::Popupmenu,
];

impl Effect {
    const fn id(self) -> &'static str {
        match self {
            Self::CursorTrail => "cursor-trail",
            Self::FocusDim => "focus-dim",
            Self::ModeTint => "mode-tint",
            Self::Elevation => "elevation",
            Self::ScrollFade => "scroll-fade",
            Self::BusyShimmer => "busy-shimmer",
            Self::BellRipple => "bell-ripple",
            Self::ChangeGlow => "change-glow",
            Self::TypingGhost => "typing-ghost",
        }
    }

    const fn title(self) -> &'static str {
        match self {
            Self::CursorTrail => "Cursor trail",
            Self::FocusDim => "Focus dim",
            Self::ModeTint => "Mode tint",
            Self::Elevation => "Elevation",
            Self::ScrollFade => "Scroll fade",
            Self::BusyShimmer => "Busy shimmer",
            Self::BellRipple => "Bell ripple",
            Self::ChangeGlow => "Change glow",
            Self::TypingGhost => "Typing ghost",
        }
    }

    fn read(self, tuning: &Tuning) -> bool {
        let effects = tuning.effects;
        match self {
            Self::CursorTrail => effects.cursor_trail,
            Self::FocusDim => effects.focus_dim,
            Self::ModeTint => effects.mode_tint,
            Self::Elevation => effects.elevation,
            Self::ScrollFade => effects.scroll_fade,
            Self::BusyShimmer => effects.busy_shimmer,
            Self::BellRipple => effects.bell_ripple,
            Self::ChangeGlow => effects.change_glow,
            Self::TypingGhost => effects.typing_ghost,
        }
    }

    fn write(self, tuning: &mut Tuning, on: bool) {
        let effects = &mut tuning.effects;
        match self {
            Self::CursorTrail => effects.cursor_trail = on,
            Self::FocusDim => effects.focus_dim = on,
            Self::ModeTint => effects.mode_tint = on,
            Self::Elevation => effects.elevation = on,
            Self::ScrollFade => effects.scroll_fade = on,
            Self::BusyShimmer => effects.busy_shimmer = on,
            Self::BellRipple => effects.bell_ripple = on,
            Self::ChangeGlow => effects.change_glow = on,
            Self::TypingGhost => effects.typing_ghost = on,
        }
    }
}

impl Value {
    /// Stable accessible identifier, unique within the experiment panel.
    const fn id(self) -> &'static str {
        match self {
            Self::Scale(ChromeRole::Title) => "title-scale",
            Self::Scale(ChromeRole::Label) => "label-scale",
            Self::Scale(ChromeRole::Header) => "header-scale",
            Self::Scale(ChromeRole::Status) => "status-scale",
            Self::Scale(ChromeRole::Popupmenu) => "popupmenu-scale",
            Self::SidebarScale => "sidebar-scale",
            Self::ContrastBase => "contrast-base",
            Self::ContrastDistinguishing => "contrast-distinguishing",
            Self::ContrastRemaining => "contrast-remaining",
            Self::Motion => "motion",
            Self::MotionDuration => "motion-duration",
            Self::Response(response) => match response {
                Response::ScrollHold => "scroll-hold",
                Response::ScrollSettle => "scroll-settle",
                Response::CursorGlide => "cursor-glide",
                Response::GlowLimit => "glow-cell-limit",
            },
            Self::Effect(effect) => effect.id(),
        }
    }

    const fn title(self) -> &'static str {
        match self {
            Self::Scale(ChromeRole::Title) => "Title scale",
            Self::Scale(ChromeRole::Label) => "Label scale",
            Self::Scale(ChromeRole::Header) => "Header scale",
            Self::Scale(ChromeRole::Status) => "Status scale",
            Self::Scale(ChromeRole::Popupmenu) => "Popup scale",
            Self::SidebarScale => "Sidebar scale",
            Self::ContrastBase => "Contrast floor · base",
            Self::ContrastDistinguishing => "Contrast floor · distinguishing",
            Self::ContrastRemaining => "Contrast floor · remaining",
            Self::Motion => "Motion",
            Self::MotionDuration => "Completion fade",
            Self::Response(response) => match response {
                Response::ScrollHold => "Wheel hold",
                Response::ScrollSettle => "Scroll settle",
                Response::CursorGlide => "Cursor glide",
                Response::GlowLimit => "Change glow cutoff",
            },
            Self::Effect(effect) => effect.title(),
        }
    }

    /// `true` when the value differs from its built-in baseline.
    fn overridden(self, tuning: &Tuning) -> bool {
        let base = Tuning::default();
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
            Self::ContrastBase | Self::ContrastDistinguishing | Self::ContrastRemaining => {
                differs(self.contrast(tuning), self.contrast(&base), 0.5)
            }
            Self::Motion => tuning.motion_mode != base.motion_mode,
            Self::MotionDuration => tuning.motion_duration_ms != base.motion_duration_ms,
            Self::Response(response) => response.get(*tuning) != response.get(base),
            Self::Effect(effect) => effect.read(tuning) != effect.read(&base),
        }
    }

    /// Current and baseline values rendered as text.
    fn describe(self, tuning: &Tuning) -> String {
        let base = Tuning::default();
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
            Self::ContrastBase | Self::ContrastDistinguishing | Self::ContrastRemaining => {
                format!(
                    "{:.1}:1 · baseline {:.1}:1",
                    self.contrast(tuning),
                    self.contrast(&base)
                )
            }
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
                on_off(effect.read(tuning)),
                on_off(effect.read(&base))
            ),
        }
    }

    fn contrast(self, tuning: &Tuning) -> f64 {
        match self {
            Self::ContrastBase => tuning.contrast_base,
            Self::ContrastDistinguishing => tuning.contrast_distinguishing,
            _ => tuning.contrast_remaining,
        }
    }

    fn set_contrast(self, tuning: &mut Tuning, next: f64) {
        match self {
            Self::ContrastBase => tuning.contrast_base = next,
            Self::ContrastDistinguishing => tuning.contrast_distinguishing = next,
            _ => tuning.contrast_remaining = next,
        }
    }

    /// Restores only this value.
    fn reset(self, tuning: &mut Tuning) {
        let base = Tuning::default();
        match self {
            Self::SidebarScale => tuning.sidebar_scale = base.sidebar_scale,
            Self::Scale(role) => {
                let mut scale = tuning.type_scale();
                let factor = base.type_scale().factor(role);
                match role {
                    ChromeRole::Title => scale.title = factor,
                    ChromeRole::Label => scale.label = factor,
                    ChromeRole::Header => scale.header = factor,
                    ChromeRole::Status => scale.status = factor,
                    ChromeRole::Popupmenu => scale.popupmenu = factor,
                }
                *tuning = tuning.with_type_scale(scale);
            }
            Self::ContrastBase | Self::ContrastDistinguishing | Self::ContrastRemaining => {
                let baseline = self.contrast(&base);
                self.set_contrast(tuning, baseline);
            }
            Self::Motion => tuning.motion_mode = base.motion_mode,
            Self::MotionDuration => tuning.motion_duration_ms = base.motion_duration_ms,
            Self::Response(response) => *response.field(tuning) = response.get(base),
            Self::Effect(effect) => effect.write(tuning, effect.read(&base)),
        }
    }

    /// One step of the experiment: `delta` is `-1`, `0` or `1`.
    fn step(self, tuning: &mut Tuning, delta: i32) {
        match self {
            Self::SidebarScale => {
                let current = tuning.sidebar_scale;
                let next =
                    (current + f32::from(i16::try_from(delta).unwrap_or(0)) * 0.05).clamp(0.5, 2.0);
                tuning.sidebar_scale = next;
            }
            Self::Scale(role) => {
                let current = tuning.type_scale().factor(role);
                let next =
                    (current + f32::from(i16::try_from(delta).unwrap_or(0)) * 0.05).clamp(0.5, 2.0);
                let mut scale = tuning.type_scale();
                match role {
                    ChromeRole::Title => scale.title = next,
                    ChromeRole::Label => scale.label = next,
                    ChromeRole::Header => scale.header = next,
                    ChromeRole::Status => scale.status = next,
                    ChromeRole::Popupmenu => scale.popupmenu = next,
                }
                *tuning = tuning.with_type_scale(scale);
            }
            Self::ContrastBase | Self::ContrastDistinguishing | Self::ContrastRemaining => {
                let next = (self.contrast(tuning)
                    + f64::from(i16::try_from(delta).unwrap_or(0)) * 0.5)
                    .max(1.0);
                self.set_contrast(tuning, next);
            }
            Self::Motion => {
                tuning.motion_mode = match (delta, tuning.motion_mode) {
                    (1 | 0, MotionMode::Auto) => MotionMode::Reduced,
                    (1 | 0, MotionMode::Reduced) => MotionMode::None,
                    (_, MotionMode::None) if delta < 0 => MotionMode::Reduced,
                    _ => MotionMode::Auto,
                };
            }
            Self::MotionDuration => {
                let step = delta * 40;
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
                *current = u16::try_from((i32::from(*current) + delta * step).clamp(0, max))
                    .unwrap_or_default();
            }
            Self::Effect(effect) => effect.write(tuning, !effect.read(tuning)),
        }
    }
}

/// `true` when `current` is at least half of one `step` away from `baseline`.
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
    resolved: (Rgb, Rgb),
    font: String,
    styles: String,
}

#[derive(PartialEq)]
struct Sample {
    flush: usize,
    high_contrast: bool,
    target: Option<(u64, u32, u32)>,
    runs: Vec<Run>,
    substitutions: usize,
}

impl Sample {
    fn painted(frame: &PresentedFrame, scene: &PresentationScene, family: &str, size: f32) -> Self {
        let mut sample = Self {
            flush: frame.flush_index,
            high_contrast: frame.high_contrast,
            target: None,
            runs: Vec::new(),
            substitutions: scene.sidebar.theme.substitutions.len(),
        };
        let Some(cursor) = frame.cursor else {
            return sample;
        };
        let Some(row) = frame
            .grids
            .get(&cursor.grid)
            .and_then(|grid| grid.row_slice(cursor.row))
        else {
            return sample;
        };
        let canvas = if let Some(float) = scene.floats.iter().find(|f| f.grid == cursor.grid) {
            float.background
        } else if cursor.grid == 1 || scene.windows.iter().any(|w| w.grid == cursor.grid) {
            scene.default_bg
        } else {
            return sample;
        };
        sample.target = Some((cursor.grid, cursor.row, cursor.col));
        let mut first = 0;
        for cells in row.chunk_by(|a, b| a.hl_id == b.hl_id) {
            let highlight = cells[0].hl_id;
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
            let face = scene.grid_face.highlighted(attr);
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
            sample.runs.push(Run {
                first,
                last: first + cells.len() - 1,
                highlight,
                requested,
                resolved,
                font: format!("{font} · {size:.1} px"),
                styles: if styles.is_empty() {
                    "Regular".into()
                } else {
                    styles.join(" · ")
                },
            });
            first += cells.len();
        }
        sample
    }
}

pub(crate) struct Inspector {
    focus: FocusHandle,
    sample: Option<Sample>,
    index: usize,
    tuning: Tuning,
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
    capture: Arc<Capture>,
    recorded_reveal: Vec<Option<CompletionReveal>>,
    /// `None` while the comparison is replaying on the background executor.
    comparison_reveal: Option<Vec<Option<CompletionReveal>>>,
    // Dropping this task cancels a stale or closed window's pending comparison.
    comparison_task: Option<Task<()>>,
    frames: Vec<PresentedFrame>,
    /// Layout inputs recorded for each frame; empty for a capture that recorded none.
    layout: Vec<nina_core::presentation::scene::LayoutParams>,
    /// Tuning changes made between each frame and the next flush.
    transitions: Vec<Vec<Tuning>>,
    scenes: Vec<PresentationScene>,
    /// One entry per recorded input: the event kinds it received and the frame it ended on.
    steps: Vec<nina_core::replay::StepObservation>,
    tuning_inputs: Vec<usize>,
}

/// Creates the lab without a window, so an owner can attach to it.
pub(crate) fn attach(
    owner: WeakEntity<NinaWorkspaceView>,
    tuning: Tuning,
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
    cx: &mut Context<'_, NinaWorkspaceView>,
) -> WeakEntity<Inspector> {
    let workspace = cx.entity();
    let inspector = attach(owner, tuning, cx);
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

/// Opens the lab on a recorded capture: no Nvim, no session, only scrubbing.
///
/// # Errors
/// Returns a message when the window cannot be opened.
pub fn open_replay(capture: &Capture, cx: &mut App) -> Result<(), String> {
    let run = nina_core::replay::replay_capture(capture);
    let frames = run.published_frames.clone();
    let scenes = nina_core::replay::scenes_for(&run);
    // Recorded steps that changed tuning, to mark them on the timeline. A step, not a flush:
    // an override that no flush published still belongs to the step that made it.
    let tuning_inputs: Vec<usize> = run
        .steps
        .iter()
        .filter(|step| {
            matches!(
                capture.inputs.get(step.step_index),
                Some(nina_core::state::CoreInput::Tuning { .. })
            )
        })
        .map(|step| step.step_index + 1)
        .collect();
    let inspector = cx.new(|cx| Inspector {
        focus: cx.focus_handle(),
        sample: None,
        index: 0,
        tuning: Tuning::default(),
        objects: None,
        baseline_objects: None,
        selected: None,
        pick_armed: false,
        owner: None,
        replay: Some(Replay {
            capture: Arc::new(capture.clone()),
            recorded_reveal: run.completion_reveals().collect(),
            comparison_reveal: None,
            comparison_task: None,
            frames,
            layout: run.published_layout,
            transitions: run.tuning_transitions,
            scenes,
            steps: run.steps,
            tuning_inputs,
        }),
        unpublished_tuning: None,
        flush: 0,
    });
    inspector.update(cx, |view, cx| {
        let last = view.replay.as_ref().map_or(0, |r| r.steps.len());
        view.scrub(last, cx);
        view.compare_completion(cx);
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
    cx.spawn(async move |_| {
        if let Err(error) = opening.await {
            tracing::error!(%error, "failed to open replay inspector");
        }
    })
    .detach();
    Ok(())
}

pub(crate) fn publish(
    view: &WeakEntity<Inspector>,
    frame: &PresentedFrame,
    scene: &PresentationScene,
    baseline: &PresentationScene,
    family: &str,
    size: f32,
    cx: &mut App,
) {
    let Some(view) = view.upgrade() else { return };
    let sample = Sample::painted(frame, scene, family, size);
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
                    .and_then(|(_, _, col)| {
                        sample.runs.iter().position(|run| run.last >= col as usize)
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
    fn step_value(&mut self, value: Value, delta: i32, cx: &mut Context<'_, Self>) {
        let before = self.tuning;
        value.step(&mut self.tuning, delta);
        if self.tuning != before {
            self.push(cx);
        }
    }

    fn reset_value(&mut self, value: Option<Value>, cx: &mut Context<'_, Self>) {
        match value {
            None => self.tuning = Tuning::default(),
            Some(value) => value.reset(&mut self.tuning),
        }
        self.push(cx);
    }

    fn push(&mut self, cx: &mut Context<'_, Self>) {
        if self.replay.is_some() {
            self.compare_completion(cx);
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

    fn compare_completion(&mut self, cx: &mut Context<'_, Self>) {
        let Some(replay) = &mut self.replay else {
            return;
        };
        replay.comparison_reveal = None;
        let capture = Arc::clone(&replay.capture);
        let duration = self.tuning.motion_duration_ms;
        cx.notify();
        let comparison = cx.background_executor().spawn(async move {
            replay_with_completion_duration(&capture, duration)
                .completion_reveals()
                .collect()
        });
        replay.comparison_task = Some(cx.spawn(async move |this, cx| {
            let reveals = comparison.await;
            let _ = this.update(cx, |view, cx| {
                // A later click may already have changed the requested duration.
                if view.tuning.motion_duration_ms == duration
                    && let Some(replay) = &mut view.replay
                {
                    replay.comparison_reveal = Some(reveals);
                    cx.notify();
                }
            });
        }));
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

    /// Shows one recorded flush: its objects, the baseline they compare against, and its cursor row.
    /// Shows one recorded step: the events it received, whether it flushed, and the objects
    /// of the newest published frame. Step `0` is before any input.
    fn scrub(&mut self, step: usize, cx: &mut Context<'_, Self>) {
        let Some(replay) = &self.replay else {
            return;
        };
        let step = step.min(replay.steps.len());
        self.flush = step;
        let observation = step.checked_sub(1).map(|index| &replay.steps[index]);
        let frame_index = observation.map_or(0, |s| s.flush_index);
        self.unpublished_tuning = observation.and_then(|s| s.retained_tuning);
        let published = frame_index
            .checked_sub(1)
            .and_then(|index| replay.frames.get(index));
        let Some(published) = published else {
            self.sample = None;
            self.objects = None;
            self.baseline_objects = None;
            cx.notify();
            return;
        };
        // Tuning takes effect on the retained frame at once. A capture that ends before the
        // next flush would otherwise never show the experiment it recorded.
        let relaid = self.unpublished_tuning.and_then(|tuning| {
            nina_core::replay::scene_with_tuning(
                &replay.frames,
                &replay.layout,
                &replay.transitions,
                frame_index,
                tuning,
            )
            .map(|scene| (tuning, scene))
        });
        let (frame, scene) = match relaid {
            Some((tuning, scene)) => {
                let mut frame = published.clone();
                frame.tuning = tuning;
                (frame, scene)
            }
            None => (published.clone(), replay.scenes[frame_index - 1].clone()),
        };
        self.sample = Some(Sample::painted(
            &frame,
            &scene,
            DEFAULT_FONT_FAMILY,
            DEFAULT_FONT_SIZE_PX,
        ));
        self.objects = Some(Inspection::build(&frame, &scene));
        // Baseline is the same frame laid out with built-in values, not the recorded overrides,
        // and with the memory that produced `scene` so that tuning is the only difference.
        self.baseline_objects = nina_core::replay::scene_with_tuning(
            &replay.frames,
            &replay.layout,
            &replay.transitions,
            frame_index,
            Tuning::default(),
        )
        .map(|baseline| Inspection::build(&frame, &baseline));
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
    tuning: &Tuning,
    cx: &mut Context<'_, Inspector>,
) -> impl IntoElement {
    let at = step.checked_sub(1);
    let reveal_text = |reveal: Option<CompletionReveal>| {
        reveal.map_or_else(
            || "No menu at this step".into(),
            |r| format!("{} ms · {:.1}% opacity", r.duration_ms, 100.0 * r.opacity),
        )
    };
    let recorded = reveal_text(at.and_then(|i| replay.recorded_reveal[i]));
    let comparison = replay.comparison_reveal.as_ref().map_or_else(
        || "Replaying recorded inputs…".into(),
        |reveals| reveal_text(at.and_then(|i| reveals[i])),
    );
    let tick = at.map_or(0, |i| replay.steps[i].virtual_time_ms);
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
        .child(experiment_row(Value::MotionDuration, tuning, cx))
}

fn experiment_values() -> impl Iterator<Item = Value> {
    SCALES
        .into_iter()
        .map(Value::Scale)
        .chain([
            Value::SidebarScale,
            Value::ContrastBase,
            Value::ContrastDistinguishing,
            Value::ContrastRemaining,
            Value::Motion,
            Value::MotionDuration,
        ])
        .chain(RESPONSES.into_iter().map(Value::Response))
        .chain(EFFECTS.into_iter().map(Value::Effect))
}

/// Builds one experiment row: title, current vs baseline, step controls and per-value reset.
fn experiment_row(value: Value, tuning: &Tuning, cx: &mut Context<'_, Inspector>) -> AnyElement {
    experiment_row_inner(value, tuning, cx).into_any_element()
}

fn experiment_row_inner(
    value: Value,
    tuning: &Tuning,
    cx: &mut Context<'_, Inspector>,
) -> impl IntoElement {
    let changed = value.overridden(tuning);
    let name = value.title();
    let step = |delta: i32| {
        move |this: &mut Inspector, cx: &mut Context<'_, Inspector>| {
            this.step_value(value, delta, cx);
        }
    };
    let controls = div().flex().items_center().gap_1();
    let controls = match value {
        Value::Scale(_)
        | Value::SidebarScale
        | Value::ContrastBase
        | Value::ContrastDistinguishing
        | Value::ContrastRemaining
        | Value::MotionDuration
        | Value::Response(_) => controls
            .child(button("−", "decrement", cx, step(-1)))
            .child(button("+", "increment", cx, step(1))),
        Value::Effect(effect) => controls.child(button(
            if effect.read(tuning) { "Off" } else { "On" },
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
        .id(value.id())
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
                .child(label("value", value.describe(tuning)))
                .child(label(
                    "status",
                    if changed { "overridden" } else { "baseline" },
                )),
        )
        .child(div().pl(px(140.)).child(controls))
}

#[cfg(test)]
#[test]
fn response_controls_reset_only_the_selected_value() {
    let mut tuning = Tuning::default();
    for response in RESPONSES {
        Value::Response(response).step(&mut tuning, 1);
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
    Value::Response(Response::CursorGlide).reset(&mut tuning);
    assert_eq!(
        tuning,
        Tuning {
            cursor_glide_ms: 85,
            ..stepped
        }
    );
    assert!(!Value::Response(Response::CursorGlide).overridden(&tuning));
    assert!(Value::Response(Response::ScrollSettle).overridden(&tuning));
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

fn object_row(object: &Object, selected: bool, cx: &mut Context<'_, Inspector>) -> AnyElement {
    let id = object.id;
    let name = format!(
        "{} · {}",
        object.role,
        match object.id {
            ObjectId::Window { grid } | ObjectId::Float { grid } => format!("grid {grid}"),
            ObjectId::Tab { tab } => format!("tab {tab}"),
            ObjectId::Buffer { buffer } => format!("buffer {buffer}"),
            ObjectId::Popupmenu => "popupmenu".into(),
            ObjectId::Cursor => "cursor".into(),
        }
    );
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

fn rect_text(rect: Option<nina_core::presentation::scene::Rect>) -> String {
    rect.map_or("no geometry".into(), |r| {
        format!(
            "x {:.0} · y {:.0} · {:.0}×{:.0} px",
            r.x, r.y, r.width, r.height
        )
    })
}

fn objects_panel(
    objects: Option<&Inspection>,
    baseline: Option<&Inspection>,
    selected: Option<ObjectId>,
    // `Some(armed)` in a live session, `None` when there is nothing to pick.
    pick_armed: Option<bool>,
    cx: &mut Context<'_, Inspector>,
) -> AnyElement {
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
    let Some(objects) = objects else {
        return panel
            .child("Waiting for a painted frame")
            .into_any_element();
    };
    let mut rows = Vec::new();
    for object in &objects.objects {
        rows.push(object_row(object, selected == Some(object.id), cx));
    }
    panel = panel.child(
        div()
            .id("object-rows")
            .role(Role::Group)
            .aria_label("Presented objects")
            .max_h(px(150.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .children(rows),
    );
    match selected.and_then(|id| objects.get(id)) {
        Some(object) => {
            let before = baseline.and_then(|b| b.get(object.id)).and_then(|o| o.rect);
            panel = panel
                .child(label(
                    "detail-role",
                    format!("{} · {}", object.role, provenance_text(object.role_source)),
                ))
                .child(label(
                    "detail-rect",
                    format!("Displayed   {}", rect_text(object.rect)),
                ))
                .child(label(
                    "detail-baseline",
                    format!("Baseline    {}", rect_text(before)),
                ))
                .child(label(
                    "detail-source",
                    format!("Geometry · {}", provenance_text(object.rect_source)),
                ))
                .child(label(
                    "detail-cells",
                    match object.cells_source {
                        Some(source) => format!("Cells · {}", provenance_text(source)),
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
                        None => "No anchor reported".into(),
                    },
                ))
                .child(label("detail-reason", object.reason.clone()));
        }
        None => {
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
    /// Recorded capture: scrub flushes, inspect objects, compare with the built-in baseline.
    fn render_replay(&mut self, cx: &mut Context<'_, Self>) -> AnyElement {
        let Some(replay) = self.replay.as_ref() else {
            return div().child("Not in replay mode").into_any_element();
        };
        let total = replay.steps.len();
        let step = self.flush;
        let tuned_here = replay.tuning_inputs.contains(&step);
        let (received, flushed, frame_index) = if step == 0 {
            (Vec::new(), false, 0)
        } else {
            let s = &replay.steps[step - 1];
            (s.received.clone(), s.flushed, s.flush_index)
        };
        let root = div()
            .id("frame-lab")
            .role(Role::Group)
            .aria_label("Frame lab")
            .track_focus(&self.focus)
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
                    .child(label(
                        "tuning-marks",
                        format!("Tuning changes at steps {:?}", replay.tuning_inputs),
                    )),
            )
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
                        (true, _, 0) => "No input yet".to_string(),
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
        let root = root.child(completion_comparison(replay, step, &self.tuning, cx));
        let Some(objects) = self.objects.as_ref() else {
            return root
                .child(label(
                    "state",
                    if frame_index == 0 {
                        "Before the first flush"
                    } else {
                        "No objects"
                    },
                ))
                .into_any_element();
        };
        let shown = &replay.frames[objects.flush_index - 1];
        let tuning = self.unpublished_tuning.unwrap_or(shown.tuning);
        root.child(label(
            "state",
            format!(
                "Frame {} · tuning sidebar {} · motion {:?}{}",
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
        .child(objects_panel(
            self.objects.as_ref(),
            self.baseline_objects.as_ref(),
            self.selected,
            None,
            cx,
        ))
        .into_any_element()
    }

    fn render_live(&mut self, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let tuning = self.tuning;
        let mut rows = Vec::new();
        let any_override = experiment_values().any(|value| value.overridden(&tuning));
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
        if let (Some((grid, row, _)), Some(run)) = (sample.target, sample.runs.get(self.index)) {
            panel = panel
                .child(label(
                    "target",
                    format!(
                        "Grid {grid} · row {row} · columns {}–{} · hl {}",
                        run.first, run.last, run.highlight
                    ),
                ))
                .child(label("styles", run.styles.clone()))
                .child(label("font", run.font.clone()))
                .child(
                    div()
                        .text_color(rgb(MUTED))
                        .child("Cell ink / paper · before overlays"),
                )
                .child(colors("Requested", run.requested))
                .child(colors("Displayed", Some(run.resolved)));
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
            panel = panel.child("No cursor row in this frame");
        }
        for value in experiment_values() {
            rows.push(experiment_row(value, &tuning, cx));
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
        .child(objects_panel(
            self.objects.as_ref(),
            self.baseline_objects.as_ref(),
            self.selected,
            Some(self.pick_armed),
            cx,
        ))
        .child(experiment)
        .child(
            div()
                .text_color(rgb(MUTED))
                .child("Zero-based cells · ← → inspect styles · Esc close"),
        )
    }
}
