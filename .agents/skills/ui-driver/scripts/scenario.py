# /// script
# requires-python = ">=3.11"
# dependencies = [
#   "jeepney==0.9.0; sys_platform == 'linux'",
#   "pyobjc-framework-ApplicationServices==13.1; sys_platform == 'darwin'",
#   "uiautomation==2.0.29; sys_platform == 'win32'",
# ]
# ///
"""Run a multi-step accessibility scenario against one process and report every step.

A scenario is a Python file exposing `run(s)`, where `s` is a `Scenario`.
Each step observes fresh state, acts at most once, and records pass, warning or failure.
A failing step stops the scenario; nothing retries blindly.

Usage (from this directory):
  uv run --isolated --no-project --script scripts/scenario.py --pid 123 --list
  uv run --isolated --no-project --script scripts/scenario.py --pid 123 generic/actionable-controls
  uv run --isolated --no-project --script scripts/scenario.py --pid 123 /tmp/ephemeral/check.py

Ephemeral checks belong in the OS temp directory.
Scenarios worth keeping live under `scripts/scenarios/<topic>/<name>.py`.
"""

import argparse
import importlib.util
import json
import os
import subprocess
import sys
import time
import traceback
from dataclasses import dataclass, field
from pathlib import Path

sys.dont_write_bytecode = True

SCENARIOS = Path(__file__).resolve().parent / "scenarios"


@dataclass
class Step:
    name: str
    ok: bool = True
    error: str | None = None
    detail: dict = field(default_factory=dict)
    warnings: list[str] = field(default_factory=list)


class Failure(Exception):
    """A step assertion failed; the scenario stops."""


