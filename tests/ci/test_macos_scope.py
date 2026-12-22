from __future__ import annotations

import importlib.util
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[2] / ".github" / "scripts" / "macos_scope.py"
spec = importlib.util.spec_from_file_location("macos_scope", SCRIPT)
assert spec is not None and spec.loader is not None
macos_scope = importlib.util.module_from_spec(spec)
sys.modules["macos_scope"] = macos_scope
spec.loader.exec_module(macos_scope)


def git(cwd: Path, *args: str) -> str:
    return subprocess.run(
        ["git", *args], cwd=cwd, capture_output=True, text=True, check=True
    ).stdout.strip()


class TestMacosScope(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.repo = Path(self._tmp.name)
        git(self.repo, "init")
        git(self.repo, "config", "user.name", "Test")
        git(self.repo, "config", "user.email", "test@example.com")
        self.write("src/status.rs", "pub fn status() {}\n")
        self.write("src/fsmonitor.rs", '#[cfg(target_os = "linux")]\npub fn daemons() {}\n')
        self.write("deploy/install.sh", "#!/bin/sh\n")
        self.write("deploy/drawbar-maintenance.service", "[Unit]\n")
        self.commit()
        self.base = git(self.repo, "rev-parse", "HEAD")

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def write(self, path: str, text: str) -> None:
        target = self.repo / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text, encoding="utf-8")

    def commit(self) -> None:
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-m", "change")

    def scope(self) -> bool:
        ok, _ = macos_scope.needs_macos(self.base, "HEAD", self.repo)
        return ok

    def test_linux_only_change_skips_macos(self) -> None:
        self.write("src/status.rs", "pub fn status() { todo!() }\n")
        self.write("deploy/drawbar-maintenance.service", "[Unit]\nDescription=x\n")
        self.commit()
        self.assertFalse(self.scope())

    def test_platform_branching_file_needs_macos(self) -> None:
        self.write("src/fsmonitor.rs", '#[cfg(target_os = "linux")]\npub fn daemons() { todo!() }\n')
        self.commit()
        self.assertTrue(self.scope())

    def test_new_platform_branch_needs_macos(self) -> None:
        self.write("src/status.rs", 'pub fn status() { if cfg!(target_os = "linux") {} }\n')
        self.commit()
        self.assertTrue(self.scope())

    def test_removing_the_last_platform_branch_needs_macos(self) -> None:
        self.write("src/fsmonitor.rs", "pub fn daemons() {}\n")
        self.commit()
        self.assertTrue(self.scope())

    def test_installer_needs_macos(self) -> None:
        self.write("deploy/install.sh", "#!/bin/sh\necho hi\n")
        self.commit()
        self.assertTrue(self.scope())

    def test_macos_named_file_needs_macos(self) -> None:
        self.write("deploy/com.ottoops.drawbar.plist", "<plist/>\n")
        self.commit()
        self.assertTrue(self.scope())

    def test_ci_workflow_needs_macos(self) -> None:
        self.write(".github/workflows/ci.yml", "name: ci\n")
        self.commit()
        self.assertTrue(self.scope())

    def test_release_workflow_needs_macos(self) -> None:
        self.write(".github/workflows/release.yml", "name: release\n")
        self.commit()
        self.assertTrue(self.scope())

    def test_install_smoke_action_needs_macos(self) -> None:
        self.write(".github/actions/install-smoke/action.yml", "name: smoke\n")
        self.commit()
        self.assertTrue(self.scope())

    def test_download_retry_needs_macos(self) -> None:
        self.write(".github/scripts/retry.sh", "#!/usr/bin/env bash\n")
        self.commit()
        self.assertTrue(self.scope())

    def test_bad_base_fails_toward_macos(self) -> None:
        ok, _ = macos_scope.needs_macos("0" * 40, "HEAD", self.repo)
        self.assertTrue(ok)


if __name__ == "__main__":
    unittest.main()
