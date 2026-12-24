#!/usr/bin/env python
#MISE description="Verify offline manual resources and the release manual overlay for Pages"

import shutil
import subprocess
import tempfile
import tomllib
from html.parser import HTMLParser
from pathlib import Path
from urllib.parse import unquote, urlsplit

ROOT = Path(__file__).resolve().parents[2]
HELP = Path("share/nina/help")
MAN = Path("share/man/man1/nina.1")


class Page(HTMLParser):
    def __init__(self, path):
        super().__init__()
        self.links = []
        self.resources = []
        self.ids = set()
        self.feed(path.read_text(encoding="utf-8"))

    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        if "id" in attrs:
            assert attrs["id"] and attrs["id"] not in self.ids, attrs["id"]
            self.ids.add(attrs["id"])
        if tag == "a":
            self.links.append(attrs["href"])
        elif tag in {"link", "img", "script"}:
            self.resources.append(attrs.get("src") or attrs["href"])


def run(task, *args, **options):
    return subprocess.run(["mise", "run", "--skip-tools", task, *args], cwd=ROOT, **options)


def main():
    version = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]
    with tempfile.TemporaryDirectory(prefix="nina manual ") as tmp:
        scratch = Path(tmp).resolve()
        prefix = scratch / "preview output"
        run("manual", prefix, check=True)
        help_dir = prefix / HELP
        pages = {path.name: Page(path) for path in help_dir.glob("*.html")}
        assert len(pages) >= 2 and "index.html" in pages and "reference.html" in pages
        for name, page in pages.items():
            assert version in (help_dir / name).read_text(encoding="utf-8"), name
            assert pages.keys() <= set(page.links), name
            for href in page.resources + page.links:
                url = urlsplit(href)
                if href in page.links and url.scheme == "https":
                    continue  # Explicit outbound links are not page dependencies.
                assert not url.scheme and not url.netloc and not url.path.startswith("/"), (name, href)
                target = (help_dir / unquote(url.path or name)).resolve()
                assert target.is_relative_to(help_dir) and target.is_file(), (name, href)
                if url.fragment:
                    assert unquote(url.fragment) in pages[target.name].ids, (name, href)
        assert version in (prefix / MAN).read_text(encoding="utf-8").replace(r"\-", "-")

        rejected = run("manual", "relative-prefix", capture_output=True, text=True)
        assert rejected.returncode and "prefix must be an absolute path" in rejected.stderr

        edit = scratch / "edited checkout"
        for file in ("Cargo.toml", "assets/brand/docs/seal.svg", "mise-tasks/manual.py"):
            target = edit / file
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(ROOT / file, target)
        shutil.copytree(ROOT / "docs/manual", edit / "docs/manual")
        reference = edit / "docs/manual/reference.toml"
        with reference.open("a", encoding="utf-8") as source:
            source.write("\n[[section]]\ntitle = 'Edited example'\nexample = '''\n"
                         ".example nina --server localhost:1234 <&>\n'''")
        run(edit / "mise-tasks/manual.py", prefix, check=True)
        html = (help_dir / "reference.html").read_text(encoding="utf-8")
        man = (prefix / MAN).read_text(encoding="utf-8")
        assert '<code>--nvim &lt;PATH&gt;</code>' in html
        assert r"\-\-nvim <PATH>" in man and "`" not in man
        assert ".example nina --server localhost:1234 &lt;&amp;&gt;" in html
        assert r"\&.example nina \-\-server localhost:1234 <&>" in man
        check_pages(scratch, edit, version)
    print("Manual: links and examples verified; Pages replaces only help/ using the release checkout.")


def check_pages(scratch, release, workspace_version):
    release_version = "9.8.7" if workspace_version != "9.8.7" else "9.8.6"
    manifest = release / "Cargo.toml"
    manifest.write_text(f'[workspace.package]\nversion = "{release_version}"\n', encoding="utf-8")

    site = scratch / "existing Pages site"
    unchanged = {
        ".nojekyll": b"",
        "index.html": b'<a href="help/">Read the manual</a>',
        "brand/social-card.png": b"landing artwork",
        "other/notes.txt": b"unrelated site asset",
    }
    for name, contents in unchanged.items():
        path = site / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(contents)
    old_help = site / "help"
    (old_help / "assets").mkdir(parents=True)
    (old_help / "index.html").write_text("old manual", encoding="utf-8")
    (old_help / "retired.html").touch()
    (old_help / "assets/retired.svg").touch()

    def files():
        return {path.relative_to(site).as_posix(): path.read_bytes() for path in site.rglob("*") if path.is_file()}

    run("manual-pages", release, site, check=True)
    assert f"Version {release_version}" in (old_help / "index.html").read_text(encoding="utf-8")
    assert "Edited example" in (old_help / "reference.html").read_text(encoding="utf-8")
    assert (old_help / "assets/seal.svg").is_file()
    after = files()
    assert not any("retired" in name for name in after), after.keys()
    assert {name: data for name, data in after.items() if not name.startswith("help/")} == unchanged

    (release / "docs/manual/index.toml").write_text("invalid TOML", encoding="utf-8")
    assert run("manual-pages", release, site, capture_output=True).returncode
    assert files() == after, "Failed generation changed the Pages checkout"


if __name__ == "__main__":
    main()
