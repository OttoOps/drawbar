from __future__ import annotations

import importlib.util
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from types import ModuleType

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPTS_DIR = REPO_ROOT / ".github" / "scripts"


def load_script(name: str) -> ModuleType:
    path = SCRIPTS_DIR / f"{name}.py"
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


is_release_bump = load_script("is_release_bump")
changelog_notes = load_script("changelog_notes")


def git(cwd: Path, *args: str) -> str:
    proc = subprocess.run(
        ["git", *args],
        cwd=cwd,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        check=True,
    )
    return proc.stdout.strip()


class TestIsReleaseBump(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.repo = Path(self._tmp.name)
        git(self.repo, "init")
        git(self.repo, "config", "user.name", "Test")
        git(self.repo, "config", "user.email", "test@example.com")
        (self.repo / "Cargo.toml").write_text(
            '[package]\nname = "drawbar"\nversion = "0.24.0"\nedition = "2024"\n',
            encoding="utf-8",
        )
        (self.repo / "Cargo.lock").write_text(
            'version = 4\n\n[[package]]\nname = "drawbar"\nversion = "0.24.0"\n'
            '\n[[package]]\nname = "anyhow"\nversion = "1.0.0"\n'
            'source = "registry+https://github.com/rust-lang/crates.io-index"\n',
            encoding="utf-8",
        )
        (self.repo / "CHANGELOG.md").write_text("# Changelog\n\n## [Unreleased]\n", encoding="utf-8")
        (self.repo / "src").mkdir()
        (self.repo / "src" / "main.rs").write_text("fn main() {}\n", encoding="utf-8")
        git(self.repo, "add", ".")
        git(self.repo, "commit", "-m", "initial")
        self.base = git(self.repo, "rev-parse", "HEAD")

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def _bump(self, new_ver: str = "0.24.1", lock_ver: str | None = None) -> None:
        lock_v = new_ver if lock_ver is None else lock_ver
        (self.repo / "Cargo.toml").write_text(
            f'[package]\nname = "drawbar"\nversion = "{new_ver}"\nedition = "2024"\n',
            encoding="utf-8",
        )
        (self.repo / "Cargo.lock").write_text(
            f'version = 4\n\n[[package]]\nname = "drawbar"\nversion = "{lock_v}"\n'
            '\n[[package]]\nname = "anyhow"\nversion = "1.0.0"\n'
            'source = "registry+https://github.com/rust-lang/crates.io-index"\n',
            encoding="utf-8",
        )
        (self.repo / "CHANGELOG.md").write_text(
            f"# Changelog\n\n## [Unreleased]\n\n## [{new_ver}] - 2026-12-01\n\n- fix\n",
            encoding="utf-8",
        )

    def test_accepts_pure_release_bump(self) -> None:
        self._bump("0.24.1")
        git(self.repo, "add", ".")
        git(self.repo, "commit", "-m", "chore: release v0.24.1")
        ok, msg = is_release_bump.check_release_bump(self.base, "HEAD", self.repo)
        self.assertTrue(ok, msg)

    def test_rejects_extra_source_file(self) -> None:
        self._bump("0.24.1")
        (self.repo / "src" / "main.rs").write_text("fn main() { println!(\"hi\"); }\n", encoding="utf-8")
        git(self.repo, "add", ".")
        git(self.repo, "commit", "-m", "chore: release with code")
        ok, msg = is_release_bump.check_release_bump(self.base, "HEAD", self.repo)
        self.assertFalse(ok, msg)

    def test_rejects_dependency_change_in_cargo_toml(self) -> None:
        self._bump("0.24.1")
        (self.repo / "Cargo.toml").write_text(
            '[package]\nname = "drawbar"\nversion = "0.24.1"\nedition = "2024"\n'
            '\n[dependencies]\nanyhow = "1"\n',
            encoding="utf-8",
        )
        git(self.repo, "add", ".")
        git(self.repo, "commit", "-m", "chore: release with dep")
        ok, msg = is_release_bump.check_release_bump(self.base, "HEAD", self.repo)
        self.assertFalse(ok, msg)

    def test_rejects_dependency_change_in_cargo_lock(self) -> None:
        self._bump("0.24.1")
        (self.repo / "Cargo.lock").write_text(
            'version = 4\n\n[[package]]\nname = "drawbar"\nversion = "0.24.1"\n'
            '\n[[package]]\nname = "anyhow"\nversion = "1.0.99"\n'
            'source = "registry+https://github.com/rust-lang/crates.io-index"\n',
            encoding="utf-8",
        )
        git(self.repo, "add", ".")
        git(self.repo, "commit", "-m", "chore: lock dep bump")
        ok, msg = is_release_bump.check_release_bump(self.base, "HEAD", self.repo)
        self.assertFalse(ok, msg)

    def test_rejects_mismatched_lockfile_version(self) -> None:
        self._bump("0.24.1", lock_ver="0.24.2")
        git(self.repo, "add", ".")
        git(self.repo, "commit", "-m", "chore: lock mismatch")
        ok, msg = is_release_bump.check_release_bump(self.base, "HEAD", self.repo)
        self.assertFalse(ok, msg)

    def test_rejects_missing_lockfile_update(self) -> None:
        (self.repo / "Cargo.toml").write_text(
            '[package]\nname = "drawbar"\nversion = "0.24.1"\nedition = "2024"\n',
            encoding="utf-8",
        )
        git(self.repo, "add", ".")
        git(self.repo, "commit", "-m", "chore: forgot Cargo.lock")
        ok, msg = is_release_bump.check_release_bump(self.base, "HEAD", self.repo)
        self.assertFalse(ok, msg)

    def test_rejects_invalid_semver(self) -> None:
        self._bump("not-a-version")
        git(self.repo, "add", ".")
        git(self.repo, "commit", "-m", "chore: bad version")
        ok, msg = is_release_bump.check_release_bump(self.base, "HEAD", self.repo)
        self.assertFalse(ok, msg)

    def test_rejects_empty_diff(self) -> None:
        ok, msg = is_release_bump.check_release_bump(self.base, "HEAD", self.repo)
        self.assertFalse(ok, msg)


class TestChangelogNotes(unittest.TestCase):
    SAMPLE = """# Changelog

## [Unreleased]

## [0.24.0](https://github.com/OttoOps/drawbar/compare/v0.23.0...v0.24.0) - 2026-12-01

### Added

- one thing

### Fixed

- another thing

## [0.23.0] - 2026-11-30

### Fixed

- older fix
"""

    def test_extracts_version_with_compare_link(self) -> None:
        notes = changelog_notes.extract_notes(self.SAMPLE, "v0.24.0")
        self.assertIn("### Added\n\n- one thing", notes)
        self.assertIn("### Fixed\n\n- another thing", notes)
        self.assertNotIn("older fix", notes)
        self.assertTrue(
            notes.endswith(
                "**Full Changelog**: https://github.com/OttoOps/drawbar/compare/v0.23.0...v0.24.0\n"
            )
        )

    def test_extracts_version_without_compare_link(self) -> None:
        notes = changelog_notes.extract_notes(self.SAMPLE, "0.23.0")
        self.assertEqual(notes, "### Fixed\n\n- older fix\n")

    def test_raises_on_missing_version(self) -> None:
        with self.assertRaises(ValueError):
            changelog_notes.extract_notes(self.SAMPLE, "9.9.9")

    def test_raises_on_empty_section(self) -> None:
        with self.assertRaises(ValueError):
            changelog_notes.extract_notes("## [Unreleased]\n\n## [0.1.0]\n\n## [0.0.1]\n- x\n", "0.1.0")

    def test_missing_changelog_exits_nonzero_for_the_fallback(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            missing = str(Path(tmp) / "CHANGELOG.md")
            self.assertEqual(changelog_notes.main(["changelog_notes.py", missing, "0.1.0"]), 1)



if __name__ == "__main__":
    unittest.main()
