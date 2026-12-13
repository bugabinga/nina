"""Best-effort macOS Accessibility adapter. Requires prior user authorization."""

import ApplicationServices as ax
from element import Element

ROLES = {
    "AXTabGroup": "tablist",
    "AXList": "listbox",
    "AXRow": "item",
    "AXTextField": "entry",
    "AXTextArea": "entry",
    "AXStaticText": "label",
}


def attribute(obj, name):
    error, value = ax.AXUIElementCopyAttributeValue(obj, name, None)
    if error in (ax.kAXErrorAttributeUnsupported, ax.kAXErrorNoValue):
        return None
    if error:
        raise RuntimeError(f"AX attribute unavailable: {name} ({error})")
    return value


class Driver:
    def __init__(self, pid):
        if not ax.AXIsProcessTrusted():
            raise RuntimeError("Accessibility permission required")
        self.pid = pid

    def roots(self):
        return [ax.AXUIElementCreateApplication(self.pid)]

    def children(self, obj):
        result = []
        for child in attribute(obj, "AXChildren") or []:
            error, pid = ax.AXUIElementGetPid(child, None)
            if error:
                raise RuntimeError("AX child PID unavailable")
            if pid == self.pid:
                result.append(child)
        return result

    def read(self, objs):
        """Describes each of `objs` and lists its children, in order."""
        return [(self.describe(obj), self.children(obj)) for obj in objs]

    def describe(self, obj):
        kind = attribute(obj, "AXRole") or "AXUnknown"
        subrole = attribute(obj, "AXSubrole")
        role = "tab" if subrole == "AXTabButton" else ROLES.get(kind, kind[2:].lower())
        name = attribute(obj, "AXTitle") or attribute(obj, "AXDescription") or ""
        states = [
            state
            for state in ("enabled", "selected", "focused")
            if attribute(obj, "AX" + state.title())
        ]
        error, names = ax.AXUIElementCopyActionNames(obj, None)
        if error and error != ax.kAXErrorActionUnsupported:
            raise RuntimeError(f"AX action query failed ({error})")
        actions = {}
        for action in names or []:
            key = "activate" if action == "AXPress" else action
            actions[key] = lambda a=action: ax.AXUIElementPerformAction(obj, a) == 0
        error, writable = ax.AXUIElementIsAttributeSettable(obj, "AXFocused", None)
        if not error and writable:
            actions["focus"] = lambda: (
                ax.AXUIElementSetAttributeValue(obj, "AXFocused", True) == 0
            )
        read = None
        if subrole != "AXSecureTextField" and role in ("entry", "label"):
            read = lambda: attribute(obj, "AXValue")
        return Element(
            role, str(name), states, actions, read, refresh=lambda: self.describe(obj)
        )
