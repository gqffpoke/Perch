"""Rebuild help/key reference and terminal screenshot without external packages."""
import argparse
from html import escape
from pathlib import Path
import os
import re
import subprocess
import unicodedata as uc

ROOT = Path("docs/user")


def cli_docs(binary):
    def visit(parts):
        text = subprocess.check_output([binary, *parts, "--help"], encoding="utf-8",
                                       env={**os.environ, "NO_COLOR": "1"})
        text = "\n".join(line.rstrip() for line in text.splitlines()).strip()
        text = text.replace("Usage: perch.exe", "Usage: perch")
        name = " ".join(["perch", *parts])
        if parts and "\nOptions:" in text:
            # Global flags inherited from the root are shown once.
            lines = text.splitlines()
            text = "\n".join(row for row in lines if not re.search(
                r"^\s+(?:--(?:profile|config-dir|data-dir|portable|read-only|non-interactive|format)\b|-h, --help)", row))
            text = text.removesuffix("\nOptions:").rstrip()
        yield f"## `{name}`\n\n```text\n{text}\n```\n"
        if "\nCommands:\n" in text:
            commands = text.split("\nCommands:\n", 1)[1].split("\n\n", 1)[0]
            for line in commands.splitlines():
                child = line.split()[0]
                if child != "help":
                    yield from visit([*parts, child])
    preface = "# CLI reference\n\nGenerated from the executable. Global options apply to all commands.\n"
    (ROOT / "cli.md").write_text(preface + "\n" + "\n".join(visit([])), encoding="utf-8", newline="\n")


def keys():
    source = Path("crates/perch-tui/src/keys.rs").read_text(encoding="utf-8")
    lines = ["# Key bindings", "", "Generated from the default bindings. Uppercase is significant.",
             "See [the user guide](README.md#daily-reading) for selection, prompts and pointer controls."]
    for key, title in (("BINDINGS", "Normal"), ("READER", "Reader overrides")):
        rows = source.split(f"const {key}:", 1)[1].split("];", 1)[0]
        lines.extend(["", f"## {title}", "", "| Keys | Command |", "|---|---|"])
        bindings = re.findall(r'\("([^"]+)",\s*"([^"]+)"\)', rows)
        if not bindings:
            raise ValueError(f"No bindings found in {key}")
        for chord, command in bindings:
            lines.append(f"| `{chord}` | `{command}` |")
    (ROOT / "keys.md").write_text("\n".join(lines) + "\n", encoding="utf-8", newline="\n")


def screen():
    """Render the actual PTY capture. No feed, date, or row is mocked here."""
    rows = Path("target/tools/perch-screen.txt").read_text(encoding="utf-8").splitlines()
    if len(rows) != 45 or "Field Notes" not in rows[1]:
        raise ValueError("Expected the Perch PTY test fixture")
    source = Path("target/tools/perch-screen.ansi").read_bytes().decode()
    bg, fg = "#11191e", "#e2e8e8"
    colors = {36: "#64d3c2", 90: "#719098", 39: fg}
    picture = ['<svg xmlns="http://www.w3.org/2000/svg" width="1312" height="752" viewBox="0 0 1312 752">',
               '<title>Perch, 160 columns by 45 rows, from the PTY integration test</title>',
               f'<rect width="100%" height="100%" fill="{bg}"/>',
               '<g xml:space="preserve" font-family="Cascadia Mono,Consolas,monospace" font-size="13">']
    x = y = 0
    color = fg
    bold = underline = reverse = italic = False
    cells = [{} for _ in rows]

    def erase(row, start, end):
        for col in range(start, min(end, 160)):
            cells[row].pop(col, None)
            if reverse:
                cells[row][col] = (" ", 1, color, False, False, True, False)

    for chunk in re.split(r'(\x1b\[[?0-9;]*[a-zA-Z])', source):
        if not chunk:
            continue
        if chunk.startswith("\x1b["):
            params, final = chunk[2:-1], chunk[-1]
            if final == 'H':
                y, x = (int(n)-1 for n in (params or "1;1").split(";"))
            elif final == 'C':
                x += int(params or "1")
            elif final == 'm':
                for n in map(int, (params or "0").split(";")):
                    if n == 0:
                        bold = underline = reverse = italic = False
                        color = fg
                    elif n in colors: color = colors[n]
                    elif n in (1, 22): bold = n == 1
                    elif n in (4, 24): underline = n == 4
                    elif n in (7, 27): reverse = n == 7
                    elif n in (3, 23): italic = n == 3
                    else: raise ValueError(f"Unhandled color attribute {n}")
            elif final == "X":
                # Erase cells, not cursor position (Crossterm can encode
                # long runs of spaces as this sequence).
                erase(y, x, x + int(params or "1"))
            elif final == "K":
                mode = int(params or "0")
                if mode == 0:
                    erase(y, x, 160)
                elif mode == 1:
                    erase(y, 0, x + 1)
                elif mode == 2:
                    erase(y, 0, 160)
                else:
                    raise ValueError(f"Unhandled line erase mode {mode}")
            elif final == "J":
                mode = int(params or "0")
                if mode == 2:
                    for j in range(len(cells)):
                        erase(j, 0, 160)
                elif mode == 0:
                    erase(y, x, 160)
                    for j in range(y + 1, len(cells)):
                        erase(j, 0, 160)
                else:
                    raise ValueError(f"Unhandled display erase mode {mode}")
            elif final != "l":
                raise ValueError(f"Unhandled sequence {chunk!r}")
            continue
        for char in chunk:
            # Explicit CR/LF consumes the pending wrap at the right margin.
            if char == "\r":
                x = 0
                continue
            if char == "\n":
                y += 1
                x = 0
                continue
            if x >= 160:
                y += 1
                x = 0
            if uc.category(char).startswith("C"):
                raise ValueError(f"Unsupported control character {char!r}")
            if uc.combining(char):
                previous = max((col for col in cells[y] if col < x), default=-1)
                if previous >= 0:
                    base, *style = cells[y][previous]
                    cells[y][previous] = (base + char, *style)
                    continue
            width = 2 if uc.east_asian_width(char) in ("W", "F") else 1
            cells[y][x] = (char, width, color, bold, underline, reverse, italic)
            if width == 2:
                cells[y].pop(x + 1, None)
            x += width
    for y, (row, got) in enumerate(zip(rows, cells)):
        parts = []
        offset = 0
        for x, (char, width, color, bold, underline, reverse, italic) in sorted(got.items()):
            parts.extend((" " * (x - offset), char))
            offset = x + width
            px, py = 16 + 8*x, 16 + 16*y
            if reverse:
                picture.append(f'<rect x="{px}" y="{py}" width="{8*width}" height="16" fill="{color}"/>')
            if char != " ":
                attrs = (' font-weight="bold"' if bold else '') + (' font-style="italic"' if italic else '')
                if underline: attrs += ' text-decoration="underline"'
                picture.append(f'<text x="{px}" y="{py+13}" fill="{bg if reverse else color}"{attrs}>{escape(char)}</text>')
        if "".join(parts).rstrip() != row.rstrip():
            raise ValueError(f"ANSI and plain captures disagree on row {y + 1}")
    picture += ["</g>", "</svg>"]
    (ROOT / "reader.svg").write_text("\n".join(picture) + "\n", encoding="utf-8", newline="\n")


if __name__ == "__main__":
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("--binary", type=Path)
    args.add_argument("--screen", action="store_true")
    options = args.parse_args()
    if options.screen:
        screen()
    if options.binary:
        cli_docs(options.binary.resolve())
    keys()
