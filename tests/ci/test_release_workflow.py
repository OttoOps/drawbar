from __future__ import annotations

import os
import re
import subprocess
import textwrap
import unittest
from pathlib import Path

WORKFLOW = Path(__file__).resolve().parents[2] / ".github" / "workflows" / "release.yml"
INSTALL_ACTION = (
    Path(__file__).resolve().parents[2] / ".github" / "actions" / "install-smoke" / "action.yml"
)
TAG_STEP = "The tag matches the Cargo.toml version"


def job_block(name: str) -> str:
    text = WORKFLOW.read_text(encoding="utf-8")
    pattern = rf"^  {re.escape(name)}:\n(.*?)(?=^  [A-Za-z0-9_-]+:\n|\Z)"
    match = re.search(pattern, text, re.MULTILINE | re.DOTALL)
    if match is None:
        raise AssertionError(f"job {name!r} not found in {WORKFLOW}")
    return match.group(1)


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


class TestReleasePipelineInvariants(unittest.TestCase):
    def test_linux_builds_use_pinned_setup_mold_without_apt(self) -> None:
        block = job_block("build-linux")
        self.assertIn("rui314/setup-mold@339e96b4ff1f3bd865856ba4cbbe8818a7acb038", block)
        self.assertNotIn("apt-get", block)
        self.assertNotIn("musl-tools", block)
        self.assertIn("readelf -p .comment \"$BIN\" | grep -q 'mold '", block)

    def test_sign_macos_waits_for_macos_builds_only_and_cleans_keychain_first(self) -> None:
        block = job_block("sign-macos")
        self.assertIn("needs: [version, build-macos]", block)
        self.assertNotIn("build-linux", block)
        delete_pos = block.index("- name: Delete the temporary keychain")
        quarantine_pos = block.index("- name: A quarantined copy runs")
        checkout_pos = block.index("uses: actions/checkout@v7")
        install_pos = block.index("uses: ./.github/actions/install-smoke")
        self.assertLess(delete_pos, quarantine_pos)
        self.assertLess(delete_pos, checkout_pos)
        self.assertLess(delete_pos, install_pos)
        self.assertIn('is-tag: "true"', block)

    def test_install_jobs_and_publish_dependencies(self) -> None:
        linux_install = job_block("install-linux")
        self.assertIn("needs: [version, build-linux]", linux_install)
        self.assertIn("uses: ./.github/actions/install-smoke", linux_install)

        mac_install = job_block("install-macos")
        self.assertIn("needs: [version, build-macos]", mac_install)
        self.assertIn("!startsWith(github.ref, 'refs/tags/v')", mac_install)
        self.assertIn("uses: ./.github/actions/install-smoke", mac_install)

        publish = job_block("publish")
        self.assertIn("needs: [version, build-linux, build-macos, install-linux, sign-macos]", publish)
        sums_pos = publish.index("- name: Write SHA256SUMS")
        attest_pos = publish.index("uses: actions/attest-build-provenance@v4")
        release_pos = publish.index("- name: Create the GitHub Release")
        self.assertLess(sums_pos, attest_pos)
        self.assertLess(attest_pos, release_pos)
        for target in (
            "aarch64-apple-darwin",
            "aarch64-unknown-linux-gnu",
            "aarch64-unknown-linux-musl",
            "x86_64-apple-darwin",
            "x86_64-unknown-linux-gnu",
            "x86_64-unknown-linux-musl",
        ):
            self.assertIn(f"drawbar-$VERSION-{target}.tar.gz", publish)

    def test_no_job_level_env_uses_runner_context(self) -> None:
        text = WORKFLOW.read_text(encoding="utf-8")
        for match in re.finditer(r"^    env:\n((?:      .*\n)+)", text, re.MULTILINE):
            self.assertNotIn("runner.", match.group(1))

    def test_install_smoke_action_exists_and_uses_bash(self) -> None:
        text = INSTALL_ACTION.read_text(encoding="utf-8")
        self.assertIn("deploy/install.sh", text)
        self.assertIn("codesign --verify --strict", text)
        self.assertIn("cargo-lane.slice", text)
        steps_section = text.split("\n  steps:\n", 1)[1]
        step_blocks = re.split(r"(?m)^    - ", steps_section)
        run_steps = [b for b in step_blocks[1:] if re.search(r"(?m)^      run:", b)]
        self.assertGreaterEqual(len(run_steps), 10)
        for block in run_steps:
            name = block.splitlines()[0]
            self.assertRegex(
                block,
                r"(?m)^      shell: bash$",
                f"step {name!r} must declare shell: bash",
            )


if __name__ == "__main__":
    unittest.main()
