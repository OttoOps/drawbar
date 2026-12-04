from __future__ import annotations

import fcntl
import json
import os
import shutil
import socket
import stat
import subprocess
import tarfile
import tempfile
import time
import textwrap
import unittest
from pathlib import Path

SRC = Path(__file__).resolve().parents[2] / "contrib" / "cargo-lane"

FAKE_CARGO = r"""#!/usr/bin/env bash
printf '%s\n' "$*" >> "$FAKE_LOG/cargo.calls"
printf 'ACTIVE=%s JOBS=%s\n' "${CARGO_LANE_ACTIVE:-}" "${CARGO_BUILD_JOBS:-}" >> "$FAKE_LOG/cargo.env"
args=("$@")
for ((i = 0; i < ${#args[@]}; i++)); do
  [ "${args[$i]}" = mutants ] || continue
  rest=("${args[@]:$((i + 1))}")
  for a in "${rest[@]}"; do
    if [ "$a" = --list ]; then
      for ((n = 0; n < ${FAKE_MUTANTS:-3}; n++)); do echo "src/lib.rs:$n: replace f -> bool with true"; done
      exit 0
    fi
  done
  out=$PWD
  for ((j = 0; j < ${#rest[@]}; j++)); do [ "${rest[$j]}" = -o ] && out=${rest[$((j + 1))]}; done
  mkdir -p "$out/mutants.out"
  printf '{"total_mutants":3,"caught":2,"missed":1,"timeout":0,"unviable":0,"success":0,"outcomes":[{"summary":"Success"}]}' > "$out/mutants.out/outcomes.json"
  [ -n "${FAKE_HOLD:-}" ] && sleep "$FAKE_HOLD"
  exit "${FAKE_EXIT:-2}"
done
exit "${FAKE_EXIT:-0}"
"""

FAKE_SYSTEMD_RUN = r"""#!/usr/bin/env bash
printf '%s\n' "$*" >> "$FAKE_LOG/systemd-run.calls"
printf '%s\n' "${XDG_RUNTIME_DIR:-}" >> "$FAKE_LOG/systemd-run.xdg"
[ -n "${FAKE_SYSTEMD_DOWN:-}" ] && { echo "Failed to connect to bus" >&2; exit 1; }
while [ $# -gt 0 ] && [ "$1" != -- ]; do shift; done
shift
exec "$@"
"""

FAKE_BOAT = r"""#!/usr/bin/env bash
printf '%s\n' "$*" >> "$FAKE_LOG/boat.calls"
case $1 in
  limits)
    [ -n "${FAKE_BOAT_DOWN:-}" ] && exit 1
    if [ -n "${FAKE_BOAT_NO_STARTS:-}" ]; then
      echo '{"canStart":true,"planIncluded":{"vmHoursRemaining":500},"starts":{"day":{"remaining":0}},"startWindowFull":{"freesAt":"2026-12-04T22:56:19Z"}}'
    else
      echo '{"canStart":true,"planIncluded":{"vmHoursRemaining":500}}'
    fi ;;
  snapshots) echo '{"named":[],"saved":[]}' ;;
  new)
    [ -n "${FAKE_BOAT_NEW_FAILS:-}" ] && { echo '{"error":"limit_reached"}'; exit 1; }
    echo '{"event":"ready","id":"bx_fake"}' ;;
  info) echo '{"sandbox":{"hydrated":true,"state":"running"}}' ;;
  ssh)
    if [[ "$*" == *"tar czf -"* ]]; then
      t=$(mktemp -d); mkdir -p "$t/mutants.out"
      printf '{"total_mutants":2,"caught":1,"missed":1,"timeout":0,"unviable":0,"success":0,"outcomes":[{"summary":"Success"}]}' > "$t/mutants.out/outcomes.json"
      echo "src/lib.rs:1: replace f" > "$t/mutants.out/missed.txt"
      tar czf - -C "$t" mutants.out; rm -rf "$t"
    else
      cat > "$FAKE_LOG/upload.tar.gz"
    fi ;;
  exec)
    printf '%s\n' "$*" >> "$FAKE_LOG/boat.exec"
    case " $* " in
      *" --detach "*) echo '{"pid":4242}' ;;
      *" --status "*) echo '{"running":false,"exitCode":'"${FAKE_SHARD_EXIT:-2}"'}' ;;
      *) echo '{"type":"stdout","data":"ran on boat\n"}'; exit "${FAKE_REMOTE_EXIT:-0}" ;;
    esac ;;
  usage) echo '{"dollars":0.01}' ;;
  list) echo '{"sandboxes":[{"id":"bx_fake","name":"'"${FAKE_BOAT_NAME:-x}"'"}]}' ;;
  delete) ;;
esac
"""

FAKE_GH = """#!/usr/bin/env bash
printf '%s\\n' "$*" >> "$FAKE_LOG/gh.calls"
[ -n "${FAKE_GH_OK:-}" ] && exit 0
exit 1
"""

