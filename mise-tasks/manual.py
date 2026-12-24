#!/usr/bin/env python
#MISE description="Generate the offline Nina manual and Unix man page under an absolute prefix"

import argparse
import re
import shutil
import tomllib
from html import escape
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "docs/manual"
HELP = Path("share/nina/help")
MAN = Path("share/man/man1/nina.1")


def read_toml(path):
    with path.open("rb") as source:
        return tomllib.load(source)


def render_html(topics, current, version):
    topic = topics[current]
    links = []
    for slug, entry in topics.items():
        active = ' aria-current="page"' if slug == current else ""
        links.append(f'<li><a href="{slug}.html"{active}>{escape(entry["title"])}</a></li>')
    sections = []
    contents = []
    for section in topic["section"]:
        heading = escape(section["title"])
        anchor = re.sub("[^a-z0-9]+", "-", section["title"].lower()).strip("-")
        contents.append(f'<li><a href="#{anchor}">{heading}</a></li>')
        sections.append(f'<section><h2 id="{anchor}">{heading}</h2>')
        for paragraph in section.get("text", []):
            text = re.sub(r"`([^`]+)`", r"<code>\1</code>", escape(paragraph))
            sections.append(f"<p>{text}</p>")
        if example := section.get("example"):
            sections.append(f"<pre><code>{escape(example.rstrip())}</code></pre>")
        for link in section.get("link", []):
            sections.append(f'<p><a href="{escape(link["href"])}">{escape(link["label"])}</a></p>')
        if figure := section.get("figure"):
            sections.extend([
                '<figure>',
                f'<img src="assets/{escape(figure["file"])}" alt="{escape(figure["alt"])}"'
                f' width="{figure["width"]}" height="{figure["height"]}">',
                f'<figcaption>{escape(figure["caption"])}</figcaption>',
                '</figure>',
            ])
        sections.append("</section>")
    title = escape(topic["title"])
    nav = "\n".join(links)
    content = "\n".join(sections)
    outline = ""
    if len(contents) > 3:
        outline = f'<details open><summary>On this page</summary><ul>{"".join(contents)}</ul></details>'
    return f'''<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title} · Nina User Manual</title>
<link rel="stylesheet" href="assets/manual.css">
</head>
<body>
<a class="skip" href="#topic">Skip to topic</a>
<header>
<img src="assets/seal.svg" width="48" height="48" alt="">
<div><strong>Nina User Manual</strong><small>Version {escape(version)}</small></div>
</header>
<div class="layout">
<nav aria-label="Manual topics"><ul>
{nav}
</ul>
{outline}
</nav>
<main id="topic" tabindex="-1">
<h1>{title}</h1>
{content}
</main>
</div>
</body>
</html>
'''


def roff(text):
    text = text.replace("\\", r"\e").replace("-", r"\-")
    return "\n".join(r"\&" + line if line.startswith((".", "'")) else line
                     for line in text.split("\n"))


def render_man(topic, version):
    lines = [f'.TH NINA 1 "" "Nina {roff(version)}" "User Commands"']
    for section in topic["section"]:
        lines.append(f'.SH "{roff(section["title"].upper())}"')
        for index, paragraph in enumerate(section.get("text", [])):
            if index:
                lines.append(".PP")
            lines.append(roff(paragraph.replace("`", "")))
        if example := section.get("example"):
            lines.extend([".PP", ".nf", roff(example.rstrip()), ".fi"])
    return "\n".join(lines) + "\n"


def generate(prefix):
    version = read_toml(ROOT / "Cargo.toml")["workspace"]["package"]["version"]
    topics = {
        path.stem: read_toml(path)
        for path in sorted(SOURCE.glob("*.toml"), key=lambda path: (path.stem != "index", path.stem == "reference", path.stem))
    }
    help_dir = prefix / HELP
    shutil.copytree(SOURCE / "assets", help_dir / "assets", dirs_exist_ok=True)
    shutil.copyfile(ROOT / "assets/brand/docs/seal.svg", help_dir / "assets/seal.svg")
    for slug in topics:
        (help_dir / f"{slug}.html").write_text(render_html(topics, slug, version), encoding="utf-8", newline="\n")
    man = prefix / MAN
    man.parent.mkdir(parents=True, exist_ok=True)
    man.write_text(render_man(topics["reference"], version), encoding="utf-8", newline="\n")
    print(help_dir / "index.html")
    print(man)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description="Generate the offline Nina manual and Unix man page.")
    parser.add_argument("prefix", type=Path, help="absolute output directory")
    args = parser.parse_args()
    if not args.prefix.is_absolute():
        parser.error("prefix must be an absolute path")
    generate(args.prefix)
