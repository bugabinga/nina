#!/usr/bin/env python
#MISE description="Cache the pinned Nugu release for offline Nina builds (no font installation)"

import hashlib
import json
import os
import shutil
import sys
import tempfile
import urllib.request
from pathlib import Path
from zipfile import ZipFile

ROOT = Path(__file__).resolve().parents[1]
NOTICES = ROOT / "crates/nina-gpui/fonts/nugu"
ARCHIVE = ROOT / "target/nugu-font-0.2.0.zip"
URL = f"https://pkg.bugabinga.net/releases/nugu-font/eb0c9b067bb78eda4f0dfd1a1102d0146c1f6db7/{ARCHIVE.name}"
SHA256 = "e08290b3f7b6dbe430834ab092be6bb319a947574d7cf61adca85b6231478370"


def verify(path):
    with path.open("rb") as source:
        digest = hashlib.file_digest(source, "sha256").hexdigest()
        if digest != SHA256:
            raise ValueError(f"Nugu SHA-256 mismatch: {path} ({path.stat().st_size} bytes, got {digest}, expected {SHA256})")


def bootstrap():
    if ARCHIVE.exists():
        verify(ARCHIVE)
        return
    if os.environ.get("CARGO_NET_OFFLINE") == "true":
        raise FileNotFoundError(f"Missing {ARCHIVE}; run `mise run fonts` online first")
    ARCHIVE.parent.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=ARCHIVE.parent) as temp:
        path = Path(temp) / ARCHIVE.name
        with urllib.request.urlopen(URL, timeout=120) as source, path.open("wb") as dest:
            shutil.copyfileobj(source, dest)
        verify(path)
        path.replace(ARCHIVE)


def embed(out):
    with ZipFile(ARCHIVE) as release, (out / "nugu.bin").open("wb") as data:
        for name in release.namelist():
            if name.startswith("LICENSES/"):
                notice = NOTICES / Path(name).name
                if release.read(name).split() != notice.read_bytes().split():
                    raise ValueError(f"Stale Nugu notice: {notice}")
        manifest = json.loads(release.read("manifest.json"))
        # GPUI uses the first face in a family for explicit fallback chains.
        names = sorted((n for n in manifest if n.endswith(".ttf")),
                       key=lambda n: (not n.endswith("-Regular.ttf"), n))
        faces = []
        for name in names:
            face = manifest[name]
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


if __name__ == "__main__":
    bootstrap()
    if sys.argv[1:] == ["--embed"]:
        print(f"cargo::rerun-if-changed={ARCHIVE}")
        embed(Path(os.environ["OUT_DIR"]))
    print(f"Verified {ARCHIVE}")
