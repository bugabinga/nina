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
import sys
import time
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

    def resolve(
        self, role=None, name=None, within: dict | None = None, action=None, timeout=0.0
    ) -> dict:
        """Fresh snapshot; returns the one matching node's description (with `path`)."""
        deadline = time.monotonic() + timeout
        prefix = (within["path"] + ".") if within else ""
        while True:
            nodes = _snapshot(self.driver)
            matches = [
                (p, n)
                for p, n in nodes
                if p.startswith(prefix)
                and _matches(p, n, role, name)
                and (action is None or action in n.actions)
            ]
            if len(matches) == 1:
                p, n = matches[0]
                return n.describe(p)
            if len(matches) > 1:
                self.fail(
                    f"ambiguous selector: {len(matches)} matches", role=role, name=name
                )
            if time.monotonic() >= deadline:
                self.fail("no matching node", role=role, name=name)
            time.sleep(0.1)

    def wait(self, role=None, name=None, path=None, state=None, timeout=8.0) -> dict:
        """Waits until exactly one node matches (and carries `state`); records the result."""
        deadline = time.monotonic() + timeout
        while True:
            nodes = _snapshot(self.driver)
            matches = [(p, n) for p, n in nodes if _matches(p, n, role, name, path)]
            error = None
            if len(matches) > 1:
                self.fail(
                    f"ambiguous selector: {len(matches)} matches", role=role, name=name
                )
            if not matches:
                error = "no matching node"
            elif state is not None and state not in matches[0][1].states:
                error = f"state not observed: {state}"
            if error is None:
                p, n = matches[0]
                result = n.describe(p)
                self._current.detail["observed"] = result
                return result
            if time.monotonic() >= deadline:
                self.fail(error, role=role, name=name)
            time.sleep(0.1)

    def absent(self, role=None, name=None, timeout=0.0):
        """Asserts that no node matches now (or within `timeout`)."""
        deadline = time.monotonic() + timeout
        while True:
            count = len(self.tree(role=role, name=name))
            if count == 0:
                return
            if time.monotonic() >= deadline:
                self.fail(f"expected absence, found {count}", role=role, name=name)
            time.sleep(0.1)

    def act(self, action: str, role=None, name=None, path=None) -> dict:
        """Dispatches one advertised action; success is a separate `wait`."""
        observed_path, node = self._one(role=role, name=name, path=path)
        before = node.describe(observed_path)
        if action not in node.actions:
            self.fail(f"unsupported action: {action}", node=before)
        if not node.actions[action]():
            self.fail(
                "native action rejected; inspect again before retrying", node=before
            )
        self._current.detail["dispatched"] = {"action": action, "node": before}
        return before

    def text(self, role=None, name=None, path=None) -> str:
        _, node = self._one(role=role, name=name, path=path)
        if node.read is None:
            self.fail("text unavailable or protected")
        value = node.read()
        self._current.detail["length"] = len(value)
        return value

    def styles(self, offset: int, role=None, name=None, path=None) -> dict:
        _, node = self._one(role=role, name=name, path=path)
        if node.styles is None:
            self.fail("native text attributes unavailable or protected")
        try:
            value = node.styles(offset)
        except RuntimeError as exc:
            self.fail(str(exc))
        self._current.detail["styles"] = value
        return value

    def _one(self, role=None, name=None, path=None):
        nodes = _snapshot(self.driver)
        matches = [(p, n) for p, n in nodes if _matches(p, n, role, name, path)]
        if not matches:
            self.fail("no matching node", role=role, name=name)
        if len(matches) > 1:
            self.fail(
                f"ambiguous selector: {len(matches)} matches", role=role, name=name
            )
        return matches[0]

    # -- assertions ------------------------------------------------------------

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
        report = scenario.report(str(path))
        report["duration_s"] = round(time.monotonic() - started, 3)
        print(json.dumps(report, ensure_ascii=True))
        sys.exit(0 if report["ok"] else 1)
    except (RuntimeError, TypeError, FileNotFoundError) as exc:
        sys.exit(json.dumps({"error": str(exc)}))
    except Exception as exc:  # noqa: BLE001 - native errors may include private text
        sys.exit(
            json.dumps({"error": f"native accessibility failure: {type(exc).__name__}"})
        )


if __name__ == "__main__":
    main()
