"""Validate private Weston scanout, then capture a continuous native editing run."""

import json
import os
import signal
import socket
import subprocess as sp
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))  # -I drops the script directory as well as PYTHONPATH.
from editor_profile import nvim_args
from private_weston import SOURCE_SHA256, build_weston, module_map, verify_runtime


def build(root, src, weston):
    xml = "/usr/share/wayland-protocols/stable/presentation-time/presentation-time.xml"
    for mode, suffix in [("client-header", "h"), ("private-code", "c")]:
        sp.run(
            ["wayland-scanner", mode, xml, root / f"presentation.{suffix}"], check=True
        )
    cc = ["cc", "-O2", "-shared", "-fPIC", "-Wall", "-Werror"]
    sp.run(
        [
            *cc,
            "-I",
            root,
            HERE / "client.c",
            root / "presentation.c",
            "-o",
            root / "client.so",
            "-lwayland-client",
            "-ldl",
        ],
        check=True,
    )
    flags = sp.check_output(
        [
            "pkg-config",
            "--cflags",
            "--libs",
            "pixman-1",
            "wayland-server",
        ],
        text=True,
    ).split()
    sp.run(
        [
            *cc,
            "-Wno-attributes",
            "-I",
            src / "frontend",
            "-I",
            src / "include",
            "-I",
            weston / "include",
            HERE / "weston.c",
            "-o",
            root / "probe.so",
            "-L",
            weston / "libweston",
            "-lweston-15",
            *flags,
        ],
        check=True,
    )


def stop(p):
    if p is None:
        return
    try:
        os.killpg(p.pid, signal.SIGTERM)
        p.wait(timeout=2)
    except sp.TimeoutExpired:
        os.killpg(p.pid, signal.SIGKILL)
        p.wait()
    except ProcessLookupError:
        p.wait()


