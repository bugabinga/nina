#!/usr/bin/env python
#MISE description="Check packaged layout with a stub manual and stub binaries"

import runpy
import tempfile
import unittest
from pathlib import Path
from zipfile import ZipFile

PACKAGE = Path(__file__).resolve().parents[1] / "mise-tasks/package.py"
bundle = runpy.run_path(str(PACKAGE))["bundle"]


class BundleTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="nina-package-test-")
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.archive = self.root / "nina.zip"
        self.manual = self.root / "manual"
        self.manual_files = {
            "share/nina/help/index.html": b'<img src="assets/boxes.svg">',
            "share/nina/help/assets/boxes.svg": b'<svg xmlns="http://www.w3.org/2000/svg"/>',
            "share/nina/help/topics/installation.html": b"<h1>Install Nina</h1>",
            "share/man/man1/nina.1": b".TH NINA 1",
        }
        for path, contents in self.manual_files.items():
            dest = self.manual / path
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_bytes(contents)
        (self.manual / "unrelated.txt").touch()

    def binaries(self, windows):
        binaries = [self.root / (name + (".exe" if windows else "")) for name in ("nina", "nina-gpui")]
        for path in binaries:
            path.write_bytes(b"stub binary")
            path.chmod(0o755)
        return binaries

    def test_extractable_layout(self):
        for windows in (False, True):
            with self.subTest(windows=windows):
                binaries = self.binaries(windows)
                bundle(self.archive, binaries, self.manual, windows)
                expected = self.manual_files.copy()
                if windows:
                    del expected["share/man/man1/nina.1"]
                with ZipFile(self.archive) as source:
                    self.assertCountEqual(source.namelist(), [
                        *expected,
                        *(f"bin/{path.name}" for path in binaries),
                        "licenses/LICENSE",
                        "licenses/JetBrainsMono-LICENSE",
                        "licenses/SymbolsNerdFontMono-LICENSE",
                    ])
                    for entry, content in expected.items():
                        self.assertEqual(source.read(entry), content)

    def test_incomplete_manual_cannot_be_packaged(self):
        (self.manual / "share/nina/help/assets/boxes.svg").unlink()
        with self.assertRaisesRegex(ValueError, "missing manual assets"):
            bundle(self.archive, self.binaries(False), self.manual, False)
        self.assertFalse(self.archive.exists())


if __name__ == "__main__":
    unittest.main()
