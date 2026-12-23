#!/usr/bin/env python
#MISE description="Build, verify and zip Nina for the current native release target"

import argparse
import json
import os
import platform
import shutil
import subprocess
import tempfile
import tomllib
from pathlib import Path
from zipfile import ZIP_DEFLATED, ZipFile

ROOT = Path(__file__).resolve().parents[1]
TARGETS = {
    ("Linux", "x86_64"): ("linux-x86_64", "x86_64-unknown-linux-gnu"),
    ("Darwin", "arm64"): ("macos-aarch64", "aarch64-apple-darwin"),
    ("Windows", "AMD64"): ("windows-x86_64", "x86_64-pc-windows-msvc"),
}
HELP = Path("share/nina/help")
MAN = Path("share/man/man1/nina.1")
LICENSES = (
    ROOT / "LICENSE",
    ROOT / "crates/nina-gpui/fonts/nugu/IBM-Plex.txt",
    ROOT / "crates/nina-gpui/fonts/nugu/OFL-1.1.txt",
    ROOT / "crates/nina-gpui/fonts/nugu/Code-icons.txt",
    ROOT / "crates/nina-gpui/fonts/nugu/NotoMath.txt",
    ROOT / "crates/nina-gpui/fonts/SymbolsNerdFontMono-LICENSE",
)


def bundle(archive, binary, manual, system):
    help_dir = manual / HELP
    if not (help_dir / "index.html").is_file():
        raise ValueError(f"missing manual index: {help_dir / 'index.html'}")
    help_files = sorted(path for path in help_dir.rglob("*") if path.is_file())
    if not any(path.suffix.lower() not in (".html", ".htm") for path in help_files):
        raise ValueError(f"missing manual assets: {help_dir}")
    files = [(path, path.relative_to(manual).as_posix()) for path in help_files]
    if system != "Windows":
        files.append((manual / MAN, MAN.as_posix()))
    if system == "Linux":
        files.append((ROOT / "assets/linux/nina.desktop", "share/applications/nina.desktop"))
        files.append((ROOT / "assets/brand/docs/seal.svg", "share/icons/hicolor/scalable/apps/nina.svg"))
    files.extend((path, f"licenses/{path.name}") for path in LICENSES)
    files.append((binary, f"bin/{binary.name}"))
    with ZipFile(archive, "w", ZIP_DEFLATED) as output:
        for path, name in files:
            output.write(path, name)


def extract(archive, install, windows):
    install.mkdir()
    if windows:
        with ZipFile(archive) as source:
            source.extractall(install)
    else:
        # Exercise a normal Unix extractor so missing execute bits cannot be masked.
        subprocess.run(["unzip", "-q", archive, "-d", install], check=True)


def verify(archive, scratch, version, windows):
    install = scratch / "fresh install"
    extract(archive, install, windows)
    home = scratch / "fresh home"
    home.mkdir()
    config = scratch / "fresh config"
    env = {
        "PATH": "",
        "HOME": str(home),
        "USERPROFILE": str(home),
        "XDG_CONFIG_HOME": str(config),
        "APPDATA": str(config),
        "LOCALAPPDATA": str(config),
    }
    if windows:
        env["SystemRoot"] = os.environ["SystemRoot"]
    elif "LD_LIBRARY_PATH" in os.environ:
        env["LD_LIBRARY_PATH"] = os.environ["LD_LIBRARY_PATH"]
    binary = install / "bin" / ("nina.exe" if windows else "nina")
    result = subprocess.run(
        [binary, "--version"], cwd=home, env=env, capture_output=True, text=True, timeout=15,
    )
    expected = f"nina {version}\n"
    if result.returncode or result.stdout != expected or result.stderr:
        raise ValueError(
            f"{binary} --version: expected {expected!r}, got exit {result.returncode}, "
            f"stdout={result.stdout!r}, stderr={result.stderr!r}"
        )
    if config.exists() or any(home.iterdir()):
        raise ValueError(f"{binary} --version wrote into an isolated config path or home")
    print(result.stdout, end="", flush=True)

    # Exercise the documented side-by-side update with existing user files.
    previous = scratch / "previous install"
    install.rename(previous)
    files = {
        config / "nina/config.kdl": b"columns 117\n",
        config / "nvim/init.lua": b"vim.o.number = true\n",
    }
    for path, contents in files.items():
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(contents)
    previous_help = previous / HELP / "index.html"
    previous_help.write_bytes(b"previous manual")
    extract(archive, install, windows)
    report = subprocess.run(
        [binary, "--print-config"], cwd=home, env=env, capture_output=True, text=True,
        timeout=15, check=True,
    )
    if "columns = 117 [source: config-file:" not in report.stdout:
        raise ValueError("Updated installation did not load the existing Nina configuration")
    if any(path.read_bytes() != contents for path, contents in files.items()):
        raise ValueError("Update changed user configuration")
    if previous_help.read_bytes() != b"previous manual" or any(
        f"Version {version}" not in (install / HELP / topic).read_text(encoding="utf-8")
        for topic in ("index.html", "reference.html")
    ):
        raise ValueError("Side-by-side installations did not retain separate versioned manuals")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path, help="directory in which to write the verified ZIP")
    args = parser.parse_args()
    system = platform.system()
    machine = platform.machine()
    if (system, machine) not in TARGETS:
        parser.error(f"unsupported native target: {system} {machine}")
    label, target = TARGETS[system, machine]
    windows = system == "Windows"
    workspace = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]
    version = workspace["package"]["version"]
    # Release candidates must commit the synchronized Cargo.lock along with their version bump.
    lock = tomllib.loads((ROOT / "Cargo.lock").read_text(encoding="utf-8"))
    for name in ("nina", "nina-core", "nina-gpui"):
        if not any(p["name"] == name and p["version"] == version and "source" not in p for p in lock["package"]):
            raise ValueError(f"Cargo.lock does not record workspace version {version} for {name}; update and commit Cargo.lock")

    with tempfile.TemporaryDirectory(prefix="nina-package-") as temp:
        scratch = Path(temp).resolve()
        manual = scratch / "manual"
        subprocess.run(["mise", "run", "--skip-tools", "manual", manual], cwd=ROOT, check=True)
        # Resolve Cargo's target directory instead of assuming it is under the checkout.
        metadata = json.loads(subprocess.check_output(
            ["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"], cwd=ROOT,
        ))
        subprocess.run(
            ["cargo", "build", "--locked", "--release", "--target", target, "--bin", "nina"],
            cwd=ROOT, check=True,
        )
        bin_dir = Path(metadata["target_directory"]) / target / "release"
        binary = bin_dir / ("nina.exe" if windows else "nina")
        archive = scratch / f"nina-{label}.zip"
        bundle(archive, binary, manual, system)
        verify(archive, scratch, version, windows)
        # Create the output only after the actual archive passes native verification.
        args.output.mkdir(parents=True, exist_ok=True)
        output = args.output / archive.name
        shutil.copyfile(archive, output)
        print(output.resolve())


if __name__ == "__main__":
    main()