FAKE_MUTANTS_REMOTE = r"""#!/usr/bin/env bash
printf '%s\n' "$*" >> "$FAKE_LOG/mutants-remote.calls"
[ "${FAKE_REMOTE_EXIT:-2}" = 75 ] && exit 75
while [ $# -gt 0 ]; do [ "$1" = --root ] && root=$2; shift; done
mkdir -p "$root/mutants.out"
printf '{"total_mutants":100,"caught":99,"missed":1,"timeout":0,"unviable":0,"success":0,"outcomes":[{"summary":"Success"}],"graded_on":"boat"}' > "$root/mutants.out/outcomes.json"
exit "${FAKE_REMOTE_EXIT:-2}"
"""


def write_exe(path: Path, text: str) -> None:
    path.write_text(text, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


@unittest.skipUnless(shutil.which("jq") and shutil.which("flock"), "needs jq and flock")
class CargoLaneTest(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)
        self.lane = self.tmp / "opt"
        shutil.copytree(SRC, self.lane)
        self.shim_bin = self.tmp / "bin"
        self.shim_bin.mkdir()
        for tool in ("cargo", "cargo-lane", "mutants-remote", "boat-cargo"):
            (self.shim_bin / tool).symlink_to(self.lane / "bin" / tool)
        self.fake = self.tmp / "fake"
        self.fake.mkdir()
        write_exe(self.fake / "cargo", FAKE_CARGO)
        write_exe(self.fake / "systemd-run", FAKE_SYSTEMD_RUN)
        write_exe(self.fake / "boat", FAKE_BOAT)
        write_exe(self.fake / "gh", FAKE_GH)
        write_exe(self.fake / "systemctl", "#!/usr/bin/env bash\nexit 0\n")
        self.log = self.tmp / "log"
        self.log.mkdir()
        self.state = self.tmp / "state"
        self.config = self.tmp / "config"
        self.repo = self.tmp / "repo"
        self.repo.mkdir()
        self.git("init", "-q")
        self.git("config", "user.name", "Test")
        self.git("config", "user.email", "test@example.com")
        self.git("remote", "add", "origin", "https://github.com/OttoOps/drawbar.git")
        (self.repo / "src").mkdir()
        (self.repo / "src" / "lib.rs").write_text("pub fn f() -> bool { false }\n")
        (self.repo / ".gitignore").write_text("/target\n")
        self.git("add", ".")
        self.git("commit", "-q", "-m", "init")
        self.set_config()

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def git(self, *args: str) -> str:
        return subprocess.run(
            ["git", *args], cwd=self.repo, capture_output=True, text=True, check=True
        ).stdout.strip()

    def set_config(self, **values: str) -> None:
        lines = [f"{k}={v}" for k, v in values.items()]
        self.config.write_text("\n".join(lines) + "\n", encoding="utf-8")

    def env(self, **extra: str) -> dict[str, str]:
        env = {
            k: v
            for k, v in os.environ.items()
            if k not in ("CLAUDECODE", "T3CODE_THREAD_ID", "CODEX_THREAD_ID", "CARGO_LANE", "CARGO_LANE_ACTIVE", "CARGO_BUILD_JOBS", "CARGO_LANE_REAL")
        }
        env.update(
            PATH=f"{self.shim_bin}:{self.fake}:/usr/bin:/bin",
            HOME=str(self.tmp),
            CARGO_LANE_STATE=str(self.state),
            CARGO_LANE_CONFIG=str(self.config),
            FAKE_LOG=str(self.log),
            CARGO_LANE_SYSTEMD="1",
        )
        env.update(extra)
        return env

    def cargo(self, *args: str, **extra: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            ["cargo", *args], cwd=self.repo, env=self.env(**extra), capture_output=True, text=True, timeout=60
        )

    def calls(self, tool: str) -> list[str]:
        path = self.log / f"{tool}.calls"
        return path.read_text().splitlines() if path.exists() else []

    def decisions(self) -> list[dict[str, object]]:
        path = self.state / "decisions.jsonl"
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    def test_light_subcommands_pass_straight_through(self) -> None:
        r = self.cargo("metadata", "--format-version", "1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["metadata --format-version 1"])
        self.assertEqual(self.calls("systemd-run"), [])
        self.assertEqual(self.calls("boat"), [])

    def test_builds_run_in_the_capped_slice(self) -> None:
        r = self.cargo("build", "--release")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["build --release"])
        scope = self.calls("systemd-run")
        self.assertEqual(len(scope), 1)
        self.assertIn("--scope", scope[0])
        self.assertIn("--slice=cargo-lane.slice", scope[0])
        self.assertIn("ACTIVE=1", (self.log / "cargo.env").read_text())
        self.assertEqual(self.calls("boat"), [])

    def test_scope_off_runs_builds_directly(self) -> None:
        self.set_config(scope="off")
        r = self.cargo("check", CARGO_LANE_SYSTEMD="")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["check"])
        self.assertEqual(self.calls("systemd-run"), [])

    def test_auto_scope_falls_back_when_systemd_is_unreachable(self) -> None:
        runtime = self.tmp / "run"
        runtime.mkdir()
        bus = socket.socket(socket.AF_UNIX)
        bus.bind(str(runtime / "bus"))
        try:
            r = self.cargo("build", CARGO_LANE_SYSTEMD="", XDG_RUNTIME_DIR=str(runtime), FAKE_SYSTEMD_DOWN="1")
        finally:
            bus.close()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["build"])
        self.assertEqual(len(self.calls("systemd-run")), 1)
        self.assertTrue(self.calls("systemd-run")[0].endswith("-- true"))

    def test_scope_finds_the_user_bus_without_xdg_runtime_dir(self) -> None:
        env = self.env()
        env.pop("XDG_RUNTIME_DIR", None)
        env.pop("DBUS_SESSION_BUS_ADDRESS", None)
        r = subprocess.run(["cargo", "build"], cwd=self.repo, env=env, capture_output=True, text=True, timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual((self.log / "systemd-run.xdg").read_text().split(), [f"/run/user/{os.getuid()}"])

    def test_unscoped_fallback_is_logged(self) -> None:
        runtime = self.tmp / "run"
        runtime.mkdir()
        r = self.cargo("build", CARGO_LANE_SYSTEMD="", XDG_RUNTIME_DIR=str(runtime))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["build"])
        self.assertEqual(self.decisions()[-1]["decision"], "unscoped")

    def test_nested_cargo_skips_the_lane(self) -> None:
        r = self.cargo("test", CARGO_LANE_ACTIVE="1", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["test"])
        self.assertEqual(self.calls("systemd-run"), [])

    def test_shim_skips_a_copy_of_itself_on_path(self) -> None:
        other = self.tmp / "other"
        other.mkdir()
        shutil.copy(self.lane / "bin" / "cargo", other / "cargo")
        env = self.env()
        env["PATH"] = f"{self.shim_bin}:{other}:{self.fake}:/usr/bin:/bin"
        r = subprocess.run(["cargo", "fetch"], cwd=self.repo, env=env, capture_output=True, text=True, timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["fetch"])

    def test_cargo_lane_off_passes_everything_through(self) -> None:
        r = self.cargo("mutants", "--timeout", "60", CARGO_LANE="off")
        self.assertEqual(r.returncode, 2, r.stderr)
        self.assertEqual(self.calls("cargo"), ["mutants --timeout 60"])
        self.assertEqual(self.calls("systemd-run"), [])

    def test_test_outside_an_agent_session_runs_locally(self) -> None:
        self.set_config(offload="auto", offload_repos="OttoOps/drawbar", offload_min_rustc="0")
        r = self.cargo("test", "-q")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["test -q"])
        self.assertEqual(self.calls("boat"), [])

    def test_test_without_contention_runs_locally(self) -> None:
        self.set_config(
            offload="auto", offload_repos="OttoOps/drawbar", offload_min_rustc="100000",
            offload_min_load="100000", offload_min_mem_avail_gib="0",
        )
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["test"])
        self.assertEqual(self.calls("boat"), [])

    def test_test_under_contention_runs_on_boat(self) -> None:
        self.set_config(offload="auto", offload_repos="OttoOps/drawbar", offload_min_rustc="0")
        r = self.cargo("test", "--locked", CLAUDECODE="1", FAKE_REMOTE_EXIT="101")
        self.assertEqual(r.returncode, 101, r.stderr)
        self.assertIn("ran on boat", r.stdout)
        self.assertEqual(self.calls("cargo"), [])
        execs = (self.log / "boat.exec").read_text()
        self.assertIn("cargo test --locked", execs)
        self.assertTrue(any(c.startswith("new ") and "--no-env" in c for c in self.calls("boat")))
        self.assertEqual(self.decisions()[-1]["decision"], "offload")

    def test_no_starts_left_runs_locally(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar")
        r = self.cargo("test", CLAUDECODE="1", FAKE_BOAT_NO_STARTS="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("no sandbox starts left until 2026-12-04T22:56:19Z", r.stderr)
        self.assertEqual(self.calls("cargo"), ["test"])
        self.assertFalse([c for c in self.calls("boat") if c.startswith("new ")])
        self.assertEqual(self.decisions()[-1]["reason"], "boat cannot start a sandbox")

    def test_local_runs_wait_for_a_slot(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar", local_slots="1", local_slot_wait="0")
        self.state.mkdir(parents=True, exist_ok=True)
        held = os.open(self.state / "local-slot.1.lock", os.O_WRONLY | os.O_CREAT)
        fcntl.flock(held, fcntl.LOCK_EX)
        try:
            r = self.cargo("test", CLAUDECODE="1", FAKE_BOAT_NO_STARTS="1")
            self.assertEqual(r.returncode, 75, r.stderr)
            self.assertIn("no local slot freed up", r.stderr)
            self.assertEqual(self.calls("cargo"), [])
            self.assertEqual(self.decisions()[-1]["decision"], "lane-busy")
        finally:
            os.close(held)
        r = self.cargo("test", CLAUDECODE="1", FAKE_BOAT_NO_STARTS="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["test"])

    def test_local_slot_is_not_held_by_the_build(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar", local_slots="1", local_slot_wait="0")
        write_exe(
            self.fake / "cargo",
            "#!/usr/bin/env bash\nprintf '%s\\n' \"$*\" >> \"$FAKE_LOG/cargo.calls\"\n"
            "ls -l /proc/$$/fd > \"$FAKE_LOG/cargo.fds\"\n",
        )
        r = self.cargo("test", CLAUDECODE="1", FAKE_BOAT_NO_STARTS="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertNotIn("local-slot", (self.log / "cargo.fds").read_text())

    def test_cancelling_a_queued_run_stops_cargo_first(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar", local_slots="1", local_slot_wait="0")
        pidfile = self.log / "cargo.pid"
        write_exe(
            self.fake / "cargo",
            "#!/usr/bin/env bash\nread -r line\nprintf '%s\\n' \"$line\" > \"$FAKE_LOG/cargo.stdin\"\n"
            "echo $$ > \"$FAKE_LOG/cargo.pid\"\nexec sleep 30\n",
        )
        run = subprocess.Popen(
            ["cargo", "test"], cwd=self.repo, env=self.env(CLAUDECODE="1", FAKE_BOAT_NO_STARTS="1"),
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )
        try:
            assert run.stdin is not None
            run.stdin.write("from stdin\n")
            run.stdin.flush()
            deadline = time.monotonic() + 20
            while not pidfile.exists() and time.monotonic() < deadline:
                time.sleep(0.05)
            child = int(pidfile.read_text())
            run.terminate()
            run.wait(timeout=10)
            self.assertFalse(Path(f"/proc/{child}").exists(), "cargo outlived its cancelled wrapper")
        finally:
            run.kill()
            run.communicate()
        self.assertEqual((self.log / "cargo.stdin").read_text(), "from stdin\n")

    def test_local_runs_record_why_they_stayed(self) -> None:
        self.set_config(offload="auto", offload_repos="OttoOps/drawbar", offload_min_rustc="0")
        r = self.cargo("test")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.decisions()[-1]["decision"], "local")
        self.assertEqual(self.decisions()[-1]["reason"], "not an agent session")

    def test_copy_without_git_offloads_by_its_manifest(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar")
        copy = self.tmp / "review-copy"
        (copy / "src").mkdir(parents=True)
        (copy / "target" / "debug").mkdir(parents=True)
        (copy / "Cargo.toml").write_text(
            "[package]\nname = 'drawbar'\nrepository = 'https://github.com/OttoOps/drawbar'\n"
        )
        (copy / "src" / "lib.rs").write_text("pub fn f() {}\n")
        (copy / "target" / "debug" / "big").write_text("x")
        (copy / "target" / "debug" / "Cargo.lock").write_text("x")
        (copy / "Cargo.lock").write_text("version = 4\n")
        (copy / ".env").write_text("TOKEN=x\n")
        (copy / ".gitignore").write_text("/target\n/private.key\nCargo.lock\n")
        (copy / "private.key").write_text("secret\n")
        r = subprocess.run(
            ["cargo", "test", "--locked"], cwd=copy / "src", env=self.env(CODEX_THREAD_ID="t"),
            capture_output=True, text=True, timeout=60,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("ran on boat", r.stdout)
        self.assertEqual(self.calls("cargo"), [])
        self.assertIn("cd ~/drawbar/src && cargo test --locked", (self.log / "boat.exec").read_text())
        packed = subprocess.run(
            ["tar", "tzf", str(self.log / "upload.tar.gz")], capture_output=True, text=True, check=True
        ).stdout.split()
        self.assertIn("src/lib.rs", packed)
        self.assertIn("Cargo.toml", packed)
        self.assertIn("Cargo.lock", packed)
        self.assertFalse([f for f in packed if "target" in f or ".env" in f or "private" in f], packed)

    def test_copy_without_git_or_ignored_lockfile_offloads(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/inspan")
        copy = self.tmp / "review-copy"
        (copy / "src").mkdir(parents=True)
        (copy / "target" / "debug").mkdir(parents=True)
        (copy / "Cargo.toml").write_text(
            '[package]\nname = "inspan"\nrepository = "https://github.com/OttoOps/inspan"\n'
        )
        (copy / "src" / "lib.rs").write_text("pub fn f() {}\n")
        (copy / "Cargo.lock").write_text("version = 4\n")
        (copy / "target" / "debug" / "Cargo.lock").write_text("x")
        (copy / ".gitignore").write_text("/target\n")
        r = subprocess.run(
            ["cargo", "test"], cwd=copy, env=self.env(CODEX_THREAD_ID="t"),
            capture_output=True, text=True, timeout=60,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("ran on boat", r.stdout)
        self.assertEqual(self.calls("cargo"), [])
        packed = subprocess.run(
            ["tar", "tzf", str(self.log / "upload.tar.gz")], capture_output=True, text=True, check=True
        ).stdout.split()
        self.assertIn("Cargo.lock", packed)
        self.assertFalse([f for f in packed if "target" in f], packed)

    def test_offload_drops_target_dir(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar")
        for args in (["--target-dir", "/tmp/t"], ["--target-dir=/tmp/t"]):
            r = self.cargo("test", *args, "--locked", "--", "--target-dir", CLAUDECODE="1")
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertIn("ran on boat", r.stdout)
        self.assertEqual(self.calls("cargo"), [])
        execs = (self.log / "boat.exec").read_text().splitlines()
        self.assertEqual(len(execs), 2)
        self.assertTrue(all("cargo test --locked -- --target-dir" in e for e in execs), execs)
        self.assertFalse([e for e in execs if "/tmp/t" in e], execs)

    def test_a_member_repository_does_not_offload_its_workspace(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar")
        root = self.tmp / "workspace"
        member = root / "public"
        (member / "src").mkdir(parents=True)
        (root / "private").mkdir()
        (root / "Cargo.toml").write_text('[workspace]\nmembers = ["public", "private"]\n')
        (root / ".gitignore").write_text("/target\n")
        (root / "private" / "data.txt").write_text("secret\n")
        (member / "Cargo.toml").write_text(
            '[package]\nname = "drawbar"\nrepository = "https://github.com/OttoOps/drawbar"\n'
        )
        r = subprocess.run(
            ["cargo", "test"], cwd=member, env=self.env(CODEX_THREAD_ID="t"),
            capture_output=True, text=True, timeout=60,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["test"])
        self.assertEqual(self.calls("boat"), [])
        self.assertEqual(self.decisions()[-1]["reason"], "no GitHub repository for this directory")

    def test_copy_without_git_or_gitignore_stays_local(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar")
        copy = self.tmp / "bare-copy"
        (copy / "src").mkdir(parents=True)
        (copy / "Cargo.toml").write_text(
            '[package]\nname = "drawbar"\nrepository = "https://github.com/OttoOps/drawbar"\n'
        )
        (copy / "private.key").write_text("secret\n")
        r = subprocess.run(
            ["cargo", "test"], cwd=copy, env=self.env(CODEX_THREAD_ID="t"),
            capture_output=True, text=True, timeout=60,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["test"])
        self.assertFalse((self.log / "upload.tar.gz").exists())
        self.assertFalse([c for c in self.calls("boat") if c.startswith("new ")])
        self.assertEqual(self.decisions()[-1]["reason"], "boat run failed before cargo started")

    def test_per_repo_thresholds_override_the_defaults(self) -> None:
        quiet = dict(offload="auto", offload_min_rustc="100000", offload_min_mem_avail_gib="0")
        self.set_config(offload_repos="OttoOps/drawbar:100000:1000", **quiet)
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["test"])
        self.set_config(offload_repos="OttoOps/inspan:0 OttoOps/drawbar:0", **quiet)
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("ran on boat", r.stdout)
        self.assertEqual(self.calls("cargo"), ["test"])

    def test_offload_falls_back_when_boat_cannot_start(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar")
        r = self.cargo("clippy", FAKE_BOAT_NEW_FAILS="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["clippy"])
        self.assertIn("running locally", r.stderr)

    def test_offload_skips_repos_not_listed(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/inspan")
        r = self.cargo("test")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["test"])
        self.assertEqual(self.calls("boat"), [])

    def test_offload_skips_ide_style_calls(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar")
        r = self.cargo("test", "--no-run", "--message-format=json")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["test --no-run --message-format=json"])

    def test_mutants_list_passes_through(self) -> None:
        r = self.cargo("mutants", "--list")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["mutants --list"])
        self.assertEqual(self.calls("systemd-run"), [])

    def test_small_mutants_run_on_the_capped_local_lane(self) -> None:
        r = self.cargo("mutants", "--file", "src/lib.rs", "-j", "8", FAKE_BOAT_DOWN="1")
        self.assertEqual(r.returncode, 2, r.stderr)
        self.assertEqual(self.calls("cargo")[-1], "mutants --file src/lib.rs -j 2")
        self.assertIn("ACTIVE=1 JOBS=4", (self.log / "cargo.env").read_text().splitlines()[-1])
        scope = self.calls("systemd-run")[-1]
        self.assertIn("MemoryMax=12G", scope)
        self.assertIn("MemorySwapMax=0", scope)
        self.assertTrue((self.repo / "mutants.out" / "outcomes.json").exists())

    def test_unscoped_mutants_lane_is_logged(self) -> None:
        runtime = self.tmp / "run"
        runtime.mkdir()
        r = self.cargo(
            "mutants", "--file", "src/lib.rs", FAKE_BOAT_DOWN="1", CARGO_LANE_SYSTEMD="", XDG_RUNTIME_DIR=str(runtime)
        )
        self.assertEqual(r.returncode, 2, r.stderr)
        self.assertIn({"cmd": "mutants", "decision": "unscoped"}, [
            {"cmd": d["cmd"], "decision": d["decision"]} for d in self.decisions() if "cmd" in d
        ])

    def test_second_local_run_waits_for_the_lane(self) -> None:
        self.state.mkdir(parents=True, exist_ok=True)
        with open(self.state / "mutants.lock", "w") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            r = self.cargo("mutants", "--file", "src/lib.rs")
        self.assertEqual(r.returncode, 75, r.stderr)
        self.assertIn("lane is busy", r.stderr)
        self.assertNotIn("mutants --file src/lib.rs", self.calls("cargo"))
        self.assertEqual(self.decisions()[-1]["decision"], "lane-busy")

    def test_same_tree_reuses_the_cached_result(self) -> None:
        first = self.cargo("mutants", "--file", "src/lib.rs")
        self.assertEqual(first.returncode, 2, first.stderr)
        runs = len(self.calls("cargo"))
        second = self.cargo("mutants", "--file", "src/lib.rs")
        self.assertEqual(second.returncode, 2, second.stderr)
        self.assertEqual(len(self.calls("cargo")), runs)
        self.assertIn("reusing the mutants result", second.stderr)
        (self.repo / "src" / "lib.rs").write_text("pub fn f() -> bool { true }\n")
        third = self.cargo("mutants", "--file", "src/lib.rs")
        self.assertEqual(third.returncode, 2, third.stderr)
        self.assertGreater(len(self.calls("cargo")), runs)

    def test_failed_runs_are_not_cached(self) -> None:
        self.cargo("mutants", "--file", "src/lib.rs", FAKE_EXIT="1")
        runs = len(self.calls("cargo"))
        r = self.cargo("mutants", "--file", "src/lib.rs")
        self.assertEqual(r.returncode, 2, r.stderr)
        self.assertGreater(len(self.calls("cargo")), runs)

    def test_whole_crate_runs_go_to_boat(self) -> None:
        write_exe(self.lane / "bin" / "mutants-remote", FAKE_MUTANTS_REMOTE)
        r = self.cargo("mutants", "--timeout", "60", FAKE_MUTANTS="100")
        self.assertEqual(r.returncode, 2, r.stderr)
        remote = self.calls("mutants-remote")
        self.assertEqual(len(remote), 1)
        self.assertIn("--shards 3 --type large", remote[0])
        self.assertTrue(remote[0].endswith("-- --timeout 60"))
        self.assertNotIn("mutants --timeout 60", self.calls("cargo"))
        self.assertEqual(self.decisions()[-1]["decision"], "remote")

    def test_boat_failure_falls_back_to_the_local_lane(self) -> None:
        write_exe(self.lane / "bin" / "mutants-remote", FAKE_MUTANTS_REMOTE)
        r = self.cargo("mutants", FAKE_MUTANTS="100", FAKE_REMOTE_EXIT="75")
        self.assertEqual(r.returncode, 2, r.stderr)
        self.assertIn("falling back to the local lane", r.stderr)
        self.assertEqual(self.calls("cargo")[-1], "mutants")

    def test_runs_over_the_cost_cap_and_hard_max_are_refused(self) -> None:
        self.set_config(mutants_seconds_per_mutant="drawbar=45")
        r = self.cargo("mutants", FAKE_MUTANTS="2000")
        self.assertEqual(r.returncode, 75, r.stderr)
        self.assertIn("GitHub Actions", r.stderr)
        self.assertEqual(self.calls("cargo"), ["mutants --list"])
        self.assertEqual(self.decisions()[-1]["decision"], "refused")

    def test_runs_over_the_cost_cap_under_the_hard_max_stay_local(self) -> None:
        self.set_config(mutants_remote_max_dollars="0.001")
        write_exe(self.lane / "bin" / "mutants-remote", FAKE_MUTANTS_REMOTE)
        r = self.cargo("mutants", FAKE_MUTANTS="100")
        self.assertEqual(r.returncode, 2, r.stderr)
        self.assertEqual(self.calls("mutants-remote"), [])
        self.assertEqual(self.calls("cargo")[-1], "mutants")

    def remote(self, *args: str, **extra: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            ["mutants-remote", "--shards", "2", *args], cwd=self.repo, env=self.env(FAKE_GH_OK="1", **extra),
            capture_output=True, text=True, timeout=120,
        )

    def posted(self) -> bool:
        return any("statuses/" in c for c in self.calls("gh"))

    def test_remote_grading_merges_shards_and_posts_the_commit_status(self) -> None:
        r = self.remote("--", "--timeout", "60")
        self.assertEqual(r.returncode, 2, r.stderr)
        merged = json.loads((self.repo / "mutants.out" / "outcomes.json").read_text())
        self.assertEqual((merged["total_mutants"], merged["missed"], merged["graded_on"]), (4, 2, "boat"))
        self.assertTrue(self.posted())
        self.assertTrue(any("--no-env" in c for c in self.calls("boat") if c.startswith("new ")))

    def test_baseline_failure_posts_no_status(self) -> None:
        r = self.remote(FAKE_SHARD_EXIT="4")
        self.assertEqual(r.returncode, 4, r.stderr)
        self.assertFalse(self.posted())

    def test_package_scoped_run_posts_no_status(self) -> None:
        r = self.remote("--", "-p", "drawbar")
        self.assertEqual(r.returncode, 2, r.stderr)
        self.assertFalse(self.posted())

    def test_untracked_files_block_the_status(self) -> None:
        (self.repo / "src" / "new.rs").write_text("pub fn g() {}\n")
        r = self.remote()
        self.assertEqual(r.returncode, 2, r.stderr)
        self.assertFalse(self.posted())

    def test_zero_shards_is_rejected(self) -> None:
        r = subprocess.run(["mutants-remote", "--shards", "0"], cwd=self.repo, env=self.env(), capture_output=True, text=True, timeout=30)
        self.assertEqual(r.returncode, 2)
        self.assertEqual(self.calls("boat"), [])

    def test_cache_key_covers_cwd_untracked_files_and_the_diff_file(self) -> None:
        (self.repo / "sub").mkdir()
        (self.repo / "sub" / "notes.rs").write_text("a\n")
        diff = self.tmp / "sel.diff"
        diff.write_text("one\n")

        def key(cwd: Path) -> str:
            r = subprocess.run(
                ["bash", "-c", f'set -u; . "{self.lane}/lib/common.sh"; cl_load_config; '
                 f'eval "$(sed -n "/^in_diff_file() {{/,/^}}/p;/^cache_key() {{/,/^}}/p" "{self.lane}/bin/cargo-lane")"; '
                 f'cache_key "{self.repo}" mutants --in-diff "{diff}"'],
                cwd=cwd, env=self.env(), capture_output=True, text=True, timeout=30,
            )
            self.assertEqual(r.returncode, 0, r.stderr)
            return r.stdout.strip()

        base = key(self.repo)
        self.assertEqual(base, key(self.repo))
        in_sub = key(self.repo / "sub")
        self.assertNotEqual(base, in_sub)
        (self.repo / "sub" / "notes.rs").write_text("b\n")
        self.assertNotEqual(key(self.repo / "sub"), in_sub)
        before_diff = key(self.repo)
        diff.write_text("two\n")
        self.assertNotEqual(key(self.repo), before_diff)

    def test_unknown_config_keys_are_ignored(self) -> None:
        self.config.write_text("offload=sometimes\nrm_rf=/\n# note\n\nmutants_lane_max_jobs = 3 # three\n")
        r = subprocess.run(
            ["bash", "-c", f'. "{self.lane}/lib/common.sh"; cl_load_config; echo "$offload $mutants_lane_max_jobs ${{rm_rf:-unset}}"'],
            env=self.env(), capture_output=True, text=True, timeout=30,
        )
        self.assertEqual(r.stdout.strip(), "sometimes 3 unset")
        self.assertIn("ignoring unknown config key 'rm_rf'", r.stderr)

    def test_worktree_tarball_skips_deleted_tracked_files(self) -> None:
        (self.repo / "src" / "lib.rs").unlink()
        (self.repo / "src" / "other.rs").write_text("x\n")
        out = self.tmp / "src.tar.gz"
        r = subprocess.run(
            ["bash", "-c", f'. "{self.lane}/lib/common.sh"; cl_tar_worktree "{self.repo}" "{out}"'],
            env=self.env(), capture_output=True, text=True, timeout=30,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        with tarfile.open(out) as tar:
            self.assertEqual(sorted(n for n in tar.getnames() if n.startswith("src/")), ["src/other.rs"])

    def test_worktree_tarball_leaves_secrets_and_results_out(self) -> None:
        for name in (".env", ".env.local", "deploy/key.pem", "credentials.json", "mutants.out/outcomes.json", "src/keep.rs"):
            path = self.repo / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text("x\n")
        out = self.tmp / "src.tar.gz"
        subprocess.run(
            ["bash", "-c", f'. "{self.lane}/lib/common.sh"; cl_tar_worktree "{self.repo}" "{out}"'],
            env=self.env(), check=True, timeout=30,
        )
        with tarfile.open(out) as tar:
            names = set(tar.getnames())
        self.assertIn("src/keep.rs", names)
        self.assertIn("src/lib.rs", names)
        for secret in (".env", ".env.local", "deploy/key.pem", "credentials.json", "mutants.out/outcomes.json"):
            self.assertNotIn(secret, names)

    def test_installer_links_and_uninstalls(self) -> None:
        prefix = self.tmp / "install" / "cargo-lane"
        bindir = self.tmp / "install" / "bin"
        env = self.env(XDG_CONFIG_HOME=str(self.tmp / "xdg"), CARGO_LANE_UNIT_DIR=str(self.tmp / "units"))
        r = subprocess.run(
            ["bash", str(SRC / "install.sh"), "--prefix", str(prefix), "--bin", str(bindir)],
            env=env, capture_output=True, text=True, timeout=60,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        for tool in ("cargo", "cargo-lane", "mutants-remote", "boat-cargo"):
            self.assertEqual(os.readlink(bindir / tool), str(prefix / "bin" / tool))
        self.assertTrue((self.tmp / "xdg" / "cargo-lane" / "config").exists())
        unit = (self.tmp / "units" / "cargo-lane-golden.service").read_text()
        self.assertIn(f"ExecStart={prefix}/bin/cargo-lane golden", unit)
        self.assertIn("MemorySwapMax=0", (self.tmp / "units" / "cargo-lane.slice").read_text())
        dropins = self.tmp / "units" / "cargo-lane.slice.d"
        self.assertIn(f"CPUQuota={len(os.sched_getaffinity(0)) * 50}%", (dropins / "50-cargo-lane-cpu.conf").read_text())
        (dropins / "override.conf").write_text("[Slice]\nMemoryMax=30%\n")
        r = subprocess.run(
            ["bash", str(SRC / "install.sh"), "--prefix", str(prefix), "--bin", str(bindir), "--uninstall"],
            env=env, capture_output=True, text=True, timeout=60,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertFalse(prefix.exists())
        self.assertFalse((self.tmp / "units" / "cargo-lane.slice").exists())
        self.assertEqual([f.name for f in dropins.iterdir()], ["override.conf"])
        self.assertEqual(list(bindir.iterdir()), [])
        self.assertTrue((self.tmp / "xdg" / "cargo-lane" / "config").exists())

    def test_installer_refuses_a_foreign_prefix(self) -> None:
        shared = self.tmp / "shared"
        shared.mkdir()
        (shared / "keep.txt").write_text("mine\n")
        for extra in ([], ["--uninstall"]):
            r = subprocess.run(
                ["bash", str(SRC / "install.sh"), "--prefix", str(shared), "--bin", str(self.tmp / "b"), *extra],
                env=self.env(CARGO_LANE_UNIT_DIR=str(self.tmp / "units")), capture_output=True, text=True, timeout=60,
            )
            self.assertEqual(r.returncode, 1, r.stdout)
            self.assertTrue((shared / "keep.txt").exists())

    def test_installer_normalizes_a_relative_prefix_with_odd_characters(self) -> None:
        r = subprocess.run(
            ["bash", str(SRC / "install.sh"), "--prefix", "odd|&dir/lane/", "--bin", "b"],
            cwd=self.tmp, env=self.env(CARGO_LANE_UNIT_DIR=str(self.tmp / "units"), XDG_CONFIG_HOME=str(self.tmp / "xdg")),
            capture_output=True, text=True, timeout=60,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        prefix = self.tmp / "odd|&dir" / "lane"
        self.assertEqual(os.readlink(self.tmp / "b" / "cargo-lane"), str(prefix / "bin" / "cargo-lane"))
        self.assertIn(f"ExecStart={prefix}/bin/cargo-lane golden", (self.tmp / "units" / "cargo-lane-golden.service").read_text())

    def test_installer_refuses_to_replace_a_real_file(self) -> None:
        bindir = self.tmp / "install" / "bin"
        bindir.mkdir(parents=True)
        (bindir / "cargo").write_text("#!/bin/sh\n")
        r = subprocess.run(
            ["bash", str(SRC / "install.sh"), "--prefix", str(self.tmp / "p"), "--bin", str(bindir)],
            env=self.env(), capture_output=True, text=True, timeout=60,
        )
        self.assertEqual(r.returncode, 1)
        self.assertIn("not a link", r.stderr)
        self.assertFalse((self.tmp / "p").exists())


if __name__ == "__main__":
    unittest.main()
