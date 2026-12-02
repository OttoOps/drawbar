from __future__ import annotations

import os
import subprocess
import textwrap
import unittest
from pathlib import Path

WORKFLOW = Path(__file__).resolve().parents[2] / ".github" / "workflows" / "release.yml"
TAG_STEP = "The tag matches the Cargo.toml version"


def step_script(name: str) -> str:
    lines = WORKFLOW.read_text(encoding="utf-8").splitlines()
    start = next(i for i, line in enumerate(lines) if line.strip() == f"- name: {name}")
    step_indent = len(lines[start]) - len(lines[start].lstrip())
    for i in range(start + 1, len(lines)):
        line = lines[i]
        indent = len(line) - len(line.lstrip())
        if line.strip() and indent <= step_indent:
            break
        if line.strip() == "run: |":
            body = []
            for raw in lines[i + 1 :]:
                if raw.strip() and len(raw) - len(raw.lstrip()) <= indent:
                    break
                body.append(raw)
            return textwrap.dedent("\n".join(body)) + "\n"
    raise AssertionError(f"step {name!r} has no run: | block")


def run_tag_check(tag: str, version: str) -> subprocess.CompletedProcess[str]:
    env = {**os.environ, "TAG": tag, "VERSION": version}
    return subprocess.run(
        ["bash", "-e", "-c", step_script(TAG_STEP)],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )


class TestTagCheck(unittest.TestCase):
    def test_matching_tag_passes(self) -> None:
        proc = run_tag_check("v0.2.0", "0.2.0")
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)

    def test_mismatched_tag_fails(self) -> None:
        proc = run_tag_check("v0.2.1", "0.2.0")
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("tag v0.2.1 does not match the Cargo.toml version 0.2.0", proc.stdout)


if __name__ == "__main__":
    unittest.main()
