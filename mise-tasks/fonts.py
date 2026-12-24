#!/usr/bin/env python
#MISE description="Cache the pinned Nugu release for offline Nina builds (no font installation)"

import hashlib
import http.client
import json
import os
import re
import shutil
import sys
import tempfile
import urllib.error
import urllib.request
from pathlib import Path
from zipfile import ZipFile

ROOT = Path(__file__).resolve().parents[1]
NOTICES = ROOT / "crates/nina-gpui/fonts/nugu"
PIN = NOTICES / "pin.json"
REGISTRY = "https://pkg.bugabinga.net/releases/nugu-font"


def version(value):
    if not re.fullmatch(r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}", value):
        raise ValueError(f"Expected a stable Nugu version, got {value!r}")
    return tuple(map(int, value.split(".")))


def location(pin):
    version(pin["version"])
    if not re.fullmatch("[0-9a-f]{40}", pin["commit"]) or not re.fullmatch("[0-9a-f]{64}", pin["sha256"]):
        raise ValueError("Invalid Nugu commit or SHA-256")
    archive = ROOT / f"target/nugu-font-{pin['version']}.zip"
    return archive, f"{REGISTRY}/{pin['commit']}/{archive.name}"


def verify(path, expected):
    with path.open("rb") as source:
        digest = hashlib.file_digest(source, "sha256").hexdigest()
        if digest != expected:
            raise ValueError(f"Nugu SHA-256 mismatch: {path} ({path.stat().st_size} bytes, got {digest}, expected {expected})")


def download(url, path, size):
    # A bounded read can return EOF without raising IncompleteRead. Only resume
    # within this temporary download, never append to a cached file.
    offset = 0
    attempts = 3
    for attempt in range(1, attempts + 1):
        request = urllib.request.Request(url)
        if offset:
            request.add_header("Range", f"bytes={offset}-")
        try:
            with urllib.request.urlopen(request, timeout=120) as source:
                if source.status == 200:
                    # No range support: the response replaces the prefix.
                    offset = 0
                    if size is None and source.headers.get("Content-Length"):
                        size = int(source.headers["Content-Length"])
                elif (source.status != 206 or not offset
                      or source.headers.get("Content-Range") != f"bytes {offset}-{size - 1}/{size}"):
                    raise ValueError(f"Unexpected Nugu response at byte {offset}: HTTP {source.status}")
                with path.open("ab" if offset else "wb") as dest:
                    shutil.copyfileobj(source, dest)
        except urllib.error.HTTPError as error:
            error.close()
            if error.code not in (502, 503, 504) or attempt == attempts:
                raise
        except (ConnectionError, TimeoutError, http.client.IncompleteRead, urllib.error.URLError) as error:
            if attempt == attempts or (isinstance(error, urllib.error.URLError)
                                       and not isinstance(error.reason, (ConnectionError, TimeoutError))):
                raise
        else:
            if size is None or path.stat().st_size >= size:
                return  # Verify the full SHA-256 once, outside the retry loop.
        offset = path.stat().st_size if size is not None and path.exists() else 0
        if attempt < attempts:
            print(f"Nugu transfer interrupted; retrying from byte {offset} of {size or 'unknown'}", file=sys.stderr)
    raise ValueError(f"Incomplete Nugu download: {offset} of {size} bytes")


def bootstrap(pin):
    archive, url = location(pin)
    if archive.exists():
        verify(archive, pin["sha256"])
        return archive
    if os.environ.get("CARGO_NET_OFFLINE") == "true":
        raise FileNotFoundError(f"Missing {archive}; run `mise run fonts` online first")
    archive.parent.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=archive.parent) as temp:
        path = Path(temp) / archive.name
        download(url, path, pin.get("inventory", {}).get("archive_bytes"))
        verify(path, pin["sha256"])
        path.replace(archive)
    return archive


