"""Capture a settled compositor frame at an opt-in native gate checkpoint."""

import os
import subprocess as sp
import tempfile
import time
from pathlib import Path


def checkpoint(name, *, replay_step=None):
    runtime = os.environ.get("NINA_UI_FRAME_RUNTIME")
    if not runtime:
        return
    output = Path(os.environ["NINA_UI_EVIDENCE"])
    target = output / f"{os.environ['NINA_UI_FRAME_CASE']}--{name}.png"
    env = dict(os.environ, XDG_RUNTIME_DIR=runtime, WAYLAND_DISPLAY="probe")
    env.pop("WAYLAND_SOCKET", None)
    env.pop("DISPLAY", None)
    # A fresh AT-SPI snapshot can precede the matching compositor commit.
    time.sleep(0.6)
    with tempfile.TemporaryDirectory(dir=output) as temp:
        sp.run(
            ["weston-screenshooter"],
            cwd=temp,
            env=env,
            stdout=sp.DEVNULL,
            stderr=sp.DEVNULL,
            check=True,
            timeout=5,
        )
        (png,) = Path(temp).glob("wayland-screenshot*.png")
        png.rename(target)
    if replay_step is not None:
        target.with_suffix(".step").write_text(f"{replay_step}\n", encoding="ascii")
