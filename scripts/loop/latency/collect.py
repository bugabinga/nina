"""One clean checkout, two release builds, one private compositor build per campaign."""

import hashlib
import itertools
import json
import os
import shutil
import signal
import subprocess as sp
import sys
import tarfile
import tempfile
import threading
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from probe import build, build_weston, probe, terminate
from quiet import Meter, become_subreaper, describe as busiest

REFERENCE = "99a64bdf4b5959382f4d0632593564eb71474998"
# Retried pairs across all 224; each pair at most once.
MAX_RETRIES = 3
RATES = (60, 144)
CASES = list(
    itertools.product(
        ("editing", "scrolling", "completion", "split"),
        ("clean", "bugabinga"),
        ("off", "on"),
        RATES,
    )
)


def memory_backed(path):
    # The fixture journals every input. On disk, an I/O stall delays Nvim and
    # can lock the editor's frame loop late, measuring storage, not Nina.
    kind = sp.check_output(["stat", "-f", "-c", "%T", path], text=True).strip()
    if kind != "tmpfs":
        raise RuntimeError(f"capture root is on {kind}, not tmpfs")
    return path


def clean_head():
    if sp.check_output(["git", "status", "--porcelain"]):
        raise RuntimeError("dirty candidate")
    return sp.check_output(["git", "rev-parse", "--verify", "HEAD"], text=True).strip()


def releases(root, revisions):
    # Use the build task's release invocation from the trusted candidate root.
    # Never activate the archived config. Keep the two Cargo targets apart.
    src = root / "reference"
    src.mkdir()
    archive = root / "source.tar"
    sp.run(["git", "archive", "--output", archive, revisions["reference"]], check=True)
    with tarfile.open(archive) as source:
        source.extractall(src, filter="data")
    env = dict(os.environ, CARGO_BUILD_JOBS="3", RAYON_NUM_THREADS="3")
    binaries = {}
    for side, tree in (("reference", src), ("candidate", Path.cwd())):
        # Dependencies are part of the product. Freeze each side to its own
        # committed resolution, not to the other product's dependency graph.
        revision = revisions[side]
        lock = sp.check_output(["git", "show", f"{revision}:Cargo.lock"])
        target = root / f"{side}-target"
        if (tree / "Cargo.lock").read_bytes() != lock:
            raise RuntimeError(f"{side}: lockfile differs from {revision}")
        sp.run(
            [
                "mise", "exec", "--", "cargo", "build", "--locked", "--release",
                "-p", "nina-gpui", "--manifest-path", tree / "Cargo.toml",
                "--target-dir", target,
            ],
            env=env,
            check=True,
        )
        binaries[side] = target / "release/nina"
    return binaries


def digest(parts):
    result = hashlib.sha256()
    for item in parts:
        result.update(len(item).to_bytes(8, "big"))
        result.update(item)
    return result.hexdigest()


def fingerprints(binaries, root):
    assets = [
        HERE.parent / "latency-collect.nu",
        HERE.parents[1] / "nvim_sandbox.py",
        *sorted(p for p in HERE.iterdir() if p.is_file()),
        root / "probe.so",
        root / "client.so",
        *binaries.values(),
    ]
    tools = [
        ["rustc", "-Vv"],
        ["cargo", "-V"],
        ["cc", "--version"],
        ["meson", "--version"],
        ["nvim", "--version"],
        ["pkg-config", "--modversion", "wayland-server", "wayland-client"],
    ]
    return {
        "host": digest(
            [
                str(os.uname()).encode(),
                b"\n".join(sorted(sp.check_output(["fc-list"]).splitlines())),
                Path("/proc/sys/kernel/random/boot_id").read_bytes(),
            ]
        ),
        "toolchain": digest(sp.check_output(cmd) for cmd in tools),
        "collector": digest(p.read_bytes() for p in assets),
    }