def inventory(release):
    faces = [entry for entry in release.infolist() if entry.filename.endswith(".ttf")]
    return {
        "archive_bytes": Path(release.filename).stat().st_size,
        "ttf_bytes": sum(entry.file_size for entry in faces),
        "desktop_faces": len(faces),
        "licenses": sorted(n.removeprefix("LICENSES/") for n in release.namelist() if n.startswith("LICENSES/")),
    }


def notices(release):
    files = {f"LICENSES/{path.name}": path for path in NOTICES.glob("*.txt")}
    if sorted(n for n in release.namelist() if n.startswith("LICENSES/")) != sorted(files):
        changed = set(release.namelist()) ^ set(files)
        names = sorted(n for n in changed if n.startswith("LICENSES/"))
        raise ValueError(f"Nugu license inventory changed: {names}; review packaging and --font-licenses")
    result = {}
    for name, path in files.items():
        content = release.read(name)
        if not content.strip():
            raise ValueError(f"Empty Nugu notice: {name}")
        if content.split() != path.read_bytes().split():
            result[path] = content
    return result


def embed(archive, out, pin):
    with ZipFile(archive) as release, (out / "nugu.bin").open("wb") as data:
        if inventory(release) != pin["inventory"]:
            raise ValueError("Nugu archive does not match the pinned inventory")
        if stale := notices(release):
            raise ValueError(f"Stale Nugu notices: {list(stale)}")
        manifest = json.loads(release.read("manifest.json"))
        # GPUI uses the first face in a family for explicit fallback chains.
        names = [
            "static/ttf/NuguCode-Regular.ttf",
            "static/ttf/NuguCode-Bold.ttf",
            "static/ttf/NuguCode-Italic.ttf",
            "static/ttf/NuguCode-BoldItalic.ttf",
            "static/ttf/NuguSansCondensed-Regular.ttf",
            "static/ttf/NuguSansCondensed-Bold.ttf",
        ]
        faces = []
        for name in names:
            face = manifest[name]
            if type(face["weight"]) is not int or type(face["italic"]) is not bool or not isinstance(face["family"], str):
                raise ValueError(f"Invalid Nugu face metadata: {name}")
            content = release.read(name)
            if hashlib.sha256(content).hexdigest() != face["sha256"]:
                raise ValueError(f"Nugu manifest mismatch: {name}")
            start = data.tell()
            data.write(content)
            faces.append(
                f'NuguFace {{ family: {json.dumps(face["family"])}, weight: {face["weight"]}, '
                f'italic: {json.dumps(face["italic"])}, variable: {json.dumps(bool(face["axes"]))}, '
                f'range: {start:_}..{data.tell():_} }},\n'
            )
        (out / "nugu.rs").write_text("&[\n" + "".join(faces) + "]\n", encoding="utf-8")

        # Only Linux renderer tests include these stand-ins for user-installed fonts.
        if os.environ.get("CARGO_CFG_TARGET_OS") == "linux":
            fixtures = [
                "NuguCode-Thin", "NuguMono-Regular", "NuguMono-Italic", "NuguMono-ThinItalic",
                "NuguMono-BoldItalic", "NuguSerif-Regular", "NuguSerif-Bold", "NuguSans-Regular",
                "NuguSans-BoldItalic", "NuguSansArabic-Regular", "NuguSansHebrew-Regular",
            ]
            for fixture in fixtures:
                (out / f"{fixture}.ttf").write_bytes(release.read(f"static/ttf/{fixture}.ttf"))
            (out / "test-fonts.rs").write_text(
                "&[\n" + "".join(f'include_bytes!("{f}.ttf") as &[u8],\n' for f in fixtures) + "]\n",
                encoding="utf-8",
            )
            (out / "NuguCodeVar-Roman.ttf").write_bytes(release.read("variable/NuguCodeVar-Roman.ttf"))


if __name__ == "__main__":
    pin = json.loads(PIN.read_text())
    archive = bootstrap(pin)
    if sys.argv[1:] == ["--embed"]:
        print(f"cargo::rerun-if-changed={archive}")
        embed(archive, Path(os.environ["OUT_DIR"]), pin)
    print(f"Verified {archive}")
