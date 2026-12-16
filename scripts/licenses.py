"""Generate redistribution notices from the two locked release graphs.

Uses cargo's local registry (and cargo's normal crate downloads). No credentials or
workspace paths are written to the output. Run from the workspace root.
"""
from collections import defaultdict
from hashlib import sha256
import json
from pathlib import Path
import re
import subprocess
import sys

TARGETS = ["x86_64-pc-windows-msvc", "x86_64-unknown-linux-gnu"]
OUTPUT = Path("THIRD-PARTY-LICENSES.txt")
EXTRA = Path(__file__).with_name("licenses")


def metadata(target):
    cmd = ["cargo", "metadata", "--format-version", "1", "--locked", "--all-features",
           "--filter-platform", target]
    return json.loads(subprocess.check_output(cmd))


def shipping_dependencies(graph):
    # Include non-dev dependencies (build-time notices are harmless supersets).
    packages = {p["id"]: p for p in graph["packages"]}
    nodes = {n["id"]: n for n in graph["resolve"]["nodes"]}
    todo = [p for p in graph["workspace_members"] if packages[p]["name"] == "perch"]
    assert len(todo) == 1
    selected = {}
    while todo:
        key = todo.pop()
        if key not in selected:
            selected[key] = packages[key]
            for dep in nodes[key]["deps"]:
                if any(k["kind"] != "dev" for k in dep["dep_kinds"]):
                    todo.append(dep["pkg"])
    return {k: p for k, p in selected.items() if p["source"]}


def licenses(package, mpl):
    root = Path(package["manifest_path"]).parent
    candidates = {p for p in root.rglob("*") if p.is_file() and
                  re.match(r"^(licen[cs]e|copying|copyright|notice|unlicense)([-_. ]|$)",
                           p.name, re.I) and p.suffix not in {".rs", ".json", ".html"}}
    if package["license_file"]:
        candidates.add(Path(package["license_file"]))
    name = package["name"]
    if not candidates:
        # Certain subcrates omit the parent workspace's license on crates.io:
        # use the upstream notice pinned to the revision in .cargo_vcs_info.json.
        if name == "selectors" and package["license"] == "MPL-2.0":
            candidates.add(mpl)
        else:
            candidate = EXTRA / (("base64-simd" if name == "vsimd" else name) + ".txt")
            if not candidate.is_file():
                raise ValueError(f"Missing license notice: {name} {package['version']}")
            revision = json.loads((root / ".cargo_vcs_info.json").read_text())["git"]["sha1"]
            if revision not in candidate.read_text(encoding="utf-8").splitlines()[0]:
                raise ValueError(f"{name}: refresh upstream notice for {revision}")
            candidates.add(candidate)
    for path in sorted(candidates):
        text = path.read_text(encoding="utf-8-sig").strip()
        if text:
            yield "\n".join(line.rstrip() for line in text.splitlines())


def render():
    packages = {}
    for target in TARGETS:
        packages.update(shipping_dependencies(metadata(target)))
    mpl = next(Path(p["manifest_path"]).parent / "LICENSE" for p in packages.values()
               if p["name"] == "cssparser" and p["license"] == "MPL-2.0")
    output = [
        "Perch | third-party licenses", "",
        "All-features release dependency graphs for Windows MSVC and Linux GNU (x86_64).",
        "Includes build dependencies. Source links identify the original, unmodified",
        "crate sources, including the source for MPL-2.0 components. This product",
        "also uses SQLite (public domain): https://sqlite.org/copyright.html",
        "Where an alternative license is offered, distribution relies on the",
        "permissive option included below. Identical texts are printed only once.", "",
        "Packages and notice identifiers", "-" * 32, ""]
    entries = defaultdict(set)
    notices = {}
    for p in sorted(packages.values(), key=lambda p: (p["name"], p["version"])):
        name, version = p["name"], p["version"]
        label = f"{name} {version}"
        identifiers = set()
        for text in licenses(p, mpl):
            digest = sha256(text.encode()).hexdigest()[:16]
            if digest in notices and notices[digest] != text:
                raise RuntimeError("Unexpected notice identifier collision")
            notices[digest] = text
            entries[digest].add(label)
            identifiers.add(digest)
        if not identifiers:
            raise ValueError(f"No license text for {label}")
        output.extend([f"{label} | {p['license'] or 'see notice'} | {', '.join(sorted(identifiers))}",
                       f"  https://crates.io/api/v1/crates/{name}/{version}/download"])
    for digest, text in sorted(notices.items()):
        output.extend(["", "=" * 70, f"NOTICE {digest}", ", ".join(sorted(entries[digest])), "", text])
    print(f"{len(packages)} dependencies, {len(notices)} distinct notices")
    return "\n".join(output) + "\n"


if __name__ == "__main__":
    result = render()
    if "--check" in sys.argv:
        if OUTPUT.read_text(encoding="utf-8") != result:
            sys.exit("Third party notices are out of date. Run python3 scripts/licenses.py")
    else:
        OUTPUT.write_text(result, encoding="utf-8", newline="\n")
