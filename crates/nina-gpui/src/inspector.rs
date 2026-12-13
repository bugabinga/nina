//! Development-only, read-only view of the last painted cursor row.

use gpui::{
    AnyElement, App, AppContext, Bounds, Context, FocusHandle, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement, Render, Role, SharedString, StatefulInteractiveElement, Styled,
    TitlebarOptions, WeakEntity, Window, WindowBounds, WindowOptions, accesskit, div, px, rgb,
    size,
};
use nina_core::presentation::ChromeRole;
use nina_core::presentation::scene::{MotionMode, PresentationScene, Tuning};
use nina_core::presentation::sidebar::Rgb;
use nina_core::state::PresentedFrame;

use crate::cell_painter::resolve_cell_colors;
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
    ContrastBase,
    ContrastDistinguishing,
    ContrastRemaining,
    Motion,
    Effect(Effect),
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
            Self::ContrastBase => "contrast-base",
            Self::ContrastDistinguishing => "contrast-distinguishing",
            Self::ContrastRemaining => "contrast-remaining",
            Self::Motion => "motion",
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
            Self::ContrastBase => "Contrast floor · base",
            Self::ContrastDistinguishing => "Contrast floor · distinguishing",
            Self::ContrastRemaining => "Contrast floor · remaining",
            Self::Motion => "Motion",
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
            Self::ContrastBase | Self::ContrastDistinguishing | Self::ContrastRemaining => {
                differs(self.contrast(tuning), self.contrast(&base), 0.5)
            }
            Self::Motion => tuning.motion_mode != base.motion_mode,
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
            Self::ContrastBase | Self::ContrastDistinguishing | Self::ContrastRemaining => {
                format!(
                    "{:.1}:1 · baseline {:.1}:1",
                    self.contrast(tuning),
                    self.contrast(&base)
                )
            }
            Self::Motion => format!("{:?} · baseline {:?}", tuning.motion_mode, base.motion_mode),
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
            Self::Effect(effect) => effect.write(tuning, effect.read(&base)),
        }
    }

    /// One step of the experiment: `delta` is `-1`, `0` or `1`.
    fn step(self, tuning: &mut Tuning, delta: i32) {
        match self {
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
            if let Some(a) = attr {
                if a.bold {
                    styles.push("Bold");
                }
                if a.italic {
                    styles.push("Italic");
                }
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
    owner: WeakEntity<NinaWorkspaceView>,
}

pub(crate) fn open(
    owner: WeakEntity<NinaWorkspaceView>,
    tuning: Tuning,
    cx: &mut Context<'_, NinaWorkspaceView>,
) -> WeakEntity<Inspector> {
    let workspace = cx.entity();
    let inspector = cx.new(|cx| Inspector {
        focus: cx.focus_handle(),
        sample: None,
        index: 0,
        tuning,
        owner,
    });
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

pub(crate) fn publish(
    view: &WeakEntity<Inspector>,
    frame: &PresentedFrame,
    scene: &PresentationScene,
    family: &str,
    size: f32,
    cx: &mut App,
) {
    let Some(view) = view.upgrade() else { return };
    let sample = Sample::painted(frame, scene, family, size);
    cx.defer(move |cx| {
        view.update(cx, |view, cx| {
            if view.sample.as_ref() == Some(&sample) {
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
        value.step(&mut self.tuning, delta);
        self.push(cx);
    }

    fn reset_value(&mut self, value: Option<Value>, cx: &mut Context<'_, Self>) {
        match value {
            None => self.tuning = Tuning::default(),
            Some(value) => value.reset(&mut self.tuning),
        }
        self.push(cx);
    }

    fn push(&mut self, cx: &mut Context<'_, Self>) {
        let tuning = self.tuning;
        let owner = self.owner.clone();
        cx.notify();
        cx.defer(move |cx| {
            let _ = owner.update(cx, |view, cx| view.tune(tuning, cx));
        });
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
        | Value::ContrastBase
        | Value::ContrastDistinguishing
        | Value::ContrastRemaining => controls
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

impl Render for Inspector {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let tuning = self.tuning;
        let mut rows = Vec::new();
        let any_override = SCALES
            .into_iter()
            .map(Value::Scale)
            .chain([
                Value::ContrastBase,
                Value::ContrastDistinguishing,
                Value::ContrastRemaining,
                Value::Motion,
            ])
            .chain(EFFECTS.into_iter().map(Value::Effect))
            .any(|value| value.overridden(&tuning));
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
        for value in SCALES
            .into_iter()
            .map(Value::Scale)
            .chain([
                Value::ContrastBase,
                Value::ContrastDistinguishing,
                Value::ContrastRemaining,
                Value::Motion,
            ])
            .chain(EFFECTS.into_iter().map(Value::Effect))
        {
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
        .child(experiment)
        .child(
            div()
                .text_color(rgb(MUTED))
                .child("Zero-based cells · ← → inspect styles · Esc close"),
        )
    }
}
