//! Translate Nina's frame-local hierarchy to GPUI containers and AccessKit leaves.
use gpui::{
    App, InteractiveElement, IntoElement, ParentElement, StatefulInteractiveElement, Styled,
    accesskit, div, px,
};
use nina_core::accessibility::{Id, Node, Role, TextCell};
use nina_core::presentation::scene::{PresentationScene, Rect};
use nina_core::presentation::sidebar::SidebarTarget;

pub(crate) fn announcements(speech: String) -> impl IntoElement {
    div()
        .absolute()
        .id("announcements")
        .role(accesskit::Role::Status)
        .aria_label(speech)
        .a11y_synthetic_children(|builder| {
            builder.parent_node().set_live(accesskit::Live::Polite);
            builder.parent_node().set_live_atomic();
        })
}

fn role(role: Role) -> accesskit::Role {
    match role {
        Role::Application => accesskit::Role::Application,
        Role::TabList => accesskit::Role::TabList,
        Role::Tab => accesskit::Role::Tab,
        Role::ListBox => accesskit::Role::ListBox,
        Role::Option => accesskit::Role::ListBoxOption,
        Role::MultilineText => accesskit::Role::MultilineTextInput,
        Role::Cursor => accesskit::Role::Label,
        Role::Dialog => accesskit::Role::Dialog,
        Role::Alert => accesskit::Role::Alert,
        Role::Log => accesskit::Role::Log,
        Role::Button => accesskit::Role::Button,
    }
}

fn color(rgb: u32) -> accesskit::Color {
    let [_, red, green, blue] = rgb.to_be_bytes();
    accesskit::Color {
        red,
        green,
        blue,
        alpha: 255,
    }
}

// AccessKit stores styling per node. Never misrepresent a mixed grid as uniformly styled.
fn apply_uniform_style(parent: &mut accesskit::Node, styles: &[nina_core::accessibility::Style]) {
    let Some(first) = styles.first() else { return };
    let attrs = &first.attributes;
    if styles.iter().any(|s| s.attributes != *attrs) {
        return;
    }
    if let Some(fg) = attrs.foreground {
        parent.set_foreground_color(color(fg));
    }
    if let Some(bg) = attrs.background {
        parent.set_background_color(color(bg));
    }
    if attrs.italic {
        parent.set_italic();
    }
    if attrs.bold {
        parent.set_font_weight(700.0);
    }
    // Colors stay RGB: AT-SPI defines fg-color and bg-color as "r,g,b", and UIA and macOS
    // take color values. Screen readers name them; Nina has no named-color channel.
    let decoration = |style| accesskit::TextDecoration {
        style,
        color: color(attrs.special.or(attrs.foreground).unwrap_or_default()),
    };
    // UIA reports a curly underline; AccessKit reduces it to "single" on AT-SPI and to a
    // plain underline on macOS.
    if attrs.undercurl {
        parent.set_underline(decoration(accesskit::TextDecorationStyle::Wavy));
    } else if attrs.underline {
        parent.set_underline(decoration(accesskit::TextDecorationStyle::Solid));
    }
    if attrs.strikethrough {
        parent.set_strikethrough(decoration(accesskit::TextDecorationStyle::Solid));
    }
}

