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
# Every request one node needs, sent without waiting for the previous reply. A round trip
# costs several times what the request itself does, so a walk pays for its depth, not for
# its node count.
NODE_REQUESTS = (
    (ATSPI + "Accessible", "GetRole", None, ()),
    (ATSPI + "Accessible", "GetInterfaces", None, ()),
    (ATSPI + "Accessible", "GetState", None, ()),
    (DBUS + ".Properties", "Get", "ss", (ATSPI + "Accessible", "Name")),
    (ATSPI + "Action", "GetActions", None, ()),
    (ATSPI + "Accessible", "GetChildren", None, ()),
)
# Nodes per exchange. Both socket buffers are finite: a larger batch can fill the sender's
# buffer with requests while the replies it cannot read yet fill the receiver's.
READ_CHUNK = 50


def _answer(result, method):
    """One node's reply to `method`; a failed request is raised where it is needed."""
    answer = result[method]
    if isinstance(answer, RuntimeError):
        raise answer
    return answer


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

    def read(self, objs):
        """Describes each of `objs` and lists its children, in order.

        All requests of a chunk go out before any reply is read, so a chunk costs one round
        trip instead of one per request.
        """
        out = []
        for start in range(0, len(objs), READ_CHUNK):
            out.extend(self._read_chunk(objs[start : start + READ_CHUNK]))
        return out

    def _read_chunk(self, objs):
        pending = {}
        for index, obj in enumerate(objs):
            for interface, method, signature, args in NODE_REQUESTS:
                serial = next(self.bus.outgoing_serial)
                self.bus.send_message(
                    new_method_call(
                        DBusAddress(obj[1], obj[0], interface), method, signature, args
                    ),
                    serial=serial,
                )
                pending[serial] = (index, interface, method)
        results = [{} for _ in objs]
        while pending:
            reply = self.bus.receive(timeout=3)
            serial = reply.header.fields.get(HeaderFields.reply_serial, -1)
            if serial not in pending:
                continue  # a signal, or a reply to something else on this connection
            index, interface, method = pending.pop(serial)
            if reply.header.message_type == MessageType.error:
                results[index][method] = RuntimeError(
                    f"AT-SPI request failed: {interface}.{method}"
                )
            else:
                results[index][method] = (
                    reply.body[0] if len(reply.body) == 1 else reply.body
                )
        return [
            (self._element(obj, result), self._children(obj, result))
            for obj, result in zip(objs, results)
        ]

    def _children(self, obj, result):
        return [
            (owner or obj[0], path)
            for owner, path in _answer(result, "GetChildren")
            if not owner or owner in self.owners
        ]

    def _element(self, obj, result):
        role_id = _answer(result, "GetRole")
        role = ROLES.get(role_id, f"atspi:{role_id}")
        interfaces = _answer(result, "GetInterfaces")
        bits = _answer(result, "GetState")[0]
        states = [name for bit, name in STATES.items() if bits & (1 << bit)]
        if "defunct" in states:
            raise RuntimeError("defunct accessible; inspect again")
        name = _answer(result, "Get")[1]
        actions = {}
        advertised = result["GetActions"]
        if isinstance(advertised, RuntimeError):
            # Only a node that has the interface owes an answer.
            if ATSPI + "Action" in interfaces:
                raise advertised
            advertised = []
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
            lambda: self.read([obj])[0][0],
        )

    def styles(self, obj, offset):
        attributes, start, end = self.call(
            obj, ATSPI + "Text", "GetAttributeRun", "ib", offset, True
        )
        if not start <= offset < end:
            raise RuntimeError("offset outside returned attribute run")
        return {"start": start, "end": end, "attributes": attributes}