def write(path, data):
    raw = json.dumps(data, separators=(",", ":"), allow_nan=False).encode()
    if len(raw) > 256000:
        raise RuntimeError("oversized capture")
    with path.open("xb") as f:
        f.write(raw)


def capture(root, binary, weston, hz, keep=None, **kwargs):
    with tempfile.TemporaryDirectory(dir=root) as run:
        try:
            return probe(Path(run), binary, hz, weston, **kwargs)
        except Exception:
            # Weston's log and the sequence-only event journal, never editor content.
            if keep is not None:
                keep.mkdir(parents=True, exist_ok=True)
                for name in ("weston.log", "events"):
                    source = Path(run) / name
                    if source.is_dir():
                        shutil.copytree(source, keep / name, dirs_exist_ok=True)
                    elif source.is_file():
                        shutil.copy2(source, keep / name)
            raise


def head():
    return sp.check_output(["git", "rev-parse", "--verify", "HEAD"], text=True).strip()


def pair(root, binaries, weston, revisions, case, number, shared, keep):
    work, profile, motion, hz = case
    name = ".".join(map(str, case))
    data = dict(shared, case=name, pair=number)
    order = (
        ("reference", "candidate") if number % 2 == 0 else ("candidate", "reference")
    )
    end = 0
    for side in order:
        meter = Meter()
        meter.start()
        result = capture(
            root,
            binaries[side],
            weston,
            hz,
            keep=keep / side,
            work=work,
            profile=profile,
            motion=motion,
        )
        load = meter.stop()
        rows = result["samples"]
        if len(rows) != 300 or rows[0][1] <= end:
            raise RuntimeError(f"{name}: overlapping or incomplete runs")
        end = rows[-1][3]
        data[side] = dict(
            result,
            revision=revisions[side],
            foreign_load={"peak": load["peak"], "mean": load["mean"], "busiest": busiest(load["top"])},
        )
    if data["reference"]["settings"] != data["candidate"]["settings"]:
        raise RuntimeError(f"{name}: profile settings changed between builds")
    return data


# Other programs using half the logical CPUs saturate the machine: a full
# Rust build did, and decided a population on one side of a pair.
SATURATED = (os.cpu_count() or 2) / 2


def metered_pair(root, binaries, weston, revisions, case, number, shared, keep, reruns):
    # Measure through ordinary desktop use, recording other programs' load per
    # side. A pair on a saturated machine is rerun once; the rerun is scored
    # whatever its load, so the gate never waits for a quiet machine.
    data = pair(root, binaries, weston, revisions, case, number, shared, keep)
    worst = max((data[side]["foreign_load"] for side in ("reference", "candidate")), key=lambda l: l["peak"])
    if worst["peak"] >= SATURATED:
        reruns.append([data["case"], number, worst["peak"], worst["busiest"]])
        data = pair(root, binaries, weston, revisions, case, number, shared, keep / "rerun")
        worst = max((data[side]["foreign_load"] for side in ("reference", "candidate")), key=lambda l: l["peak"])
    return dict(data, foreign_load=worst)


