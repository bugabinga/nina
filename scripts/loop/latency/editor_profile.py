"""Launch only the editor in a read-only sandbox for the personal profile."""

import shlex
from pathlib import Path

FIXTURE = Path(__file__).with_name("fixture.lua").resolve()


def nvim_args(root, profile, work):
    if profile == "clean":
        return [
            "--nvim",
            "/usr/bin/nvim",
            "--nvim-arg=--clean",
            "--nvim-arg=-u",
            f"--nvim-arg={FIXTURE}",
        ]
    if profile != "bugabinga":
        raise ValueError("unknown editor profile")
    home = Path.home()
    config = home / ".config/nvim"
    site = home / ".local/share/nvim/site"
    if not (config / "init.lua").is_file() or not (site / "pack").is_dir():
        raise RuntimeError("missing profile or installed packages")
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
        "--ro-bind",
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
        "/usr/bin/nvim",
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
