#!/usr/bin/env python3
"""Serve synthetic desktop-manual-test data on IPv4 loopback only."""
import argparse
from html import escape
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import re
from pathlib import Path
import struct
from urllib.parse import parse_qs, urlsplit
import zlib


DUMMY = "perch-fixture-non-secret-token"
DEVICE = "perch-fixture-device-code"


def png():
    def chunk(label, data):
        return (struct.pack(">I", len(data)) + label + data
                + struct.pack(">I", zlib.crc32(label + data)))

    colors = bytes((30, 140, 110)) * 12 + bytes((242, 152, 58)) * 12
    return (b"\x89PNG\r\n\x1a\n"
            + chunk(b"IHDR", struct.pack(">2I5B", 24, 12, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress((b"\0" + colors) * 12))
            + chunk(b"IEND", b""))


class Server(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self):
        super().__init__(("127.0.0.1", 0), Handler)
        self.base = f"http://127.0.0.1:{self.server_port}"
        self.generation = 0
        self.counts = dict(feed=0, private_ok=0, private_denied=0,
                           images=0, opened=0, token_grants=0)


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        # Do not copy request metadata or OAuth form values to logs.
        return

    def reply(self, data=b"", media="text/plain; charset=utf-8", status=200):
        if isinstance(data, str):
            data = data.encode()
        self.send_response(status)
        self.send_header("Content-Type", media)
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(data)

    def json(self, data, status=200):
        self.reply(json.dumps(data), "application/json", status)

    def local_host(self):
        return self.headers.get("Host") == f"127.0.0.1:{self.server.server_port}"

    def feed(self, scope):
        host = self.server.base
        sample = (
            ("南の図書館 Ｃ＃ ﾊﾟ e\u0301 👩‍💻 \u6f22字", "Mon, 01 Dec 2025 09:00:00 +0000"),
            ("かな・カナ・漢字　折り返し確認（長いタイトルの複数行表示と日時1行省略の目視確認用サンプル）",
             "Mon, 01 Dec 2025 08:30:00 +0000"),
            ("画像・複数ページ・選択の確認", None),
        )
        rows = [
            (f"desktop-{scope}-{i}", title, f"{host}/article?id={i}", pub_date)
            for i, (title, pub_date) in enumerate(sample, 1)
        ]
        if self.server.generation and scope == "public":
            rows.append((f"desktop-alert-{self.server.generation}",
                         f"通知フィクスチャ {self.server.generation}",
                         f"{host}/article?id=alert-{self.server.generation}",
                         None))
        body = (f"<p>Ｃａｆｅ\u0301と京都。全角・半角・結合文字 👩‍💻。</p>"
                f'<p><a href="{host}/article?id=11">ローカルリンク</a></p>'
                f'<p><img src="{host}/sample.png" alt="緑と橙の画像"></p>'
                "<h1>ADR 007 見出し表示</h1>"
                "<h2>引用・リスト・コード・表の確認</h2>"
                "<blockquote><p>引用ブロックの左罫線と折り返し表示を確認する。</p></blockquote>"
                "<ul><li>箇条書き項目 1<ul><li>入れ子項目 1-1</li></ul></li>"
                "<li><code>inline_code()</code> を含む項目 2</li></ul>"
                '<pre><code class="language-rust">'
                "fn sample() -&gt; &amp;'static str {\n"
                '    "rounded-code-block"\n'
                "}\n</code></pre>"
                "<table><thead><tr><th>項目</th><th>状態</th><th>リンク</th></tr></thead>"
                f'<tbody><tr><td>配色と罫線</td><td>OK</td><td><a href="{host}/article?id=12">表内リンク</a></td></tr>'
                "<tr><td>折り返し</td><td>長めの日本語セルと ASCII 1234567890 の混在表示</td>"
                f'<td><a href="{host}/article?id=13">詳細</a></td></tr></tbody></table>'
                + "".join(f"<p>Reader line {n} 試験用。</p>" for n in range(30)))
        articles = "".join(
            f'<item><guid isPermaLink="false">{guid}</guid><title>{escape(title)}</title>'
            f"<link>{link}</link>"
            + (f"<pubDate>{pub_date}</pubDate>" if pub_date else "")
            + f"<description>{escape(body)}</description></item>"
            for guid, title, link, pub_date in rows
        )
        self.reply(
            "<?xml version='1.0' encoding='UTF-8'?>"
            f'<rss version="2.0"><channel><title>Desktop fixture {scope}</title>'
            f"<link>{host}</link><description>Synthetic articles</description>"
            f"{articles}</channel></rss>", "application/rss+xml; charset=utf-8")

    def do_GET(self):
        if not self.local_host():
            return self.reply(status=403)
        path = urlsplit(self.path).path
        if path == "/feed.xml":
            self.server.counts["feed"] += 1
            self.feed("public")
        elif path == "/private.xml":
            valid = self.headers.get("Authorization") == f"Bearer {DUMMY}"
            self.server.counts["private_ok" if valid else "private_denied"] += 1
            if valid:
                self.feed("private")
            else:
                self.reply(status=401)
        elif path == "/sample.png":
            self.server.counts["images"] += 1
            self.reply(png(), "image/png")
        elif path == "/article":
            self.server.counts["opened"] += 1
            self.reply("Synthetic Perch test article. No external links.")
        elif path == "/verify":
            self.reply("Synthetic device flow is auto-approved. No credentials needed.")
        elif path == "/stats":
            self.json({"generation": self.server.generation, **self.server.counts})
        else:
            self.reply(status=404)

    def do_POST(self):
        if not self.local_host() or self.headers.get("Origin"):
            return self.reply(status=403)
        try:
            n = int(self.headers.get("Content-Length", "0"))
        except ValueError:
            return self.reply(status=400)
        if not 0 <= n <= 4096:
            return self.reply(status=413)
        form = parse_qs(self.rfile.read(n).decode("utf-8", "replace"))
        if self.path == "/bump" and self.headers.get("X-Perch-Fixture") == "local":
            self.server.generation += 1
            return self.json({"generation": self.server.generation})
        if self.path == "/oauth/device" and form.get("client_id") == ["perch-fixture"]:
            return self.json(dict(device_code=DEVICE, user_code="DEMO-CODE",
                                  verification_uri=self.server.base + "/verify",
                                  expires_in=60, interval=1))
        if (self.path == "/oauth/token" and form.get("device_code") == [DEVICE]
                and form.get("grant_type") == ["urn:ietf:params:oauth:grant-type:device_code"]):
            self.server.counts["token_grants"] += 1
            return self.json(dict(access_token=DUMMY, token_type="bearer", expires_in=3600))
        return self.json({"error": "invalid_request"}, status=400)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--announce", type=Path,
                      help="create a new file containing the ephemeral loopback origin")
    mode.add_argument("--check-article", help="request a synthetic loopback article only")
    parser.add_argument("--fixture-origin", help="exact announced origin for --check-article")
    args = parser.parse_args()
    if args.check_article:
        address = urlsplit(args.check_article)
        if (address.scheme != "http"
                or not re.fullmatch(r"127\.0\.0\.1:[0-9]+", address.netloc)
                or args.fixture_origin != "http://" + address.netloc
                or address.path != "/article" or address.fragment
                or not re.fullmatch(r"id=[0-9A-Za-z-]+", address.query)):
            parser.error("not a local fixture article")
        client = HTTPConnection("127.0.0.1", address.port, timeout=5)
        try:
            client.request("GET", address.path + "?" + address.query)
            response = client.getresponse()
            if response.status != 200 or not response.read(80).startswith(b"Synthetic Perch"):
                raise SystemExit("Article sink did not receive the expected synthetic response")
        finally:
            client.close()
        return
    with Server() as server, args.announce.open("x", encoding="ascii") as file:
        file.write(server.base + "\n")
        file.flush()
        print(server.base, flush=True)
        try:
            server.serve_forever()
        except KeyboardInterrupt:
            pass


if __name__ == "__main__":
    main()