class Scenario:
    """One process, observed through fresh snapshots, with one action per step at most."""

    def __init__(self, driver):
        self.driver = driver
        self.steps: list[Step] = []
        self._current: Step | None = None

    # -- steps -----------------------------------------------------------------

    def step(self, name: str) -> "Scenario":
        """Opens a named step; closes the previous one."""
        self._close()
        self._current = Step(name)
        return self

    def _close(self, ok=True, error=None):
        if self._current is None and error is not None:
            # A failure before any step was opened must still fail the run, not vanish.
            self._current = Step("scenario did not reach its first step")
        if self._current is not None:
            self._current.ok = ok
            self._current.error = error
            self.steps.append(self._current)
            self._current = None

    def fail(self, message: str, **detail):
        self._current.detail.update(detail)
        raise Failure(message)

    def warn(self, message: str, **detail):
        """Records a finding worth a human look that does not fail the scenario."""
        self._current.warnings.append(message)
        self._current.detail.update(detail)

    # -- observations ----------------------------------------------------------

    def ready(self, timeout=15.0) -> list[dict]:
        """Waits for the process to register with the accessibility bus; returns the tree."""
        deadline = time.monotonic() + timeout
        while True:
            try:
                nodes = _snapshot(self.driver)
            except (RuntimeError, ConnectionError) as exc:
                if "no accessible root" not in str(exc):
                    raise
                nodes = []
            if nodes:
                return [n.describe(p) for p, n in nodes]
            if time.monotonic() >= deadline:
                self.fail("process never registered with the accessibility bus")
            time.sleep(0.1)

    def tree(self, role=None, name=None) -> list[dict]:
        """Describes every matching node in a fresh snapshot (possibly none)."""
        nodes = _snapshot(self.driver)
        return [n.describe(p) for p, n in nodes if _matches(p, n, role, name)]

    def select(
        self, tree: list[dict], role=None, name=None, path=None, action=None, state=None
    ) -> dict:
        """Answers a selector from an already-observed `tree`: no new snapshot, no round trip.

        Use it only when the UI cannot have changed since `tree` was taken. Prefer `resolve`
        whenever an action or time has passed.
        """
        prefix = (path + ".") if path else ""
        matches = [
            n
            for n in tree
            if n["path"].startswith(prefix)
            and (role is None or n["role"] == role)
            and (name is None or n["name"] == name)
            and (action is None or action in n["actions"])
            and (state is None or state in n["states"])
        ]
        if len(matches) == 1:
            return matches[0]
        self._selector_error(role, name, path, action, state, matches, tree)

    def resolve(
        self, role=None, name=None, within: dict | None = None, action=None, timeout=0.0
    ) -> dict:
        """Fresh snapshot; returns the one matching node's description (with `path`)."""
        deadline = time.monotonic() + timeout
        prefix = (within["path"] + ".") if within else ""
        while True:
            found, nodes = self._find(role, name, None, None, None)
            scoped = [n for n in found if n["path"].startswith(prefix)]
            matches = [n for n in scoped if action is None or action in n["actions"]]
            if len(matches) == 1:
                return matches[0]
            if time.monotonic() >= deadline:
                self._selector_error(
                    role, name, prefix.rstrip(".") or None, action, None, scoped, nodes
                )
            time.sleep(0.1)

    def wait(self, role=None, name=None, path=None, state=None, timeout=8.0) -> dict:
        """Waits until exactly one node matches (and carries `state`); returns it.

        The returned node is what was on screen when the wait ended; use it to plan the next
        step instead of observing again.
        """
        deadline = time.monotonic() + timeout
        while True:
            matches, nodes = self._find(role, name, path, None, None)
            if len(matches) == 1 and (state is None or state in matches[0]["states"]):
                self._current.detail["observed"] = matches[0]
                return matches[0]
            if time.monotonic() >= deadline:
                self._selector_error(role, name, path, None, state, matches, nodes)
            time.sleep(0.1)

    def control(self, container: dict, role=None, name=None, action=None) -> dict:
        """Resolves one child of an observed `container` and returns it with its `path`.

        Containers (a settings row, a toolbar) repeat control names, so the parent scopes the
        selector. Prefer `act(..., within=container)`, which resolves container and control in
        the snapshot it dispatches on; this is for reading a control before deciding.
        """
        return self.resolve(role=role, name=name, within=container, action=action)

    def absent(self, role=None, name=None, timeout=0.0) -> list[dict]:
        """Asserts no node matches; returns what shares the role or name instead.

        An empty list means nothing similar existed. The return value lets the caller learn
        the actual shape without another observation.
        """
        deadline = time.monotonic() + timeout
        while True:
            nodes = self._all()
            # Absence is only meaningful in a tree that still exists; an empty or unreadable
            # tree proves nothing and must never pass as absence.
            if not nodes:
                self.fail("cannot prove absence: the tree is empty")
            hits = [
                n
                for n in nodes
                if (role is None or n["role"] == role)
                and (name is None or n["name"] == name)
            ]
            if not hits:
                return [
                    n
                    for n in nodes
                    if (role is not None and n["role"] == role)
                    or (name is not None and n["name"] == name)
                ]
            if time.monotonic() >= deadline:
                self.fail(
                    f"expected absence, found {len(hits)}",
                    role=role,
                    name=name,
                    found=[(n["path"], n["role"], n["name"]) for n in hits],
                )
            time.sleep(0.1)

    def act(self, action: str, role=None, name=None, path=None, within=None) -> dict:
        """Dispatches one advertised action; returns the node as seen before dispatch.

        Dispatch is not confirmation: a following `wait` or `tree` is. The returned node
        carries the `path` to confirm against. An unadvertised action is reported with the
        actions the node does offer, so the reader learns what is possible.

        `within` scopes the selector to a container given by its `role` and `name`. Both are
        resolved in the snapshot the action is dispatched on, so a row that moved between
        observations cannot redirect the action to another row's control. A container given
        only by `path` still scopes by position, which cannot be re-checked that way.
        """
        matches, nodes = self._find(role, name, path, None, None)
        if within is not None:
            if within.get("role") is None and within.get("name") is None:
                prefix = within["path"] + "."
            else:
                containers = [
                    n
                    for n in nodes
                    if (within.get("role") is None or n["role"] == within["role"])
                    and (within.get("name") is None or n["name"] == within["name"])
                ]
                if len(containers) != 1:
                    self._selector_error(
                        within.get("role"),
                        within.get("name"),
                        None,
                        None,
                        None,
                        containers,
                        nodes,
                    )
                prefix = containers[0]["path"] + "."
            matches = [n for n in matches if n["path"].startswith(prefix)]
        if len(matches) != 1:
            self._selector_error(role, name, path, action, None, matches, nodes)
        node = matches[0]
        if action not in node["actions"]:
            self.fail(
                f"unsupported action: {action}",
                node=node,
                action=action,
                advertised=node["actions"],
            )
        try:
            self._dispatch(self._handle(node), action)
        except (RuntimeError, ConnectionError) as exc:
            self.fail(f"{action} failed: {exc}", node=node, action=action)
        self._current.detail["dispatched"] = {"action": action, "node": node}
        return node

    def text(self, role=None, name=None, path=None) -> str:
        matches, nodes = self._find(role, name, path, None, None)
        if len(matches) != 1:
            self._selector_error(role, name, path, None, None, matches, nodes)
        node = matches[0]
        if not node["readable"]:
            self.fail("text unavailable or protected", node=node)
        value = self._read(self._handle(node))
        self._current.detail["observed"] = node
        self._current.detail["length"] = len(value)
        return value

    def styles(self, offset: int, role=None, name=None, path=None) -> dict:
        matches, nodes = self._find(role, name, path, None, None)
        if len(matches) != 1:
            self._selector_error(role, name, path, None, None, matches, nodes)
        node = matches[0]
        if not node["readable"]:
            self.fail("native text attributes unavailable or protected", node=node)
        try:
            value = self._style(self._handle(node), offset)
        except RuntimeError as exc:
            self.fail(str(exc), node=node, offset=offset)
        self._current.detail["observed"] = node
        self._current.detail["styles"] = value
        return value

    # -- internals -------------------------------------------------------------

    def _all(self) -> list[dict]:
        import session

        return [n.describe(p) for p, n in session.settled(self.driver)]

    def _find(self, role, name, path, action, state) -> tuple[list[dict], list[dict]]:
        """One fresh snapshot. Returns the matches and the whole tree they came from.

        Each match keeps its native handle so an action can be dispatched on the very node
        that was observed; the whole tree is what an error lists, never a later snapshot.
        """
        import session

        self._handles = {}
        nodes = []
        out = []
        for p, n in session.settled(self.driver):
            d = n.describe(p)
            nodes.append(d)
            if (
                (role is None or d["role"] == role)
                and (name is None or d["name"] == name)
                and (path is None or p == path)
                and (action is None or action in d["actions"])
                and (state is None or state in d["states"])
            ):
                self._handles[p] = n
                out.append(d)
        return out, nodes

    def _handle(self, node: dict):
        """The native handle of a node found by the last `_find`, valid for this snapshot only."""
        handle = getattr(self, "_handles", {}).get(node["path"])
        if handle is None:
            self.fail("node handle expired; observe again before acting", node=node)
        return handle

    def _dispatch(self, handle, action: str) -> bool:
        import session

        return session.act(handle, action)

    def _read(self, handle) -> str:
        import session

        return session.read_text(handle)

    def _style(self, handle, offset: int) -> dict:
        import session

        return session.read_styles(handle, offset)

    def _selector_error(self, role, name, path, action, state, matches, nodes):
        """Fails with what was there in the same snapshot, so the report teaches the truth."""
        if len(matches) > 1:
            problem = f"{len(matches)} matches"
        elif matches:
            problem = "match lacked " + ("action" if action else "state")
        else:
            problem = "no matching node"
        near = [
            (n["path"], n["role"], n["name"], n["actions"], n["states"])
            for n in nodes
            if (role is not None and n["role"] == role)
            or (name is not None and n["name"] == name)
        ]
        self.fail(
            problem,
            role=role,
            name=name,
            path=path,
            action=action,
            state=state,
            candidates=near[:12],
        )

    # -- assertions ------------------------------------------------------------

    def exited(self, timeout=10.0):
        """Asserts the process is gone.

        Two independent facts must both hold: the accessibility tree can no longer be read,
        and the operating system no longer runs the process. A dropped bus, a hung window or
        a traversal limit makes the first true while the application lives; only the second
        proves the exit. Never use it to prove a node disappeared from a living application.
        """
        deadline = time.monotonic() + timeout
        while True:
            try:
                tree_readable = bool(self._all())
            except (RuntimeError, ConnectionError):
                tree_readable = False
            if not tree_readable and not _process_alive(self.driver.pid):
                return
            if time.monotonic() >= deadline:
                self.fail(
                    "process did not exit",
                    pid=self.driver.pid,
                    tree_readable=tree_readable,
                )
            time.sleep(0.1)

    def check(self, condition: bool, message: str, **detail) -> bool:
        if not condition:
            self.fail(message, **detail)
        return condition

    def advise(self, condition: bool, message: str, **detail) -> bool:
        """Like `check`, but a failed condition only warns."""
        if not condition:
            self.warn(message, **detail)
        return condition

    def expect_error(self, message: str, fn, *args, **kwargs):
        """Runs `fn` and requires it to fail with exactly `message`."""
        try:
            fn(*args, **kwargs)
        except Failure as exc:
            self.check(
                str(exc) == message,
                f"expected error {message!r}",
                actual=str(exc),
            )
            self._current.detail["rejected"] = message
            return
        self.fail(f"expected error {message!r}, but the step succeeded")

    # -- report ----------------------------------------------------------------

    def report(self, scenario: str) -> dict:
        self._close()
        return {
            "scenario": scenario,
            "ok": all(step.ok for step in self.steps),
            "warnings": sum(len(step.warnings) for step in self.steps),
            "steps": [vars(step) for step in self.steps],
        }


