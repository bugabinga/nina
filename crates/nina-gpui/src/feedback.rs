//! Bounded overlays painted above their own tiled grid, below floats and completion.

use gpui::{ContentMask, PathBuilder, Window, fill, outline, point, px};
use nina_core::presentation::feedback::{BellFeedback, Pulse};
use nina_core::presentation::scene::{BusyIndicator, PresentationScene, Rect, TiledWindowSurface};
use nina_core::presentation::sidebar::Rgb;
use nina_core::state::{CursorPosition, PresentedFrame};

use crate::cell_painter::{rect_to_bounds, rgb_to_hsla};

pub(crate) fn float_edge(
    window: &mut Window,
    scene: &PresentationScene,
    frame: &PresentedFrame,
    surface: &nina_core::presentation::scene::FloatingSurface,
) {
    use nina_core::presentation::scene::FloatRole;
    let rim = frame
        .hl_groups
        .get("FloatBorder")
        .and_then(|id| frame.hl_attrs.get(id))
        .and_then(|style| style.foreground)
        .map_or(scene.default_fg, Rgb);
    let color = rgb_to_hsla(rim, 0.68 * surface.edge_emphasis);
    let r = surface.rect;
    match surface.role {
        FloatRole::PluginFloat | FloatRole::UnknownFloat => window.paint_quad(outline(
            rect_to_bounds(r),
            color,
            gpui::BorderStyle::default(),
        )),
        // ui2 windows sit on the bottom rows; their reported edge is the top one.
        FloatRole::Pager | FloatRole::Dialog | FloatRole::Message | FloatRole::Command => {
            window.paint_quad(fill(
                rect_to_bounds(Rect::new(r.x, r.y, r.width, 2.0)),
                color,
            ));
        }
    }
}

pub(crate) fn busy(window: &mut Window, scene: &PresentationScene, frame: &PresentedFrame) {
    let state = scene.feedback.busy_indicator;
    if state == BusyIndicator::Hidden {
        return;
    }
    let r = scene
        .windows
        .iter()
        .find(|win| win.focused)
        .map_or(scene.editor_rect, |w| w.rect);
    let bar = Rect::new(r.x, r.y, r.width, 2.0);
    let moving = state == BusyIndicator::Shimmer;
    window.paint_quad(fill(
        rect_to_bounds(bar),
        rgb_to_hsla(scene.default_fg, if moving { 0.12 } else { 0.45 }),
    ));
    if moving {
        let width = r.width * 0.3;
        let x = r.x - width + (r.width + width) * f32::from(frame.feedback.sweep_ms) / 1200.0;
        window.with_content_mask(
            Some(ContentMask {
                bounds: rect_to_bounds(bar),
            }),
            |window| {
                window.paint_quad(fill(
                    rect_to_bounds(Rect::new(x, r.y, width, 2.0)),
                    rgb_to_hsla(scene.default_fg, 0.72),
                ));
            },
        );
    }
}

pub(crate) fn bell_marker(window: &mut Window, scene: &PresentationScene) {
    if !scene.feedback.bell_marker {
        return;
    }
    let sidebar = &scene.sidebar;
    let canvas = sidebar.theme.fill_bg;
    let ink = if sidebar.theme.fill_fg.contrast_ratio(canvas) >= 4.5 {
        sidebar.theme.fill_fg
    } else if Rgb(0).contrast_ratio(canvas) >= 4.5 {
        Rgb(0)
    } else {
        Rgb(0xff_ff_ff)
    };
    // A title or scrolled cards can occupy the header. Use the empty left
    // gutter then, never cover text or change the editor's size for a bell.
    let band = sidebar
        .title_band_height_px()
        .min(sidebar.viewport_height_px);
    if !sidebar.title.is_empty()
        || sidebar.scroll_offset_px > 0.0
        || band < 24.0
        || scene.editor_rect.x < 32.0
    {
        let width = (sidebar.padding_px() / 2.0).min(scene.editor_rect.x);
        let marker = Rect::new(0.0, 0.0, width, sidebar.viewport_height_px.min(48.0));
        window.paint_quad(fill(rect_to_bounds(marker), rgb_to_hsla(ink, 1.0)));
        return;
    }
    let (x, y) = (scene.editor_rect.x - 30.0, (band - 20.0) / 2.0);
    let at = |dx, dy| point(px(x + dx), px(y + dy));
    let mut bell = PathBuilder::stroke(px(1.5));
    bell.move_to(at(4.0, 13.0));
    bell.line_to(at(6.0, 11.0));
    bell.line_to(at(6.0, 9.0));
    bell.curve_to(at(14.0, 9.0), at(10.0, 1.0));
    bell.line_to(at(14.0, 11.0));
    bell.line_to(at(16.0, 13.0));
    bell.line_to(at(4.0, 13.0));
    bell.move_to(at(9.0, 16.0));
    bell.line_to(at(11.0, 16.0));
    if let Ok(path) = bell.build() {
        window.paint_path(path, rgb_to_hsla(ink, 1.0));
    }
}

