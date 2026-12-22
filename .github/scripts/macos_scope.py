#!/usr/bin/env python3
"""Print true iff the diff from <base> to HEAD needs a macOS runner.

Pull requests check on Linux only unless they touch code that behaves
differently on macOS. Tags always build, sign and install on macOS.
"""

from __future__ import annotations

import re
import subprocess
import sys
from pathlib import Path

MACOS_PATHS = {
    ".github/workflows/ci.yml",
    ".github/workflows/release.yml",
    ".github/actions/install-smoke/action.yml",
    ".github/scripts/check_macho.py",
    ".github/scripts/macos_scope.py",
    ".github/scripts/retry.sh",
    "deploy/install.sh",
}

MACOS_NAME_RE = re.compile(r"macos|darwin|apple|launchd|\.plist$", re.IGNORECASE)

PLATFORM_CODE_RE = re.compile(rb"target_os|target_vendor|consts::OS")


def git(args: list[str], cwd: Path) -> bytes | None:
    proc = subprocess.run(["git", *args], cwd=cwd, capture_output=True, check=False)
    return proc.stdout if proc.returncode == 0 else None


def reason_for(path: str, base: str, head: str, repo: Path) -> str | None:
    if path in MACOS_PATHS:
        return "builds, installs or gates macOS"
    if MACOS_NAME_RE.search(path):
        return "is named for macOS"
    for rev in (base, head):
        blob = git(["show", f"{rev}:{path}"], repo)
        if blob is not None and PLATFORM_CODE_RE.search(blob):
            return f"branches on the target OS at {rev}"
    return None


def needs_macos(base: str, head: str = "HEAD", repo: Path | None = None) -> tuple[bool, list[str]]:
    cwd = repo if repo is not None else Path.cwd()
    raw = git(["diff", "--name-only", "--no-renames", base, head], cwd)
    if raw is None:
        return True, ["git diff failed, so check macOS to be safe"]
    reasons = []
    for path in raw.decode("utf-8").splitlines():
        why = reason_for(path, base, head, cwd)
        if why:
            reasons.append(f"{path} {why}")
    return bool(reasons), reasons


def main(argv: list[str]) -> int:
    if len(argv) not in {2, 3}:
        print("usage: macos_scope.py <base-rev> [head-rev]", file=sys.stderr)
        return 2
    ok, reasons = needs_macos(argv[1], argv[2] if len(argv) == 3 else "HEAD")
    for line in reasons:
        print(line, file=sys.stderr)
    print("true" if ok else "false")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
