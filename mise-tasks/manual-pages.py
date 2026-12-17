#!/usr/bin/env python
#MISE description="Replace help/ in a disposable Pages checkout with the manual from a release checkout"

import argparse
import shutil
import subprocess
import tempfile
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description="Refresh only the generated Pages manual.")
    parser.add_argument("release", type=Path, help="checkout of the published release tag")
    parser.add_argument("site", type=Path, help="disposable checkout of the Pages branch")
    args = parser.parse_args()

    site = args.site.resolve(strict=True)
    if not (site / "index.html").is_file() or not (site / ".nojekyll").is_file():
        parser.error("expected an existing Pages landing site with .nojekyll")
    help_dir = site / "help"
    if help_dir.is_symlink() or (help_dir.exists() and not help_dir.is_dir()):
        parser.error("expected Pages help/ to be a directory")

    generator = args.release.resolve(strict=True) / "mise-tasks/manual.py"
    with tempfile.TemporaryDirectory(prefix="nina-pages-") as temp:
        prefix = Path(temp).resolve()
        subprocess.run(["mise", "run", "--skip-tools", generator, prefix], check=True)
        generated = prefix / "share/nina/help"
        if not (generated / "index.html").is_file():
            parser.error("release did not generate help/index.html")
        if help_dir.exists():
            shutil.rmtree(help_dir)
        shutil.copytree(generated, help_dir)


if __name__ == "__main__":
    main()
