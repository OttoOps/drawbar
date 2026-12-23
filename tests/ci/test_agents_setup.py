from __future__ import annotations

import concurrent.futures
import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from typing import Any

from test_pool_command_policy import FAKE_BOAT

ROOT = Path(__file__).resolve().parents[2]
DRAWBAR = Path(os.environ.get("DRAWBAR_BIN") or ROOT / "target/debug/drawbar")
NPM = shutil.which("npm")
NODE = shutil.which("node")

NPM_LEDGER = r'''#!/usr/bin/python3
import json
import os
import sys
from pathlib import Path

with Path(os.environ["FAKE_NPM_LOG"]).open("a") as log:
    log.write(json.dumps({"args": sys.argv[1:], "cwd": os.getcwd()}) + "\n")
if os.environ.get("FAKE_NPM_FAIL_SET") and sys.argv[1:3] == ["config", "set"]:
    sys.exit(1)
os.execv(os.environ["FIXTURE_NPM"], [os.environ["FIXTURE_NPM"], *sys.argv[1:]])
'''

FAKE_GIT = r'''#!/usr/bin/python3
import json
import os
import sys
from pathlib import Path

with Path(os.environ["FAKE_GIT_LOG"]).open("a") as log:
    log.write(json.dumps(sys.argv[1:]) + "\n")
origin = Path(os.environ["FAKE_ORIGIN"])
if sys.argv[1:] == ["remote", "get-url", "origin"] and origin.is_file():
    print(origin.read_text().strip())
else:
    sys.exit(1)
'''


