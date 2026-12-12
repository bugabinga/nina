//! Development-only, read-only view of the last painted cursor row.

use gpui::{
    App, AppContext, Bounds, Context, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent,
    ParentElement, Render, Role, SharedString, StatefulInteractiveElement, Styled, TitlebarOptions,
    WeakEntity, Window, WindowBounds, WindowOptions, div, px, rgb, size,
};
use nina_core::presentation::scene::PresentationScene;
use nina_core::presentation::sidebar::Rgb;
use nina_core::state::PresentedFrame;

use crate::cell_painter::resolve_cell_colors;
use crate::workspace_view::NinaWorkspaceView;

const LIME: u32 = 0x00c8_f487;
const MUTED: u32 = 0x00a4_b1a7;
const PANEL: u32 = 0x001c_211f;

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
}

pub(crate) fn open(cx: &mut Context<'_, NinaWorkspaceView>) -> WeakEntity<Inspector> {
    let owner = cx.entity();
    let inspector = cx.new(|cx| Inspector {
        focus: cx.focus_handle(),
        sample: None,
        index: 0,
    });
    let weak = inspector.downgrade();
    let bounds = Bounds::centered(None, size(px(520.), px(590.)), cx);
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
            cx.observe_release_in(&owner, window, |_, window, _| window.remove_window())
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
    fn step(&mut self, delta: isize, cx: &mut Context<'_, Self>) {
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
            "left" => self.step(-1, cx),
            "right" => self.step(1, cx),
            "escape" => window.remove_window(),
            _ => {}
        }
    }
}

impl Render for Inspector {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let mut root = div()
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
        root = root
            .child(label("flush", format!("Live · flush {}", sample.flush)))
            .child(div().text_color(rgb(LIME)).child(label(
                "palette",
                if sample.high_contrast {
                    "High contrast · override"
                } else {
                    "Editor palette · no override"
                },
            )));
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
            let button = |name: &'static str, delta: isize| {
                div()
                    .id(name)
                    .role(Role::Button)
                    .aria_label(name)
                    .bg(rgb(0x0037_423d))
                    .px_3()
                    .py_2()
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(0x0045_514c)))
                    .on_click(cx.listener(move |this, _, _, cx| this.step(delta, cx)))
                    .child(name)
            };
            panel = panel.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(button("Previous style", -1))
                    .child(format!("{} / {}", self.index + 1, sample.runs.len()))
                    .child(button("Next style", 1)),
            );
        } else {
            panel = panel.child("No cursor row in this frame");
        }
        root.child(panel)
            .child(label(
                "fallbacks",
                format!(
                    "Sidebar · {} automatic color substitutions",
                    sample.substitutions
                ),
            ))
            .child(
                div()
                    .text_color(rgb(MUTED))
                    .child("Zero-based cells · ← → inspect styles · Esc close"),
            )
    }
}