def exercise(channel, stream, applied, nina, hz, controls, navigation):
    def receive():
        row = stream.readline().split()
        if not row or row[0] == "error":
            raise RuntimeError(" ".join(row) or "Weston stopped")
        return row[0], list(map(int, row[1:]))

    def check_edit(seq):
        if nina.poll() is not None or applied.read_text().splitlines() != [
            f"{i:03d}" for i in range(seq + 1)
        ]:
            raise RuntimeError("unexpected fixture outcome")

    def wait_edit(seq, timeout):
        # Wait for the fixture's journal, not a guessed delay: a fixed sleep
        # hides a slow or racing start and only fails when it is too short.
        expected = [f"{i:03d}" for i in range(seq + 1)]
        deadline = time.monotonic() + timeout
        while True:
            if nina.poll() is not None:
                raise RuntimeError("editor exited before its edit")
            lines = applied.read_text().splitlines()
            if lines == expected:
                return
            if lines != expected[: len(lines)]:
                raise RuntimeError("unexpected fixture outcome")
            if time.monotonic() > deadline:
                raise RuntimeError(f"fixture edit {seq} not applied")
            time.sleep(0.002)

    def await_idle_refreshes(period):
        # Weston counts refreshes without a repaint. Wait until two pass, e.g.
        # after startup motion, instead of guessing how long Nina animates.
        deadline = time.monotonic() + 10
        start = control(b"Q", "idle")[0]
        while time.monotonic() < deadline:
            time.sleep(period / 1e9)
            if control(b"Q", "idle")[0] >= start + 2:
                return
        raise RuntimeError("compositor never idle")

    def control(command, expected):
        channel.sendall(command)
        deadline = time.monotonic() + 4
        while time.monotonic() < deadline:
            event, values = receive()
            if event == expected:
                return values
            if event == "waiting" and command == b"F":
                time.sleep(0.05)
                channel.sendall(command)
            elif event != "presented":
                raise RuntimeError("unexpected native event")
        raise RuntimeError(f"missing {expected}")

    # Do not use any startup or calibration interval as a latency observation.
    wait_edit(0, 20)
    *focus, period = control(b"F", "focus")
    if focus != [nina.pid, 1200, 760, hz * 1000] or period != 1_000_000_000 // hz:
        raise RuntimeError("unexpected focus or mode")
    await_idle_refreshes(period)
    idle = 0
    for seq in (1, 2):
        input_id, _, _, _, idle_ticks, _ = control(b"I", "input")
        if input_id != seq or idle_ticks <= idle + 1:
            raise RuntimeError("calibration input or idle refresh sequence")
        idle = idle_ticks
        deadline = time.monotonic() + 4
        while True:
            event, row = receive()
            if event != "presented" or time.monotonic() > deadline:
                raise RuntimeError("missing calibration presentation")
            if row[0] == seq:
                break
        wait_edit(seq, 4)
        await_idle_refreshes(period)
        if control(b"C", "calibrated") != [seq % 2]:
            raise RuntimeError("calibration order")

    # Repeat both transitions as controls before reporting any observation.
    # Each new action starts only after the opposite state was presented.
    events = []
    for seq in (3, 4, 5, 6, 7):
        deadline = time.monotonic() + 4
        stalled = controls and seq == 6
        input_id, start, target, tick, idle, painting = control(
            b"S" if stalled else b"I", "input"
        )
        if input_id != seq:
            raise RuntimeError("unexpected input sequence")
        while True:
            event, row = receive()
            if event != "presented" or time.monotonic() > deadline:
                raise RuntimeError("missing matching presentation")
            outcome, pattern, commit, presented, refresh, msc, painted, latch, _, intended, grid = row
            if commit < start or pattern == (seq - 1) % 2:
                continue
            if (
                outcome != seq
                or pattern != seq % 2
                or presented <= commit
                or not 0 < target <= tick + 1 <= msc
                or not 0 <= painted - painting < msc - tick
                or refresh != 1_000_000_000 // hz
            ):
                raise RuntimeError("unverified commit or feedback")
            if stalled and (painted - painting < 2 or msc <= target):
                raise RuntimeError("paint stall did not miss real refreshes")
            # Attribution controls, both directions. The stall is the
            # compositor's: it latched the edit, meant to present it one
            # refresh after the latch, and lost the ticks spent in paint. An
            # undisturbed frame appears at the refresh Weston intended.
            lost = painted - painting
            if stalled and not (
                commit <= latch and abs(grid - intended - lost * refresh) < refresh
            ):
                raise RuntimeError("paint stall not attributed to the compositor")
            if not stalled and lost == 0 and presented - grid < refresh and not (
                commit <= latch and grid <= intended < grid + refresh
            ):
                raise RuntimeError("undisturbed frame not presented when intended")
            check_edit(seq)
            if seq <= 4 or not controls:
                break
            events.append(
                {
                    "probe_hz": hz,
                    "input_id": seq,
                    "applied_input_id": outcome,
                    "input_ns": start,
                    "commit_ns": commit,
                    "presented_ns": presented,
                    "feedback_refresh_ns": refresh,
                    "msc": msc,
                    "target_refresh": target,
                    "input_refresh": tick,
                    "idle_ticks": idle,
                    "ticks_in_paint": painted - painting,
                    "stalled": stalled,
                    "source_sha256": SOURCE_SHA256,
                }
            )
            break

    if controls:
        return {"hz": hz, "available": True, "refresh_ns": period, "controls": events}
    for seq in range(8, 18):
        if control(b"I", "input")[0] != seq:
            raise RuntimeError("mask input")
        deadline = time.monotonic() + 4
        while True:
            event, row = receive()
            if event != "presented" or time.monotonic() > deadline:
                raise RuntimeError("missing mask presentation")
            expected = (1 << (seq - 8)) if seq < 17 else 0
            if row[0] == seq and (not navigation or row[1] == expected):
                break
        check_edit(seq)
        if not navigation and seq != 17 and control(b"M", "mask") != [seq]:
            raise RuntimeError("mask calibration order")
    # Keep startup, menu reveal and calibration presentations out of the run:
    # the measured stream starts after idle refreshes, and editing() ignores
    # any presentation committed before its first input.
    await_idle_refreshes(period)
    samples, repaints = editing(channel, receive, hz)
    check_edit(317)
    return {"refresh_ns": period, "samples": samples, "repaints": repaints}


