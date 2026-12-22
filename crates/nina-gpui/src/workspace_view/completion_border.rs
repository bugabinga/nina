//! Paint only the ring outside the choices: translucent cells must composite once.

use gpui::{App, BorderStyle, ContentMask, Window, fill, outline, px};
use nina_core::presentation::scene::{PopupBorderStyle, PopupmenuSurface, Rect};

use crate::cell_painter::{make_font, paint_text_line, rect_to_bounds, rgb_to_hsla};

pub(super) fn paint(
    window: &mut Window,
    cx: &mut App,
    menu: &PopupmenuSurface,
    family: &str,
    font_size: f32,
    alpha: f32,
) {
    let Some(border) = &menu.border else { return };
    let outer = menu.rect;
    let panel = border.panel;
    let right = panel.x + panel.width;
    let bottom = panel.y + panel.height;
    let cell_width = menu.cell_width_px;
    let row_height = menu.row_height_px;
    let color = rgb_to_hsla(border.foreground, alpha);
    let shade = |window: &mut Window, rect: Rect, (bg, blend)| {
        let opacity = alpha * (1.0 - f32::from(blend) / 100.0);
        if opacity > 0.0 && rect.width > 0.0 && rect.height > 0.0 {
            window.paint_quad(fill(rect_to_bounds(rect), rgb_to_hsla(bg, opacity)));
        }
    };
    let normal = (border.background, border.blend);
    if border.style == PopupBorderStyle::Shadow {
        shade(
            window,
            Rect::new(right, panel.y, cell_width, row_height),
            border.through,
        );
        shade(
            window,
            Rect::new(
                right,
                panel.y + row_height,
                cell_width,
                panel.height - row_height,
            ),
            normal,
        );
        shade(
            window,
            Rect::new(panel.x, bottom, cell_width, row_height),
            border.through,
        );
        shade(
            window,
            Rect::new(panel.x + cell_width, bottom, panel.width, row_height),
            normal,
        );
        return;
    }

    let left_width = panel.x - outer.x;
    let top_height = panel.y - outer.y;
    let right_width = outer.x + outer.width - right;
    let bottom_height = outer.y + outer.height - bottom;
    let cells = [
        Rect::new(outer.x, outer.y, left_width, top_height),
        Rect::new(panel.x, outer.y, panel.width, top_height),
        Rect::new(right, outer.y, right_width, top_height),
        Rect::new(right, panel.y, right_width, panel.height),
        Rect::new(right, bottom, right_width, bottom_height),
        Rect::new(panel.x, bottom, panel.width, bottom_height),
        Rect::new(outer.x, bottom, left_width, bottom_height),
        Rect::new(outer.x, panel.y, left_width, panel.height),
    ];
    for (i, rect) in cells.into_iter().enumerate() {
        if rect.width <= 0.0 || rect.height <= 0.0 {
            continue;
        }
        shade(window, rect, normal);
        if let PopupBorderStyle::Custom(entries) = &border.style {
            let glyph = entries[i].as_str();
            if glyph.trim().is_empty() {
                continue;
            }
            let mask = ContentMask {
                bounds: rect_to_bounds(rect),
            };
            window.with_content_mask(Some(mask), |window| {
                let mut y = rect.y;
                while y < rect.y + rect.height - 0.5 {
                    let mut x = rect.x;
                    while x < rect.x + rect.width - 0.5 {
                        let _ = paint_text_line(
                            window,
                            cx,
                            glyph,
                            x,
                            y,
                            row_height,
                            make_font(family, false, false),
                            font_size,
                            color,
                        );
                        x += cell_width;
                    }
                    y += row_height;
                }
            });
        }
    }
    // Continuous strokes avoid gaps when font advances differ from editor cells.
    let strokes: &[f32] = match border.style {
        PopupBorderStyle::Double => &[-1.5, 1.5],
        PopupBorderStyle::Bold => &[-0.5, 0.5],
        PopupBorderStyle::Rounded | PopupBorderStyle::Single => &[0.0],
        _ => return,
    };
    for &offset in strokes {
        let x = cell_width * 0.5 + offset;
        let y = row_height * 0.5 + offset;
        let rect = Rect::new(
            outer.x + x,
            outer.y + y,
            outer.width - x * 2.0,
            outer.height - y * 2.0,
        );
        let mut line = outline(rect_to_bounds(rect), color, BorderStyle::default());
        if border.style == PopupBorderStyle::Rounded {
            line.corner_radii = px(cell_width * 0.75).into();
        }
        window.paint_quad(line);
    }
}
