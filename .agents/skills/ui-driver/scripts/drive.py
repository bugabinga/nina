# /// script
# requires-python = ">=3.11"
# dependencies = [
#   "jeepney==0.9.0; sys_platform == 'linux'",
#   "pyobjc-framework-ApplicationServices==13.1; sys_platform == 'darwin'",
#   "uiautomation==2.0.29; sys_platform == 'win32'",
# ]
# ///
"""One process, one native accessibility snapshot per observation, at most one action."""

import argparse
import json
import sys

# Set before importing siblings so a one-shot call never writes bytecode beside the sources.
sys.dont_write_bytecode = True

from session import Stale, act, adapter, observe, read_styles, read_text, snapshot


def execute(driver, args):
    """One observation: waits up to `args.timeout` for the selector, then acts at most once."""
    try:
        _, matches = observe(
            driver,
            role=args.role,
            name=args.name,
            path=args.path,
            state=args.state if args.command == "wait" else None,
            timeout=args.timeout if args.command == "wait" else 0.0,
        )
    except RuntimeError as exc:
        # `observe` reports a bare outcome; add what was there so the error teaches.
        raise missing(driver, args, cause=str(exc)) from exc
    if args.command == "tree":
        return [n.describe(p) for p, n in matches]
    if len(matches) > 1:
        raise ambiguous(matches)
    if not matches:
        raise missing(driver, args)
    path, node = matches[0]
    result = node.describe(path)
    if args.command == "act":
        if args.action not in node.actions:
            raise RuntimeError(
                f"unsupported action: {args.action}; advertised: {list(node.actions)}"
            )
        act(node, args.action)
        return {"dispatched": args.action, "verified": False, "before": result}
    if args.command == "styles":
        return read_styles(node, args.offset)
    if args.command == "text":
        return {"text": read_text(node)}
    return result


def ambiguous(matches):
    """Names every match so the reader can pick a `--path`."""
    listed = ", ".join(f"{p} {n.role} {n.name!r}" for p, n in matches[:12])
    more = " …" if len(matches) > 12 else ""
    return RuntimeError(f"ambiguous selector: {len(matches)} matches: {listed}{more}")


def missing(driver, args, cause=None):
    """Says what shared the role or the name, so the reader learns the actual shape."""
    try:
        nodes = snapshot(driver)
    except Stale:
        return RuntimeError(
            "no matching node; the tree changed while reading, try again"
        )
    near = [
        (p, n.role, n.name, list(n.actions))
        for p, n in nodes
        if (args.role is not None and n.role == args.role)
        or (args.name is not None and n.name == args.name)
    ]
    if not near:
        return RuntimeError(
            f"no matching node ({cause})" if cause else "no matching node"
        )
    listed = ", ".join(
        f"{p} {r} {name!r} {actions}" for p, r, name, actions in near[:12]
    )
    return RuntimeError(f"no matching node; similar: {listed}")


def main():
    parser = argparse.ArgumentParser(
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog="""Examples (replace PID and selectors with observed values):
  --pid 123 tree
  --pid 123 act activate --role tab --name Settings
  --pid 123 wait --role tab --name Settings --state selected
  --pid 123 text --role entry --name Search
  --pid 123 styles --role entry --name Search --offset 0

Tree includes accessible names, which may themselves contain private data.
Paths are snapshot-local; inspect again after UI changes. Selectors match exactly.
Use wait after act: dispatch is not confirmation. Do not retry blindly on timeout.
Linux requires an enabled AT-SPI session. macOS requires Accessibility permission.
Windows requires a UI Automation provider at compatible privilege level.""",
    )
    parser.add_argument("--pid", required=True, type=int)
    parser.add_argument("command", choices=["tree", "wait", "act", "text", "styles"])
    parser.add_argument("action", nargs="?", help="exact advertised action for act")
    parser.add_argument(
        "--offset",
        type=int,
        help="styles: zero-based Unicode character offset (AT-SPI), not bytes or cells",
    )
    parser.add_argument("--role")
    parser.add_argument("--name")
    parser.add_argument("--path", help="dot-separated child indices from tree")
    parser.add_argument("--state", help="required state for wait")
    parser.add_argument(
        "--timeout",
        type=float,
        default=3,
        help="wait polling budget in seconds (0..60)",
    )
    args = parser.parse_args()
    if args.pid <= 0 or not 0 <= args.timeout <= 60:
        parser.error("invalid PID or timeout")
    if bool(args.action) != (args.command == "act"):
        parser.error("act requires exactly one action; other commands take none")
    if args.state is not None and args.command != "wait":
        parser.error("--state is for wait only")
    if (args.command == "styles") != (args.offset is not None) or (
        args.offset is not None and not 0 <= args.offset < 2**31
    ):
        parser.error(
            "styles requires --offset in 0..2147483647; other commands take none"
        )
    if args.command in ("act", "text", "styles") and not (args.role or args.name):
        parser.error("require --role or --name, not a path alone")
    try:
        print(json.dumps(execute(adapter(args.pid), args), ensure_ascii=True))
    except RuntimeError as exc:
        sys.exit(json.dumps({"error": str(exc)}))
    except Exception as exc:  # noqa: BLE001 - native errors may include private text
        # Avoid dumping arbitrary native data or text from a failed request.
        sys.exit(
            json.dumps({"error": f"native accessibility failure: {type(exc).__name__}"})
        )


if __name__ == "__main__":
    main()
