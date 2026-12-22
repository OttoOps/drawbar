"""Check a binary that a Linux runner compiled for macOS.

It must be for the target's processor, run on the oldest macOS that
MACOSX_DEPLOYMENT_TARGET names, and load only libraries every Mac has.
"""

from __future__ import annotations

import os
import struct
import sys
from pathlib import Path

MAGIC_64 = 0xFEEDFACF
PROCESSORS = {"aarch64-apple-darwin": 0x0100000C, "x86_64-apple-darwin": 0x01000007}
LC_VERSION_MIN_MACOSX = 0x24
LC_BUILD_VERSION = 0x32
LC_REQ_DYLD = 0x80000000
DYLIB_COMMANDS = {0xC, 0x18, 0x1F, 0x20, 0x23}
EVERY_MAC_HAS = {"/usr/lib/libSystem.B.dylib", "/usr/lib/libiconv.2.dylib"}


def problems(data: bytes, target: str, oldest_macos: str) -> list[str]:
    magic, processor, _, _, commands = struct.unpack_from("<5I", data)
    if (magic, processor) != (MAGIC_64, PROCESSORS[target]):
        return [f"is not a {target} Mach-O file"]
    oldest = None
    dylibs = set()
    at = 32
    for _ in range(commands):
        command, size = struct.unpack_from("<2I", data, at)
        if command & ~LC_REQ_DYLD in DYLIB_COMMANDS:
            name = at + struct.unpack_from("<I", data, at + 8)[0]
            dylibs.add(data[name : data.index(b"\0", name)].decode())
        elif command in (LC_VERSION_MIN_MACOSX, LC_BUILD_VERSION):
            version = struct.unpack_from("<I", data, at + (8 if command == LC_VERSION_MIN_MACOSX else 12))[0]
            oldest = f"{version >> 16}.{version >> 8 & 0xFF}"
            if patch := version & 0xFF:
                oldest += f".{patch}"
        at += size
    found = []
    if oldest != oldest_macos:
        found.append(f"needs macOS {oldest}, not {oldest_macos}")
    if extra := sorted(dylibs - EVERY_MAC_HAS):
        found.append(f"loads {', '.join(extra)}")
    return found


def main(argv: list[str]) -> int:
    if len(argv) != 2 or argv[1] not in PROCESSORS:
        print(f"usage: check_macho.py <binary> {'|'.join(PROCESSORS)}", file=sys.stderr)
        return 2
    path, target = argv
    found = problems(Path(path).read_bytes(), target, os.environ["MACOSX_DEPLOYMENT_TARGET"])
    for problem in found:
        print(f"::error::{path} {problem}")
    return int(bool(found))


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
