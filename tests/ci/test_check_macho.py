from __future__ import annotations

import importlib.util
import struct
import sys
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[2] / ".github" / "scripts" / "check_macho.py"
ARM = "aarch64-apple-darwin"
INTEL = "x86_64-apple-darwin"
SYSTEM = "/usr/lib/libSystem.B.dylib"


spec = importlib.util.spec_from_file_location("check_macho", SCRIPT)
assert spec is not None and spec.loader is not None
check_macho = importlib.util.module_from_spec(spec)
sys.modules["check_macho"] = check_macho
spec.loader.exec_module(check_macho)


def macho(processor: int, version_command: bytes, *dylibs: str) -> bytes:
    commands = [version_command]
    for dylib in dylibs:
        name = dylib.encode() + b"\0"
        name += b"\0" * (-len(name) % 8)
        commands.append(struct.pack("<6I", 0xC, 24 + len(name), 24, 0, 0, 0) + name)
    body = b"".join(commands)
    return struct.pack("<8I", 0xFEEDFACF, processor, 0, 2, len(commands), len(body), 0, 0) + body


def build_version(major: int, minor: int) -> bytes:
    return struct.pack("<6I", 0x32, 24, 1, major << 16 | minor << 8, 0, 0)


def version_min(major: int, minor: int, patch: int = 0) -> bytes:
    return struct.pack("<4I", 0x24, 16, major << 16 | minor << 8 | patch, 0)


class TestCheckMacho(unittest.TestCase):
    def test_supported_binaries_pass(self) -> None:
        arm = macho(0x0100000C, build_version(11, 0), SYSTEM)
        intel = macho(0x01000007, version_min(10, 12), SYSTEM, "/usr/lib/libiconv.2.dylib")
        self.assertEqual(check_macho.problems(arm, ARM, "11.0"), [])
        self.assertEqual(check_macho.problems(intel, INTEL, "10.12"), [])

    def test_a_newer_macos_fails(self) -> None:
        binary = macho(0x01000007, build_version(15, 0), SYSTEM)
        self.assertEqual(check_macho.problems(binary, INTEL, "10.12"), ["needs macOS 15.0, not 10.12"])
        patched = macho(0x01000007, version_min(10, 12, 6), SYSTEM)
        self.assertEqual(check_macho.problems(patched, INTEL, "10.12"), ["needs macOS 10.12.6, not 10.12"])

    def test_a_library_some_macs_lack_fails(self) -> None:
        binary = macho(0x0100000C, build_version(11, 0), SYSTEM, "/opt/homebrew/lib/libzstd.1.dylib")
        self.assertEqual(check_macho.problems(binary, ARM, "11.0"), ["loads /opt/homebrew/lib/libzstd.1.dylib"])

    def test_the_wrong_processor_or_format_fails(self) -> None:
        binary = macho(0x0100000C, build_version(11, 0), SYSTEM)
        self.assertEqual(check_macho.problems(binary, INTEL, "11.0"), [f"is not a {INTEL} Mach-O file"])
        self.assertEqual(check_macho.problems(b"\x7fELF" + bytes(60), ARM, "11.0"), [f"is not a {ARM} Mach-O file"])


if __name__ == "__main__":
    unittest.main()