// AccessKit exposes native text ranges only when the text input has TextRun
// children. These are formatting data, filtered out of the platform widget tree.
fn text_runs(
    builder: &mut gpui::A11ySubtreeBuilder<'_>,
    node: &Node,
    cells: &[TextCell],
    scale: f32,
) {
    let mut cells = cells.iter().peekable();
    let mut previous = None;
    let mut spans = node.styles.iter().peekable();
    let mut start = 0;
    while start < node.value.len() {
        while spans.next_if(|s| s.bytes.end <= start).is_some() {}
        let style = spans.peek().copied().filter(|s| s.bytes.contains(&start));
        let mut end = style.map_or(start, |s| s.bytes.end);
        if node.value.as_bytes().get(end) == Some(&b'\n') {
            end += 1;
        }
        if end <= start {
            break;
        }
        let text = &node.value[start..end];
        let id = builder.synthetic_node_id(("text", start));
        let mut run = accesskit::Node::new(accesskit::Role::TextRun);
        let mut lengths = Vec::with_capacity(text.len());
        // AccessKit offsets are Unicode scalars, but Nvim owns the grid advance.
        // Combining scalars share a box and wide cells include their continuation.
        let mut origin = None;
        let mut current: Option<Rect> = None;
        let mut positions = Vec::with_capacity(text.len());
        let mut widths = Vec::with_capacity(text.len());
        for (byte, ch) in text.char_indices() {
            let offset = start + byte;
            while cells.next_if(|cell| cell.bytes.end <= offset).is_some() {}
            if ch != '\n' {
                let next = cells
                    .peek()
                    .filter(|cell| cell.bytes.contains(&offset))
                    .map(|cell| cell.bounds);
                // A wrapping exchange can put the tail of a line left of its
                // head. AccessKit positions must increase within a run. Keep
                // clipped spans separate so they cannot erase visible bounds.
                if byte > 0
                    && (current.is_some() != next.is_some()
                        || current.zip(next).is_some_and(|(a, b)| b.x < a.x))
                {
                    end = offset;
                    break;
                }
                current = next;
            }
            lengths.push(u8::try_from(ch.len_utf8()).unwrap_or_default());
            if let Some(rect) = current {
                let left = *origin.get_or_insert(rect);
                let newline = ch == '\n';
                positions.push((rect.x - left.x + if newline { rect.width } else { 0.0 }) * scale);
                widths.push(if newline { 0.0 } else { rect.width * scale });
            }
        }
        let text = &node.value[start..end];
        run.set_value(text);
        run.set_character_lengths(lengths);
        if let (Some(first), Some(last)) = (origin, current)
            && positions.len() == run.character_lengths().len()
        {
            run.set_text_direction(accesskit::TextDirection::LeftToRight);
            run.set_bounds(accesskit::Rect {
                x0: f64::from(first.x * scale),
                y0: f64::from(first.y * scale),
                x1: f64::from((last.x + last.width) * scale),
                y1: f64::from((first.y + first.height) * scale),
            });
            run.set_character_positions(positions);
            run.set_character_widths(widths);
        }
        if let Some(style) = style {
            apply_uniform_style(&mut run, std::slice::from_ref(style));
        }
        if let Some(prev) = previous {
            run.set_previous_on_line(prev);
        }
        previous = if end < node.value.len() && !text.ends_with('\n') {
            run.set_next_on_line(builder.synthetic_node_id(("text", end)));
            Some(id)
        } else {
            None
        };
        builder.push_child(id, run);
        start = end;
    }
}

