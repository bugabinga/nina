"""Build only the private Weston frontend, headless output, GL renderer and kiosk shell."""

import hashlib
import os
import shutil
import subprocess as sp
import tarfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
VERSION = "15.0.1"
ARCHIVE = f"weston-{VERSION}.tar.xz"
URL = f"https://gitlab.freedesktop.org/wayland/weston/-/releases/{VERSION}/downloads/{ARCHIVE}"
# Independently checked against Arch Linux's weston 15.0.1-3 PKGBUILD.
SOURCE_SHA256 = "551d039bfb0c837ba5a4d027cdb8ee16bded0eedb789821f8025d8a64b791f6d"
MODULES = [
    "libweston/backend-headless/headless-backend.so",
    "libweston/renderer-gl/gl-renderer.so",
    "kiosk-shell/kiosk-shell.so",
]


def build_weston(root):
    archive = root / ARCHIVE
    if local := os.environ.get("NINA_WESTON_ARCHIVE"):
        shutil.copyfile(local, archive)
    else:
        sp.run(
            [
                "curl",
                "-q",
                "--fail",
                "--silent",
                "--show-error",
                "--location",
                "--proto",
                "=https",
                "--max-time",
                "60",
                "--max-filesize",
                "4000000",
                "--output",
                archive,
                URL,
            ],
            check=True,
        )
    if hashlib.sha256(archive.read_bytes()).hexdigest() != SOURCE_SHA256:
        raise RuntimeError("Weston source archive SHA-256 mismatch")
    with tarfile.open(archive, "r:xz") as source:
        source.extractall(root, filter="data")
    src = root / f"weston-{VERSION}"
    backend = src / "libweston/backend-headless"
    for header in ["refresh.h", "refresh-backend.h"]:
        shutil.copyfile(HERE / header, backend / header)
    sp.run(
        ["patch", "--batch", "--fuzz=0", "headless.c"],
        # Keep upstream indentation byte-exact without literal tabs in the fixture.
        input=(HERE / "headless.patch").read_bytes().replace(b"\\t", b"\t"),
        cwd=backend,
        check=True,
        stdout=sp.DEVNULL,
    )
    build = root / "build"
    disabled = [
        "backend-drm",
        "backend-pipewire",
        "backend-rdp",
        "backend-vnc",
        "backend-wayland",
        "backend-x11",
        "renderer-vulkan",
        "xwayland",
        "systemd",
        "remoting",
        "pipewire",
        "shell-desktop",
        "shell-ivi",
        "shell-lua",
        "color-management-lcms",
        "demo-clients",
        "tests",
        "wcap-decode",
    ]
    sp.run(
        [
            "meson",
            "setup",
            "--wrap-mode=nodownload",
            "--buildtype=release",
            "-Dbackend-default=headless",
            "-Dsimple-clients=",
            "-Dtools=",
            *(f"-D{option}=false" for option in disabled),
            build,
            src,
        ],
        check=True,
        stdout=sp.DEVNULL,
    )
    sp.run(
        ["ninja", "-j3", "-C", build, "frontend/weston", *MODULES],
        check=True,
        stdout=sp.DEVNULL,
    )
    return src, build


def module_map(build):
    return ";".join(f"{Path(name).name}={build / name}" for name in MODULES)


def verify_runtime(build, pid):
    # Reject system fallback even if it happens to be the same version.
    paths = {
        line.split(maxsplit=5)[-1]
        for line in Path(f"/proc/{pid}/maps").read_text().splitlines()
    }
    for name in [
        "frontend/weston",
        "frontend/libexec_weston.so",
        "libweston/libweston-15.so",
        *MODULES,
    ]:
        if str((build / name).resolve(strict=True)) not in paths:
            raise RuntimeError(f"private Weston component not loaded: {name}")