def collect(root, directory, nonce, status):
    revisions = {"reference": REFERENCE, "candidate": clean_head()}
    binaries = releases(root, revisions)
    status["activity"] = "Building private Weston GL scanout"
    src, weston = build_weston(root)
    build(root, src, weston)
    shared = dict(fingerprints(binaries, root), nonce=nonce)
    failures = directory / "failures"

    def unchanged():
        # Binaries are fingerprinted, so later worktree edits cannot alter what
        # was measured. A new HEAD or changed host, tools or harness can.
        if head() != revisions["candidate"]:
            raise RuntimeError("candidate revision changed")
        changed = [k for k, v in fingerprints(binaries, root).items() if shared[k] != v]
        if changed:
            raise RuntimeError(f"capture environment changed: {', '.join(changed)}")

    modes = []
    for hz in RATES:
        status["activity"] = f"Checking independent {hz} Hz scanout and paint stall"
        keep = failures / f"controls.{hz}"
        modes.append(capture(root, binaries["candidate"], weston, hz, keep=keep, controls=True))
    retries = []
    loads = []
    reruns = []
    for index, case in enumerate(CASES):
        name = ".".join(map(str, case))
        for number in range(7):
            status.update(activity=f"{name}: pair {number + 1}/7", current=index)
            for attempt in (1, 2):
                keep = failures / f"{name}.{number}.{attempt}"
                try:
                    result = metered_pair(root, binaries, weston, revisions, case, number, shared, keep, reruns)
                    break
                except (RuntimeError, TimeoutError) as reason:
                    # Rerun both sides of one pair once. A repeated or frequent
                    # failure is a finding, not noise.
                    if attempt == 2 or len(retries) == MAX_RETRIES:
                        raise
                    retries.append({"case": name, "pair": number, "reason": describe(reason)})
            write(directory / f"{name}.{number}.json", result)
            loads.append([name, number, result["foreign_load"]["peak"], result["foreign_load"]["busiest"]])
        status["activity"] = f"{name}: rechecking capture environment"
        unchanged()
    status["activity"] = "Writing manifest"
    write(
        directory / "manifest.json",
        dict(
            shared,
            **revisions,
            version=2,
            builds={
                side: {
                    "lock": hashlib.sha256(sp.check_output(["git", "show", f"{revision}:Cargo.lock"])).hexdigest(),
                    "binary": hashlib.sha256(binaries[side].read_bytes()).hexdigest(),
                }
                for side, revision in revisions.items()
            },
            modes=modes,
            retries=retries,
            foreign_loads=loads,
            saturated_reruns=reruns,
            saturation_limit=SATURATED,
            source="weston-gl-native",
            feedback="wp_presentation_feedback.presented",
            clock="CLOCK_MONOTONIC",
        ),
    )


def describe(reason):
    # Collector messages are ours. Reduce tool failures to program and status:
    # command lines and OS errors may carry paths or sandbox environment.
    if isinstance(reason, sp.CalledProcessError):
        cmd = reason.cmd[0] if isinstance(reason.cmd, (list, tuple)) else reason.cmd
        return f"{Path(str(cmd)).name} exited {reason.returncode}"
    if isinstance(reason, RuntimeError):
        return str(reason)
    if isinstance(reason, OSError):
        return f"{type(reason).__name__}: {reason.strerror or 'no detail'}"
    return type(reason).__name__


def main(directory, nonce):
    status = {
        "activity": "Building paired release executables",
        "current": 0,
        "total": len(CASES),
    }
    try:
        run(directory, nonce, status)
    except Exception as reason:
        # Exactly one structured line reaches the gate: stage and stable reason.
        line = f"{status['activity']}: {describe(reason)}"[:200]
        print(f"collector failed: {line}", file=sys.stderr, flush=True)
        raise SystemExit(1) from None


def run(directory, nonce, status):
    if directory.is_symlink() or any(directory.iterdir()) or not nonce:
        raise RuntimeError("expected empty private directory and nonce")
    # Orphaned descendants stay ours, so their CPU is never charged as foreign.
    become_subreaper()
    signal.signal(signal.SIGTERM, terminate)
    done = threading.Event()

    def heartbeat():
        if path := os.environ.get("PI_LOOP_GATE_PROGRESS"):
            while True:
                Path(path).write_text(json.dumps(status))
                if done.wait(3):
                    break

    thread = threading.Thread(target=heartbeat)
    thread.start()
    try:
        temp = memory_backed(tempfile.gettempdir())
        with tempfile.TemporaryDirectory(prefix="nina-perf-", dir=temp) as tmp:
            collect(Path(tmp), directory, nonce, status)
    finally:
        done.set()
        thread.join()


if __name__ == "__main__":
    main(Path(sys.argv[1]), sys.argv[2])
