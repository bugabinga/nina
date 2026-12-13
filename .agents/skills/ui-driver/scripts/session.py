"""One process, one native accessibility snapshot per observation, at most one action.

Shared by the one-shot CLI (`drive.py`) and multi-step scenarios (`scenario.py`).
Importing this module never touches the accessibility bus.
"""

import sys
import time

sys.dont_write_bytecode = True

CANDIDATE_LIMIT = 12


def adapter(pid):
    if sys.platform == "linux":
        from linux_atspi import Driver
    elif sys.platform == "darwin":
        from mac_ax import Driver
    elif sys.platform == "win32":
        from windows_uia import Driver
    else:
        raise RuntimeError("unsupported operating system")
    return Driver(pid)


class Stale(RuntimeError):
    """The tree changed while being read; the observation is incomplete, not wrong."""


def snapshot(driver):
    """Every node of the tree in pre-order, each with its native handle.

    Reading one level at a time lets adapters batch native requests across siblings.
    A failed request invalidates the entire snapshot.
    """
    frontier = driver.roots()
    root_count = len(frontier)
    levels = []
    count = 0
    while frontier:
        count += len(frontier)
        if count > 2000 or len(levels) > 64:
            raise RuntimeError("incomplete tree: traversal limit exceeded")
        try:
            rows = driver.read(frontier)
        except RuntimeError as exc:
            if "defunct" in str(exc) or "AT-SPI request failed" in str(exc):
                raise Stale(str(exc)) from exc
            raise
        if len(rows) != len(frontier):
            raise ValueError(
                "incomplete tree: adapter returned the wrong number of nodes"
            )
        levels.append(iter(rows))
        frontier = [child for _, children in rows for child in children]

    nodes = []
    _preorder(levels, nodes, root_count)
    return nodes


def _preorder(levels, nodes, siblings, depth=0, prefix=""):
    # Breadth-first and pre-order visit each depth in the same left-to-right order.
    for i in range(siblings):
        node, children = next(levels[depth])
        path = prefix + str(i)
        nodes.append((path, node))
        if children:
            _preorder(levels, nodes, len(children), depth + 1, path + ".")


def settled(driver, timeout=2.0):
    """A complete snapshot, retrying while the tree keeps changing under us."""
    deadline = time.monotonic() + timeout
    while True:
        try:
            return snapshot(driver)
        except Stale:
            if time.monotonic() >= deadline:
                raise
            time.sleep(0.05)


class SelectorMiss(RuntimeError):
    """A complete observation failed the selector, not the native transport."""

    def __init__(self, reason, nodes):
        super().__init__(reason)
        self.nodes = nodes


def matching(nodes, role=None, name=None, path=None, *, prefix=""):
    """Keep matching (path, handle) pairs from one snapshot in traversal order."""
    if role is None and name is None and path is None and not prefix:
        return nodes
    return [
        (p, n)
        for p, n in nodes
        if (role is None or n.role == role)
        and (name is None or n.name == name)
        and (path is None or p == path)
        and (not prefix or p.startswith(prefix))
    ]


def similar(nodes, role, name):
    """Describe nodes sharing either selector field, in snapshot order."""
    for path, node in nodes:
        if (role is not None and node.role == role) or (
            name is not None and node.name == name
        ):
            yield node.describe(path)


def observe(driver, role=None, name=None, path=None, state=None, timeout=0.0):
    """Polls fresh snapshots until the selector matches (and carries `state`).

    Returns the snapshot and every matching `(path, element)`; the caller decides whether many matches are a
    list answer (`tree`) or an ambiguity error.
    """
    deadline = time.monotonic() + timeout
    while True:
        nodes = snapshot(driver)
        matches = matching(nodes, role, name, path)
        if not nodes:
            error = "no accessible root for PID; check process, session and accessibility permissions"
        elif not matches:
            error = "no matching node"
        elif state is not None and not any(state in n.states for _, n in matches):
            error = f"state not observed: {state}"
        else:
            return nodes, matches
        if time.monotonic() >= deadline:
            raise SelectorMiss(error, nodes)
        time.sleep(0.1)


def read_text(node):
    if node.read is None:
        raise RuntimeError("text unavailable or protected")
    return node.read()


def read_styles(node, offset):
    if node.styles is None:
        raise RuntimeError("native text attributes unavailable or protected")
    return node.styles(offset)


def act(node, action):
    """Dispatches one advertised action; raises unless the application accepted it.

    The node is read again immediately before dispatch. A walk can take thousands of round
    trips, so the node observed earlier may have been relabelled, replaced or removed, and an
    action list read earlier may have been reordered. Acting on the stale description would
    click the wrong thing; a mismatch stops the action instead.
    """
    if action not in node.actions:
        raise RuntimeError(
            f"unsupported action: {action}; advertised: {list(node.actions)}"
        )
    target = node
    if node.refresh is not None:
        try:
            target = node.refresh()
        except (RuntimeError, ConnectionError) as exc:
            raise RuntimeError(f"node vanished before dispatch: {exc}") from exc
        if (target.role, target.name) != (node.role, node.name):
            raise RuntimeError(
                f"node changed before dispatch: {node.role} {node.name!r} is now "
                f"{target.role} {target.name!r}"
            )
    if action not in target.actions:
        raise RuntimeError(
            f"node changed before dispatch: {action} is no longer advertised; "
            f"advertised: {list(target.actions)}"
        )
    if not target.actions[action]():
        raise RuntimeError("native action rejected; inspect again before retrying")
    return True
