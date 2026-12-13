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
import time


def adapter(pid):
    sys.dont_write_bytecode = True
    if sys.platform == "linux":
        from linux_atspi import Driver
    elif sys.platform == "darwin":
        from mac_ax import Driver
    elif sys.platform == "win32":
        from windows_uia import Driver
    else:
        raise RuntimeError("unsupported operating system")
    return Driver(pid)


def snapshot(driver):
    # Never decide uniqueness on a truncated traversal.
    pending = [(str(i), root) for i, root in enumerate(driver.roots())][::-1]
    nodes = []
    while pending:
        path, obj = pending.pop()
        if len(nodes) >= 2000 or path.count(".") > 64:
            raise RuntimeError("incomplete tree: traversal limit exceeded")
        nodes.append((path, driver.describe(obj)))
        children = driver.children(obj)
        pending.extend(
            (f"{path}.{i}", children[i]) for i in reversed(range(len(children)))
        )
    return nodes


def execute(driver, args):
    deadline = time.monotonic() + args.timeout
    while True:
        nodes = snapshot(driver)
        matches = [
            (p, n)
            for p, n in nodes
            if (args.role is None or n.role == args.role)
            and (args.name is None or n.name == args.name)
            and (args.path is None or p == args.path)
        ]
        if not nodes:
            error = "no accessible root for PID; check process, session and accessibility permissions"
        elif not matches:
            error = "no matching node"
        elif args.command == "tree":
            return [n.describe(p) for p, n in matches]
        elif len(matches) > 1:
            raise RuntimeError(f"ambiguous selector: {len(matches)} matches")
        else:
            path, node = matches[0]
            result = node.describe(path)
            if args.command == "act":
                if args.action not in node.actions:
                    raise RuntimeError(f"unsupported action: {args.action}")
                if not node.actions[args.action]():
                    raise RuntimeError(
                        "native action rejected; inspect again before retrying"
                    )
                return {"dispatched": args.action, "verified": False, "before": result}
            if args.command == "styles":
                if node.styles is None:
                    raise RuntimeError(
                        "native text attributes unavailable or protected"
                    )
                return node.styles(args.offset)
            if args.command == "text":
                if node.read is None:
                    raise RuntimeError("text unavailable or protected")
                return {"text": node.read()}
            if not args.state or args.state in node.states:
                return result
            error = f"state not observed: {args.state}"
        if args.command != "wait" or time.monotonic() >= deadline:
            raise RuntimeError(error)
        time.sleep(0.1)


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
