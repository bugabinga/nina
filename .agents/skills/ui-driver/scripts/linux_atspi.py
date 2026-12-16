"""AT-SPI2 over its accessibility bus, without system Python or global settings changes."""

import os
from functools import partial

from element import Element
from jeepney import DBusAddress, HeaderFields, MessageType, new_method_call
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
ELEMENT_REQUESTS = (
    (ATSPI + "Accessible", "GetRole", None, ()),
    (ATSPI + "Accessible", "GetInterfaces", None, ()),
    (ATSPI + "Accessible", "GetState", None, ()),
)
DISPATCH_REQUESTS = (
    *ELEMENT_REQUESTS,
    (DBUS + ".Properties", "Get", "ss", (ATSPI + "Accessible", "Name")),
)
# Get Name and Description together without adding a round trip per node.
TREE_REQUESTS = (
    *ELEMENT_REQUESTS,
    (DBUS + ".Properties", "GetAll", "s", (ATSPI + "Accessible",)),
    (ATSPI + "Accessible", "GetChildren", None, ()),
)
ACTION_REQUEST = (ATSPI + "Action", "GetActions", None, ())
BUS_REF = (DBUS, "/org/freedesktop/DBus")
PID_METHOD = "GetConnectionUnixProcessID"
# Nodes or owners per exchange. A larger batch can fill the sender's
# buffer with requests while the replies it cannot read yet fill the receiver's.
READ_CHUNK = 50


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
        self.bus = open_dbus_connection(address)
        self.call = partial(call, self.bus)

    def roots(self):
        self.owners = set()
        roots = self.call(ROOT, ATSPI + "Accessible", "GetChildren")
        # Check each distinct connection once per snapshot, never across snapshots.
        owners = {owner: {} for owner, _ in roots}
        if any(not owner.startswith(":") for owner in owners):
            raise RuntimeError("registry did not return a unique bus owner")
        rows = list(owners.items())
        for start in range(0, len(rows), READ_CHUNK):
            self._exchange(
                (BUS_REF, result, (DBUS, PID_METHOD, "s", (owner,)))
                for owner, result in rows[start : start + READ_CHUNK]
            )
        self.owners = {
            owner for owner, result in rows if result[PID_METHOD] == self.pid
        }
        return [ref for ref in roots if ref[0] in self.owners]

    def read(self, objs):
        """Read each chunk in two batches: metadata, then advertised actions only."""
        out = []
        for start in range(0, len(objs), READ_CHUNK):
            rows = [(obj, {}) for obj in objs[start : start + READ_CHUNK]]
            self._query(rows, TREE_REQUESTS)
            for obj, result in rows:
                children = [
                    (owner or obj[0], path)
                    for owner, path in result["GetChildren"]
                    if not owner or owner in self.owners
                ]
                out.append((self._element(obj, result), children))
        return out

    def _refresh(self, obj):
        """Revalidate the dispatch target without traversing its children."""
        result = {}
        self._query([(obj, result)], DISPATCH_REQUESTS)
        return self._element(obj, result)

    def _query(self, rows, requests):
        self._exchange((obj, result, req) for obj, result in rows for req in requests)
        self._exchange(
            (obj, result, ACTION_REQUEST)
            for obj, result in rows
            if ATSPI + "Action" in result["GetInterfaces"]
        )

    def _exchange(self, batch):
        """Route replies by serial into each destination's result dict, keyed by method."""
        pending = {}
        for (owner, path), result, request in batch:
            interface, method, signature, args = request
            serial = next(self.bus.outgoing_serial)
            address = DBusAddress(path, owner, interface)
            self.bus.send_message(
                new_method_call(address, method, signature, args), serial=serial
            )
            pending[serial] = (result, interface, method)
        # Drain the entire batch before reporting failure so retries start clean.
        error = None
        while pending:
            reply = self.bus.receive(timeout=3)
            serial = reply.header.fields.get(HeaderFields.reply_serial, -1)
            if serial not in pending:
                continue  # a signal, or a reply to something else on this connection
            result, interface, method = pending.pop(serial)
            if reply.header.message_type == MessageType.error:
                error = error or f"AT-SPI request failed: {interface}.{method}"
            else:
                result[method] = reply.body[0] if len(reply.body) == 1 else reply.body
        if error:
            raise RuntimeError(error)

    def _element(self, obj, result):
        role_id = result["GetRole"]
        role = ROLES.get(role_id, f"atspi:{role_id}")
        interfaces = result["GetInterfaces"]
        bits = result["GetState"][0]
        states = [name for bit, name in STATES.items() if bits & (1 << bit)]
        if "defunct" in states:
            raise RuntimeError("defunct accessible; inspect again")
        props = result.get("GetAll")
        if props is None:  # dispatch refresh reads Name alone
            name, description = result["Get"][1], None
        else:
            name = props["Name"][1]
            description = props.get("Description", ("s", None))[1]
        actions = {}
        advertised = result.get("GetActions", ())
        for i, (action, _, _) in enumerate(advertised):
            key = (
                "activate"
                if action.casefold() in ("click", "press", "activate")
                else action
            )
            if not key or key in actions:
                raise RuntimeError("ambiguous native actions")
            actions[key] = partial(self.call, obj, ATSPI + "Action", "DoAction", "i", i)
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
            partial(self._refresh, obj),
            description=description,
            selection_container=ATSPI + "Selection" in interfaces,
        )

    def styles(self, obj, offset):
        attributes, start, end = self.call(
            obj, ATSPI + "Text", "GetAttributeRun", "ib", offset, True
        )
        if not start <= offset < end:
            raise RuntimeError("offset outside returned attribute run")
        return {"start": start, "end": end, "attributes": attributes}
