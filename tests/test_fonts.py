#!/usr/bin/env python3
#MISE description="Check Nugu updates against a disposable registry and offline cache"

import hashlib
import json
import runpy
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from unittest.mock import patch
from zipfile import ZipFile

UPDATE = runpy.run_path(str(Path(__file__).resolve().parents[1] / "mise-tasks/fonts/update.py"))
fonts = UPDATE["fonts"]
update = UPDATE["update"]


class FontDownload(unittest.TestCase):
    def setUp(self):
        temp = self.enterContext(tempfile.TemporaryDirectory())
        self.requests = []
        self.responses = []
        requests, responses = self.requests, self.responses

        class Registry(BaseHTTPRequestHandler):
            def do_GET(self):
                requests.append(self.headers.get("Range"))
                status, content_range, body = responses.pop(0)
                self.send_response(status)
                self.send_header("Content-Length", str(8 if status == 200 else len(body)))
                if content_range:
                    self.send_header("Content-Range", content_range)
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *_):
                pass

        server = self.enterContext(HTTPServer(("127.0.0.1", 0), Registry))
        worker = threading.Thread(target=server.serve_forever, args=(0.01,))
        worker.start()
        self.addCleanup(worker.join)
        self.addCleanup(server.shutdown)
        self.enterContext(patch.multiple(fonts, ROOT=Path(temp), REGISTRY=f"http://127.0.0.1:{server.server_port}"))
        self.enterContext(patch.dict(fonts.os.environ, CARGO_NET_OFFLINE="false", no_proxy="127.0.0.1"))
        self.pin = {"version": "1.0.0", "commit": "a" * 40, "sha256": hashlib.sha256(b"abcdefgh").hexdigest()}
        self.archive = fonts.location(self.pin)[0]

    def test_short_body_resumes_without_a_pinned_size(self):
        self.responses.extend([(200, None, b"abc"), (206, "bytes 3-7/8", b"defgh")])
        self.assertEqual(fonts.bootstrap(self.pin).read_bytes(), b"abcdefgh")
        self.assertEqual(self.requests, [None, "bytes=3-"])

    def test_temporary_gateway_error_preserves_offset(self):
        self.responses.extend([(200, None, b"abc"), (503, None, b""), (206, "bytes 3-7/8", b"defgh")])
        self.assertEqual(fonts.bootstrap(self.pin).read_bytes(), b"abcdefgh")
        self.assertEqual(self.requests, [None, "bytes=3-", "bytes=3-"])

    def test_full_response_replaces_short_prefix(self):
        self.responses.extend([(200, None, b"abc"), (200, None, b"abcdefgh")])
        self.assertEqual(fonts.bootstrap(self.pin).read_bytes(), b"abcdefgh")

    def test_corrupt_or_incomplete_download_never_enters_cache(self):
        self.pin["inventory"] = {"archive_bytes": 8}
        for responses, reason in [
            ([(200, None, b"corrupt!")], "SHA-256 mismatch"),
            ([(200, None, b"abc"), (206, "bytes 2-7/8", b"cdefgh")], "Unexpected Nugu response"),
            ([(200, None, b"abc")] * 3, "Incomplete Nugu download"),
        ]:
            with self.subTest(reason=reason):
                self.requests.clear()
                self.responses.extend(responses)
                with self.assertRaisesRegex(ValueError, reason):
                    fonts.bootstrap(self.pin)
                self.assertEqual(len(self.requests), len(responses))
                self.assertFalse(self.archive.exists())


class FontUpdate(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        self.pin = root / "pin.json"
        self.old = {"version": "0.9.0", "commit": "a" * 40, "sha256": "0" * 64}
        self.old["inventory"] = {"archive_bytes": 512, "ttf_bytes": 8, "desktop_faces": 1, "licenses": ["notice.txt"]}
        self.pin.write_text(json.dumps(self.old))
        self.notice = root / "notice.txt"
        self.notice.write_bytes(b"old")
        self.enterContext(patch.multiple(fonts, ROOT=root, PIN=self.pin, NOTICES=root))
        self.archive = root / "target/nugu-font-0.10.0.zip"
        self.archive.parent.mkdir()
        self.enterContext(patch.dict(fonts.os.environ, CARGO_NET_OFFLINE="true"))

    def release(self, *, bad_face=False, extra_license=False):
        with ZipFile(self.archive, "w") as archive:
            archive.writestr("LICENSES/notice.txt", b"new")
            if extra_license:
                archive.writestr("LICENSES/another.txt", b"new dependency")
            archive.writestr("regular.ttf", b"wrong" if bad_face else b"font")
            archive.writestr("manifest.json", json.dumps({
                "regular.ttf": {"sha256": hashlib.sha256(b"font").hexdigest()}
            }))
        return {
            "version": "0.10.0", "commit": "b" * 40,
            "files": {self.archive.name: {
                "url": f"{fonts.REGISTRY}/{'b' * 40}/{self.archive.name}",
                "sha256": hashlib.sha256(self.archive.read_bytes()).hexdigest(),
            }},
        }

    def test_update_then_rebuild_offline(self):
        latest = self.release()
        update(latest)
        pin = json.loads(self.pin.read_text())
        self.assertEqual(pin["version"], "0.10.0")
        self.assertEqual(pin["inventory"], {"archive_bytes": self.archive.stat().st_size, "ttf_bytes": 4,
                                            "desktop_faces": 1, "licenses": ["notice.txt"]})
        self.assertEqual(fonts.bootstrap(pin), self.archive)
        self.assertEqual(self.notice.read_bytes(), b"new")
        self.archive.unlink()
        update(latest)  # Already current: no download.
        latest["files"][self.archive.name]["sha256"] = "1" * 64
        with self.assertRaisesRegex(ValueError, "same version"):
            update(latest)
        with self.assertRaisesRegex(ValueError, "downgrade"):
            update(self.old)
        self.assertEqual(json.loads(self.pin.read_text()), pin)

    def test_pending_pr_skips_download(self):
        latest = self.release()
        self.archive.unlink()
        update(latest, "https://github.com/bugabinga/nina/pull/1")
        self.assertEqual(json.loads(self.pin.read_text()), self.old)

    def test_reject_before_changing_tracked_files(self):
        latest = self.release()
        self.archive.write_bytes(b"truncated")
        with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
            update(latest)
        with self.assertRaisesRegex(ValueError, "manifest mismatch"):
            update(self.release(bad_face=True))
        with self.assertRaisesRegex(ValueError, "license inventory"):
            update(self.release(extra_license=True))
        latest["files"][self.archive.name]["url"] = "https://example.org/font.zip"
        with self.assertRaisesRegex(ValueError, "archive URL"):
            update(latest)
        self.assertEqual(json.loads(self.pin.read_text()), self.old)
        self.assertEqual(self.notice.read_bytes(), b"old")


if __name__ == "__main__":
    unittest.main()
