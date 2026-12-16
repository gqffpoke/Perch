"""Smoke-test a locally built distribution using only loopback and temporary files."""
from hashlib import sha256
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
import re
import tomllib
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
from threading import Thread
import zipfile

from package import RELEASE, VERSION, WINDOWS, LINUX


class Feed(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        if self.path != "/rss":
            self.send_error(404)
            return
        feed = """<?xml version="1.0" encoding="UTF-8"?>
        <rss version="2.0"><channel><title>Test feed</title>
        <link>https://example.invalid/</link><description>Loopback</description>
        <item><title>京都の新着</title><guid isPermaLink="false">guid-1</guid>
        <description>Rust &amp; C#</description><link>https://example.invalid/1</link>
        </item></channel></rss>""".encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/rss+xml; charset=utf-8")
        self.send_header("Content-Length", str(len(feed)))
        self.end_headers()
        self.wfile.write(feed)


def unpack(root):
    target, ext, name = ((WINDOWS, "zip", "perch.exe") if sys.platform == "win32"
                         else (LINUX, "tar.gz", "perch"))
    archive = RELEASE / f"perch-v{VERSION}-{target}.{ext}"
    checksum = f"{sha256(archive.read_bytes()).hexdigest()}  {archive.name}"
    if checksum not in (RELEASE / "SHA256SUMS").read_text(encoding="ascii").splitlines():
        raise ValueError(f"Checksum mismatch for {archive}")
    binary = root / name
    if ext == "zip":
        with zipfile.ZipFile(archive) as file:
            binary.write_bytes(file.read(name))
            guide = file.read("docs/user/README.md").decode()
    else:
        with tarfile.open(archive) as file:
            member = file.getmember(name)
            if not member.isfile() or member.mode != 0o755:
                raise ValueError("Missing executable permission")
            binary.write_bytes(file.extractfile(member).read())
            binary.chmod(member.mode)
            guide = file.extractfile("docs/user/README.md").read().decode()
    return binary, guide


def smoke(root, url):
    binary, guide = unpack(root)
    env = {k: v for k, v in os.environ.items()
           if not k.upper().startswith("PERCH_") and not k.upper().endswith("_PROXY")}
    env.update({"NO_PROXY": "*", "NO_COLOR": "1"})

    def run(*args, profile="source", fails=False):
        args = [binary, "--config-dir", root / profile / "cfg",
                "--data-dir", root / profile / "data",
                "--non-interactive", "--format", "json", *args]
        call = subprocess.run(args, cwd=root, env=env, encoding="utf-8",
                              capture_output=True, timeout=25)
        if (call.returncode != 0) != fails:
            raise RuntimeError(f"{args[8:]}: {call.returncode}, {call.stderr}")
        if not fails:
            return json.loads(call.stdout or "null")

    def check(value, label):
        if not value:
            raise RuntimeError(f"Smoke failed: {label}")

    info = subprocess.check_output([binary, "--version"], cwd=root, env=env,
                                   encoding="utf-8", timeout=10)
    check(VERSION in info, "build version")
    health = run("doctor", profile="offline")
    check(health.get("configuration_generation", 0) >= 1
          and health.get("configuration_pending") is False
          and health.get("configuration_privacy_hold") is False,
          "clean isolated startup exposes an active configuration, not a pending generation")
    offline = "https://example.invalid/no-network.xml"
    run("feed", "add", "--offline", offline, profile="offline")
    check(run("feed", "list", profile="offline")[0]["url"] == offline, "offline add")
    # Check every user-guide TOML block against the packaged binary. They
    # should remain copyable and never depend on local user settings.
    samples = re.findall(r"```toml\n(.*?)```", guide, re.DOTALL)
    check(bool(samples), "packaged configuration documentation")
    for n, sample in enumerate(samples):
        keys = tomllib.loads(sample)
        profile = f"sample-{n}"
        name = (
            "rules.toml" if "rules" in keys else
            "searches.toml" if "searches" in keys else
            "keymap.toml" if "articles" in keys else
            "themes/lagoon.toml" if "inherits" in keys else
            "config.toml"
        )
        file = root / profile / "cfg" / name
        file.parent.mkdir(parents=True)
        file.write_text(sample, encoding="utf-8")
        run("config", "validate", profile=profile)
    cfg = root / "source" / "cfg"
    cfg.mkdir(parents=True)
    (cfg / "config.toml").write_text(
        '[network.proxy]\nmode="off"\n[notifications]\nenabled=false\n', encoding="utf-8")
    (cfg / "rules.toml").write_text(
        '[[rules]]\nid="city"\nname="City"\ncondition="title:京都"\n'
        'actions=[{type="add_tag",tag="city"}]\n', encoding="utf-8")
    run("feed", "add", url, "--folder", "News/Local")
    feeds = run("feed", "list")
    check(len(feeds) == 1 and feeds[0]["url"] == url, "local RSS")
    feed_id = str(feeds[0]["id"])
    run("feed", "edit", feed_id, "--setting", 'interval="manual"',
        "--setting", 'stale_after="off"', "--setting", "surge_threshold=0",
        "--setting", "mark_unread_on_update=false")
    show = run("feed", "show", feed_id)
    check(show["next_fetch"] is None and show["next_fetch_reason"] == "manual interval",
          "manual feed has no deadline")
    expected_feed_settings = {"stale_after": "off", "surge_threshold": 0,
                              "mark_unread_on_update": False}
    for key, value in expected_feed_settings.items():
        check(show["effective_settings"][key] == {"value": value, "source": "feed"},
              f"explicit per-feed value: {key}")
    run("feed", "edit", feed_id, "--setting", 'interval="1m"',
        "--setting", "mark_unread_on_update=inherit")
    show = run("feed", "show", feed_id)
    check(show["next_fetch"] is not None and show["next_fetch_reason"] != "manual interval",
          "scheduled feed resumes without a restart")
    check(show["effective_settings"]["mark_unread_on_update"]["source"] == "inherited",
          "inheritance restored without a sticky false override")
    # Record the changed feed metadata before exercising the restore.
    feeds = run("feed", "list")
    articles = run("search", "title:京都 tag:city")
    check(len(articles) == 1 and articles[0]["title"] == "京都の新着", "rules and Japanese search")
    article = str(articles[0]["id"])
    check(run("unread")["unread"] == 1, "unread at import")
    run("article", "read", article)
    run("article", "star", article)
    check(run("unread")["unread"] == 0, "mark read")
    preview = run("article", "batch", "unread", article, "--dry-run")
    check(preview["changed"] == 1 and preview["undoable"], "batch dry-run identifies the candidate")
    run("article", "batch", "unread", article, "--without-undo", fails=True)
    check(run("unread")["unread"] == 0, "dry-run and refused non-undoable batch leave state unchanged")
    history = run("feed", "show", feed_id, "--history")
    check(bool(history), "origination of local download history")
    view = {"version": 1, "focus": "articles", "preview": False}
    view_file = Path("data/state/view-v1.json")
    source_view = root / "source" / view_file
    source_view.parent.mkdir(parents=True, exist_ok=True)
    source_view.write_text(json.dumps(view), encoding="utf-8")
    snapshot = root / "snapshot.db"
    run("backup", "create", snapshot)
    before = sha256(snapshot.read_bytes()).digest()
    run("backup", "create", snapshot, fails=True)
    check(sha256(snapshot.read_bytes()).digest() == before, "no backup overwrite")
    run("backup", "restore", snapshot, "--yes", profile="restored")
    check(run("database", "check", profile="restored")["integrity"] == "ok", "database check")
    check(run("feed", "list", profile="restored") == feeds, "restored subscriptions")
    check(run("unread", profile="restored")["unread"] == 0, "restored read state")
    check(run("feed", "show", feed_id, "--history", profile="restored") == [],
          "default backup excludes download history")
    check(not (root / "restored" / view_file).exists(), "default backup excludes UI state")
    saved = run("search", "tag:city is:starred", profile="restored")
    check(len(saved) == 1 and saved[0]["title"] == articles[0]["title"], "restored tags and stars")
    optional = root / "with-history.db"
    run("backup", "create", optional, "--include-history", "--include-ui-state")
    run("backup", "restore", optional, "--yes", profile="ignore-view")
    check(run("feed", "show", feed_id, "--history", profile="ignore-view") == history,
          "opt-in history survives restore")
    check(not (root / "ignore-view" / view_file).exists(), "restore omits view without opt-in")
    suppressed = root / "disabled-view" / "cfg" / "config.toml"
    suppressed.parent.mkdir(parents=True)
    suppressed.write_text("[general]\nremember_ui = false\n", encoding="utf-8")
    run("backup", "restore", optional, "--restore-ui-state", "--yes",
        profile="disabled-view", fails=True)
    check(not (root / "disabled-view" / view_file).exists(), "disabled UI state cannot be restored")
    run("backup", "restore", optional, "--restore-ui-state", "--yes", profile="load-view")
    saved_view = json.loads((root / "load-view" / view_file).read_text(encoding="utf-8"))
    check(all(saved_view.get(k) == v for k, v in view.items()), "opt-in view state survives restore")
    print(f"Verified Perch {VERSION}: native archive, config examples, doctor, offline add, RSS,"
          " rules, search, state, and default and opt-in restores.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="perch-smoke-") as tmp:
        with HTTPServer(("127.0.0.1", 0), Feed) as server:
            thread = Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                smoke(Path(tmp).resolve(), f"http://127.0.0.1:{server.server_port}/rss")
            finally:
                server.shutdown()
                thread.join()
