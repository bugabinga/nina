"""AT-SPI2 over its accessibility bus, without system Python or global settings changes."""

import os
from functools import partial

from element import Element
from jeepney import DBusAddress, MessageType, new_method_call
from jeepney.io.blocking import open_dbus_connection

ATSPI = "org.a11y.atspi."
ROOT = (ATSPI + "Registry", "/org/a11y/atspi/accessible/root")
DBUS = "org.freedesktop.DBus"
# Stable AtspiRole and AtspiStateType numbers from atspi-constants.h.
ROLES = {
    2: "alert",
    7: "checkbox",
    11: "combo",
    16: "dialog",
    23: "window",
    29: "label",
    31: "list",
    32: "item",
    33: "menu",
    34: "menubar",
    35: "menuitem",
    37: "tab",
    38: "tablist",
    39: "panel",
    40: "password",
    43: "button",
    44: "radio",
    51: "slider",
    54: "status",
    55: "table",
    61: "text",
    65: "tree",
    69: "window",
    75: "application",
    78: "embedded",
    79: "entry",
    88: "link",
    91: "treeitem",
    98: "listbox",
}
STATES = {
    1: "active",
    3: "busy",
    4: "checked",
    6: "defunct",
    7: "editable",
    8: "enabled",
    10: "expanded",
    11: "focusable",
    12: "focused",
    17: "multiline",
    20: "pressed",
    22: "selectable",
    23: "selected",
    25: "showing",
    30: "visible",
}


def call(bus, ref, interface, method, signature=None, *args):
    owner, path = ref
    address = DBusAddress(path, owner, interface)
    reply = bus.send_and_get_reply(
        new_method_call(address, method, signature, args), timeout=3
    )
    if reply.header.message_type == MessageType.error:
        raise RuntimeError(f"AT-SPI request failed: {interface}.{method}")
    return reply.body[0] if len(reply.body) == 1 else reply.body


class Driver:
    def __init__(self, pid):
        self.pid = pid
        address = os.getenv("AT_SPI_BUS_ADDRESS")
        if not address:
            with open_dbus_connection() as session:
                address = call(
                    session,
                    ("org.a11y.Bus", "/org/a11y/bus"),
                    "org.a11y.Bus",
                    "GetAddress",
                )
        self.call = partial(call, open_dbus_connection(address))

    def roots(self):
        self.owners = set()
        roots = self.call(ROOT, ATSPI + "Accessible", "GetChildren")
        for owner, _ in roots:
            if not owner.startswith(":"):
                raise RuntimeError("registry did not return a unique bus owner")
            pid = self.call(
                (DBUS, "/org/freedesktop/DBus"),
                DBUS,
                "GetConnectionUnixProcessID",
                "s",
                owner,
            )
            if pid == self.pid:
                self.owners.add(owner)
        return [ref for ref in roots if ref[0] in self.owners]

    def children(self, obj):
        children = self.call(obj, ATSPI + "Accessible", "GetChildren")
        return [
            (owner or obj[0], path)
            for owner, path in children
            if not owner or owner in self.owners
        ]

    def styles(self, obj, offset):
        attributes, start, end = self.call(
            obj, ATSPI + "Text", "GetAttributeRun", "ib", offset, True
        )
        if not start <= offset < end:
            raise RuntimeError("offset outside returned attribute run")
        return {"start": start, "end": end, "attributes": attributes}

    def describe(self, obj):
        get = partial(self.call, obj, ATSPI + "Accessible")
        role_id = get("GetRole")
        role = ROLES.get(role_id, f"atspi:{role_id}")
        interfaces = get("GetInterfaces")
        bits = get("GetState")[0]
        states = [name for bit, name in STATES.items() if bits & (1 << bit)]
        if "defunct" in states:
            raise RuntimeError("defunct accessible; inspect again")
        name = self.call(
            obj, DBUS + ".Properties", "Get", "ss", ATSPI + "Accessible", "Name"
        )[1]
        actions = {}
        if ATSPI + "Action" in interfaces:
            for i, (action, _, _) in enumerate(
                self.call(obj, ATSPI + "Action", "GetActions")
            ):
                key = (
                    "activate"
                    if action.casefold() in ("click", "press", "activate")
                    else action
                )
                if not key or key in actions:
                    raise RuntimeError("ambiguous native actions")
                actions[key] = partial(
                    self.call, obj, ATSPI + "Action", "DoAction", "i", i
                )
        if "focusable" in states and ATSPI + "Component" in interfaces:
            actions.setdefault(
                "focus", partial(self.call, obj, ATSPI + "Component", "GrabFocus")
            )
        read = None
        if role != "password" and ATSPI + "Text" in interfaces:
            read = partial(self.call, obj, ATSPI + "Text", "GetText", "ii", 0, -1)
        return Element(
            role,
            name,
            states,
            actions,
            read,
            partial(self.styles, obj) if read else None,
            partial(self.describe, obj),
        )
