from __future__ import annotations

import os
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[2] / ".github" / "scripts" / "retry.sh"

COMMAND = """#!/bin/sh
echo "$*" >> "$STATE/calls"
try=$(wc -l < "$STATE/calls")
echo "try $try" >&2
[ "$try" -gt "$FAILURES" ] || exit "$((10 + try))"
"""


class TestRetry(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.state = Path(tmp.name)
        self.executable("sleep", '#!/bin/sh\necho "$1" >> "$STATE/waits"\n')
        self.executable("download", COMMAND)

    def executable(self, name: str, text: str) -> None:
        path = self.state / name
        path.write_text(text, encoding="utf-8")
        path.chmod(0o755)

    def lines(self, name: str) -> list[str]:
        path = self.state / name
        return path.read_text(encoding="utf-8").splitlines() if path.exists() else []

    def retry(self, failures: int) -> subprocess.CompletedProcess[str]:
        env = {
            **os.environ,
            "PATH": f"{self.state}:{os.environ['PATH']}",
            "STATE": str(self.state),
            "FAILURES": str(failures),
        }
        return subprocess.run(
            [str(SCRIPT), "download", "two words", "x"],
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )

    def test_success_runs_once(self) -> None:
        proc = self.retry(failures=0)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(self.lines("calls"), ["two words x"])
        self.assertEqual(self.lines("waits"), [])

    def test_a_later_try_recovers(self) -> None:
        proc = self.retry(failures=3)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(len(self.lines("calls")), 4)
        self.assertEqual(self.lines("waits"), ["5", "15", "45"])

    def test_the_last_failure_is_reported(self) -> None:
        proc = self.retry(failures=9)
        self.assertEqual(proc.returncode, 14)
        self.assertEqual(len(self.lines("calls")), 4)
        self.assertEqual(proc.stderr.splitlines()[-1], "try 4")


if __name__ == "__main__":
    unittest.main()
