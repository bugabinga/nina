"""One clean checkout, two release builds, one private compositor build per campaign."""

import hashlib
import itertools
import json
import os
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

REFERENCE = "99a64bdf4b5959382f4d0632593564eb71474998"
RATES = (60, 144)
CASES = list(
    itertools.product(
        ("editing", "scrolling", "completion", "split"),
        ("clean", "bugabinga"),
        ("off", "on"),
        RATES,
    )
)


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
        ["/usr/bin/nvim", "--version"],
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


def capture(root, binary, weston, hz, **kwargs):
    with tempfile.TemporaryDirectory(dir=root) as run:
        return probe(Path(run), binary, hz, weston, **kwargs)


def pair(root, binaries, weston, revisions, case, number, shared):
    work, profile, motion, hz = case
    name = ".".join(map(str, case))
    data = dict(shared, case=name, pair=number)
    order = (
        ("reference", "candidate") if number % 2 == 0 else ("candidate", "reference")
    )
    end = 0
    for side in order:
        result = capture(
            root, binaries[side], weston, hz, work=work, profile=profile, motion=motion
        )
        rows = result["samples"]
        if len(rows) != 300 or rows[0][1] <= end:
            raise RuntimeError(f"{name}: overlapping or incomplete runs")
        end = rows[-1][3]
        data[side] = dict(result, revision=revisions[side])
    if data["reference"]["settings"] != data["candidate"]["settings"]:
        raise RuntimeError(f"{name}: profile settings changed between builds")
    return data


def collect(root, directory, nonce, status):
    revisions = {"reference": REFERENCE, "candidate": clean_head()}
    binaries = releases(root, revisions)
    status["activity"] = "Building private Weston GL scanout"
    src, weston = build_weston(root)
    build(root, src, weston)
    shared = dict(fingerprints(binaries, root), nonce=nonce)
    modes = []
    for hz in RATES:
        status["activity"] = f"Checking independent {hz} Hz scanout and paint stall"
        modes.append(capture(root, binaries["candidate"], weston, hz, controls=True))
    for index, case in enumerate(CASES):
        name = ".".join(map(str, case))
        for number in range(7):
            status.update(activity=f"{name}: pair {number + 1}/7", current=index)
            result = pair(root, binaries, weston, revisions, case, number, shared)
            write(directory / f"{name}.{number}.json", result)
    if clean_head() != revisions["candidate"] or fingerprints(binaries, root) != {
        k: v for k, v in shared.items() if k != "nonce"
    }:
        raise RuntimeError("capture environment changed")
    write(
        directory / "manifest.json",
        dict(
            shared,
            **revisions,
            version=1,
            builds={
                side: {
                    "lock": hashlib.sha256(sp.check_output(["git", "show", f"{revision}:Cargo.lock"])).hexdigest(),
                    "binary": hashlib.sha256(binaries[side].read_bytes()).hexdigest(),
                }
                for side, revision in revisions.items()
            },
            modes=modes,
            source="weston-gl-native",
            feedback="wp_presentation_feedback.presented",
            clock="CLOCK_MONOTONIC",
        ),
    )


def main(directory, nonce):
    if directory.is_symlink() or any(directory.iterdir()) or not nonce:
        raise RuntimeError("expected empty private directory and nonce")
    signal.signal(signal.SIGTERM, terminate)
    status = {
        "activity": "Building paired release executables",
        "current": 0,
        "total": len(CASES),
    }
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
        with tempfile.TemporaryDirectory(prefix="nina-perf-") as tmp:
            collect(Path(tmp), directory, nonce, status)
    finally:
        done.set()
        thread.join()


if __name__ == "__main__":
    main(Path(sys.argv[1]), sys.argv[2])
