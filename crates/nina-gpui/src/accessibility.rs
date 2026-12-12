//! Translate Nina's frame-local hierarchy to GPUI containers and AccessKit leaves.
use gpui::{InteractiveElement, IntoElement, StatefulInteractiveElement, Styled, accesskit, div};
use nina_core::accessibility::{Id, Node, Role};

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
    }
}

pub(crate) fn surface(node: Node, active: Option<Id>) -> impl IntoElement {
    let mut surface = div()
        .absolute()
        .id(gpui::SharedString::from(format!("{:?}", node.id)))
        .role(role(node.role))
        .aria_label(node.name);
    if active == Some(node.id) {
        surface = surface.aria_active_descendant();
    }
    surface.a11y_synthetic_children(move |builder| {
        let parent = builder.parent_node();
        if matches!(
            node.role,
            Role::MultilineText | Role::Dialog | Role::Log | Role::Alert
        ) {
            parent.set_read_only();
            if !node.value.is_empty() {
                parent.set_value(node.value);
            }
        }
        if let Some(count) = node.count.and_then(|n| usize::try_from(n).ok()) {
            if node.id == Id::Completion {
                parent.set_size_of_set(count);
            } else {
                parent.set_row_count(count);
            }
        }
        for child in node.children {
            let id = builder.synthetic_node_id(child.id);
            let mut leaf = accesskit::Node::new(role(child.role));
            leaf.set_label(child.name);
            if let Some(selected) = child.selected {
                leaf.set_selected(selected);
            }
            if let Some(modified) = child.modified {
                leaf.set_description(if modified { "Modified" } else { "Unmodified" });
            }
            if node.active == Some(child.id) {
                builder.parent_node().set_active_descendant(id);
            }
            builder.push_child(id, leaf);
        }
    })
}
