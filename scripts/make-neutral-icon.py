# SPDX-License-Identifier: MPL-2.0
"""Writes the community build's neutral icon set: a plain rounded square, no
letters, no logo. Standard library only.

    python3 scripts/make-neutral-icon.py [output dir]

The output dir defaults to src-tauri/icons beside this script's parent.
"""

import struct
import sys
import zlib
from pathlib import Path

FILL = (0x4B, 0x5A, 0x6E)  # neutral slate
MARGIN = 0.0625  # share of the canvas left clear on each side
RADIUS = 0.22  # corner radius as a share of the square's side


def rounded_square(size):
    """RGBA rows of the square, anti-aliased by signed distance."""
    inset = size * MARGIN
    half = (size - 2 * inset) / 2
    radius = half * 2 * RADIUS
    centre = size / 2
    rows = []
    for y in range(size):
        row = bytearray()
        for x in range(size):
            # Distance from the pixel centre to the rounded square's edge.
            qx = abs(x + 0.5 - centre) - (half - radius)
            qy = abs(y + 0.5 - centre) - (half - radius)
            outside = (max(qx, 0) ** 2 + max(qy, 0) ** 2) ** 0.5
            distance = outside + min(max(qx, qy), 0) - radius
            alpha = round(255 * min(max(0.5 - distance, 0), 1))
            row += bytes((*FILL, alpha))
        rows.append(bytes(row))
    return rows


def png(size):
    def chunk(kind, data):
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))

    raw = b"".join(b"\x00" + row for row in rounded_square(size))
    header = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)  # 8-bit RGBA
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", header)
        + chunk(b"IDAT", zlib.compress(raw, 9))
        + chunk(b"IEND", b"")
    )


def ico(images):
    """PNG-compressed ICO entries (Windows Vista and later)."""
    header = struct.pack("<HHH", 0, 1, len(images))
    offset = len(header) + 16 * len(images)
    entries, data = b"", b""
    for size, image in images:
        side = 0 if size >= 256 else size
        entries += struct.pack("<BBBBHHII", side, side, 0, 0, 1, 32, len(image), offset)
        offset += len(image)
        data += image
    return header + entries + data


def icns(images):
    body = b"".join(kind + struct.pack(">I", len(image) + 8) + image for kind, image in images)
    return b"icns" + struct.pack(">I", len(body) + 8) + body


def main():
    default = Path(__file__).resolve().parent.parent / "src-tauri" / "icons"
    out = Path(sys.argv[1]) if len(sys.argv) > 1 else default
    out.mkdir(parents=True, exist_ok=True)
    sizes = {size: png(size) for size in (16, 24, 32, 48, 64, 128, 256, 512)}
    files = {
        "32x32.png": sizes[32],
        "128x128.png": sizes[128],
        "128x128@2x.png": sizes[256],
        "icon.png": sizes[512],
        "icon.ico": ico([(size, sizes[size]) for size in (16, 24, 32, 48, 64, 256)]),
        "icon.icns": icns([(b"ic07", sizes[128]), (b"ic08", sizes[256]), (b"ic09", sizes[512])]),
    }
    for name, data in files.items():
        (out / name).write_bytes(data)
        print(f"{name} {len(data)} bytes")


if __name__ == "__main__":
    main()
