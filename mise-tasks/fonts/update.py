#!/usr/bin/env python
#MISE description="Verify the latest stable Nugu release and update Nina's pin and notices"

import hashlib
import json
import os
import sys
import urllib.request
from pathlib import Path
from zipfile import ZipFile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import fonts


def report(current, pin, changes):
    before, after = current["inventory"], pin["inventory"]
    print(f"### Nugu {current['version']} → {pin['version']}\n")
    print("| Upstream inventory | Previous | Proposed | Change |")
    print("|---|---:|---:|---:|")
    for key, title in [("archive_bytes", "Archive"), ("ttf_bytes", "Archive TTFs")]:
        old, new = before[key], after[key]
        print(f"| {title} | {old / 2**20:.1f} MiB | {new / 2**20:.1f} MiB | {new / old - 1:+.1%} |")
    for title, old, new in [("Desktop faces", before["desktop_faces"], after["desktop_faces"]),
                            ("Licenses", len(before["licenses"]), len(after["licenses"]))]:
        print(f"| {title} | {old} | {new} | {new - old:+d} |")
    print("\nVerified archive SHA-256 and font manifest.\n")
    for title, names in [("Added", set(after["licenses"]) - set(before["licenses"])),
                         ("Removed", set(before["licenses"]) - set(after["licenses"])),
                         ("Changed", {p.name for p in changes} & set(before["licenses"]))]:
        if names:
            print(f"- {title}: {', '.join(sorted(names))}")


def update(latest, pending=None):
    current = json.loads(fonts.PIN.read_text())
    version = latest["version"]
    if fonts.version(version) < fonts.version(current["version"]):
        raise ValueError("Refusing a Nugu downgrade")
    artifact = latest["files"][f"nugu-font-{version}.zip"]
    pin = {"version": version, "commit": latest["commit"], "sha256": artifact["sha256"]}
    _, url = fonts.location(pin)
    if artifact["url"] != url:
        raise ValueError("Unexpected Nugu archive URL")
    if version == current["version"]:
        if any(current[key] != value for key, value in pin.items()):
            raise ValueError("Published Nugu release changed under the same version")
        print(f"Nugu {version} already pinned")
        return

    if pending:
        print(f"Nugu {version} available. Review pending update: {pending}")
        return

    archive = fonts.bootstrap(pin)
    with ZipFile(archive) as release:
        changes = fonts.notices(release)
        pin["inventory"] = fonts.inventory(release)
        manifest = json.loads(release.read("manifest.json"))
        files = [n for n in release.namelist() if n.endswith((".ttf", ".otf", ".woff2"))]
        if not any(n.endswith(".ttf") for n in files) or sorted(files) != sorted(manifest):
            raise ValueError("Incomplete Nugu font inventory")
        for name, face in manifest.items():
            with release.open(name) as source:
                if hashlib.file_digest(source, "sha256").hexdigest() != face["sha256"]:
                    raise ValueError(f"Nugu manifest mismatch: {name}")

    report(current, pin, changes)
    for path, content in changes.items():
        path.write_bytes(content)
    fonts.PIN.write_text(json.dumps(pin, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    if os.environ.get("CARGO_NET_OFFLINE") == "true":
        sys.exit("Updating the Nugu pin requires network access")
    with urllib.request.urlopen(f"{fonts.REGISTRY}/latest.json", timeout=30) as response:
        update(json.load(response), os.environ.get("NUGU_PENDING_PR"))
