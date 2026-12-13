"""Best-effort Windows UI Automation adapter. Never synthesize mouse input."""

import uiautomation as uia
from element import Element

ROLES = {
    "TabItem": "tab",
    "Tab": "tablist",
    "List": "listbox",
    "ListItem": "item",
    "Edit": "entry",
    "Text": "label",
    "Document": "text",
    "Pane": "panel",
}


class Driver:
    def __init__(self, pid):
        self.pid = pid

    def roots(self):
        return self.children(uia.GetRootControl())

    def children(self, obj):
        return [child for child in obj.GetChildren() if child.ProcessId == self.pid]

    def read(self, objs):
        """Describes each of `objs` and lists its children, in order."""
        return [(self.describe(obj), self.children(obj)) for obj in objs]

    def describe(self, obj):
        kind = obj.ControlTypeName.removesuffix("Control")
        role = ROLES.get(kind, kind.lower())
        states = []
        actions = {}
        enabled = obj.IsEnabled
        if enabled:
            states.append("enabled")
        if obj.HasKeyboardFocus:
            states.append("focused")
        if obj.IsKeyboardFocusable:
            states.append("focusable")
            if enabled:
                actions["focus"] = obj.SetFocus
        selection = obj.GetPattern(uia.PatternId.SelectionItemPattern)
        invoke = obj.GetPattern(uia.PatternId.InvokePattern)
        if selection:
            states.append("selectable")
            if selection.IsSelected:
                states.append("selected")
            if enabled:
                actions["activate"] = selection.Select
        elif enabled and invoke:
            actions["activate"] = invoke.Invoke
        value = None if obj.IsPassword else obj.GetPattern(uia.PatternId.ValuePattern)
        return Element(
            role,
            obj.Name,
            states,
            actions,
            (lambda: value.Value) if value else None,
            refresh=lambda: self.describe(obj),
        )