@unittest.skipUnless(sys.platform == "linux" and DRAWBAR.is_file(), "needs an already built Linux drawbar")
@unittest.skipUnless(NPM and NODE, "needs npm and node for isolated offline npm configuration")
class AgentsSetupTest(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory(prefix="drawbar-agents-setup-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.home = self.root / "home"
        self.opt = self.home / ".local/opt/drawbar"
        self.bin = self.home / ".local/bin"
        self.fake = self.root / "fake"
        self.work = self.root / "work"
        self.config = self.home / ".config/drawbar/config.toml"
        self.launcher = self.config.parent / "npm-shell"
        self.rule = self.opt / "boat-only"
        self.npmrc = self.home / ".npmrc"
        self.state = self.home / ".local/state/drawbar/pool/pool.json"
        for path in (self.home, self.home / ".local", self.opt.parent, self.opt, self.bin,
                     self.home / ".config", self.fake, self.work, self.config.parent,
                     self.root / "pool-config", self.root / "runtime", self.root / "tmp"):
            path.mkdir(parents=True, exist_ok=True)
            path.chmod(0o700)
        self.binary = self.opt / "drawbar"
        shutil.copy2(DRAWBAR, self.binary)
        for name in ("drawbar", "cargo", "cargo-lane", "browser-lane", "boat"):
            (self.bin / name).symlink_to(self.binary)
        assert NODE is not None
        (self.fake / "node").symlink_to(Path(NODE).resolve())
        for name, source in (("npm", NPM_LEDGER), ("git", FAKE_GIT), ("boat", FAKE_BOAT)):
            path = self.fake / name
            path.write_text(source)
            path.chmod(0o755)
        (self.work / "origin").write_text("https://github.com/acme/widgets.git\n")
        (self.work / "package.json").write_text(json.dumps({
            "name": "drawbar-setup-fixture", "version": "1.0.0",
            "scripts": {"greet": "printf 'fixture script ran\\n'"},
        }))
        (self.root / "global.npmrc").write_text("")
        self.npmrc.write_text("fund=false\naudit=false\n")
        (self.fake / "controls.json").write_text(json.dumps({"limits": {
            "canStart": True, "startWindowFull": None,
            "planIncluded": {"vmHoursRemaining": 10000},
            "starts": {"day": {"used": 0, "remaining": 500},
                       "hour": {"remaining": 100}, "minute": {"remaining": 10}},
        }}))
        self.config.write_text(
            '# Existing approvals and quotas must survive setup.\n'
            '[lane]\nenabled = true\n'
            '[lane.cargo]\noffload_repos = ["acme/widgets:1:2"]\n'
            '[lane.browser]\nrepos = ["acme/browser"]\n'
            '[pool]\nenabled = true\nmin_plan_hours = 75\n'
            f'boat = {json.dumps(str(self.fake / "boat"))}\n'
            f'boat_config_home = {json.dumps(str(self.root / "pool-config"))}\n'
            '[pool.agent]\nmax_running = 2\nmax_running_size = 2\n'
            'ease_below = 0\nmax_growth = 1\nwait_secs = 0\n'
            '[pool.agent.groups.browser]\nmax_held = 1\n'
        )

    def env(self, **extra: str) -> dict[str, str]:
        assert NPM is not None
        return {
            "PATH": f"{self.bin}:{self.fake}:/usr/bin:/bin",
            "HOME": str(self.home), "TMPDIR": str(self.root / "tmp"),
            "XDG_RUNTIME_DIR": str(self.root / "runtime"),
            "XDG_CACHE_HOME": str(self.home / ".cache"),
            "XDG_DATA_HOME": str(self.home / ".local/share"),
            "T3CODE_THREAD_ID": "setup-fixture",
            "FIXTURE_NPM": str(Path(NPM).resolve()),
            "FAKE_NPM_LOG": str(self.fake / "npm.calls"),
            "FAKE_GIT_LOG": str(self.fake / "git.calls"),
            "FAKE_ORIGIN": str(self.work / "origin"),
            "FAKE_BOAT_DIR": str(self.fake),
            "npm_config_globalconfig": str(self.root / "global.npmrc"),
            "npm_config_prefix": str(self.home / ".local"),
            "npm_config_cache": str(self.home / ".cache/npm"),
            "npm_config_offline": "true", "npm_config_update_notifier": "false",
            "npm_config_audit": "false", "npm_config_fund": "false",
            **extra,
        }

    def call(self, *args: str, code: int = 0, env: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
        result = subprocess.run(args, cwd=self.work, env=env or self.env(),
                                stdin=subprocess.DEVNULL, capture_output=True, text=True, check=False, timeout=30)
        self.assertEqual(result.returncode, code, f"{args!r}\n{result.stdout}\n{result.stderr}")
        return result

    def agents(self, *args: str, code: int = 0, env: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
        return self.call("drawbar", "agents", *args, code=code, env=env)

    def status(self, env: dict[str, str] | None = None) -> dict[str, Any]:
        status = json.loads(self.agents("status", "--json", env=env).stdout)
        assert isinstance(status, dict)
        return status

    def npm_calls(self) -> list[dict[str, Any]]:
        path = self.fake / "npm.calls"
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    def boat_calls(self, verb: str) -> list[dict[str, Any]]:
        path = self.fake / "calls"
        calls = [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []
        return [call for call in calls if call["args"][0] == verb]

    def unchanged_files(self, *paths: Path) -> dict[Path, tuple[bytes, int, int, int]]:
        return {path: (path.read_bytes(), path.stat().st_mode, path.stat().st_ino, path.stat().st_mtime_ns)
                for path in paths}

    def test_enable_rejects_an_untrusted_launcher_directory_before_registration(self) -> None:
        for directory in (self.config.parent, self.home / ".config"):
            directory.chmod(0o770)
            result = self.agents("enable", code=1)
            self.assertIn(str(directory), result.stderr)
            directory.chmod(0o700)
            self.assertFalse(self.rule.exists())
            self.assertFalse(self.launcher.exists())
            self.assertNotIn("script-shell", self.npmrc.read_text())

    def test_enable_refuses_a_redirected_user_config(self) -> None:
        alternate = self.root / "another.npmrc"
        for key in ("npm_config_userconfig", "NPM_CONFIG_USERCONFIG"):
            result = self.agents("enable", code=1, env=self.env(**{key: str(alternate)}))
            self.assertIn("userconfig", result.stderr)
            self.assertFalse(self.rule.exists())
            self.assertFalse(self.launcher.exists())
            self.assertFalse(alternate.exists())
        self.agents("enable", env=self.env(npm_config_userconfig=str(self.npmrc)))
        self.assertTrue(self.status()["npm"])

    def test_enable_is_idempotent_and_preserves_settings(self) -> None:
        before = self.config.read_bytes()
        self.agents("enable")
        self.assertEqual(self.config.read_bytes(), before)
        self.assertEqual(self.rule.read_bytes(), b"")
        self.assertEqual(stat.S_IMODE(self.rule.stat().st_mode), 0o600)
        self.assertTrue(os.access(self.launcher, os.X_OK))
        selected = self.call("npm", "config", "get", "script-shell", "--location=user").stdout.strip()
        self.assertEqual(selected, str(self.launcher))
        self.assertIn("fund=false", self.npmrc.read_text())
        self.assertIn("audit=false", self.npmrc.read_text())
        paths = (self.config, self.rule, self.launcher, self.npmrc)
        installed = self.unchanged_files(*paths)
        self.agents("enable")
        self.assertEqual(self.unchanged_files(*paths), installed)
        setters = [call for call in self.npm_calls() if call["args"][:2] == ["config", "set"]]
        self.assertEqual(len(setters), 1)
        self.assertEqual(setters[0]["cwd"], str(self.home))
        self.assertFalse((self.fake / "calls").exists())
        self.assertIn("fixture script ran", self.call("npm", "run", "greet", "--silent").stdout)

    def test_status_reports_routing_approvals_and_limits(self) -> None:
        before = self.status()
        expected = {"policy": "standard", "agent": True, "repository": "acme/widgets", "cargo": True,
                    "browser": False, "npm": False, "missingShims": [], "offloadDisabled": False,
                    "minPlanHours": 75, "growthPercent": 100, "maxRunning": 2, "baseRunning": 2,
                    "maxBrowser": 1, "baseBrowser": 1, "maxSize": 2, "baseSize": 2, "maxGrowth": 1}
        self.assertEqual(before, expected)
        self.assertEqual(self.agents().stdout, self.agents("status").stdout)
        self.agents("enable")
        after = self.status()
        self.assertIn(after["policy"], ("boat", "permit"))
        expected.update(policy=after["policy"], npm=True)
        self.assertEqual(after, expected)
        text = self.agents("status").stdout
        for phrase in ("Session    agent", "Repository acme/widgets", "Cargo approved", "browser blocked",
                       "Drawbar script shell active", "Up to 2 agent slots", "75 VM-hours reserved",
                       "Up to 1 lease (base 1)", "Combined limit of 2", "drawbar agents allow browser"):
            self.assertIn(phrase, text)
        self.assertEqual(self.agents("local").stdout, self.agents("local", "status").stdout)
        self.assertFalse((self.fake / "calls").exists())

    def test_status_handles_missing_origin_and_missing_shim(self) -> None:
        self.agents("enable")
        (self.work / "origin").unlink()
        (self.bin / "browser-lane").unlink()
        status = self.status()
        self.assertIsNone(status["repository"])
        self.assertFalse(status["cargo"] or status["browser"])
        self.assertEqual(status["missingShims"], ["browser-lane"])
        text = self.agents("status").stdout
        self.assertIn("no supported GitHub origin", text)
        self.assertIn("Put ~/.local/bin first for browser-lane", text)

    def test_agent_cannot_remove_the_policy_or_install_without_either_shim(self) -> None:
        self.agents("enable")
        original = self.config.read_text()
        for action, section in [("uninstall", None), ("install", "pool"), ("install", "lane")]:
            with self.subTest(action=action, section=section):
                if section:
                    self.config.write_text(original.replace(f"[{section}]\nenabled = true", f"[{section}]\nenabled = false"))
                paths = (self.rule, self.binary, self.config, self.launcher, self.npmrc)
                before = self.unchanged_files(*paths)
                error = self.call("drawbar", action, code=1)
                self.assertIn("only the owner outside an agent", error.stderr)
                self.assertEqual(self.unchanged_files(*paths), before)
                for name in ("cargo", "boat", "browser-lane"):
                    self.assertEqual((self.bin / name).resolve(), self.binary)
        self.assertFalse((self.fake / "calls").exists())

    def test_unusable_pool_state_stops_setup_before_registering_npm(self) -> None:
        (self.home / ".local").chmod(0o775)
        before = self.unchanged_files(self.npmrc, self.config)
        failure = self.agents("enable", code=1)
        self.assertIn("cannot use the shared queue", failure.stderr)
        self.assertFalse(self.rule.exists() or self.launcher.exists())
        self.assertEqual(self.unchanged_files(self.npmrc, self.config), before)
        self.assertFalse(self.npm_calls())

    def test_custom_user_npm_shell_is_preserved(self) -> None:
        self.npmrc.write_text("fund=false\nscript-shell=/bin/bash\n")
        paths = (self.config, self.npmrc)
        before = self.unchanged_files(*paths)
        failure = self.agents("enable", code=1)
        self.assertIn("custom script-shell", failure.stderr)
        self.assertEqual(self.unchanged_files(*paths), before)
        self.assertFalse(self.rule.exists() or self.launcher.exists())
        self.assertEqual(self.status()["policy"], "standard")
        self.assertFalse(any(call["args"][:2] == ["config", "set"] for call in self.npm_calls()))

    def test_environment_npm_shell_conflict_does_not_activate(self) -> None:
        env = self.env(npm_config_script_shell="/bin/bash")
        paths = (self.config, self.npmrc)
        before = self.unchanged_files(*paths)
        self.assertIn("custom script-shell", self.agents("enable", code=1, env=env).stderr)
        self.assertEqual(self.unchanged_files(*paths), before)
        self.assertFalse(self.rule.exists() or self.launcher.exists())

    def test_doctor_checks_project_routing_only_after_enable(self) -> None:
        def checks(**extra: str) -> dict[str, dict[str, str]]:
            result = subprocess.run(["drawbar", "doctor", "--json"], cwd=self.work, env=self.env(**extra),
                                    stdin=subprocess.DEVNULL, capture_output=True, text=True, check=False, timeout=30)
            return {c["id"]: c for c in json.loads(result.stdout)["checks"]}

        self.assertNotIn("lane.agents", checks())
        self.agents("enable")
        self.assertEqual(checks()["lane.agents"]["level"], "ok")
        other = self.root / "project" / "drawbar"
        other.mkdir(parents=True)
        (other / "config.toml").write_text("[lane]\nenabled=false\n[pool]\nenabled=false\n")
        managed = checks(XDG_CONFIG_HOME=str(other.parent))
        self.assertEqual(managed["lane.agents"]["level"], "ok")
        self.assertEqual(managed["pool.shim"]["level"], "ok")
        self.assertNotIn("enabled = false", managed["lane.install"]["message"])
        (self.work / ".npmrc").write_text("script-shell=/bin/bash\n")
        conflict = checks()["lane.agents"]
        self.assertEqual(conflict["level"], "fail")
        self.assertIn("project .npmrc", conflict["fix"])
        self.assertFalse(self.boat_calls("new"))

    def test_project_npm_shell_conflict_is_reported_without_overwriting(self) -> None:
        project_npmrc = self.work / ".npmrc"
        project_npmrc.write_text("script-shell=/bin/bash\n")
        before = self.unchanged_files(project_npmrc)
        self.agents("enable")
        self.assertEqual(self.unchanged_files(project_npmrc), before)
        self.assertFalse(self.status()["npm"])
        self.assertIn("not routed here", self.agents("status").stdout)
        project_npmrc.unlink()
        self.assertTrue(self.status()["npm"])

    def test_existing_launcher_is_preserved(self) -> None:
        self.launcher.write_text("#!/bin/sh\nexec /bin/sh \"$@\"\n")
        self.launcher.chmod(0o755)
        paths = (self.config, self.launcher, self.npmrc)
        before = self.unchanged_files(*paths)
        self.agents("enable", code=1)
        self.assertEqual(self.unchanged_files(*paths), before)
        self.assertFalse(self.rule.exists())

    def test_npm_failure_leaves_policy_inactive_and_enable_can_retry(self) -> None:
        paths = (self.config, self.npmrc)
        before = self.unchanged_files(*paths)
        failure = self.agents("enable", code=1, env=self.env(FAKE_NPM_FAIL_SET="1"))
        self.assertIn("npm config set failed", failure.stderr)
        self.assertEqual(self.unchanged_files(*paths), before)
        self.assertFalse(self.rule.exists())
        self.assertEqual(self.status()["policy"], "standard")
        self.agents("enable")
        self.assertTrue(self.status()["npm"])
        self.assertTrue(self.rule.is_file())

    def test_agents_cannot_change_local_switch_or_approvals(self) -> None:
        self.agents("enable")
        paths = (self.config, self.rule, self.launcher, self.npmrc)
        before = self.unchanged_files(*paths)
        policy = self.status()["policy"]
        local = self.agents("local", "status").stdout
        for marker in ("T3CODE_THREAD_ID", "CODEX_THREAD_ID", "CLAUDECODE"):
            env = self.env(T3CODE_THREAD_ID="")
            env[marker] = "fixture-agent"
            for args in (("local", "on"), ("local", "off"), ("allow", "cargo"),
                         ("allow", "browser"), ("allow", "both")):
                with self.subTest(marker=marker, command=args):
                    refused = self.agents(*args, code=77, env=env)
                    self.assertIn("owner", refused.stderr)
                    self.assertEqual(self.unchanged_files(*paths), before)
                    self.assertEqual(self.status()["policy"], policy)
                    self.assertEqual(self.agents("local", "status").stdout, local)
        self.assertFalse((self.fake / "calls").exists())

    def test_project_xdg_directories_share_pool_and_concurrent_quota(self) -> None:
        self.agents("enable")
        environments = []
        project_states = []
        for index in range(8):
            project = self.root / f"project-{index}"
            config = project / "config/drawbar/config.toml"
            config.parent.mkdir(parents=True)
            config.write_bytes(self.config.read_bytes())
            project_state = project / "state"
            project_state.mkdir()
            project_states.append(project_state)
            environments.append(self.env(XDG_CONFIG_HOME=str(config.parent.parent),
                                         XDG_STATE_HOME=str(project_state), T3CODE_THREAD_ID=f"project-{index}"))

        def acquire(env: dict[str, str]) -> subprocess.CompletedProcess[str]:
            return subprocess.run(["drawbar", "pool", "acquire", "agent", "--wait", "0"],
                                  cwd=self.work, env=env, stdin=subprocess.DEVNULL,
                                  capture_output=True, text=True, check=False, timeout=30)

        with concurrent.futures.ThreadPoolExecutor(max_workers=8) as workers:
            results = list(workers.map(acquire, environments))
        self.assertEqual(sorted(result.returncode for result in results), [0, 0] + [75] * 6,
                         [(result.returncode, result.stdout, result.stderr) for result in results])
        acquired = [json.loads(result.stdout) for result in results if result.returncode == 0]
        self.assertEqual(len({item["id"] for item in acquired}), 2)
        self.assertEqual(len(self.boat_calls("new")), 2)
        self.assertTrue(self.state.is_file())
        for env, project_state in zip(environments, project_states):
            status = json.loads(self.call("drawbar", "pool", "status", "--json", env=env).stdout)
            self.assertEqual({member["id"] for member in status["members"]}, {item["id"] for item in acquired})
            self.assertEqual(status["agents"]["maxRunning"], 2)
            self.assertFalse((project_state / "drawbar/pool").exists())
            self.assertEqual(self.status(env)["maxRunning"], 2)
        for item in acquired:
            self.call("drawbar", "pool", "release", item["lease"], env=environments[-1])
        reused = self.call("boat", "new", env=environments[0]).stdout.strip()
        self.assertIn(reused, {item["id"] for item in acquired})
        self.call("boat", "delete", reused, env=environments[0])
        self.assertEqual(len(self.boat_calls("new")), 2)
        self.assertFalse(self.boat_calls("delete") or self.boat_calls("stop"))
        for verb in ("new", "limits", "list", "extend"):
            for call in self.boat_calls(verb):
                self.assertEqual(call["config"], str(self.root / "pool-config"))
                self.assertEqual(call["no_update"], "1")


if __name__ == "__main__":
    unittest.main()