def editing(channel, receive, hz):
    # Append rows only when feedback confirms a frame containing the edit.
    # One cumulative image can prove several edits after discarded commits.
    inputs = []
    rows = []
    # Every presented frame's refresh, latch (repaint entry), presentation,
    # Weston's scheduled repaint and intended presentation, and the refresh's
    # expiration: the deadline evidence that attributes a missed refresh.
    repaints = []
    deadline = time.monotonic() + 12
    channel.sendall(b"R")
    while len(rows) < 300:
        event, row = receive()
        if time.monotonic() > deadline:
            raise RuntimeError("incomplete edit stream")
        if event == "input":
            seq, start, target, tick, _, _ = row
            if (
                seq != 18 + len(inputs)
                or target > tick + 1
                or (inputs and (start <= inputs[-1][0] or target != inputs[-1][1] + 1))
            ):
                raise RuntimeError("input sequence or deadline changed")
            inputs.append((start, target))
            continue
        if event != "presented":
            raise RuntimeError("unexpected event during editing")
        outcome, visible, commit, presented, refresh, msc, _, latch, scheduled, intended, grid = row
        if not inputs or commit < inputs[0][0]:
            continue
        if (
            latch < commit
            or scheduled >= intended
            or presented < grid
            or (repaints and (msc <= repaints[-1][0] or latch < repaints[-1][1]))
        ):
            raise RuntimeError("repaint latch out of order")
        repaints.append([msc, latch, presented, scheduled, intended, grid])
        if (
            not len(rows) <= visible <= outcome - 17 <= len(inputs)
            or presented <= commit
            or refresh != 1_000_000_000 // hz
            or (
                rows
                and (
                    commit < rows[-1][2]
                    or presented < rows[-1][3]
                    or msc < rows[-1][5]
                    or (msc == rows[-1][5]) != (presented == rows[-1][3])
                )
            )
        ):
            raise RuntimeError(
                f"unverified presentation: inputs={len(inputs)}, outcomes={outcome - 17}, visible={visible}, confirmed={len(rows)}, msc={msc}"
            )
        for index in range(len(rows), visible):
            start, target = inputs[index]
            if commit < start or msc < target:
                raise RuntimeError("presentation predates edit")
            rows.append([index, start, commit, presented, target, msc, index])
    if (
        len(inputs) != 300
        or abs(inputs[-1][0] - inputs[0][0] - 299 * refresh) > 2 * refresh
    ):
        raise RuntimeError("input span outside two refresh periods")
    return rows, repaints


