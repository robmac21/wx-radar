#!/usr/bin/env python3
"""Build wx-radar_<version>_arm64.deb from the cross-compiled binary.

Pure Python (no dpkg-deb needed), so it runs on macOS as well as Linux:
a .deb is an `ar` archive of debian-binary, control.tar.gz and data.tar.gz.

Usage: python3 packaging/make_deb.py <path to wx-radar binary> <out dir>
"""
import gzip
import hashlib
import io
import os
import re
import sys
import tarfile
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def cargo_field(pattern, default):
    text = open(os.path.join(ROOT, "Cargo.toml"), encoding="utf-8").read()
    m = re.search(pattern, text, re.M)
    return m.group(1) if m else default


def version():
    return cargo_field(r'^version\s*=\s*"([^"]+)"', "0.0.0")


def maintainer():
    """First entry of Cargo.toml `authors`, "Name <email>"."""
    return cargo_field(r'^authors\s*=\s*\[\s*"([^"]+)"', "")


def targz(entries):
    """entries: list of (path, bytes or None for a directory, mode)."""
    raw = io.BytesIO()
    now = int(time.time())
    with tarfile.open(fileobj=raw, mode="w", format=tarfile.GNU_FORMAT) as tar:
        for path, data, mode in entries:
            info = tarfile.TarInfo(path)
            info.mtime = now
            info.uid = info.gid = 0
            info.uname = info.gname = "root"
            info.mode = mode
            if data is None:
                info.type = tarfile.DIRTYPE
                tar.addfile(info)
            else:
                info.size = len(data)
                tar.addfile(info, io.BytesIO(data))
    return gzip.compress(raw.getvalue(), mtime=0)


def ar(members):
    """Common-format ar archive, as dpkg expects."""
    out = io.BytesIO()
    out.write(b"!<arch>\n")
    now = int(time.time())
    for name, data in members:
        header = (
            f"{name:<16}{now:<12}{0:<6}{0:<6}{0o100644:<8o}{len(data):<10}".encode() + b"`\n"
        )
        assert len(header) == 60
        out.write(header)
        out.write(data)
        if len(data) % 2:
            out.write(b"\n")
    return out.getvalue()


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    binary, out_dir = sys.argv[1], sys.argv[2]
    exe = open(binary, "rb").read()
    if exe[:4] != b"\x7fELF" or exe[18:20] != b"\xb7\x00":  # ELF, machine = aarch64
        sys.exit(f"{binary} is not an arm64 Linux binary; build with --target aarch64-unknown-linux-musl")
    desktop = open(os.path.join(ROOT, "wx-radar.desktop"), "rb").read()
    readme = open(os.path.join(ROOT, "README.md"), "rb").read()
    icon = open(os.path.join(ROOT, "packaging", "icon.png"), "rb").read()
    maint = maintainer()
    if "<" not in maint or "TODO" in maint:
        # Fine for installing yourself; publish.sh refuses until it's set.
        print("note: no author set (python3 packaging/set_author.py ...); using a local placeholder", file=sys.stderr)
        maint = "WX Radar <wx-radar@localhost>"
    ver = version()

    data_entries = [
        ("./", None, 0o755),
        ("./usr/", None, 0o755),
        ("./usr/bin/", None, 0o755),
        ("./usr/bin/wx-radar", exe, 0o755),
        ("./usr/share/", None, 0o755),
        ("./usr/share/APPLaunch/", None, 0o755),
        ("./usr/share/APPLaunch/applications/", None, 0o755),
        ("./usr/share/APPLaunch/applications/wx-radar.desktop", desktop, 0o644),
        ("./usr/share/APPLaunch/share/", None, 0o755),
        ("./usr/share/APPLaunch/share/images/", None, 0o755),
        ("./usr/share/APPLaunch/share/images/wx-radar.png", icon, 0o644),
        ("./usr/share/doc/", None, 0o755),
        ("./usr/share/doc/wx-radar/", None, 0o755),
        ("./usr/share/doc/wx-radar/README.md", readme, 0o644),
    ]
    files = [(p, d) for p, d, _ in data_entries if d is not None]
    md5sums = "".join(f"{hashlib.md5(d).hexdigest()}  {p[2:]}\n" for p, d in files).encode()
    installed_kb = (sum(len(d) for _, d in files) + 1023) // 1024

    control = f"""Package: wx-radar
Version: {ver}
Architecture: arm64
Maintainer: {maint}
Installed-Size: {installed_kb}
Depends: ffmpeg, curl
Section: utils
Priority: optional
Description: Animated weather radar and a 3-day forecast for the CardputerZero
 Shows the last 1-2 hours of rain and snow radar around you as a loop, over
 a dark map, and a 3-day forecast, on an M5Stack CardputerZero running
 Gh0st OS. Finds you with a GPS receiver or a place you type. Radar from
 RainViewer, map from OpenStreetMap and CARTO, forecast from Open-Meteo.
""".encode()

    control_tgz = targz([
        ("./", None, 0o755),
        ("./control", control, 0o644),
        ("./md5sums", md5sums, 0o644),
    ])
    data_tgz = targz(data_entries)
    deb = ar([("debian-binary", b"2.0\n"), ("control.tar.gz", control_tgz), ("data.tar.gz", data_tgz)])

    os.makedirs(out_dir, exist_ok=True)
    out = os.path.join(out_dir, f"wx-radar_{ver}_arm64.deb")
    with open(out, "wb") as f:
        f.write(deb)
    print(out)


if __name__ == "__main__":
    main()