def _process_alive(pid: int) -> bool:
    """Whether the operating system still runs `pid`; a zombie counts as gone."""
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    try:
        with open(f"/proc/{pid}/stat") as stat:
            return stat.read().rsplit(")", 1)[1].split()[0] != "Z"
    except (OSError, IndexError):
        pass
    state = subprocess.run(
        ["ps", "-o", "stat=", "-p", str(pid)],
        capture_output=True,
        text=True,
        check=False,
    ).stdout.strip()
    return bool(state) and not state.startswith("Z")


def _matches(path, node, role, name, path_=None) -> bool:
    return (
        (role is None or node.role == role)
        and (name is None or node.name == name)
        and (path_ is None or path == path_)
    )


def _snapshot(driver):
    import session

    return session.settled(driver)


def load(path: Path, entry: str):
    spec = importlib.util.spec_from_file_location(path.stem.replace("-", "_"), path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    fn = getattr(module, entry, None)
    if not callable(fn):
        raise TypeError(f"{path} does not define {entry}(s)")
    return fn


def resolve_scenario(name: str) -> Path:
    candidate = Path(name)
    if candidate.suffix == ".py":
        if not candidate.is_file():
            raise FileNotFoundError(candidate)
        return candidate
    path = SCENARIOS / f"{name}.py"
    if not path.is_file():
        raise FileNotFoundError(f"no scenario {name!r} under {SCENARIOS}")
    return path


def list_scenarios() -> list[str]:
    return sorted(
        str(path.relative_to(SCENARIOS).with_suffix(""))
        for path in SCENARIOS.rglob("*.py")
        if not path.name.startswith("_")
    )


def _unexpected(exc: Exception) -> str:
    """Summarizes a failure the scenario API does not raise itself.

    Driver-raised errors carry their own fixed wording and no node text. Anything else comes
    from a native binding and is named by type only.
    """
    if isinstance(exc, (RuntimeError, ConnectionError, OSError)):
        return f"{type(exc).__name__}: {exc}"
    return f"native accessibility failure: {type(exc).__name__}"


def main():
    parser = argparse.ArgumentParser(
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog="""Each step observes fresh state before acting and records what it saw.
Names and text may contain private data; keep reports in OS temp space.
A failing step stops the scenario. Fix the application or the scenario; never retry blindly.""",
    )
    parser.add_argument("--pid", type=int)
    parser.add_argument(
        "scenario", nargs="?", help="name under scripts/scenarios or a .py file"
    )
    parser.add_argument("--entry", default="run", help="scenario function to call")
    parser.add_argument("--list", action="store_true", help="list persisted scenarios")
    args = parser.parse_args()
    if args.list:
        print(json.dumps(list_scenarios()))
        return
    if not args.pid or not args.scenario:
        parser.error("--pid and a scenario are required")
    if args.pid <= 0:
        parser.error("invalid PID")
    try:
        import session

        path = resolve_scenario(args.scenario)
        run = load(path, args.entry)
        scenario = Scenario(session.adapter(args.pid))
        started = time.monotonic()
        try:
            run(scenario)
            scenario._close()
        except Failure as exc:
            scenario._close(ok=False, error=str(exc))
        except Exception as exc:  # noqa: BLE001 - a broken run must still report its steps
            if os.environ.get("UI_DRIVER_DEBUG"):
                traceback.print_exc()
            scenario._close(ok=False, error=_unexpected(exc))
        report = scenario.report(str(path))
        report["duration_s"] = round(time.monotonic() - started, 3)
        print(json.dumps(report, ensure_ascii=True))
        sys.exit(0 if report["ok"] else 1)
    except (RuntimeError, TypeError, FileNotFoundError) as exc:
        sys.exit(json.dumps({"error": str(exc)}))
    except Exception as exc:  # noqa: BLE001 - native errors may include private text
        if os.environ.get("UI_DRIVER_DEBUG"):
            traceback.print_exc()
        sys.exit(
            json.dumps({"error": f"native accessibility failure: {type(exc).__name__}"})
        )


if __name__ == "__main__":
    main()
