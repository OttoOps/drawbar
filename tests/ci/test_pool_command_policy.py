from __future__ import annotations

import concurrent.futures
import json
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
DRAWBAR = Path(os.environ.get("DRAWBAR_BIN", ROOT / "target/debug/drawbar"))

FAKE_BOAT = r'''#!/usr/bin/python3
import fcntl
import json
import os
import sys
import time
from pathlib import Path

root = Path(os.environ["FAKE_BOAT_DIR"])
args = sys.argv[1:]
with (root / "lock").open("a") as lock:
    fcntl.flock(lock, fcntl.LOCK_EX)
    with (root / "calls").open("a") as log:
        log.write(json.dumps({"args": args, "config": os.environ.get("XDG_CONFIG_HOME"),
                              "no_update": os.environ.get("BOAT_NO_UPDATE")}) + "\n")
    state = root / "boxes.json"
    boxes = json.loads(state.read_text()) if state.exists() else {}
    controls = json.loads((root / "controls.json").read_text())
    verb = args[0]
    def value(flag, default=""):
        return args[args.index(flag) + 1] if flag in args else default
    def emit(value):
        print(json.dumps(value))
    if verb == "limits":
        emit(controls["limits"])
    elif verb == "list":
        emit({"sandboxes": list(boxes.values())})
    elif verb == "info":
        if args[1] not in boxes:
            emit({"error": "not_found"})
            sys.exit(1)
        emit({"sandbox": boxes[args[1]]})
    elif verb == "snapshots":
        emit({"named": [{"name": "rust-base"}, {"name": "web-golden-acme--widgets"}], "saved": []})
    elif verb == "new":
        if controls.get("new_error"):
            emit({"error": controls["new_error"]})
            sys.exit(1)
        seq = root / "sequence"
        n = int(seq.read_text()) + 1 if seq.exists() else 1
        seq.write_text(str(n))
        key = f"bx_{n}"
        ttl = int(value("--ttl", "3600"))
        now = time.time()
        stamp = lambda t: time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(t))
        boxes[key] = {"id": key, "name": value("--name"), "state": "running", "hydrated": True,
                      "createdAt": stamp(now), "stoppedAt": None, "archiveAfter": stamp(now + ttl),
                      "ttlSeconds": ttl}
        state.write_text(json.dumps(boxes))
        emit({"event": "created", "id": key})
        emit({"event": "ready", "id": key})
    elif verb in ("extend", "resume", "stop", "delete"):
        key = args[1]
        if key not in boxes:
            emit({"error": "not_found"})
            sys.exit(1)
        if verb == "delete":
            del boxes[key]
        elif verb in ("resume", "stop"):
            boxes[key]["state"] = "running" if verb == "resume" else "stopped"
        state.write_text(json.dumps(boxes))
    elif verb == "exec":
        sys.exit(controls.get("exec_code", 0))
    elif verb == "ssh":
        sys.exit(1)
    elif verb not in ("push", "billing", "env", "api-key"):
        sys.exit(2)
'''


