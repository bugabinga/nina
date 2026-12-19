"""Foreign CPU: user-space CPU used by programs outside this collector's tree.

Timing results are only comparable on a quiet machine. Another agent, a build,
speech synthesis or an animated browser tab can push a frame past a 144 Hz
deadline for either build.

Foreign user time = Δ(system user+nice time from /proc/stat)
                  − Δ(own tree: utime + cutime of every live process in it).
/proc/stat includes processes that started and exited inside the window.
Kernel, IRQ and softirq time, which our own rendering causes, is not counted.
The collector is a child subreaper, so orphaned descendants stay in the tree
and are reaped into it rather than into init.
"""

import ctypes
import os
import threading
import time
from pathlib import Path

TICK = os.sysconf("SC_CLK_TCK")
# Peak foreign user-space cores tolerated in any 1 s window. Measured on the
# development desktop: left alone with one busy browser tab, 1 s windows had
# p50 0.25, p99 0.55 and 1 of 459 over 0.75; with other agents working, 102 of
# 286 exceeded 0.75. This separates those states; it is not a measured
# threshold of harm, so every pair records its load.
LIMIT = 0.75
INTERVAL = 1.0
PR_SET_CHILD_SUBREAPER = 36


class MachineBusy(Exception):
    """Other programs used too much CPU to measure; not a product failure."""


def become_subreaper():
    libc = ctypes.CDLL(None, use_errno=True)
    if libc.prctl(PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) != 0:
        raise OSError(ctypes.get_errno(), "prctl(PR_SET_CHILD_SUBREAPER)")


def _system_user():
    with open("/proc/stat") as f:
        cpu = f.readline().split()
    return int(cpu[1]) + int(cpu[2])  # user + nice, USER_HZ ticks


def _program(pid, comm):
    # Browsers name processes after threads ("MainThread", "Isolated Web Co");
    # people know the program: name it after the executable when readable.
    # Processes may rewrite argv, so use the executable they run.
    try:
        return Path(os.readlink(f"/proc/{pid}/exe")).name.removesuffix(" (deleted)") or comm
    except OSError:
        return comm


def _stat(pid):
    raw = Path(f"/proc/{pid}/stat").read_text()
    comm = raw[raw.index("(") + 1 : raw.rindex(")")]
    fields = raw[raw.rindex(")") + 2 :].split()
    # fields[0] is state (stat field 3), so field n is fields[n - 3].
    return int(fields[1]), _program(pid, comm), int(fields[11]), int(fields[13])  # ppid, program, utime, cutime


def _snapshot(own):
    """System user ticks, own-tree user ticks and per-pid user ticks for naming."""
    system = _system_user()
    processes = {}
    for entry in os.scandir("/proc"):
        if entry.name.isdigit():
            try:
                processes[int(entry.name)] = _stat(entry.name)
            except (OSError, ValueError):
                pass
    tree = {own}
    grew = True
    while grew:
        grew = False
        for pid, (ppid, *_rest) in processes.items():
            if ppid in tree and pid not in tree:
                tree.add(pid)
                grew = True
    own_ticks = sum(processes[p][2] + processes[p][3] for p in tree if p in processes)
    others = {pid: (p[1], p[2]) for pid, p in processes.items() if pid not in tree}
    return system, own_ticks, others


def _top(before, after, elapsed):
    by_name = {}
    for pid, (comm, ticks) in after.items():
        old = before.get(pid)
        used = ticks - old[1] if old and old[0] == comm else ticks
        if used > 0:
            by_name[comm] = by_name.get(comm, 0) + used / TICK / elapsed
    return sorted(by_name.items(), key=lambda item: -item[1])[:3]


def describe(top):
    return ", ".join(f"{name} {share * 100:.0f}%" for name, share in top) or "unnamed short-lived programs"


class Meter:
    """Samples foreign user CPU every INTERVAL; `stop()` gives peak, mean and top."""

    def __init__(self, own=None):
        self.own = own or os.getpid()
        self.done = threading.Event()

    def start(self):
        self.began = time.monotonic()
        self.first = _snapshot(self.own)
        self.peak = (0.0, [])
        self.thread = threading.Thread(target=self._run, daemon=True)
        self.thread.start()

    def _run(self):
        previous, at = self.first, self.began
        while not self.done.wait(INTERVAL):
            current, now = _snapshot(self.own), time.monotonic()
            load = self._load(previous, current, now - at)
            if load > self.peak[0]:
                self.peak = (load, _top(previous[2], current[2], now - at))
            previous, at = current, now

    @staticmethod
    def _load(a, b, elapsed):
        foreign = (b[0] - a[0]) - (b[1] - a[1])
        return max(foreign, 0) / TICK / max(elapsed, 1e-3)

    def stop(self):
        self.done.set()
        self.thread.join()
        last, now = _snapshot(self.own), time.monotonic()
        mean = self._load(self.first, last, now - self.began)
        return {"peak": round(self.peak[0], 3), "mean": round(mean, 3), "top": self.peak[1]}


def wait_until_quiet(status, deadline_s=900):
    """Block until foreign load stays under LIMIT for one window."""
    give_up = time.monotonic() + deadline_s
    while True:
        meter = Meter()
        meter.start()
        time.sleep(INTERVAL * 1.05)
        load = meter.stop()
        if load["peak"] <= LIMIT:
            return load
        if time.monotonic() > give_up:
            raise MachineBusy(
                f"machine busy for {deadline_s / 60:g} min: {describe(load['top'])}"
            )
        status["activity"] = f"Waiting for a quiet machine: {describe(load['top'])}"
