"""Launch only the editor in a read-only sandbox for the personal profile."""

import shlex
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
import nvim_sandbox

FIXTURE = Path(__file__).with_name("fixture.lua").resolve()


def nvim_args(root, profile, work):
    if profile == "clean":
        return [
            "--nvim",
            nvim_sandbox.executable(),
            "--nvim-arg=--clean",
            "--nvim-arg=-u",
            f"--nvim-arg={FIXTURE}",
        ]
    if profile != "bugabinga":
        raise ValueError("unknown editor profile")
    home = Path.home()
    config = home / ".config/nvim"
    site = home / ".local/share/nvim/site"
    if not config.is_dir():
        raise RuntimeError("missing Nvim config directory")
    # Same isolation boundary as qa:explore. No host sockets, writable home,
    # sessions, network, or inherited editor environment in personal Nvim.
    command = [
        "/usr/bin/bwrap",
        "--unshare-all",
        "--unshare-user",
        "--disable-userns",
        "--die-with-parent",
        "--new-session",
        "--clearenv",
        "--setenv",
        "HOME",
        str(home),
        "--setenv",
        "PATH",
        "/usr/bin:/bin",
        "--setenv",
        "LANG",
        "C.UTF-8",
        "--setenv",
        "PROBE_APPLIED",
        "/run/probe/applied",
        "--setenv",
        "PROBE_PROFILE",
        profile,
        "--setenv",
        "PROBE_WORK",
        work,
        "--ro-bind",
        "/usr",
        "/usr",
        "--symlink",
        "usr/bin",
        "/bin",
        "--symlink",
        "usr/lib",
        "/lib",
        "--symlink",
        "usr/lib",
        "/lib64",
        "--proc",
        "/proc",
        "--dev",
        "/dev",
        "--tmpfs",
        "/tmp",
        "--ro-bind",
        str(config.resolve()),
        str(config),
        "--ro-bind-try",
        str(site.resolve()),
        str(site),
        "--ro-bind",
        str(FIXTURE),
        "/run/fixture.lua",
        "--bind",
        str(root / "events"),
        "/run/probe",
        "--chdir",
        "/tmp",
        *nvim_sandbox.sandbox_editor(),
    ]
    wrapper = root / "nvim-profile"
    wrapper.write_text("#!/bin/sh\nexec " + shlex.join(command) + ' "$@"\n')
    wrapper.chmod(0o700)
    return [
        "--nvim",
        str(wrapper),
        "--nvim-arg=--cmd",
        "--nvim-arg=luafile /run/fixture.lua",
    ]