pub(crate) fn completion<F: Fn(usize, bool, &mut App) + Clone + 'static>(
    node: Node,
    mut accept: Option<Node>,
    layout: &nina_core::presentation::scene::PopupmenuSurface,
    generation: u64,
    invoke: Option<&F>,
) -> impl IntoElement + use<F> {
    let active_row = node
        .children
        .iter()
        .position(|child| Some(child.id) == node.active);
    // Match pointer targets, excluding decorative borders, padding and the scrollbar.
    let panel = layout.panel();
    let width = layout
        .scrollbar()
        .map_or(panel.width, |bar| bar.x - panel.x);
    let height = layout.row_height_px;
    let mut list = div()
        .absolute()
        .left(px(0.0))
        .top(px(0.0))
        .size_full()
        .id(gpui::SharedString::from(format!("completion-{generation}")))
        .role(role(node.role))
        .aria_label(node.name)
        .a11y_synthetic_children(move |builder| {
            // GPUI calls this after prepainting the real children. Set the relation
            // on the list, without claiming native focus from the editor cursor.
            let list = builder.parent_node();
            if let Some(count) = node.count.and_then(|n| usize::try_from(n).ok()) {
                list.set_size_of_set(count);
            }
            if let Some(id) = active_row.and_then(|row| list.children().get(row).copied()) {
                list.set_active_descendant(id);
            }
        });
    let mut command = None;
    let mut y = 0.0;
    for child in node.children {
        let Id::Item(index) = child.id else { continue };
        let selected = node.active == Some(child.id);
        let mut option = div()
            .absolute()
            .left(px(0.0))
            .top(px(y))
            .w(px(width))
            .h(px(height))
            .id(index)
            .role(role(child.role))
            .aria_label(child.name.clone())
            .aria_selected(selected);
        if let Some(invoke) = invoke.cloned() {
            // AT-SPI Selection.SelectChild and the option's Action both map to Click.
            // A separate control is required to accept without making selection commit.
            let select = invoke.clone();
            option = option.on_a11y_action(accesskit::Action::Click, move |_, _, cx| {
                select(index, false, cx);
            });
            if let Some(accept) = accept.take_if(|a| a.id == Id::Accept(index)) {
                command = Some(
                    div()
                        .absolute()
                        .left(px(0.0))
                        .top(px(y))
                        .w(px(width))
                        .h(px(height))
                        .id(gpui::SharedString::from(format!(
                            "accept-{generation}-{index}"
                        )))
                        .role(role(accept.role))
                        .aria_label(accept.name)
                        .on_a11y_action(accesskit::Action::Click, move |_, _, cx| {
                            invoke(index, true, cx);
                        }),
                );
            }
        }
        list = list.child(option);
        y += height;
    }
    // Keep the command outside the list's Selection child indices.
    div()
        .absolute()
        .left(px(panel.x))
        .top(px(layout.first_row_y()))
        .w(px(width))
        .h(px(y))
        .child(list)
        .children(command)
}