@unittest.skipUnless(DRAWBAR.is_file(), "needs an already built drawbar")
class PoolCommandPolicyTest(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory(prefix="drawbar-command-policy-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        for name in ("home", "config/drawbar", "state", "fake", "bin", "pool-config", "work"):
            (self.root / name).mkdir(parents=True, exist_ok=True)
            (self.root / name).chmod(0o700)
        self.real_boat = self.root / "fake/boat"
        self.real_boat.write_text(FAKE_BOAT)
        self.real_boat.chmod(0o755)
        (self.root / "bin/boat").symlink_to(DRAWBAR.resolve())
        (self.root / "bin/drawbar").symlink_to(DRAWBAR.resolve())
        self.controls: dict[str, Any] = {"limits": {
            "canStart": True, "startWindowFull": None, "planIncluded": {"vmHoursRemaining": 10000},
            "starts": {"day": {"used": 0, "remaining": 500}, "hour": {"remaining": 100},
                       "minute": {"remaining": 10}},
        }}
        self.write_controls()
        self.set_config()

    def write_controls(self) -> None:
        (self.root / "fake/controls.json").write_text(json.dumps(self.controls))

    def set_config(self, agent: str = "", cargo: str = "", extra: str = "") -> None:
        (self.root / "config/drawbar/config.toml").write_text(
            f'[pool]\nboat = {json.dumps(str(self.real_boat))}\n'
            f'boat_config_home = {json.dumps(str(self.root / "pool-config"))}\n'
            f'[pool.agent]\nwait_secs = 0\n{agent}\n[pool.cargo]\nwait_secs = 0\n{cargo}\n{extra}\n'
        )

    def env(self, **extra: str) -> dict[str, str]:
        return {"PATH": f'{self.root / "bin"}:{self.root / "fake"}:/usr/bin:/bin',
                "HOME": str(self.root / "home"), "XDG_CONFIG_HOME": str(self.root / "config"),
                "XDG_STATE_HOME": str(self.root / "state"), "FAKE_BOAT_DIR": str(self.root / "fake"),
                "T3CODE_THREAD_ID": "fixture-agent", **extra}

    def call(self, *args: str, env: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
        return subprocess.run(args, env=env or self.env(), cwd=self.root / "work", stdin=subprocess.DEVNULL,
                              capture_output=True, text=True, check=False, timeout=30)

    def pool(self, *args: str, code: int = 0) -> dict[str, Any]:
        result = self.call("drawbar", "pool", *args)
        self.assertEqual(result.returncode, code, result.stderr + result.stdout)
        report = json.loads(result.stdout)
        assert isinstance(report, dict)
        return report

    def calls(self, verb: str) -> list[dict[str, Any]]:
        path = self.root / "fake/calls"
        calls = [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []
        return [call for call in calls if call["args"][0] == verb]

    def test_shim_reuses_warm_sandbox_and_keeps_config_boundary(self) -> None:
        first = self.call("boat", "new", "--type", "large", "--name", "work")
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertEqual(self.call("boat", "exec", "work", "--", "true").returncode, 0)
        self.assertEqual(self.call("boat", "delete", "work").returncode, 0)
        second = self.call("boat", "new", "--type=large", env=self.env(T3CODE_THREAD_ID="another"))
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertEqual(first.stdout, second.stdout)
        self.assertEqual(len(self.calls("new")), 1)
        self.assertEqual(len(self.calls("extend")), 1)
        self.assertEqual(self.calls("exec")[0]["config"], str(self.root / "config"))
        self.assertEqual(self.calls("new")[0]["config"], str(self.root / "pool-config"))
        self.assertEqual(self.calls("new")[0]["no_update"], "1")
        self.assertFalse(self.calls("stop") or self.calls("delete"))

    def test_run_returns_remote_exit_and_releases_lease(self) -> None:
        self.controls["exec_code"] = 7
        self.write_controls()
        result = self.call("boat", "run", "--", "false")
        self.assertEqual(result.returncode, 7, result.stderr)
        self.assertEqual(self.pool("acquire", "agent")["via"], "running")
        self.assertEqual(len(self.calls("new")), 1)

    def test_run_clears_push_destination_before_upload(self) -> None:
        push = self.root / "input"
        push.mkdir()
        result = self.call("boat", "run", "--push", str(push), "--", "true")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("rm -rf", " ".join(self.calls("exec")[0]["args"]))
        self.assertEqual(len(self.calls("push")), 1)

    def test_other_session_cannot_hand_back_a_lease(self) -> None:
        key = self.call("boat", "new").stdout.strip()
        result = self.call("boat", "delete", key, env=self.env(T3CODE_THREAD_ID="other"))
        self.assertEqual(result.returncode, 0, result.stderr)
        members = json.loads((self.root / "state/drawbar/pool/pool.json").read_text())["members"]
        self.assertEqual(members[key]["status"], "leased")
        self.assertFalse(self.calls("delete") or self.calls("stop"))

    def test_supported_agent_refusals_never_start(self) -> None:
        for args in (("--count", "2"), ("--host", "sample"), ("--org", "sample"), ("--personal",),
                     ("--api-url", "https://boat.invalid")):
            with self.subTest(args=args):
                result = self.call("boat", "new", *args)
                self.assertEqual(result.returncode, 77, result.stderr)
        self.assertFalse(self.calls("new"))

    def test_account_reads_pass_and_account_changes_refuse(self) -> None:
        for args in (("billing",), ("env", "list"), ("api-key", "usage")):
            self.assertEqual(self.call("boat", *args).returncode, 0)
        for change in (("billing", "upgrade"), ("env", "set", "EXAMPLE=value"), ("api-key", "create")):
            self.assertEqual(self.call("boat", *change).returncode, 77)
        self.assertEqual([len(self.calls(v)) for v in ("billing", "env", "api-key")], [1, 1, 1])

    def test_group_limits_also_apply_to_warm_reuse(self) -> None:
        self.set_config(extra="[pool.agent.groups.browser]\nmax_held = 1")
        first = self.pool("acquire", "agent", "--group", "browser")
        self.pool("acquire", "agent", "--group", "browser", code=75)
        self.pool("release", first["lease"])
        self.assertEqual(self.pool("acquire", "agent", "--group", "browser")["id"], first["id"])
        self.assertEqual(len(self.calls("new")), 1)

    def test_group_start_reserve_and_cargo_slots(self) -> None:
        self.set_config(cargo='repo_slots = { "acme/widgets" = 0 }',
                        extra="[pool.agent.groups.browser]\nstart_reserve = 500")
        self.pool("acquire", "agent", "--group", "browser", code=75)
        self.pool("acquire", "cargo", "--repo", "acme/widgets", "--from", "rust-base", code=77)
        self.assertFalse(self.calls("new"))

    def test_weighted_running_size_limits(self) -> None:
        self.set_config(agent="max_running = 8\nmax_running_size = 2")
        self.pool("acquire", "agent", "--", "--type", "large")
        self.pool("acquire", "agent", "--", "--type", "small", code=75)
        self.pool("acquire", "agent", "--", "--type", "xlarge", code=77)
        self.assertEqual(len(self.calls("new")), 1)

    def test_concurrent_acquires_obey_running_limit(self) -> None:
        self.set_config(agent="max_running = 2\nmax_running_size = 2")
        def acquire(index: int) -> subprocess.CompletedProcess[str]:
            return self.call("boat", "new", env=self.env(T3CODE_THREAD_ID=f"agent-{index}"))
        with concurrent.futures.ThreadPoolExecutor(max_workers=8) as workers:
            results = list(workers.map(acquire, range(16)))
        self.assertEqual(sorted(r.returncode for r in results), [0, 0] + [75] * 14,
                         [(r.returncode, r.stderr) for r in results])
        self.assertEqual(len(self.calls("new")), 2)
        self.assertEqual(len({r.stdout for r in results if r.returncode == 0}), 2)

    def test_cargo_retry_avoids_previous_slot(self) -> None:
        self.set_config(cargo="slots = 2")
        first = self.pool("acquire", "cargo", "--repo", "acme/widgets", "--from", "rust-base")
        self.pool("release", first["lease"])
        second = self.pool("acquire", "cargo", "--repo", "acme/widgets", "--from", "rust-base",
                           "--avoid-id", first["id"], "--avoid-slot", first["name"])
        self.assertNotEqual(first["id"], second["id"])
        self.assertNotEqual(first["name"], second["name"])

    def test_cargo_and_oneshot_start_failures_report_retry(self) -> None:
        self.controls["new_error"] = "disk_failure"
        self.write_controls()
        for args in (("cargo", "--repo", "acme/widgets", "--from", "rust-base"),
                     ("oneshot", "--name", "cargo-lane-run-widgets-123-456", "--from", "rust-base")):
            with self.subTest(args=args):
                failure = self.pool("acquire", *args, code=75)
                self.assertTrue(failure["retry"], failure)
        self.assertEqual(len(self.calls("new")), 2)

    def test_temporary_capacity_error_differs_from_sandbox_failure(self) -> None:
        self.controls["new_error"] = "no_ready_machine"
        self.write_controls()
        cargo = self.pool("acquire", "cargo", "--repo", "acme/widgets", "--from", "rust-base", code=75)
        one = self.pool("acquire", "oneshot", "--name", "cargo-lane-run-widgets-123-456",
                        "--from", "rust-base", code=75)
        self.assertFalse(cargo["retry"])
        self.assertTrue(one["retry"])

    def prepare_lane(self, boat_only: bool = False) -> None:
        binary = DRAWBAR.resolve()
        if boat_only:
            install = self.root / "isolated-install"
            install.mkdir(mode=0o700)
            binary = install / "drawbar"
            shutil.copy2(DRAWBAR, binary)
            (install / "boat-only").touch(mode=0o600)
        for name in ("cargo", "boat-cargo", "browser-lane"):
            (self.root / "bin" / name).symlink_to(binary)
        git = self.root / "fake/git"
        git.write_text("""#!/usr/bin/python3
import os
import sys
args = sys.argv[1:]
if args[:1] == ["-C"]:
    args = args[2:]
if args == ["rev-parse", "--show-toplevel"]:
    print(os.getcwd())
elif args == ["rev-parse", "--git-dir"]:
    print(".git")
elif args == ["remote", "get-url", "origin"]:
    print("https://github.com/acme/widgets.git")
elif args[:1] == ["ls-files"]:
    sys.stdout.buffer.write(b"input.txt\\0")
else:
    sys.exit(1)
""")
        git.chmod(0o755)
        (self.root / "work/input.txt").write_text("fixture\n")
        for name in ("cargo", "systemd-run", "systemctl"):
            path = self.root / "fake" / name
            path.write_text(f'#!/bin/sh\nprintf "called\\n" >> "$FAKE_BOAT_DIR/{name}.calls"\nexit 42\n')
            path.chmod(0o755)

    @unittest.skipUnless(shutil.which("jq"), "needs jq")
    def test_direct_browser_lane_uses_browser_group_before_upload(self) -> None:
        self.prepare_lane()
        self.set_config(extra='[pool.agent.groups.browser]\nmax_held = 1\n'
                        '[lane.browser]\nrepos = ["acme/widgets"]')
        self.pool("acquire", "agent", "--group", "browser")
        result = self.call("browser-lane", "--", "true")
        self.assertEqual(result.returncode, 75, result.stderr)
        self.assertIn("browser group holds its limit", result.stderr)
        self.assertEqual(len(self.calls("new")), 1)
        self.assertFalse(self.calls("ssh") or self.calls("exec"))
        self.assertEqual(self.calls("snapshots")[0]["config"], str(self.root / "pool-config"))

    @unittest.skipUnless(shutil.which("jq"), "needs jq")
    def test_a_permanent_refusal_stays_permanent_in_both_lanes(self) -> None:
        self.prepare_lane(boat_only=True)
        self.set_config(agent="max_running_size = 1", cargo="slots = 0",
                        extra='[lane.cargo]\noffload_repos = ["acme/widgets"]\n'
                              '[lane.browser]\nrepos = ["acme/widgets"]\ntype = "large"')
        for args in (("browser-lane", "--", "true"), ("boat-cargo", "--", "test"), ("cargo", "test")):
            result = self.call(*args)
            self.assertEqual(result.returncode, 77, (args, result.stderr))
        self.assertFalse(self.calls("new") or self.calls("ssh") or self.calls("exec"))
        self.assertFalse((self.root / "fake/cargo.calls").exists())

    @unittest.skipUnless(shutil.which("jq"), "needs jq")
    def test_direct_boat_cargo_uses_configured_slots(self) -> None:
        self.prepare_lane()
        self.set_config(cargo="slots = 1", extra='[lane.cargo]\noffload_repos = ["acme/widgets"]')
        self.pool("acquire", "cargo", "--repo", "acme/widgets", "--from", "rust-base")
        result = self.call("boat-cargo", "--", "test")
        self.assertEqual(result.returncode, 75, result.stderr)
        self.assertIn("no pool sandbox for acme/widgets is usable now", result.stderr)
        self.assertEqual(len(self.calls("new")), 1)
        self.assertFalse(self.calls("ssh") or self.calls("exec"))
        self.assertFalse((self.root / "fake/cargo.calls").exists())

    @unittest.skipUnless(shutil.which("jq"), "needs jq")
    def test_cargo_retries_a_failed_sandbox_once_without_local_execution(self) -> None:
        self.prepare_lane(boat_only=True)
        self.set_config(extra='[lane.cargo]\noffload = "always"\noffload_repos = ["acme/widgets"]')
        self.controls["new_error"] = "disk_failure"
        self.write_controls()
        result = self.call("cargo", "test")
        self.assertEqual(result.returncode, 75, result.stderr)
        self.assertEqual(len(self.calls("new")), 2, result.stderr)
        self.assertFalse((self.root / "fake/cargo.calls").exists())
        self.assertFalse((self.root / "fake/systemd-run.calls").exists())

    def test_zero_starts_refuses_without_retry_or_start(self) -> None:
        self.controls["limits"]["starts"]["day"]["remaining"] = 0
        self.write_controls()
        result = self.pool("acquire", "agent", code=75)
        self.assertFalse(result["retry"])
        self.assertFalse(self.calls("new"))

    def test_hour_minute_and_start_window_refuse_without_start(self) -> None:
        limits = self.controls["limits"]
        changes = ((limits, "canStart", False), (limits, "startWindowFull", {"freesAt": "later"}),
                   (limits["starts"]["hour"], "remaining", 0),
                   (limits["starts"]["minute"], "remaining", 0))
        for target, key, value in changes:
            with self.subTest(key=key, value=value):
                old = target[key]
                target[key] = value
                self.write_controls()
                self.pool("acquire", "agent", code=75)
                target[key] = old
        self.assertFalse(self.calls("new"))

    @unittest.skipUnless(shutil.which("jq"), "needs jq")
    def test_installed_policy_refuses_local_cargo_and_browser_overrides(self) -> None:
        self.prepare_lane(boat_only=True)
        cases = (("cargo", "CARGO_LANE", "local"), ("cargo", "CARGO_LANE", "off"),
                 ("cargo", "CARGO_LANE", "bypass"), ("cargo", "CARGO_LANE_ACTIVE", "1"),
                 ("browser-lane", "BROWSER_LANE", "local"),
                 ("browser-lane", "BROWSER_LANE_RUN", "local"))
        for command, key, value in cases:
            with self.subTest(command=command, key=key, value=value):
                args = ("test",) if command == "cargo" else ("--", "true")
                result = self.call(command, *args, env=self.env(**{key: value}))
                self.assertEqual(result.returncode, 77, result.stderr)
        self.assertFalse(self.calls("new"))
        self.assertFalse((self.root / "fake/cargo.calls").exists())
        self.assertFalse((self.root / "fake/systemd-run.calls").exists())

    def test_unrelated_config_typo_cannot_drop_pool_limits(self) -> None:
        self.set_config(agent="max_running = 1")
        first = self.call("boat", "new")
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertEqual(self.call("boat", "new").returncode, 75)
        config = self.root / "config/drawbar/config.toml"
        config.write_text(config.read_text() + '\n[lane.browser]\nworkres = 4\n')
        result = self.call("boat", "new")
        self.assertNotEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(self.calls("new")), 1)

    def test_repeated_size_option_never_changes_last_value(self) -> None:
        result = self.call("boat", "new", "--type", "large", "--type", "default")
        if result.returncode in (2, 77):
            self.assertFalse(self.calls("new"))
            return
        self.assertEqual(result.returncode, 0, result.stderr)
        args = self.calls("new")[0]["args"]
        types = [args[index + 1] for index, arg in enumerate(args) if arg == "--type"]
        self.assertEqual(types[-1], "default")

    def test_pool_config_permission_error_fails_before_boat(self) -> None:
        (self.root / "pool-config").chmod(0o777)
        self.pool("acquire", "agent", code=75)
        self.assertFalse(self.calls("limits") or self.calls("new"))

    def test_relative_xdg_state_uses_temporary_home_fallback(self) -> None:
        result = self.call("boat", "new", env=self.env(XDG_STATE_HOME="relative"))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue((self.root / "home/.local/state/drawbar/pool/pool.json").exists())
        self.assertFalse((self.root / "work/relative").exists())


if __name__ == "__main__":
    unittest.main()