def probe(
    root,
    nina,
    hz,
    weston_build,
    *,
    controls=False,
    work="editing",
    profile="clean",
    motion="off",
):
    navigation = work in ("scrolling", "completion")
    if not navigation and work not in ("editing", "split"):
        raise RuntimeError(f"unverified workload: {work}")
    policy = {"off": "none", "on": "full"}[motion]
    # No inherited display, bus, activation services, user config or editor endpoint.
    env = {
        "PATH": "/usr/bin",
        "HOME": str(root),
        "XDG_RUNTIME_DIR": str(root),
        "XDG_SESSION_TYPE": "wayland",
        "WAYLAND_DISPLAY": "probe",
        "LANG": "C.UTF-8",
        "DBUS_SESSION_BUS_ADDRESS": f"unix:path={root}/bus",
    }
    config = root / "bus.conf"
    config.write_text(f"""<busconfig><type>session</type><listen>unix:path={root}/bus</listen>
        <policy context="default"><allow send_destination="*"/><allow receive_sender="*"/>
        <allow own="*"/></policy></busconfig>""")
    (root / "events").mkdir()
    args = [nina, "--motion", policy, *nvim_args(root, profile, work)]
    resolved = sp.check_output([*args, "--print-config"], cwd=root, env=env, text=True)
    if f"motion = {policy} [source: cli]" not in resolved.splitlines():
        raise RuntimeError("motion policy not verified")
    applied = root / "events/applied"
    applied.touch(exist_ok=False)
    parent, child = socket.socketpair()
    parent.settimeout(6)
    nina_proc = weston = bus = None
    try:
        bus = sp.Popen(
            ["dbus-daemon", "--nofork", "--print-address", f"--config-file={config}"],
            start_new_session=True,
            env=env,
            stdout=sp.PIPE,
        )
        if not bus.stdout.readline():
            raise RuntimeError("private bus failed")
        with applied.open("rb") as markers:
            weston = sp.Popen(
                [
                    weston_build / "frontend/weston",
                    "--no-config",
                    "--backend=headless",
                    "--renderer=gl",
                    "--fake-seat",
                    "--shell=kiosk-shell.so",
                    "--socket=probe",
                    "--idle-time=0",
                    f"--log={root}/weston.log",
                    "--width=1200",
                    "--height=760",
                    f"--refresh-rate={hz * 1000}",
                    f"--modules={root.parent}/probe.so",
                ],
                cwd=root,
                start_new_session=True,
                pass_fds=(child.fileno(), markers.fileno()),
                stderr=sp.DEVNULL,
                env=dict(
                    env,
                    PROBE_FD=str(child.fileno()),
                    APPLIED_FD=str(markers.fileno()),
                    WESTON_MODULE_MAP=module_map(weston_build),
                    **({"PROBE_NAVIGATION": work} if navigation else {}),
                ),
            )
        child.close()
        with parent.makefile("r") as stream:
            if (
                stream.readline() != "ready\n"
                or "Using GL renderer" not in (root / "weston.log").read_text()
            ):
                raise RuntimeError("headless GL module failed")
            verify_runtime(weston_build, weston.pid)
            nina_proc = sp.Popen(
                args,
                cwd=root,
                start_new_session=True,
                env=dict(
                    env,
                    LD_PRELOAD=str(root.parent / "client.so"),
                    PROBE_APPLIED=str(applied),
                    PROBE_WORK=work,
                    PROBE_PROFILE=profile,
                ),
                stdout=sp.DEVNULL,
                stderr=sp.DEVNULL,
            )
            result = exercise(
                parent, stream, applied, nina_proc, hz, controls, navigation
            )
            if any(p.poll() is not None for p in (nina_proc, weston, bus)):
                raise RuntimeError("private session exited during capture")
            settings = json.loads(applied.with_suffix(".settings").read_text())
            if (
                settings["profile"] != profile
                or settings["work"] != work
                or settings["ui2"] is not True
            ):
                raise RuntimeError("wrong active fixture or editor profile")
            result.update(settings=settings, motion=policy)
            return result
    finally:
        parent.close()
        child.close()
        stop(nina_proc)
        stop(weston)
        stop(bus)


def terminate(signum, frame):
    # Unwind the private process groups on cancellation as well as on errors.
    raise SystemExit(128 + signum)


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, terminate)
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        src, weston_build = build_weston(root)
        build(root, src, weston_build)
        for rate in sys.argv[2:]:
            if progress := os.environ.get("PI_LOOP_GATE_PROGRESS"):
                Path(progress).write_text(
                    json.dumps(
                        {
                            "activity": f"Checking Weston GL presentation at {int(rate)} Hz",
                            "current": 0,
                            "total": 32,
                        }
                    )
                )
            for controls in (True, False):
                with tempfile.TemporaryDirectory(dir=root) as run:
                    result = probe(
                        Path(run),
                        Path(sys.argv[1]).resolve(),
                        int(rate),
                        weston_build,
                        controls=controls,
                    )
                    print(json.dumps(result), flush=True)