pub(crate) fn tile_seam(window: &mut Window, scene: &PresentationScene, tile: &TiledWindowSurface) {
    let Some((segments, intensity)) = tile.motion_seam() else {
        return;
    };
    if let Some(cut) = tile.motion_incision() {
        window.paint_quad(fill(
            rect_to_bounds(cut),
            rgb_to_hsla(scene.default_fg, intensity * 0.56),
        ));
    }
    let dark = rgb_to_hsla(scene.default_bg.mix(Rgb(0), 0.6), intensity * 0.85);
    let light = rgb_to_hsla(scene.default_fg, intensity * 0.34);
    let mut previous: Option<Rect> = None;
    for &segment in segments.iter().flatten() {
        let vertical = segment.width < segment.height;
        let paint = |window: &mut Window, r: Rect| {
            window.paint_quad(fill(rect_to_bounds(r), dark));
            window.paint_quad(fill(rect_to_bounds(r), light));
        };
        if let Some(prior) = previous {
            let connector = if vertical {
                Rect::new(
                    prior.x.min(segment.x),
                    segment.y,
                    (prior.x - segment.x).abs() + 1.0,
                    1.0,
                )
            } else {
                Rect::new(
                    segment.x,
                    prior.y.min(segment.y),
                    1.0,
                    (prior.y - segment.y).abs() + 1.0,
                )
            };
            paint(window, connector);
        }
        paint(window, segment);
        previous = Some(segment);
    }
}

pub(crate) fn tile(
    window: &mut Window,
    scene: &PresentationScene,
    frame: &PresentedFrame,
    tile: &TiledWindowSurface,
) {
    if frame.high_contrast || scene.feedback.effects_shed {
        return;
    }
    let r = tile.rect;
    let m = tile.metrics;
    let cell = |c: CursorPosition| tile.painted_cell_rect(c.row, c.col, m);
    let fx = &scene.feedback;
    let clock = &frame.feedback;
    window.with_content_mask(
        Some(ContentMask {
            bounds: rect_to_bounds(r),
        }),
        |window| {
            if fx.mode_tint && tile.focused {
                let group = if frame.mode.starts_with("insert") {
                    Some("MoreMsg")
                } else if frame.mode.starts_with("visual") {
                    Some("Question")
                } else {
                    None
                };
                if let Some(color) = group
                    .and_then(|name| frame.hl_groups.get(name))
                    .and_then(|id| frame.hl_attrs.get(id))
                    .and_then(|attr| attr.foreground)
                {
                    for i in 0..8_u8 {
                        let d = f32::from(i);
                        if r.width <= d * 2.0 || r.height <= d * 2.0 {
                            break;
                        }
                        let edge =
                            Rect::new(r.x + d, r.y + d, r.width - 2.0 * d, r.height - 2.0 * d);
                        window.paint_quad(outline(
                            rect_to_bounds(edge),
                            rgb_to_hsla(Rgb(color), 0.14 * (1.0 - d / 8.0)),
                            gpui::BorderStyle::default(),
                        ));
                    }
                }
            }
            if !fx.decorative_motion {
                return;
            }
            if fx.focus_dim {
                let strength = clock.focus_emphasis(tile.grid);
                if strength > 0.0 {
                    window.paint_quad(fill(
                        rect_to_bounds(Rect::new(r.x, r.y + r.height - 2.0, r.width, 2.0)),
                        rgb_to_hsla(scene.default_fg, strength),
                    ));
                }
            }
            if fx.bell_ripple
                && let Some(BellFeedback::Ripple(p)) = clock.bell
                && p.origin.grid == tile.grid
                && let Some(c) = cell(p.origin)
            {
                let remaining = p.remaining(Pulse::ACCENT_MS);
                let radius = m.line_height * (0.5 + 6.0 * (1.0 - remaining));
                let ring = Rect::new(
                    c.x + c.width / 2.0 - radius,
                    c.y + c.height / 2.0 - radius,
                    2.0 * radius,
                    2.0 * radius,
                );
                let mut q = outline(
                    rect_to_bounds(ring),
                    rgb_to_hsla(scene.default_fg, remaining * 0.65),
                    gpui::BorderStyle::default(),
                );
                q.corner_radii = px(radius).into();
                window.paint_quad(q);
            }
            if fx.cursor_trail
                && tile.focused
                && let (Some(p), Some(end)) = (clock.jump, scene.cursor_rect)
                && let Some(start) = cell(p.origin)
            {
                let (dx, dy) = (end.x - start.x, end.y - start.y);
                if dx.hypot(dy) > m.cell_width * 3.0 {
                    for i in 1..=32_u8 {
                        let t = f32::from(i) / 32.0;
                        let radius = m.line_height * 0.38 * t;
                        let dot = Rect::new(
                            start.x + dx * t + m.cell_width / 2.0 - radius,
                            start.y + dy * t + m.line_height / 2.0 - radius,
                            2.0 * radius,
                            2.0 * radius,
                        );
                        let mut q = fill(
                            rect_to_bounds(dot),
                            rgb_to_hsla(scene.default_fg, 0.18 * t * p.remaining(144)),
                        );
                        q.corner_radii = px(radius).into();
                        window.paint_quad(q);
                    }
                }
            }
            for p in clock.cells.iter().filter(|p| p.origin.grid == tile.grid) {
                let (color, opacity) = if fx.typing_ghost {
                    (scene.default_bg, 0.44 * p.remaining(Pulse::TYPING_MS))
                } else if !frame.mode.starts_with("insert") && frame.tuning.effects.change_glow {
                    (scene.default_fg, 0.16 * p.remaining(Pulse::ACCENT_MS))
                } else {
                    continue;
                };
                if let Some(bounds) = cell(p.origin) {
                    window.paint_quad(fill(rect_to_bounds(bounds), rgb_to_hsla(color, opacity)));
                }
            }
        },
    );
}