pub(crate) fn surface<F: Fn(SidebarTarget, accesskit::Action, &mut App) + Clone + 'static>(
    mut node: Node,
    active: Option<Id>,
    scene: Option<&PresentationScene>,
    cells: Vec<TextCell>,
    scale: f32,
    activate: Option<&F>,
) -> impl IntoElement + Styled + use<F> {
    let text_label = (matches!(node.role, Role::Dialog | Role::Alert | Role::Log)
        && !node.value.is_empty())
    .then(|| format!("{} contents", node.name));
    let mut surface = div()
        .absolute()
        .id(gpui::SharedString::from(format!("{:?}", node.id)))
        .role(role(node.role))
        .aria_label(std::mem::take(&mut node.name));
    // Sidebar controls need real elements to register GPUI actions.
    if let Some(layout) = scene
        .map(|scene| &scene.sidebar)
        .filter(|_| matches!(node.id, Id::Tabs | Id::Buffers))
    {
        // The semantic tree and painted layout are produced together in visual order.
        // Clip the native component bounds to the same viewport as pointer hit testing.
        let row = |index: usize| {
            let (y, height) = if node.id == Id::Tabs {
                let card = &layout.tabs[index];
                (card.y, card.height)
            } else {
                let item = &layout.buffers[index];
                (item.y, item.height)
            };
            let top = y - layout.scroll_offset_px;
            let clip = |v: f32| v.clamp(0.0, layout.viewport_height_px);
            (clip(top), clip(top + height))
        };
        let mut origin = 0.0;
        if let Some(last) = node.children.len().checked_sub(1) {
            origin = row(0).0;
            surface = surface
                .left(px(0.0))
                .top(px(origin))
                .w(px(layout.width_px))
                .h(px(row(last).1 - origin));
        }
        for (index, child) in node.children.drain(..).enumerate() {
            let target = match child.id {
                Id::Tab(tab) => SidebarTarget::Tab(tab),
                Id::Buffer(buffer) => SidebarTarget::Buffer(buffer),
                _ => continue,
            };
            let (top, bottom) = row(index);
            let mut item = div()
                .absolute()
                .left(px(0.0))
                .top(px(top - origin))
                .w(px(layout.width_px))
                .h(px(bottom - top))
                .id(gpui::SharedString::from(format!("{:?}", child.id)))
                .role(role(child.role))
                .aria_label(child.name)
                .aria_selected(child.selected.unwrap_or(false));
            if let Some(invoke) = activate.cloned() {
                for action in [accesskit::Action::Click, accesskit::Action::Focus] {
                    let handler = invoke.clone();
                    item = item.on_a11y_action(action, move |_, _, cx| handler(target, action, cx));
                }
            }
            if let Some(description) = child.description {
                item = item.aria_description(description);
            } else if let Some(modified) = child.modified {
                item = item.aria_description(if modified { "Modified" } else { "Unmodified" });
            }
            if node.active == Some(child.id) {
                item = item.aria_active_descendant();
            }
            surface = surface.child(item);
        }
    } else if active == Some(node.id) {
        surface = surface.aria_active_descendant();
    }
    // Keep the semantic container, but give its grid a native text provider.
    // A value on a dialog, alert or log alone does not expose text ranges.
    let container = if let Some(label) = text_label {
        node.role = Role::MultilineText;
        let mut text = div()
            .absolute()
            .id("contents")
            .role(role(node.role))
            .aria_label(label);
        if let (Some(scene), Id::Window(win)) = (scene, node.id)
            && let Some(panel) = scene.floats.iter().find(|f| f.win == win)
        {
            let cells = panel.content_rect(
                scene.command_area.cmdheight,
                panel.cell_metrics(scene.metrics),
            );
            text = text
                .left(px(cells.x - panel.rect.x))
                .top(px(cells.y - panel.rect.y))
                .w(px(cells.width))
                .h(px(cells.height));
        }
        Some(std::mem::replace(&mut surface, text))
    } else {
        None
    };
    let surface = surface.a11y_synthetic_children(move |builder| {
        if node.role == Role::MultilineText {
            text_runs(builder, &node, &cells, scale);
        }
        let parent = builder.parent_node();
        if matches!(
            node.role,
            Role::MultilineText | Role::Dialog | Role::Log | Role::Alert
        ) {
            parent.set_read_only();
            apply_uniform_style(parent, &node.styles);
            if node.omitted_cells > 0 {
                parent.set_description(format!("{} cells omitted", node.omitted_cells));
            }
            if !node.value.is_empty() {
                parent.set_value(node.value);
            }
        }
        if let Some(count) = node.count.and_then(|n| usize::try_from(n).ok()) {
            parent.set_row_count(count);
        }
        for child in node.children {
            let id = builder.synthetic_node_id(child.id);
            let mut leaf = accesskit::Node::new(role(child.role));
            if child.role == Role::Cursor {
                leaf.set_value(child.name);
            } else {
                leaf.set_label(child.name);
            }
            if let Some(selected) = child.selected {
                leaf.set_selected(selected);
            }
            if node.active == Some(child.id) {
                builder.parent_node().set_active_descendant(id);
            }
            builder.push_child(id, leaf);
        }
    });
    match container {
        Some(parent) => parent.child(surface),
        None => surface,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undercurl_stays_wavy_and_plain_underline_stays_solid() {
        let decoration = |underline, undercurl| {
            let mut node = accesskit::Node::new(accesskit::Role::TextRun);
            let style = nina_core::accessibility::Style {
                bytes: 0..1,
                highlight: 1,
                attributes: nina_core::protocol::HlAttr {
                    underline,
                    undercurl,
                    foreground: Some(0x0012_3456),
                    ..Default::default()
                },
            };
            apply_uniform_style(&mut node, &[style]);
            node.underline().map(|d| d.style)
        };
        assert_eq!(decoration(false, false), None);
        assert_eq!(
            decoration(true, false),
            Some(accesskit::TextDecorationStyle::Solid)
        );
        assert_eq!(
            decoration(false, true),
            Some(accesskit::TextDecorationStyle::Wavy)
        );
    }
}
