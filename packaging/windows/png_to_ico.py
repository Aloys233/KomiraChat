#!/usr/bin/env python3
"""将一张或多张 PNG 图标封装为标准 Windows .ico 文件（零第三方依赖）。"""

from __future__ import annotations

import pathlib
import struct
import sys

PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"


def read_png_entry(path: pathlib.Path) -> tuple[int, int, bytes]:
    data = path.read_bytes()
    if len(data) < 24 or data[:8] != PNG_SIGNATURE or data[12:16] != b"IHDR":
        raise ValueError(f"Invalid PNG file: {path}")
    width, height = struct.unpack(">II", data[16:24])
    if not (1 <= width <= 256 and 1 <= height <= 256):
        raise ValueError(f"PNG dimensions out of ICO range 1..256: {path} ({width}x{height})")
    return width, height, data


def build_ico(png_paths: list[pathlib.Path], out_path: pathlib.Path) -> None:
    entries = [read_png_entry(p) for p in png_paths]
    # 按分辨率从小到大排序，确保图标目录有序
    entries.sort(key=lambda item: (item[0], item[1]))

    header = struct.pack("<HHH", 0, 1, len(entries))
    offset = 6 + 16 * len(entries)
    dir_chunks: list[bytes] = []
    img_chunks: list[bytes] = []

    for width, height, data in entries:
        w_byte = 0 if width == 256 else width
        h_byte = 0 if height == 256 else height
        dir_chunks.append(
            struct.pack("<BBBBHHII", w_byte, h_byte, 0, 0, 1, 32, len(data), offset)
        )
        img_chunks.append(data)
        offset += len(data)

    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_bytes(header + b"".join(dir_chunks) + b"".join(img_chunks))


def main(argv: list[str]) -> int:
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    if hasattr(sys.stderr, "reconfigure"):
        sys.stderr.reconfigure(encoding="utf-8", errors="replace")
    if len(argv) < 3:
        print(f"Usage: {argv[0]} <out.ico> <in1.png> [in2.png ...]", file=sys.stderr)
        return 1
    out_path = pathlib.Path(argv[1])
    png_paths = [pathlib.Path(p) for p in argv[2:]]
    build_ico(png_paths, out_path)
    print(f"Generated ICO: {out_path} ({len(png_paths)} frames)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
