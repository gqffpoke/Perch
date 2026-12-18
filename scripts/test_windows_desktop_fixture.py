import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import unittest
from urllib.error import HTTPError
from urllib.parse import urlencode
from urllib.request import ProxyHandler, Request, build_opener

import windows_desktop_fixture as fixture


class DesktopFixtureTests(unittest.TestCase):
    def setUp(self):
        self.server = fixture.Server()
        self.worker = threading.Thread(target=self.server.serve_forever)
        self.worker.start()
        self.read = build_opener(ProxyHandler({})).open

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()
        self.worker.join()

    def request(self, path, data=None, headers=None):
        request = Request(self.server.base + path,
                          data=None if data is None else urlencode(data).encode(),
                          headers=headers or {})
        try:
            with self.read(request, timeout=3) as reply:
                return reply.read()
        except HTTPError as exc:
            exc.close()
            raise

    def test_synthetic_feed_images_and_sink_are_local(self):
        self.assertEqual(self.server.server_address[0], "127.0.0.1")
        static = self.request("/feed.xml").decode()
        self.assertIn("👩‍💻", static)
        self.assertIn("ﾊﾟ", static)
        self.assertIn("language-rust", static)
        self.assertIn("&lt;blockquote&gt;", static)
        self.assertIn("&lt;table&gt;", static)
        self.assertIn("<pubDate>Mon, 01 Dec 2025 09:00:00 +0000</pubDate>", static)
        self.assertEqual(static.count("<pubDate>"), 2)
        self.assertEqual(self.server.counts["images"], 0)
        self.assertEqual(self.request("/sample.png"), fixture.png())
        with self.assertRaisesRegex(OSError, "400"):
            self.request("/bump", {})
        self.assertEqual(json.loads(self.request("/bump", {}, {"X-Perch-Fixture": "local"})),
                         {"generation": 1})
        self.assertIn("通知フィクスチャ 1", self.request("/feed.xml").decode())
        exe = [sys.executable, "-B", str(Path(fixture.__file__)),
               "--fixture-origin", self.server.base, "--check-article"]
        self.assertEqual(subprocess.run([*exe, self.server.base + "/article?id=alert-1"],
                                        timeout=8).returncode, 0)
        self.assertEqual(self.server.counts["opened"], 1)
        rejected = subprocess.run([*exe, "https://example.invalid/article?id=1"],
                                  capture_output=True, timeout=8)
        self.assertEqual(rejected.returncode, 2)
        other_port = 1 if self.server.server_port != 1 else 2
        rejected = subprocess.run([*exe, f"http://127.0.0.1:{other_port}/article?id=1"],
                                  capture_output=True, timeout=8)
        self.assertEqual(rejected.returncode, 2)

    def test_dummy_credentials_do_not_print_or_work_outside_the_fixture(self):
        with self.assertRaisesRegex(OSError, "401"):
            self.request("/private.xml")
        device = json.loads(self.request("/oauth/device", {"client_id": "perch-fixture"}))
        self.assertEqual(device["verification_uri"], self.server.base + "/verify")
        token = json.loads(self.request("/oauth/token", {
            "device_code": device["device_code"],
            "grant_type": "urn:ietf:params:oauth:grant-type:device_code",
        }))
        private = self.request("/private.xml", headers={
            "Authorization": "Bearer " + token["access_token"],
        })
        self.assertIn(b"desktop-private-1", private)
        stats = self.request("/stats").decode()
        self.assertEqual({k: json.loads(stats)[k] for k in ("private_ok", "private_denied")},
                         {"private_ok": 1, "private_denied": 1})
        self.assertNotIn(token["access_token"], stats)

    @unittest.skipUnless(os.environ.get("PERCH_FIXTURE_BINARY"), "explicit native test binary required")
    def test_native_cli_reads_only_the_loopback_test_fixture(self):
        binary = Path(os.environ["PERCH_FIXTURE_BINARY"]).resolve(strict=True)
        with tempfile.TemporaryDirectory(prefix="perch-desktop-fixture-") as directory:
            root = Path(directory)
            cfg = root / "config"
            cfg.mkdir()
            (cfg / "config.toml").write_text(
                f'[network.proxy]\nmode="off"\n[refresh]\nstartup=false\ninterval="manual"\n'
                f'[notifications]\nenabled=false\n[auth.fixture]\nkind="bearer"\n'
                f'origins=["{self.server.base}"]\nsecret="env:PERCH_FIXTURE_PRIVATE_TOKEN"\n',
                encoding="utf-8")
            env = {k: v for k, v in os.environ.items()
                   if not k.upper().startswith("PERCH_") and not k.upper().endswith("_PROXY")}
            env.update(PERCH_FIXTURE_PRIVATE_TOKEN=fixture.DUMMY, NO_PROXY="*", NO_COLOR="1")

            def run(*args, success=True):
                call = subprocess.run([binary, "--non-interactive", "--config-dir", cfg,
                                       "--data-dir", root / "data", "--format", "json", *args],
                                      cwd=root, env=env, capture_output=True, timeout=15)
                self.assertTrue((call.returncode == 0) == success, call.stderr.decode("utf-8"))
                if success:
                    return json.loads(call.stdout or b"null")

            run("config", "validate")
            run("feed", "add", self.server.base + "/feed.xml")
            titles = [row["title"] for row in run("search", "title:南の図書館")]
            self.assertEqual(len(titles), 1)
            self.assertIn("👩‍💻", titles[0])
            self.assertEqual(self.server.counts["images"], 0)
            self.request("/bump", {}, {"X-Perch-Fixture": "local"})
            run("update", "--all", "--force")
            self.assertEqual(len(run("search", "title:通知フィクスチャ")), 1)
            run("feed", "add", self.server.base + "/private.xml", "--auth", "fixture")
            self.assertEqual(self.server.counts["private_ok"], 1)
            del env["PERCH_FIXTURE_PRIVATE_TOKEN"]
            run("update", "--all", "--force", success=False)
