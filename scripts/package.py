"""Create and inspect a local release. No network or publishing operations."""
import argparse
import gzip
from hashlib import sha256
from io import BytesIO
from pathlib import Path
import re
import stat
import struct
import tarfile
import tempfile
import tomllib
import zipfile

WINDOWS = "x86_64-pc-windows-msvc"
LINUX = "x86_64-unknown-linux-gnu"
RELEASE = Path("local-release")
VERSION = tomllib.loads(Path("Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]


def files_for(target, binary):
    files = {p: Path(p).read_bytes() for p in (
        "README.md", "README.ja.md", "LICENSE", "THIRD-PARTY-LICENSES.txt"
    )}
    for base in ("assets", "docs/user"):
        for path in sorted(Path(base).rglob("*")):
            if (path.is_file() and not path.is_symlink() and
                    path.suffix in {".md", ".ico", ".svg", ".toml", ".json", ".png"}):
                files[path.as_posix()] = path.read_bytes()
    for name, data in files.items():
        if not data:
            raise ValueError(f"Empty release input: {name}")
    data = binary.read_bytes()
    if target == WINDOWS:
        machine = struct.unpack_from("<I", data, 60)[0]
        if data[:2] != b"MZ" or data[machine:machine + 6] != b"PE\x00\x00\x64\x86":
            raise ValueError("Expected an x86_64 Windows executable")
        files["perch.exe"] = data
    else:
        if data[:6] != b"\x7fELF\x02\x01" or data[18:20] != b"\x3e\x00":
            raise ValueError("Expected an x86_64 Linux executable")
        files["perch"] = data
    return dict(sorted(files.items()))


def write_zip(path, files):
    with zipfile.ZipFile(path, "w") as archive:
        for name, data in files.items():
            item = zipfile.ZipInfo(name, date_time=(1980, 1, 1, 0, 0, 0))
            item.create_system = 3
            item.external_attr = (stat.S_IFREG | (0o755 if name == "perch.exe" else 0o644)) << 16
            archive.writestr(item, data, compress_type=zipfile.ZIP_DEFLATED, compresslevel=9)
    with zipfile.ZipFile(path) as archive:
        if archive.namelist() != list(files) or any(archive.read(n) != data for n, data in files.items()):
            raise ValueError("ZIP validation failed")


def write_tar(path, files):
    with path.open("wb") as out, gzip.GzipFile(fileobj=out, mode="wb", filename="", mtime=0) as gz:
        with tarfile.open(mode="w", fileobj=gz) as archive:
            for name, data in files.items():
                item = tarfile.TarInfo(name)
                item.size = len(data)
                item.mode = 0o755 if name == "perch" else 0o644
                archive.addfile(item, BytesIO(data))
    with tarfile.open(path) as archive:
        if (archive.getnames() != list(files) or archive.getmember("perch").mode != 0o755
                or any(archive.extractfile(n).read() != data for n, data in files.items())):
            raise ValueError("tar.gz validation failed")


def checksums():
    valid = re.compile(rf"^perch-v{re.escape(VERSION)}-({WINDOWS}\.zip|{LINUX}\.tar\.gz)$")
    results = [f"{sha256(p.read_bytes()).hexdigest()}  {p.name}\n"
               for p in sorted(RELEASE.iterdir()) if valid.match(p.name) and not p.is_symlink()]
    if not results:
        raise ValueError("No files to hash")
    with tempfile.NamedTemporaryFile(dir=RELEASE, delete=False) as file:
        file.write("".join(results).encode("ascii"))
    Path(file.name).replace(RELEASE / "SHA256SUMS")
    print("".join(results), end="")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", choices=[LINUX, WINDOWS])
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--checksums-only", action="store_true")
    args = parser.parse_args()
    if not args.checksums_only and not (args.target and args.binary):
        parser.error("Supply --target and --binary or --checksums-only.")
    RELEASE.mkdir(exist_ok=True)
    if not args.checksums_only:
        files = files_for(args.target, args.binary)
        ext, write = ("zip", write_zip) if args.target == WINDOWS else ("tar.gz", write_tar)
        dest = RELEASE / f"perch-v{VERSION}-{args.target}.{ext}"
        with tempfile.TemporaryDirectory(dir=RELEASE) as tmp:
            path = Path(tmp) / dest.name
            write(path, files)
            path.replace(dest)
        print(f"Verified {len(files)} files in {dest} ({dest.stat().st_size:,} bytes).")
    checksums()


if __name__ == "__main__":
    main()
