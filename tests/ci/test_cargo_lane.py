from __future__ import annotations

import fcntl
import json
import os
import pwd
import shutil
import signal
import socket
import stat
import subprocess
import sys
import tarfile
import tempfile
import time
import textwrap
import unittest
from pathlib import Path

SRC = Path(__file__).resolve().parents[2] / "contrib" / "cargo-lane"

FAKE_CARGO = r"""#!/usr/bin/env bash
if [[ " $* " == *" metadata --format-version 1 --offline --locked "* ]]; then
  echo $$ > "$FAKE_LOG/metadata.pid"
  printf '%s\n' "$*" >> "$FAKE_LOG/metadata.calls"
  [ -z "${FAKE_META_SLEEP:-}" ] || sleep "$FAKE_META_SLEEP"
  d=$PWD
  while [ ! -f "$d/Cargo.toml" ] && [ "$d" != / ]; do d=$(dirname "$d"); done
  deps=${FAKE_META_DEPS:-}
  [ -n "$deps" ] || deps='{}'
  jq -nc --arg root "$d" --arg target "${FAKE_META_TARGET:-$d/target}" --arg pkgs "$d ${FAKE_META_PKGS:-}" --argjson deps "$deps" '{
    workspace_root: $root, target_directory: $target, workspace_members: ["app"],
    packages: ([$pkgs | split(" ")[] | select(length > 0)
        | (if . == $root then "app" else (split("/") | last) end) as $name
        | {id: $name, source: null, manifest_path: (. + "/Cargo.toml"), name: $name, dependencies: ($deps[$name] // [])}]
      + [{id: "serde", source: "registry+https://github.com/rust-lang/crates.io-index", manifest_path: "/registry/serde/Cargo.toml", name: "serde", dependencies: []}])}'
  exit 0
fi
printf '%s\n' "$*" >> "$FAKE_LOG/cargo.calls"
echo cargo >> "$FAKE_LOG/events"
if [ -n "${FAKE_BUILD_SLEEP:-}" ]; then
  echo $$ > "$FAKE_LOG/cargo.pid"
  exec sleep "$FAKE_BUILD_SLEEP"
fi
if [ -n "${FAKE_SCOPE:-}" ] && [ -n "${FAKE_SCCACHE:-}" ]; then
  "$FAKE_SCCACHE" </dev/null >/dev/null 2>&1 &
  echo $! >> "$FAKE_SCOPE/cgroup.procs"
  echo $! >> "$FAKE_LOG/sccache.pids"
fi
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
if [ "${1:-}" = --help ]; then
  [ -n "${FAKE_SYSTEMD_OLD:-}" ] || echo "     --expand-environment=BOOL    Control expansion of environment variables"
  exit 0
fi
printf '%s\n' "$*" >> "$FAKE_LOG/systemd-run.calls"
printf '%s\n' "${XDG_RUNTIME_DIR:-}" >> "$FAKE_LOG/systemd-run.xdg"
[ -n "${FAKE_SYSTEMD_DOWN:-}" ] && { echo "Failed to connect to bus" >&2; exit 1; }
echo systemd-run >> "$FAKE_LOG/events"
while [ $# -gt 0 ] && [ "$1" != -- ]; do
  case $1 in
    --unit=*)
      if [ -n "${FAKE_CGROUP:-}" ]; then
        export FAKE_SCOPE=$FAKE_CGROUP/fake.slice/${1#--unit=}.scope
        mkdir -p "$FAKE_SCOPE"
        echo $$ >> "$FAKE_SCOPE/cgroup.procs"
      fi ;;
    --expand-environment=no) noexpand=1 ;;
  esac
  shift
done
shift
expand() {
  local s=$1 out= name
  while [[ $s =~ ^([^$]*)[$](.*)$ ]]; do
    out+=${BASH_REMATCH[1]}
    s=${BASH_REMATCH[2]}
    if [[ $s == '$'* ]]; then
      out+='$'
      s=${s:1}
    elif [[ $s =~ ^[{]([^}]*)[}](.*)$ ]]; then
      name=${BASH_REMATCH[1]}
      s=${BASH_REMATCH[2]}
      [[ $name =~ ^[A-Za-z_][A-Za-z0-9_]*$ ]] && out+=${!name:-}
    else
      out+='$'
    fi
  done
  printf '%s' "$out$s"
}
if [ -z "${noexpand:-}" ] && [ -z "${FAKE_SYSTEMD_OLD:-}" ]; then
  args=()
  for a in "$@"; do
    if [[ $a =~ ^[$]([A-Za-z0-9_]+)$ ]]; then
      name=${BASH_REMATCH[1]}
      [[ $name =~ ^[A-Za-z_][A-Za-z0-9_]*$ ]] && read -ra words <<< "${!name:-}" && args+=("${words[@]}")
    else
      args+=("$(expand "$a")")
    fi
  done
  set -- "${args[@]}"
fi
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
      echo '{"canStart":'"${FAKE_CAN_START:-true}"',"planIncluded":{"vmHoursRemaining":'"${FAKE_PLAN_HOURS:-500}"'},"starts":{"day":{"remaining":'"${FAKE_STARTS_LEFT:-500}"'}}}'
    fi ;;
  snapshots) echo '{"named":[],"saved":[]}' ;;
  new)
    sleep "${FAKE_NEW_SLEEP:-0}"
    if [ -n "${FAKE_NEW_KILL_SHARD:-}" ] && [[ "$*" == *"-$FAKE_NEW_KILL_SHARD --json"* ]]; then
      p=$PPID chain=()
      while [ "$p" -gt 1 ]; do
        mapfile -d '' a < "/proc/$p/cmdline"
        case "${a[1]:-}" in */bin/mutants-remote) chain+=("$p") ;; esac
        p=$(awk '{print $4}' "/proc/$p/stat")
      done
      kill -9 "${chain[-2]}"
      if [ -n "${FAKE_ORPHAN_SLEEP:-}" ]; then
        sleep "$FAKE_ORPHAN_SLEEP"
        { flock -n "$CARGO_LANE_STATE/pool/starts.lock" true && echo free || echo held; } >> "$FAKE_LOG/lock.orphan"
        prev=""; for a in "$@"; do [ "$prev" != --name ] || echo "$a" > "$FAKE_LOG/orphan.name"; prev=$a; done
      fi
      exit 1
    fi
    [ -z "${FAKE_LOCK_PROBE:-}" ] || { flock -n "$CARGO_LANE_STATE/pool/starts.lock" true && echo free || echo held; } >> "$FAKE_LOG/lock.new"
    [ -n "${FAKE_BOAT_NEW_FAILS:-}" ] && { echo '{"error":"limit_reached"}'; exit 1; }
    if [ -n "${FAKE_BOAT_NEW_FAILS_ONCE:-}" ] && [ ! -e "$FAKE_LOG/new.failed" ]; then
      : > "$FAKE_LOG/new.failed"; echo '{"error":"no_ready_machine"}'; exit 1
    fi
    echo '{"event":"ready","id":"bx_fake"}' ;;
  info) echo '{"sandbox":{"hydrated":true,"state":"running"}}' ;;
  ssh)
    if [[ "$*" == *cargo-lane-started* ]]; then
      [ -z "${FAKE_NOT_STARTED:-}" ] || exit 1
    elif [[ "$*" == *"tar czf -"* ]]; then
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
      *" --status "*)
        [ -z "${FAKE_LOCK_PROBE:-}" ] || { sleep 3; flock -n "$CARGO_LANE_STATE/pool/starts.lock" true && echo free || echo held; } >> "$FAKE_LOG/lock.status"
        echo '{"running":false,"exitCode":'"${FAKE_SHARD_EXIT:-2}"'}' ;;
      *)
        [ -z "${FAKE_EXEC_HOLD:-}" ] || { echo started >> "$FAKE_LOG/exec.held"; sleep "$FAKE_EXEC_HOLD" >/dev/null 2>&1; }
        echo '{"type":"stdout","data":"ran on boat\n"}'; exit "${FAKE_REMOTE_EXIT:-0}" ;;
    esac ;;
  usage) echo '{"dollars":0.01}' ;;
  list)
    if [ -n "${FAKE_LIST_PROBE:-}" ]; then
      sleep 1
      { flock -n "$CARGO_LANE_STATE/pool/starts.lock" true && echo free || echo held; } >> "$FAKE_LOG/lock.list"
      sleep "$FAKE_LIST_PROBE"
    fi
    orphan=""
    [ ! -f "$FAKE_LOG/orphan.name" ] || orphan=',{"id":"bx_orphan","name":"'"$(cat "$FAKE_LOG/orphan.name")"'"}'
    echo '{"sandboxes":[{"id":"bx_fake","name":"'"${FAKE_BOAT_NAME:-x}"'"}'"$orphan"']}' ;;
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
f=$CARGO_LANE_STATE/runs.d/$CARGO_LANE_RUN_ID
[ ! -e "$f" ] || printf 'cargo_start\t%s\n' "$(date +%s%3N)" >> "$f"
while [ $# -gt 0 ]; do [ "$1" = --root ] && root=$2; shift; done
mkdir -p "$root/mutants.out"
printf '{"total_mutants":100,"caught":99,"missed":1,"timeout":0,"unviable":0,"success":0,"outcomes":[{"summary":"Success"}],"graded_on":"boat"}' > "$root/mutants.out/outcomes.json"
exit "${FAKE_REMOTE_EXIT:-2}"
"""

POOL_BOAT = r"""#!/usr/bin/env bash
printf '%s\n' "$*" >> "$FAKE_LOG/boat.calls"
boxes=$FAKE_LOG/boxes
mkdir -p "$boxes"
box() { jq -c "$2" "$boxes/$1" > "$boxes/$1.tmp" && mv "$boxes/$1.tmp" "$boxes/$1"; }
remote() { ( for fd in /proc/$BASHPID/fd/*; do fd=${fd##*/}; [ "$fd" -gt 2 ] && eval "exec $fd>&-"; done; exec "$@" ); }
after() { local a; for a in "$@"; do [ -n "$found" ] && { printf '%s\n' "$a"; return; }; [ "$a" = "$want" ] && found=1; done; }
case $1 in
  limits)
    used=$(cat "$FAKE_LOG/starts.used" 2>/dev/null || echo 0)
    echo '{"canStart":true,"startWindowFull":null,"planIncluded":{"vmHoursRemaining":500},"starts":{"day":{"used":'"$used"',"remaining":'"$(( ${FAKE_STARTS_LEFT:-500} - used ))"'},"hour":{"remaining":'"${FAKE_HOUR_LEFT:-100}"'},"minute":{"remaining":10}}}' ;;
  snapshots)
    if [ -n "${FAKE_NO_GOLDEN:-}" ]; then echo '{"named":[],"saved":[]}'; else echo '{"named":[{"name":"golden-drawbar"}],"saved":[]}'; fi ;;
  new)
    [ -n "${FAKE_NEW_ERROR:-}" ] && { echo "{\"error\":\"$FAKE_NEW_ERROR\"}"; exit 1; }
    want=--name found=""; name=$(after "$@")
    id=bx_$(date +%s%N | tail -c 9)$RANDOM
    sleep "${FAKE_NEW_DELAY:-0}"
    [ -n "${FAKE_NEW_WARN:-}" ] && echo "warning: a newer boat CLI is available" >&2
    if [ -n "${FAKE_NEW_POOL_NOTE:-}" ]; then echo "boat pool: started a new pool sandbox" >&2; name=pool-any-fake-01; fi
    echo $(( $(cat "$FAKE_LOG/starts.used" 2>/dev/null || echo 0) + 1 )) > "$FAKE_LOG/starts.used"
    if [ -n "${FAKE_NEW_BAD_ONCE:-}" ] && [ ! -e "$FAKE_LOG/new.bad" ]; then
      : > "$FAKE_LOG/new.bad"
      jq -nc --arg id "$id" --arg n "$name" '{id:$id,name:$n,state:"running",hydrated:true,createdAt:"2026-12-04T10:00:00Z",archiveAfter:(now + 7200 | todate),ttlSeconds:7200}' > "$boxes/$id"
      [ "$FAKE_NEW_BAD_ONCE" = orphan ] || echo "{\"event\":\"created\",\"id\":\"$id\"}"
      echo '{"error":"timeout"}'; exit 1
    fi
    if [ -n "${FAKE_NEW_NOT_READY:-}" ]; then
      jq -nc --arg id "$id" --arg n "$name" '{id:$id,name:$n,state:"pending",hydrated:false,createdAt:"2026-12-04T10:00:00Z"}' > "$boxes/$id"
      echo "{\"event\":\"created\",\"id\":\"$id\"}"; echo '{"error":"timeout"}'; exit 1
    fi
    jq -nc --arg id "$id" --arg n "$name" '{id:$id,name:$n,state:"running",hydrated:true,createdAt:"2026-12-04T10:00:00Z",archiveAfter:(now + 7200 | todate),ttlSeconds:7200}' > "$boxes/$id"
    if [ -n "${FAKE_GOLDEN:-}" ]; then mkdir -p "$FAKE_LOG/home-$id"; cp -a "$FAKE_GOLDEN" "$FAKE_LOG/home-$id/drawbar"; fi
    echo "{\"event\":\"ready\",\"id\":\"$id\"}" ;;
  list)
    [ -z "${FAKE_LIST_BAD:-}" ] || { echo '{"sandboxes":[{"name":"pool-cargo-drawbar-01","id":'; exit 0; }
    [ -z "${FAKE_LIST_EMPTY:-}" ] || exit 0
    if compgen -G "$boxes/bx_*" >/dev/null; then cat "$boxes"/bx_* | jq -sc '{sandboxes:.}'; else echo '{"sandboxes":[]}'; fi ;;
  info)
    [ -z "${FAKE_INFO_FAILS:-}" ] || exit 1
    [ -z "${FAKE_INFO_ERRS:-}" ] || { jq -c '{sandbox:.}' "$boxes/$2"; exit 1; }
    [[ " ${FAKE_INFO_GONE:-} " != *" $2 "* ]] || { echo '{"error":"not_found"}'; exit 1; }
    [[ " ${FAKE_INFO_STOPPING:-} " != *" $2 "* ]] || { jq -c '{sandbox:(.state = "stopping")}' "$boxes/$2"; exit 0; }
    [[ " ${FAKE_INFO_RESTOPPED:-} " != *" $2 "* ]] || { jq -c '{sandbox:(.stoppedAt = (now | todate))}' "$boxes/$2"; exit 0; }
    [[ " ${FAKE_INFO_TOUCHED:-} " != *" $2 "* ]] || { jq -c '{sandbox:(.archiveAfter = (now + .ttlSeconds | todate))}' "$boxes/$2"; exit 0; }
    if [ -n "${FAKE_SLOW_HYDRATE:-}" ] && [ "$(jq -r .hydrated "$boxes/$2")" = false ]; then
      echo >> "$FAKE_LOG/hydrating-$2"
      [ "$(wc -l < "$FAKE_LOG/hydrating-$2")" -le 4 ] || box "$2" '.hydrated = true' >/dev/null
    fi
    if [[ " ${FAKE_RENAMED:-} " == *" $2 "* ]]; then jq -c '{sandbox:(.name = "renamed")}' "$boxes/$2"; else jq -c '{sandbox:.}' "$boxes/$2"; fi ;;
  resume)
    [ -n "${FAKE_RESUME_ERROR:-}" ] && { echo "{\"error\":\"$FAKE_RESUME_ERROR\"}"; exit 1; }
    box "$2" '.state = "running" | .archiveAfter = (now + 7200 | todate) | .ttlSeconds = 7200' ;;
  extend)
    [ -z "${FAKE_EXTEND_FAILS:-}" ] || exit 1
    [[ " ${FAKE_EXTEND_FAILS_ON:-} " != *" $2 "* ]] || exit 1
    [ ! -f "$boxes/$2" ] || box "$2" ".archiveAfter = (now + $4 | todate) | .ttlSeconds = $4" ;;
  stop)
    [ -z "${FAKE_STOP_FAILS:-}" ] || exit 1
    if [ -n "${FAKE_TRUST:-}" ]; then
      p=$PPID ok=""
      for _ in 1 2 3 4 5 6 7 8 9 10; do
        [ "$p" -gt 1 ] || break
        mapfile -d '' a < "/proc/$p/cmdline"
        case "${a[0]:-} ${a[1]:-}" in *"$FAKE_TRUST"*) ok=1; break ;; esac
        p=$(awk '{print $4}' "/proc/$p/stat")
      done
      [ -n "$ok" ] || { echo "refused: untrusted caller" >&2; exit 77; }
    fi
    box "$2" '.state = "stopped" | .stoppedAt = (now | todate)' ;;
  delete)
    [ -z "${FAKE_DELETE_FAILS:-}" ] || exit 1
    rm -f "$boxes/$2" ;;
  ssh)
    id=$2; shift 3
    mkdir -p "$FAKE_LOG/home-$id"
    if [ -n "${FAKE_PROBE_FAILS:-}" ] && [[ "$*" == *cargo-lane/result.* ]]; then exit 255; fi
    if [ -n "${FAKE_SHA_FAILS:-}" ]; then
      mkdir -p "$FAKE_LOG/badsha"
      printf '#!/usr/bin/env bash\nexit 1\n' > "$FAKE_LOG/badsha/sha256sum"; chmod +x "$FAKE_LOG/badsha/sha256sum"
      PATH=$FAKE_LOG/badsha:$PATH HOME=$FAKE_LOG/home-$id bash -c "$*"
    else
      HOME=$FAKE_LOG/home-$id bash -c "$*"
    fi ;;
  exec)
    id=$2
    while [ $# -gt 0 ] && [ "$1" != -- ]; do shift; done
    shift
    case "$*" in *setsid*) ;; *) HOME=$FAKE_LOG/home-$id bash -c "$*" >/dev/null 2>&1; exit 0 ;; esac
    printf '%s %s\n' "$id" "$*" >> "$FAKE_LOG/boat.exec"
    [ -n "${FAKE_EXEC_REJECT:-}" ] && { echo '{"error":"sandbox_unavailable"}' >&2; exit 1; }
    mkdir "$FAKE_LOG/busy-$id" 2>/dev/null || echo "$id" >> "$FAKE_LOG/shared"
    bin=$FAKE_LOG/sandbox-bin
    mkdir -p "$bin"
    printf '#!/usr/bin/env bash\necho "ran on boat"\n[ -z "${FAKE_REMOTE_STDERR:-}" ] || printf "%%b" "$FAKE_REMOTE_STDERR" >&2\n[ -z "${FAKE_SPAWN:-}" ] || { ${FAKE_SPAWN_WITH:-} sleep 60 & echo $! > "$FAKE_LOG/spawned.pid"; }\nsleep "${FAKE_HOLD:-0}"\nexit "${FAKE_REMOTE_EXIT:-0}"\n' > "$bin/cargo"
    chmod +x "$bin/cargo"
    if [ -n "${FAKE_DF:-}" ]; then
      printf '#!/usr/bin/env bash\nprintf "Use%%%%\\n %%s%%%%\\n" "${FAKE_DF_END:-$FAKE_DF}"\n' > "$bin/df"
      chmod +x "$bin/df"
    else
      rm -f "$bin/df"
    fi
    [ -z "${FAKE_NO_CARGO:-}" ] || rm -f "$bin/cargo"
    HOME=$FAKE_LOG/home-$id PATH=$bin:/usr/bin:/bin remote bash -c "$*" > "$FAKE_LOG/exec.out.$$" 2> "$FAKE_LOG/exec.err.$$"
    code=$?
    rmdir "$FAKE_LOG/busy-$id"
    if [ -n "${FAKE_SPLIT:-}" ]; then
      jq -Rsc '{type:"stderr",data:"warning: slow network\n"}, {type:"stderr",data:.[0:20]}, {type:"stdout",data:"out\n"}, {type:"stderr",data:.[20:]}' < "$FAKE_LOG/exec.err.$$"
    else
      jq -Rsc 'select(length > 0) | {type:"stderr",data:.}' < "$FAKE_LOG/exec.err.$$"
    fi
    jq -Rsc '{type:"stdout",data:.}' < "$FAKE_LOG/exec.out.$$"
    rm -f "$FAKE_LOG/exec.out.$$" "$FAKE_LOG/exec.err.$$"
    if [ -n "${FAKE_EXEC_LOSES:-}" ]; then
      [ -z "${FAKE_BOAT_STDERR:-}" ] || printf '%b' "$FAKE_BOAT_STDERR" >&2
      code=255
    fi
    exit "$code" ;;
  usage) echo '{"dollars":0.01}' ;;
esac
"""


FAKE_PGREP = r"""#!/usr/bin/env bash
[ "$*" = "-c -x rustc" ] || exec /usr/bin/pgrep "$@"
n=$(cat "$FAKE_LOG/pgrep.n" 2>/dev/null || echo 0)
echo $((n + 1)) > "$FAKE_LOG/pgrep.n"
read -ra counts <<< "${FAKE_RUSTC:-0}"
[ "$n" -lt "${#counts[@]}" ] || n=$((${#counts[@]} - 1))
echo "${counts[$n]}"
"""


FAKE_SYSTEMCTL = r"""#!/usr/bin/env bash
printf '%s\n' "$*" >> "$FAKE_LOG/systemctl.calls"
case "$*" in
  "--user show -P ControlGroup cargo-lane.slice") [ -z "${FAKE_CGROUP:-}" ] || echo /fake.slice ;;
  "--user start cargo-lane-sccache.service") echo start-sccache >> "$FAKE_LOG/events" ;;
  "--user is-active cargo-lane-sccache.service") echo active ;;
esac
exit 0
"""

def write_exe(path: Path, text: str) -> None:
    path.write_text(text, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


class LaneHarness(unittest.TestCase):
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

    def contended(self, **config: str) -> None:
        write_exe(self.fake / "pgrep", FAKE_PGREP)
        self.set_config(
            offload="auto", offload_repos="OttoOps/drawbar:100000:100000", offload_min_rustc="5",
            offload_min_mem_avail_gib="0", **config,
        )

    def git(self, *args: str) -> str:
        return subprocess.run(
            ["git", *args], cwd=self.repo, capture_output=True, text=True, check=True
        ).stdout.strip()

    def set_config(self, **values: str) -> None:
        values.setdefault("pool", "off")
        lines = [f"{k}={v}" for k, v in values.items()]
        self.config.write_text("\n".join(lines) + "\n", encoding="utf-8")

    def env(self, **extra: str) -> dict[str, str]:
        env = {
            k: v
            for k, v in os.environ.items()
            if k not in ("CLAUDECODE", "T3CODE_THREAD_ID", "CODEX_THREAD_ID", "CARGO_LANE", "CARGO_LANE_ACTIVE", "CARGO_BUILD_JOBS", "CARGO_LANE_REAL", "CARGO_LANE_SHIM", "CARGO_LANE_DEPTH", "CARGO_LANE_OVERRIDE_REPORTED", "CARGO_LANE_SETTINGS", "CARGO_LANE_REFUSED", "CARGO_LANE_SOURCE",
                         "CARGO_LANE_RUN_ID", "CARGO_LANE_RUN_PID", "CARGO_LANE_RUN_T0", "CARGO_LANE_RUN_CMD",
                         "CARGO_HOME", "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER", "CARGO_BUILD_RUSTC_WRAPPER", "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER")
        }
        env.update(
            PATH=f"{self.shim_bin}:{self.fake}:/usr/bin:/bin",
            HOME=str(self.tmp),
            XDG_CONFIG_HOME=str(self.tmp / ".config"),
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

    def runs(self) -> list[dict[str, object]]:
        path = self.state / "runs.jsonl"
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    def assert_runs_complete(self) -> list[dict[str, object]]:
        runs = self.runs()
        ids = [r["run"] for r in runs]
        self.assertEqual(len(ids), len(set(ids)), runs)
        logged = {d["run"] for d in self.decisions() if "run" in d}
        self.assertEqual(logged, set(ids), (self.decisions(), runs))
        left = list((self.state / "runs.d").glob("*")) if (self.state / "runs.d").exists() else []
        self.assertEqual(left, [])
        return runs



@unittest.skipUnless(shutil.which("jq") and shutil.which("flock"), "needs jq and flock")
class CargoLaneTest(LaneHarness):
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
        cg = self.tmp / "cgroup"
        cg.write_text("0::/user.slice/user-1000.slice/user@1000.service/cargo-lane.slice/cargo-lane-test-1.scope\n")
        r = self.cargo("test", CARGO_LANE_ACTIVE="1", CLAUDECODE="1", CARGO_LANE_PROC_CGROUP=str(cg))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["test"])
        self.assertEqual(self.calls("systemd-run"), [])
        (entry,) = self.decisions()
        self.assertEqual((entry["decision"], entry["cmd"], entry["reason"], entry["in_slice"]),
                         ("bypass", "test", "CARGO_LANE_ACTIVE", True))
        self.assertEqual(entry["cwd"], str(self.repo))
        self.assertIsInstance(entry["pid"], int)
        self.assertNotIn("run", entry)

    def test_shim_skips_a_copy_of_itself_on_path(self) -> None:
        other = self.tmp / "other"
        other.mkdir()
        shutil.copy(self.lane / "bin" / "cargo", other / "cargo")
        env = self.env()
        env["PATH"] = f"{self.shim_bin}:{other}:{self.fake}:/usr/bin:/bin"
        r = subprocess.run(["cargo", "fetch"], cwd=self.repo, env=env, capture_output=True, text=True, timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["fetch"])

    def drawbar_on_path(self) -> tuple[Path, dict[str, str]]:
        bindir = self.tmp / "drawbar-bin"
        bindir.mkdir()
        write_exe(bindir / "drawbar", "#!/usr/bin/env bash\necho drawbar ran >&2\nexit 99\n")
        (bindir / "cargo").symlink_to(bindir / "drawbar")
        env = self.env(CARGO_LANE_SHIM=f"/elsewhere/drawbar:{(bindir / 'drawbar').resolve()}")
        env["PATH"] = f"{bindir}:{self.fake}:/usr/bin:/bin"
        return bindir, env

    def test_the_drawbar_binary_named_in_cargo_lane_shim_is_not_the_real_cargo(self) -> None:
        bindir, env = self.drawbar_on_path()
        env["CARGO_LANE_REAL"] = str(bindir / "cargo")
        r = subprocess.run([str(self.lane / "bin" / "cargo"), "fetch"], cwd=self.repo, env=env, capture_output=True,
                           text=True, timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertNotIn("drawbar ran", r.stderr)
        self.assertEqual(self.calls("cargo"), ["fetch"])

    def test_doctor_accepts_drawbars_cargo_link_first_on_path(self) -> None:
        bindir, env = self.drawbar_on_path()
        r = subprocess.run([str(self.lane / "bin" / "cargo-lane"), "doctor"], cwd=self.repo, env=env,
                           capture_output=True, text=True, timeout=60)
        self.assertIn("ok    install.drift: drawbar runs the lane from the files its binary carries", r.stdout)
        self.assertIn(f"ok    path.shim: cargo on PATH is {bindir}/cargo (real cargo: {self.fake}/cargo)", r.stdout)

    def test_cargo_lane_bypass_passes_everything_through(self) -> None:
        cg = self.tmp / "cgroup"
        cg.write_text("0::/user.slice/user-1000.slice/session-2.scope\n")
        r = self.cargo("mutants", "--timeout", "60", CARGO_LANE="bypass", CARGO_LANE_PROC_CGROUP=str(cg))
        self.assertEqual(r.returncode, 2, r.stderr)
        self.assertEqual(self.calls("cargo"), ["mutants --timeout 60"])
        self.assertEqual(self.calls("systemd-run"), [])
        (entry,) = self.decisions()
        self.assertEqual((entry["decision"], entry["cmd"], entry["reason"], entry["in_slice"]),
                         ("bypass", "mutants", "CARGO_LANE=bypass", False))
        self.assertEqual(entry["cwd"], str(self.repo))
        self.assertIsInstance(entry["pid"], int)
        self.assertNotIn("run", entry)
        st = subprocess.run(["cargo-lane", "status"], cwd=self.repo, env=self.env(),
                            capture_output=True, text=True, timeout=60)
        self.assertEqual(st.returncode, 0, st.stderr)
        self.assertIn("bypasses in the last day: 1 (1 outside cargo-lane.slice)", st.stdout)

    def test_bypass_handles_flags_before_subcommand_and_combined_env(self) -> None:
        cg = self.tmp / "cgroup"
        cg.write_text("0::/user.slice/cargo-lane.slice.other/foo.scope\n")
        r = self.cargo("+nightly", "-q", "test", "--locked", CARGO_LANE="off", CARGO_LANE_ACTIVE="1",
                       CARGO_LANE_PROC_CGROUP=str(cg))
        self.assertEqual(r.returncode, 0, r.stderr)
        (entry,) = self.decisions()
        self.assertEqual((entry["decision"], entry["cmd"], entry["reason"], entry["in_slice"]),
                         ("bypass", "test", "CARGO_LANE=off,CARGO_LANE_ACTIVE", False))

    def test_bypasses_do_not_crowd_out_recent_routing_decisions_in_status(self) -> None:
        r = self.cargo("test")
        self.assertEqual(r.returncode, 0, r.stderr)
        for _ in range(12):
            b = self.cargo("check", CARGO_LANE="bypass")
            self.assertEqual(b.returncode, 0, b.stderr)
        st = subprocess.run(["cargo-lane", "status"], cwd=self.repo, env=self.env(),
                            capture_output=True, text=True, timeout=60)
        self.assertEqual(st.returncode, 0, st.stderr)
        self.assertIn("bypasses in the last day: 12", st.stdout)
        recent = st.stdout.split("recent decisions:\n", 1)[1].splitlines()
        self.assertTrue(any('"decision":"local"' in line for line in recent), recent)
        self.assertFalse(any('"decision":"bypass"' in line for line in recent), recent)

    def assert_local_mode_test_in_the_slice(self, mode: str) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar")
        r = self.cargo("test", "--locked", CARGO_LANE=mode, CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["test --locked"])
        self.assertEqual(self.calls("boat"), [])
        (scope,) = self.calls("systemd-run")
        self.assertIn("--slice=cargo-lane.slice", scope)
        self.assertIn("ACTIVE=1", (self.log / "cargo.env").read_text())
        (entry,) = self.decisions()
        self.assertEqual((entry["cmd"], entry["decision"], entry["reason"]), ("test", "local", f"CARGO_LANE={mode}"))
        (run,) = self.assert_runs_complete()
        self.assertEqual((run["cmd"], run["outcome"], run["where"]), ("test", "ok", "local"))

    def test_local_mode_runs_a_test_in_the_slice(self) -> None:
        self.assert_local_mode_test_in_the_slice("local")

    def test_cargo_lane_off_is_the_local_mode(self) -> None:
        self.assert_local_mode_test_in_the_slice("off")

    def test_local_mode_waits_for_a_local_slot(self) -> None:
        self.set_config(local_slots="1", local_slot_wait="0")
        self.state.mkdir(parents=True, exist_ok=True)
        held = os.open(self.state / "local-slot.1.lock", os.O_WRONLY | os.O_CREAT)
        fcntl.flock(held, fcntl.LOCK_EX)
        try:
            r = self.cargo("clippy", CARGO_LANE="local", CLAUDECODE="1")
        finally:
            os.close(held)
        self.assertEqual(r.returncode, 75, r.stderr)
        self.assertIn("no local slot freed up", r.stderr)
        self.assertEqual(self.calls("cargo"), [])
        self.assertEqual((self.decisions()[-1]["decision"], self.decisions()[-1]["reason"]),
                         ("lane-busy", "CARGO_LANE=local"))

    def test_local_mode_keeps_a_build_in_the_slice(self) -> None:
        r = self.cargo("build", CARGO_LANE="off")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["build"])
        (scope,) = self.calls("systemd-run")
        self.assertIn("--slice=cargo-lane.slice", scope)
        (entry,) = self.decisions()
        self.assertEqual((entry["cmd"], entry["decision"], entry["reason"]), ("build", "local", "CARGO_LANE=off"))
        (run,) = self.assert_runs_complete()
        self.assertEqual((run["cmd"], run["outcome"], run["where"]), ("build", "ok", "local"))

    def test_local_mode_grades_mutants_on_the_local_lane(self) -> None:
        write_exe(self.lane / "bin" / "mutants-remote", FAKE_MUTANTS_REMOTE)
        r = self.cargo("mutants", "--timeout", "60", CARGO_LANE="local", FAKE_MUTANTS="100")
        self.assertEqual(r.returncode, 2, r.stderr)
        self.assertEqual(self.calls("mutants-remote"), [])
        self.assertEqual(self.calls("cargo")[-1], "mutants --timeout 60")
        self.assertIn("MemoryMax=12G", self.calls("systemd-run")[-1])
        self.assertIn("--slice=cargo-lane.slice", self.calls("systemd-run")[-1])
        entry = self.decisions()[-1]
        self.assertEqual((entry["decision"], entry["reason"]), ("local-lane", "CARGO_LANE=local"))
        self.assertIn("(CARGO_LANE=local)", r.stderr)

    def test_local_mode_reuses_only_a_local_lane_result(self) -> None:
        write_exe(self.lane / "bin" / "mutants-remote", FAKE_MUTANTS_REMOTE)
        boat = self.cargo("mutants", "--timeout", "60", FAKE_MUTANTS="100")
        self.assertEqual(boat.returncode, 2, boat.stderr)
        self.assertEqual(len(self.calls("mutants-remote")), 1)
        local = self.cargo("mutants", "--timeout", "60", CARGO_LANE="local", FAKE_MUTANTS="100")
        self.assertEqual(local.returncode, 2, local.stderr)
        self.assertNotIn("reusing the mutants result", local.stderr)
        self.assertEqual(self.calls("cargo")[-1], "mutants --timeout 60")
        self.assertNotIn("graded_on", (self.repo / "mutants.out" / "outcomes.json").read_text())
        runs = len(self.calls("cargo"))
        again = self.cargo("mutants", "--timeout", "60", CARGO_LANE="local", FAKE_MUTANTS="100")
        self.assertEqual(again.returncode, 2, again.stderr)
        self.assertIn("reusing the mutants result", again.stderr)
        self.assertIn("(local lane)", again.stderr)
        self.assertEqual(len(self.calls("cargo")), runs)
        self.assertEqual(len(self.calls("mutants-remote")), 1)

    def test_local_mode_passes_light_subcommands_through(self) -> None:
        r = self.cargo("fmt", "--check", CARGO_LANE="local")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["fmt --check"])
        self.assertEqual(self.calls("systemd-run"), [])
        self.assertEqual(self.decisions(), [])

    def test_nested_cargo_in_local_mode_skips_the_lane(self) -> None:
        cg = self.tmp / "cgroup"
        cg.write_text("0::/user.slice/user-1000.slice/user@1000.service/cargo-lane.slice/cargo-lane-test-1.scope\n")
        r = self.cargo("build", CARGO_LANE="local", CARGO_LANE_ACTIVE="1", CARGO_LANE_PROC_CGROUP=str(cg))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["build"])
        self.assertEqual(self.calls("systemd-run"), [])
        (entry,) = self.decisions()
        self.assertEqual((entry["decision"], entry["reason"], entry["in_slice"]),
                         ("bypass", "CARGO_LANE=local,CARGO_LANE_ACTIVE", True))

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
        self.assertIn("cd ~/drawbar/src && command -v cargo >/dev/null && : > ~/.cargo-lane-started && cargo test --locked", (self.log / "boat.exec").read_text())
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

    def test_the_example_config_offloads_every_inspan_agent_run(self) -> None:
        r = subprocess.run(
            ["bash", "-c", f'. "{self.lane}/lib/common.sh"; cl_load_config; echo "$offload_repos"; echo "$mutants_remote_start_reserve"'],
            env=self.env(CARGO_LANE_CONFIG=str(self.lane / "config.example")), capture_output=True, text=True, timeout=30,
        )
        self.assertEqual(r.stderr, "")
        repos, reserve = r.stdout.splitlines()
        self.assertEqual(repos.split(), ["OttoOps/inspan:0:0", "OttoOps/drawbar:1.0:2"])
        self.assertEqual(reserve, "250")
        self.git("remote", "set-url", "origin", "https://github.com/OttoOps/inspan.git")
        self.set_config(
            offload="auto", offload_repos=repos, offload_min_rustc="100000",
            offload_min_load="100000", offload_min_scopes="100000", offload_min_mem_avail_gib="0",
        )
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("ran on boat", r.stdout)
        self.assertEqual(self.calls("cargo"), [])

    def test_offload_falls_back_when_boat_cannot_start(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar")
        r = self.cargo("clippy", FAKE_BOAT_NEW_FAILS="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["clippy"])
        self.assertIn("running locally", r.stderr)
        self.assertEqual(len([c for c in self.calls("boat") if c.startswith("new ")]), 1)
        self.assertEqual([d["decision"] for d in self.decisions()], ["offload", "local"])

    def test_a_busy_run_retries_a_failed_start_on_a_new_sandbox(self) -> None:
        self.contended()
        r = self.cargo("test", CLAUDECODE="1", FAKE_RUSTC="10", FAKE_BOAT_NEW_FAILS_ONCE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("ran on boat", r.stdout)
        self.assertEqual(self.calls("cargo"), [])
        names = [c.split("--name ")[1].split()[0] for c in self.calls("boat") if c.startswith("new ")]
        self.assertEqual(len(names), 2)
        self.assertNotEqual(names[0], names[1])
        decisions = self.decisions()
        self.assertEqual([d["decision"] for d in decisions], ["offload", "retry", "offload"])
        self.assertEqual(decisions[1]["reason"], "could not start a sandbox")
        (run,) = self.assert_runs_complete()
        self.assertEqual((run["where"], run["path"], run["outcome"], run["exit"]), ("boat", "one-shot", "ok", 0))
        self.assertEqual(run["boat_failure"], "could not start a sandbox")

    def test_a_busy_run_boat_cannot_serve_exits_75(self) -> None:
        self.contended()
        r = self.cargo("test", CLAUDECODE="1", FAKE_RUSTC="10", FAKE_BOAT_NEW_FAILS="1")
        self.assertEqual(r.returncode, 75, r.stderr)
        self.assertIn("still busy (10 rustc processes running)", r.stderr)
        self.assertEqual(self.calls("cargo"), [])
        self.assertEqual(len([c for c in self.calls("boat") if c.startswith("new ")]), 2)
        decisions = self.decisions()
        self.assertEqual([d["decision"] for d in decisions], ["offload", "retry", "offload", "busy"])
        self.assertEqual((decisions[-1]["reason"], decisions[-1]["boat_failure"]),
                         ("10 rustc processes running", "could not start a sandbox"))
        (run,) = self.assert_runs_complete()
        self.assertEqual((run["outcome"], run["exit"], run["boat_failure"]), ("busy", 75, "could not start a sandbox"))
        self.assertNotIn("where", run)

    def test_a_failed_offload_runs_locally_once_the_machine_is_quiet(self) -> None:
        self.contended()
        r = self.cargo("test", CLAUDECODE="1", FAKE_RUSTC="10 0", FAKE_BOAT_NEW_FAILS="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("no longer busy, so running locally", r.stderr)
        self.assertEqual(self.calls("cargo"), ["test"])
        decisions = self.decisions()
        self.assertEqual([d["decision"] for d in decisions], ["offload", "retry", "offload", "local"])
        self.assertEqual(decisions[-1]["reason"], "could not start a sandbox; this machine is no longer busy")
        (run,) = self.assert_runs_complete()
        self.assertEqual((run["where"], run["outcome"], run["boat_failure"]), ("local", "ok", "could not start a sandbox"))

    def test_a_busy_run_boat_cannot_start_is_not_retried(self) -> None:
        self.contended()
        r = self.cargo("test", CLAUDECODE="1", FAKE_RUSTC="10", FAKE_BOAT_NO_STARTS="1")
        self.assertEqual(r.returncode, 75, r.stderr)
        self.assertEqual(self.calls("cargo"), [])
        self.assertFalse([c for c in self.calls("boat") if c.startswith("new ")])
        (busy,) = self.decisions()
        self.assertEqual((busy["decision"], busy["boat_failure"]), (
            "busy", "boat cannot start a sandbox: boat has no sandbox starts left until 2026-12-04T22:56:19Z"))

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

    def reset_calls(self) -> None:
        (self.log / "gh.calls").unlink(missing_ok=True)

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

    def test_untested_or_scoped_runs_post_no_status(self) -> None:
        for args in (
            ["--check"], ["--list"], ["--list-files"], ["--timeout", "60", "--check"],
            ["--file=src/lib.rs"], ["-fsrc/lib.rs"], ["-vf", "src/lib.rs"], ["--re", "f"],
            ["-Ff"], ["--exclude-re=f"], ["-E", "f"], ["--package=drawbar"], ["--shard=0/2"],
            ["--regex", "f"], ["--examine-regex=f"], ["--examine-re", "f"], ["--exclude-regex=f"],
        ):
            with self.subTest(args=args):
                self.reset_calls()
                r = self.remote("--", *args)
                self.assertEqual(r.returncode, 2, r.stderr)
                self.assertFalse(self.posted())

    def test_unscoped_runs_with_lookalike_flags_post_the_status(self) -> None:
        for args in (
            ["--sharding", "slice"], ["--features", "x"], ["--release-notes"], ["--exclude-dirs"],
            ["-j2"], ["-Lf"], ["--", "--check", "-p", "drawbar"],
            ["-C", "--package", "-C", "drawbar"], ["--cargo-test-arg", "--check"], ["-vC", "-p"],
        ):
            with self.subTest(args=args):
                self.reset_calls()
                r = self.remote("--", *args)
                self.assertEqual(r.returncode, 2, r.stderr)
                self.assertTrue(self.posted())

    def test_untracked_files_block_the_status(self) -> None:
        (self.repo / "src" / "new.rs").write_text("pub fn g() {}\n")
        r = self.remote()
        self.assertEqual(r.returncode, 2, r.stderr)
        self.assertFalse(self.posted())

    def starts_spent(self) -> int:
        return sum(1 for c in self.calls("boat") if c.startswith("new "))

    def test_remote_grading_keeps_the_batch_start_reserve(self) -> None:
        tmp = self.tmp / "tmpdir"
        tmp.mkdir()
        r = self.remote("--shards", "1", FAKE_STARTS_LEFT="250", TMPDIR=str(tmp))
        self.assertEqual(r.returncode, 75, r.stderr)
        self.assertEqual(self.starts_spent(), 0)
        self.assertIn("250 boat starts left today", r.stderr)
        self.assertIn("more than mutants_remote_start_reserve=250", r.stderr)
        self.assertFalse((self.repo / "mutants.out").exists())
        self.assertEqual(list(tmp.iterdir()), [])
        r = self.remote("--shards", "1", FAKE_STARTS_LEFT="251")
        self.assertEqual(r.returncode, 2, r.stderr)
        self.assertEqual(self.starts_spent(), 1)

    def test_the_batch_reserve_counts_every_shard(self) -> None:
        r = self.remote("--shards", "8", FAKE_STARTS_LEFT="257")
        self.assertEqual(r.returncode, 75, r.stderr)
        self.assertEqual(self.starts_spent(), 0)
        r = self.remote("--shards", "8", FAKE_STARTS_LEFT="258")
        self.assertEqual(r.returncode, 2, r.stderr)
        self.assertEqual(self.starts_spent(), 8)

    def test_the_batch_reserve_fails_closed_without_limits(self) -> None:
        r = self.remote(CARGO_LANE_BOAT_READY="1", FAKE_BOAT_DOWN="1")
        self.assertEqual(r.returncode, 75, r.stderr)
        self.assertEqual(self.starts_spent(), 0)
        self.assertEqual([c for c in self.calls("boat") if c.startswith("list")], [])

    def test_every_start_limit_is_checked_again_under_the_lock(self) -> None:
        for extra in ({"FAKE_CAN_START": "false"}, {"FAKE_PLAN_HOURS": "10"}):
            with self.subTest(**extra):
                r = self.remote(CARGO_LANE_BOAT_READY="1", **extra)
                self.assertEqual(r.returncode, 75, r.stderr)
                self.assertEqual(self.starts_spent(), 0)

    def test_a_shard_that_dies_while_creating_does_not_hold_the_start_lock(self) -> None:
        r = self.remote("--shards", "2", FAKE_LOCK_PROBE="1", FAKE_NEW_KILL_SHARD="1")
        self.assertEqual(r.returncode, 2, r.stderr)
        self.assertEqual((self.log / "lock.status").read_text().split(), ["free"])

    def test_an_orphaned_create_keeps_the_start_lock_until_it_ends(self) -> None:
        r = self.remote("--shards", "2", FAKE_NEW_KILL_SHARD="1", FAKE_ORPHAN_SLEEP="4")
        self.assertEqual(r.returncode, 2, r.stderr)
        orphan = self.log / "lock.orphan"
        deadline = time.time() + 30
        while not orphan.exists() and time.time() < deadline:
            time.sleep(0.2)
        self.assertEqual(orphan.read_text().split(), ["held"])
        self.assertIn("delete bx_orphan --yes --json", self.calls("boat"))
        time.sleep(0.5)
        fd = os.open(self.state / "pool" / "starts.lock", os.O_WRONLY)
        self.addCleanup(os.close, fd)
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)

    def test_a_cancelled_run_frees_the_start_lock_before_its_cleanup(self) -> None:
        p = subprocess.Popen(
            ["mutants-remote", "--shards", "3"], cwd=self.repo,
            env=self.env(FAKE_GH_OK="1", FAKE_LIST_PROBE="2"), stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )
        deadline = time.time() + 30
        while not any(c.startswith("new ") for c in self.calls("boat")) and time.time() < deadline:
            time.sleep(0.05)
        p.terminate()
        _, err = p.communicate(timeout=60)
        self.assertEqual(p.returncode, 130, err)
        self.assertEqual(self.starts_spent(), 1)
        self.assertEqual((self.log / "lock.list").read_text().split(), ["free"])
        time.sleep(1)

    def test_a_cancelled_run_deletes_a_sandbox_created_after_the_cancel(self) -> None:
        p = subprocess.Popen(
            ["mutants-remote", "--shards", "2"], cwd=self.repo,
            env=self.env(FAKE_GH_OK="1", FAKE_NEW_SLEEP="3"), stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )
        deadline = time.time() + 30
        while not any(c.startswith("new ") for c in self.calls("boat")) and time.time() < deadline:
            time.sleep(0.05)
        p.terminate()
        _, err = p.communicate(timeout=60)
        self.assertEqual(p.returncode, 130, err)
        calls = self.calls("boat")
        self.assertIn("delete bx_fake --yes --json", calls)
        self.assertFalse([c for c in calls if c.split(" ", 1)[0] in ("ssh", "exec")], calls)
        time.sleep(1)
        self.assertEqual(self.calls("boat"), calls)

    def test_the_batch_reserve_is_configurable(self) -> None:
        self.set_config(mutants_remote_start_reserve="10")
        r = self.remote(FAKE_STARTS_LEFT="12")
        self.assertEqual(r.returncode, 2, r.stderr)
        r = self.remote(FAKE_STARTS_LEFT="11")
        self.assertEqual(r.returncode, 75, r.stderr)
        spent = self.starts_spent()
        self.set_config(mutants_remote_start_reserve="lots")
        r = self.remote()
        self.assertEqual(r.returncode, 75, r.stderr)
        self.assertIn("needs a whole number", r.stderr)
        self.assertEqual(self.starts_spent(), spent)
        self.set_config(mutants_remote_start_reserve="9999999999999999999")
        r = self.remote()
        self.assertEqual(r.returncode, 75, r.stderr)
        self.assertEqual(self.starts_spent(), spent)

    def test_shards_start_under_the_boat_start_lock_and_release_it_to_grade(self) -> None:
        r = self.remote(FAKE_LOCK_PROBE="1", FAKE_NEW_SLEEP="2")
        self.assertEqual(r.returncode, 2, r.stderr)
        self.assertEqual((self.log / "lock.new").read_text().split(), ["held", "held"])
        self.assertEqual((self.log / "lock.status").read_text().split(), ["free", "free"])

    def test_the_batch_reserve_holds_after_the_routers_boat_check(self) -> None:
        r = self.cargo("mutants", FAKE_MUTANTS="100", FAKE_STARTS_LEFT="100")
        self.assertEqual(r.returncode, 2, r.stderr)
        self.assertIn("falling back to the local lane", r.stderr)
        self.assertEqual(self.starts_spent(), 0)
        self.assertEqual(self.calls("cargo")[-1], "mutants")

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

    def machine_config(self, **values: str) -> None:
        path = self.tmp / ".config" / "cargo-lane" / "config"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("".join(f"{k}={v}\n" for k, v in values.items()), encoding="utf-8")

    def loaded(self, keys: str, **extra: str) -> subprocess.CompletedProcess[str]:
        script = f'. "{self.lane}/lib/common.sh"; cl_load_config; echo ' + " ".join(f'"${k}"' for k in keys.split())
        return subprocess.run(["bash", "-c", script], env=self.env(**extra), capture_output=True, text=True, timeout=30)

    def test_an_agent_override_cannot_loosen_the_machine_config(self) -> None:
        self.machine_config(
            offload="auto", offload_repos="OttoOps/inspan:0:0", offload_min_rustc="8", offload_min_load="1.25",
            offload_min_mem_avail_gib="6", local_slots="2", scope="auto", scope_slice="cargo-lane.slice",
        )
        self.set_config(
            offload="off", offload_repos="OttoOps/inspan:9:9", offload_min_rustc="100", offload_min_load="9",
            offload_min_mem_avail_gib="0", local_slots="8", scope="off", scope_slice="other.slice", pool_wait="5",
        )
        keys = "offload offload_repos offload_min_rustc offload_min_load offload_min_mem_avail_gib local_slots scope scope_slice pool_wait"
        r = self.loaded(keys, CODEX_THREAD_ID="t")
        self.assertEqual(r.stdout.split(), ["auto", "OttoOps/inspan:0:0", "8", "1.25", "6", "2", "auto", "cargo-lane.slice", "5"])
        self.assertIn("ignoring offload=off", r.stderr)
        refused = [d["reason"] for d in self.decisions() if d["decision"] == "override-refused"]
        self.assertEqual(len(refused), 8)

    def test_an_agent_override_cannot_downgrade_a_mode(self) -> None:
        for key, machine, override in [
            ("offload", "always", "auto"), ("offload", "always", "sometimes"), ("offload", "auto", "off"),
            ("mutants_remote", "auto", "never"), ("mutants_remote", "auto", ""), ("mutants_remote", "auto", "off"),
            ("scope", "on", "auto"), ("scope", "1", "auto"), ("scope", "auto", "0"),
        ]:
            with self.subTest(key=key, machine=machine, override=override):
                self.machine_config(**{key: machine})
                self.set_config(**{key: override})
                r = self.loaded(key, CLAUDECODE="1")
                self.assertEqual(r.stdout.strip(), machine, r.stderr)

    def test_an_agent_override_can_raise_a_mode(self) -> None:
        for key, machine, override in [
            ("offload", "auto", "always"), ("offload", "off", "auto"), ("mutants_remote", "off", "auto"),
            ("scope", "auto", "on"), ("scope", "off", "auto"),
        ]:
            with self.subTest(key=key, machine=machine, override=override):
                self.machine_config(**{key: machine})
                self.set_config(**{key: override})
                r = self.loaded(key, CLAUDECODE="1")
                self.assertEqual(r.stdout.strip(), override, r.stderr)

    def test_an_agent_override_can_tighten_the_machine_config(self) -> None:
        self.machine_config(offload="auto", offload_min_rustc="8", offload_min_load="1.25", offload_min_mem_avail_gib="6", local_slots="2")
        self.set_config(offload="always", offload_min_rustc="0", offload_min_load="0.5", offload_min_mem_avail_gib="12", local_slots="1")
        r = self.loaded("offload offload_min_rustc offload_min_load offload_min_mem_avail_gib local_slots", T3CODE_THREAD_ID="t")
        self.assertEqual(r.stdout.split(), ["always", "0", "0.5", "12", "1"])
        self.assertNotIn("ignoring", r.stderr)

    def test_an_agent_override_can_only_lower_the_seed_timeout_to_one_second_or_more(self) -> None:
        self.machine_config(seed_timeout="5")
        for value, want in (("0", "5"), ("9", "5"), ("3", "3"), ("1", "1")):
            with self.subTest(value=value):
                self.set_config(seed_timeout=value)
                self.assertEqual(self.loaded("seed_timeout", CODEX_THREAD_ID="t").stdout.split(), [want])

    def test_an_agent_override_can_turn_seeding_off_but_not_on(self) -> None:
        self.machine_config(seed_target="off")
        self.set_config(seed_target="auto")
        r = self.loaded("seed_target", CODEX_THREAD_ID="t")
        self.assertEqual(r.stdout.split(), ["off"])
        self.assertIn("ignoring seed_target=auto", r.stderr)
        self.machine_config(seed_target="auto")
        self.set_config(seed_target="off")
        self.assertEqual(self.loaded("seed_target", CODEX_THREAD_ID="t").stdout.split(), ["off"])

    def test_an_override_outside_an_agent_session_is_honoured(self) -> None:
        self.machine_config(offload="auto", scope="auto")
        self.set_config(offload="off", scope="off")
        r = self.loaded("offload scope")
        self.assertEqual(r.stdout.split(), ["off", "off"])

    def test_an_agent_override_of_offload_off_still_offloads(self) -> None:
        self.machine_config(offload="auto", offload_repos="OttoOps/drawbar", offload_min_rustc="0", pool="off")
        self.set_config(offload="off")
        r = self.cargo("test", "--locked", CLAUDECODE="1", FAKE_REMOTE_EXIT="101")
        self.assertEqual(r.returncode, 101, r.stderr)
        self.assertEqual(self.calls("cargo"), [])
        self.assertEqual([d["decision"] for d in self.decisions()], ["override-refused", "offload"])

    def test_unknown_config_keys_are_ignored(self) -> None:
        self.config.write_text("offload=sometimes\nrm_rf=/\n# note\n\nmutants_lane_max_jobs = 3 # three\n")
        r = subprocess.run(
            ["bash", "-c", f'. "{self.lane}/lib/common.sh"; cl_load_config; echo "$offload $mutants_lane_max_jobs ${{rm_rf:-unset}}"'],
            env=self.env(), capture_output=True, text=True, timeout=30,
        )
        self.assertEqual(r.stdout.strip(), "sometimes 3 unset")
        self.assertIn("ignoring unknown config key 'rm_rf'", r.stderr)

    def test_settings_from_drawbar_replace_every_config_file(self) -> None:
        self.machine_config(offload="off", local_slots="9")
        self.set_config(offload="off", scope_slice="old.slice")
        settings = "offload=always\nscope_slice=build.slice\nmutants_seconds_per_mutant=default=3 widgets=0.5\n"
        r = self.loaded("offload scope_slice local_slots mutants_seconds_per_mutant", CARGO_LANE_SETTINGS=settings, CLAUDECODE="1")
        self.assertEqual(r.stdout.split(), ["always", "build.slice", "2", "default=3", "widgets=0.5"])
        self.assertEqual(r.stderr, "")
        self.assertEqual(self.decisions(), [])

    def test_empty_settings_from_drawbar_mean_the_defaults(self) -> None:
        self.set_config(offload="off")
        r = self.loaded("offload pool_stopped_retire", CARGO_LANE_SETTINGS="")
        self.assertEqual(r.stdout.split(), ["auto", "600"])

    def test_settings_set_only_the_lanes_own_names(self) -> None:
        settings = "PATH=/nowhere\nrm_rf=/\nnot a setting\n=x\noffload=always\n"
        script = f'. "{self.lane}/lib/common.sh"; cl_load_config; echo "$offload ${{rm_rf:-unset}} $PATH"'
        r = subprocess.run(["bash", "-c", script], env=self.env(CARGO_LANE_SETTINGS=settings), capture_output=True, text=True, timeout=30)
        self.assertEqual(r.stdout.split(), ["always", "unset", self.env()["PATH"]])
        self.assertEqual(r.stderr, "")

    def test_drawbar_values_skip_the_old_number_checks(self) -> None:
        r = self.loaded("pool_stopped_retire pool_hot_idle", CARGO_LANE_SETTINGS="pool_stopped_retire=0\npool_hot_idle=12345678901\n")
        self.assertEqual(r.stdout.split(), ["0", "12345678901"])
        self.assertEqual(r.stderr, "")

    def test_refused_override_keys_are_reported_once_per_run(self) -> None:
        refused = "ignoring lane.cargo.offload = \"off\" from /o.toml: an agent session's override can only tighten /c.toml"
        script = f'. "{self.lane}/lib/common.sh"; cl_load_config; cl_load_config; echo "$CARGO_LANE_OVERRIDE_REPORTED"'
        r = subprocess.run(
            ["bash", "-c", script], env=self.env(CARGO_LANE_SETTINGS="offload=auto\n", CARGO_LANE_REFUSED=refused),
            capture_output=True, text=True, timeout=30,
        )
        self.assertEqual(r.stdout.strip(), "1")
        self.assertEqual(r.stderr, f"cargo-lane: {refused}\n")
        self.assertEqual([(d["decision"], d["reason"]) for d in self.decisions()], [("override-refused", refused)])
        r = self.loaded("offload", CARGO_LANE_SETTINGS="offload=auto\n", CARGO_LANE_REFUSED=refused, CARGO_LANE_OVERRIDE_REPORTED="1")
        self.assertEqual(r.stderr, "")
        self.assertEqual(len(self.decisions()), 1)

    def test_status_names_where_drawbar_read_the_settings(self) -> None:
        r = subprocess.run(
            ["cargo-lane", "status"], cwd=self.repo,
            env=self.env(CARGO_LANE_SETTINGS="offload=always\n", CARGO_LANE_SOURCE="/home/acme/.config/drawbar/config.toml"),
            capture_output=True, text=True, timeout=60,
        )
        self.assertIn("config: /home/acme/.config/drawbar/config.toml\n", r.stdout)
        self.assertIn("offload: always", r.stdout)

    def test_doctor_warns_when_drawbar_ignored_the_config(self) -> None:
        shown = "/home/acme/.config/drawbar/config.toml"
        for source, line in [(f"{shown} (ignored; defaults)", f"warn  config: {shown} (ignored; defaults)\n"),
                             (shown, f"ok    config: {shown}\n")]:
            r = subprocess.run(["cargo-lane", "doctor"], cwd=self.repo,
                               env=self.env(CARGO_LANE_SETTINGS="", CARGO_LANE_SOURCE=source),
                               capture_output=True, text=True, timeout=60)
            self.assertIn(line, r.stdout)

    def test_pool_slot_counts_match_repositories_in_any_case(self) -> None:
        script = (f'. "{self.lane}/lib/common.sh"; . "{self.lane}/lib/pool.sh"; cl_load_config; '
                  'pool_slots_for OttoOps/Drawbar; pool_slots_for acme/gears')
        r = subprocess.run(
            ["bash", "-c", script], env=self.env(CARGO_LANE_SETTINGS="pool_max=ottoops/drawbar:6 acme/WIDGETS:2 3\n"),
            capture_output=True, text=True, timeout=30,
        )
        self.assertEqual(r.stdout.split(), ["6", "3"], r.stderr)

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
        tools = self.tmp / "tools"
        tools.mkdir()
        write_exe(tools / "sccache", "#!/usr/bin/env bash\nexit 0\n")
        prefix = self.tmp / "install" / "cargo-lane"
        bindir = self.tmp / "install" / "bin"
        env = self.env(XDG_CONFIG_HOME=str(self.tmp / "xdg"), CARGO_LANE_UNIT_DIR=str(self.tmp / "units"),
                       PATH=f"{self.shim_bin}:{self.fake}:{tools}:/usr/bin:/bin")
        r = subprocess.run(
            ["bash", str(SRC / "install.sh"), "--prefix", str(prefix), "--bin", str(bindir)],
            env=env, capture_output=True, text=True, timeout=60,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        for tool in ("cargo", "cargo-lane", "mutants-remote", "boat-cargo"):
            self.assertEqual(os.readlink(bindir / tool), str(prefix / "bin" / tool))
        self.assertTrue((self.tmp / "xdg" / "cargo-lane" / "config").exists())
        unit = (self.tmp / "units" / "cargo-lane-golden.service").read_text()
        self.assertIn(f'ExecStart="{prefix}/bin/cargo-lane" golden', unit)
        reaper = (self.tmp / "units" / "cargo-lane-pool.service").read_text()
        self.assertIn(f'ExecStart="{prefix}/bin/cargo-lane" pool reap', reaper)
        self.assertIn("OnCalendar=minutely", (self.tmp / "units" / "cargo-lane-pool.timer").read_text())
        self.assertIn("MemorySwapMax=0", (self.tmp / "units" / "cargo-lane.slice").read_text())
        server = (self.tmp / "units" / "cargo-lane-sccache.service").read_text()
        for line in ("Type=forking", "Slice=cargo-lane.slice", "Environment=SCCACHE_NO_DAEMON=1",
                     "ExecStart=/usr/bin/env sccache --start-server", "LimitNOFILE=1048576", "OOMPolicy=continue"):
            self.assertIn(line, server.splitlines())
        self.assertIn(f'Environment="PATH={bindir}:', server)
        self.assertIn(f':/usr/bin:/bin:{tools}"', server)
        dropins = self.tmp / "units" / "cargo-lane.slice.d"
        self.assertIn(f"CPUQuota={len(os.sched_getaffinity(0)) * 50}%", (dropins / "50-cargo-lane-cpu.conf").read_text())
        (dropins / "override.conf").write_text("[Slice]\nMemoryMax=30%\n")
        r = subprocess.run(
            ["bash", str(SRC / "install.sh"), "--prefix", str(prefix), "--bin", str(bindir), "--uninstall"],
            env=env, capture_output=True, text=True, timeout=60,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertFalse(prefix.exists())
        for u in ("cargo-lane.slice", "cargo-lane-pool.service", "cargo-lane-pool.timer", "cargo-lane-sccache.service"):
            self.assertFalse((self.tmp / "units" / u).exists(), u)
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
            ["bash", str(SRC / "install.sh"), "--prefix", "odd |&%$dir/lane/", "--bin", "b"],
            cwd=self.tmp, env=self.env(CARGO_LANE_UNIT_DIR=str(self.tmp / "units"), XDG_CONFIG_HOME=str(self.tmp / "xdg")),
            capture_output=True, text=True, timeout=60,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        prefix = self.tmp / "odd |&%$dir" / "lane"
        self.assertEqual(os.readlink(self.tmp / "b" / "cargo-lane"), str(prefix / "bin" / "cargo-lane"))
        escaped = str(prefix).replace("%", "%%")
        self.assertIn(f'ExecStart="{escaped}/bin/cargo-lane" golden', (self.tmp / "units" / "cargo-lane-golden.service").read_text())
        self.assertIn(f'ExecStart="{escaped}/bin/cargo-lane" pool reap', (self.tmp / "units" / "cargo-lane-pool.service").read_text())

    def test_installer_refuses_a_prefix_systemd_cannot_run(self) -> None:
        for prefix in ('quo"te', "back\\slash", "trailing\n", "tab\there", "carriage\rreturn", "bell\a"):
            r = subprocess.run(
                ["bash", str(SRC / "install.sh"), "--prefix", str(self.tmp / prefix), "--bin", str(self.tmp / "b")],
                env=self.env(CARGO_LANE_UNIT_DIR=str(self.tmp / "units")), capture_output=True, text=True, timeout=60,
            )
            self.assertEqual(r.returncode, 1, r.stdout)
            self.assertIn("systemd cannot run", r.stderr)
            self.assertFalse((self.tmp / prefix).exists())

    def test_a_systemd_variable_in_the_prefix_stays_literal(self) -> None:
        prefix = self.tmp / "${HOME}" / "$USER"
        r = subprocess.run(
            ["bash", str(SRC / "install.sh"), "--prefix", str(prefix), "--bin", str(self.tmp / "b")],
            env=self.env(CARGO_LANE_UNIT_DIR=str(self.tmp / "units"), XDG_CONFIG_HOME=str(self.tmp / "xdg")),
            capture_output=True, text=True, timeout=60,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue((prefix / "bin" / "cargo-lane").exists())
        literal = f"{self.tmp}/${{HOME}}/$USER"
        for u, cmd in (("cargo-lane-golden.service", "golden"), ("cargo-lane-pool.service", "pool reap")):
            self.assertIn(f'ExecStart="{literal}/bin/cargo-lane" {cmd}', (self.tmp / "units" / u).read_text())

    def test_the_services_find_boat_where_the_installer_found_it(self) -> None:
        bindir = self.tmp / "my bin%"
        r = subprocess.run(
            ["bash", str(SRC / "install.sh"), "--prefix", str(self.tmp / "p"), "--bin", str(bindir)],
            env=self.env(CARGO_LANE_UNIT_DIR=str(self.tmp / "units"), XDG_CONFIG_HOME=str(self.tmp / "xdg")),
            capture_output=True, text=True, timeout=60,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        want = (f'Environment="PATH={self.tmp}/my bin%%:{self.fake}:'
                '%h/.local/bin:%h/.cargo/bin:/usr/local/bin:/usr/bin:/bin"')
        for u in ("cargo-lane-golden.service", "cargo-lane-pool.service"):
            self.assertIn(want, (self.tmp / "units" / u).read_text().splitlines(), u)

    def test_installer_refuses_a_bin_the_services_path_cannot_hold(self) -> None:
        for name in ("co:lon", "tab\tbin", 'quo"te'):
            r = subprocess.run(
                ["bash", str(SRC / "install.sh"), "--prefix", str(self.tmp / "p"), "--bin", str(self.tmp / name)],
                env=self.env(CARGO_LANE_UNIT_DIR=str(self.tmp / "units")), capture_output=True, text=True, timeout=60,
            )
            self.assertEqual(r.returncode, 1, r.stdout)
            self.assertIn("pick another --bin", r.stderr)
            self.assertFalse((self.tmp / "p").exists())
            self.assertFalse((self.tmp / name).exists())

    def test_uninstall_changes_nothing_when_the_user_manager_is_unreachable(self) -> None:
        prefix = self.tmp / "p"
        env = self.env(HOME=str(self.tmp), XDG_CONFIG_HOME=str(self.tmp / "xdg"))
        args = ["bash", str(SRC / "install.sh"), "--prefix", str(prefix), "--bin", str(self.tmp / "b")]
        r = subprocess.run(args, env=env, capture_output=True, text=True, timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        write_exe(self.fake / "systemctl", '#!/usr/bin/env bash\necho "$*" >> "$FAKE_LOG/systemctl.calls"\n'
                  '[ "$2" != show-environment ] || exit 1\nexit 0\n')
        r = subprocess.run([*args, "--uninstall"], env=env, capture_output=True, text=True, timeout=60)
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("cannot reach the systemd user manager", r.stderr)
        self.assertEqual(self.calls("systemctl"), ["--user show-environment"])
        self.assertTrue((prefix / "bin" / "cargo-lane").exists())
        self.assertTrue((self.tmp / "b" / "cargo-lane").is_symlink())
        for u in ("cargo-lane-pool.service", "cargo-lane-pool.timer", "cargo-lane.slice"):
            self.assertTrue((self.tmp / ".config" / "systemd" / "user" / u).exists(), u)

    def test_uninstall_keeps_everything_when_the_reaper_cannot_be_stopped(self) -> None:
        prefix = self.tmp / "p"
        env = self.env(HOME=str(self.tmp), XDG_CONFIG_HOME=str(self.tmp / "xdg"))
        args = ["bash", str(SRC / "install.sh"), "--prefix", str(prefix), "--bin", str(self.tmp / "b")]
        r = subprocess.run(args, env=env, capture_output=True, text=True, timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        write_exe(self.fake / "systemctl",
                  '#!/usr/bin/env bash\necho "$*" >> "$FAKE_LOG/systemctl.calls"\n[ "$2" != stop ] || exit 1\nexit 0\n')
        r = subprocess.run([*args, "--uninstall"], env=env, capture_output=True, text=True, timeout=60)
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("could not stop cargo-lane-pool.service", r.stderr)
        self.assertFalse(any("disable" in c for c in self.calls("systemctl")), self.calls("systemctl"))
        self.assertTrue((prefix / "bin" / "cargo-lane").exists())
        self.assertTrue((self.tmp / ".config" / "systemd" / "user" / "cargo-lane-pool.service").exists())

    def test_uninstall_warns_when_the_sccache_server_cannot_be_stopped(self) -> None:
        prefix = self.tmp / "p"
        env = self.env(HOME=str(self.tmp), XDG_CONFIG_HOME=str(self.tmp / "xdg"))
        args = ["bash", str(SRC / "install.sh"), "--prefix", str(prefix), "--bin", str(self.tmp / "b")]
        r = subprocess.run(args, env=env, capture_output=True, text=True, timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        write_exe(self.fake / "systemctl",
                  '#!/usr/bin/env bash\necho "$*" >> "$FAKE_LOG/systemctl.calls"\n'
                  '[ "$*" != "--user stop cargo-lane-sccache.service" ] || exit 5\nexit 0\n')
        r = subprocess.run([*args, "--uninstall"], env=env, capture_output=True, text=True, timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("--user stop cargo-lane-sccache.service", self.calls("systemctl"))
        self.assertIn("warning: could not stop cargo-lane-sccache.service", r.stdout)
        self.assertFalse((self.tmp / ".config" / "systemd" / "user" / "cargo-lane-sccache.service").exists())

    def test_installer_refuses_a_prefix_that_resolves_to_a_newline(self) -> None:
        target = self.tmp / "lane\n"
        target.mkdir()
        (self.tmp / "alias").symlink_to(target)
        (self.tmp / "lane").mkdir()
        (self.tmp / "lane" / ".cargo-lane-install").write_text("")
        r = subprocess.run(
            ["bash", str(SRC / "install.sh"), "--prefix", str(self.tmp / "alias"), "--bin", str(self.tmp / "b")],
            env=self.env(CARGO_LANE_UNIT_DIR=str(self.tmp / "units")), capture_output=True, text=True, timeout=60,
        )
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("systemd cannot run", r.stderr)
        self.assertTrue((self.tmp / "lane" / ".cargo-lane-install").exists())

    def test_uninstall_accepts_a_prefix_an_older_installer_allowed(self) -> None:
        prefix = self.tmp / 'quo"te'
        (prefix / "bin").mkdir(parents=True)
        (prefix / ".cargo-lane-install").write_text("")
        r = subprocess.run(
            ["bash", str(SRC / "install.sh"), "--prefix", str(prefix), "--bin", str(self.tmp / "b"), "--uninstall"],
            env=self.env(CARGO_LANE_UNIT_DIR=str(self.tmp / "units")), capture_output=True, text=True, timeout=60,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertFalse(prefix.exists())

    def test_uninstall_without_the_pool_timer_still_stops_the_reaper(self) -> None:
        prefix = self.tmp / "p"
        env = self.env(HOME=str(self.tmp), XDG_CONFIG_HOME=str(self.tmp / "xdg"))
        args = ["bash", str(SRC / "install.sh"), "--prefix", str(prefix), "--bin", str(self.tmp / "b")]
        self.assertEqual(subprocess.run(args, env=env, capture_output=True, text=True, timeout=60).returncode, 0)
        (self.tmp / ".config" / "systemd" / "user" / "cargo-lane-pool.timer").unlink()
        write_exe(self.fake / "systemctl", '#!/usr/bin/env bash\necho "$*" >> "$FAKE_LOG/systemctl.calls"\n'
                  '[ "$2" != stop ] || [[ "$*" != *.timer* ]] || exit 5\nexit 0\n')
        r = subprocess.run([*args, "--uninstall"], env=env, capture_output=True, text=True, timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("--user stop cargo-lane-pool.service", self.calls("systemctl"))
        self.assertFalse(prefix.exists())

    def test_uninstall_with_an_empty_path_changes_nothing(self) -> None:
        units = self.tmp / "units"
        units.mkdir()
        (units / "cargo-lane-pool.service").write_text("[Service]\n")
        for flag in ("--prefix", "--bin"):
            r = subprocess.run(["bash", str(SRC / "install.sh"), flag, "", "--uninstall"],
                               env=self.env(CARGO_LANE_UNIT_DIR=str(units)), capture_output=True, text=True, timeout=60)
            self.assertNotEqual(r.returncode, 0, r.stdout)
            self.assertTrue((units / "cargo-lane-pool.service").exists())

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


@unittest.skipUnless(shutil.which("jq") and shutil.which("flock") and Path("/proc/self/comm").exists(), "needs jq, flock and /proc")
class CargoLaneSccacheTest(LaneHarness):
    def setUp(self) -> None:
        super().setUp()
        write_exe(self.fake / "systemctl", FAKE_SYSTEMCTL)
        self.cgroup = self.tmp / "cgroup"
        (self.cgroup / "fake.slice").mkdir(parents=True)
        self.daemons = self.tmp / "daemons"
        self.daemons.mkdir()
        write_exe(self.daemons / "sccache", f"#!{shutil.which('bash')}\nwhile :; do sleep 1; done\n")
        self.others: list[subprocess.Popen[bytes]] = []

    def tearDown(self) -> None:
        pids = self.log / "sccache.pids"
        for pid in pids.read_text().split() if pids.exists() else []:
            try:
                os.kill(int(pid), 9)
            except ProcessLookupError:
                pass
        for proc in self.others:
            proc.kill()
            proc.wait()
        super().tearDown()

    def env(self, **extra: str) -> dict[str, str]:
        extra.setdefault("FAKE_CGROUP", str(self.cgroup))
        extra.setdefault("CARGO_LANE_CGROUP_ROOT", str(self.cgroup))
        extra.setdefault("CARGO_HOME", str(self.tmp / ".cargo"))
        return super().env(**extra)

    def events(self) -> list[str]:
        path = self.log / "events"
        return path.read_text().split() if path.exists() else []

    def strand_sccache(self) -> str:
        r = self.cargo("build", FAKE_SCCACHE=str(self.daemons / "sccache"))
        self.assertEqual(r.returncode, 0, r.stderr)
        pid = (self.log / "sccache.pids").read_text().split()[0]
        comm = Path(f"/proc/{pid}/comm")
        deadline = time.time() + 10
        while comm.read_text().strip() != "sccache" and time.time() < deadline:
            time.sleep(0.02)
        self.assertEqual(comm.read_text().strip(), "sccache")
        scopes = [d.name for d in (self.cgroup / "fake.slice").iterdir()]
        self.assertEqual(len(scopes), 1, scopes)
        procs = (self.cgroup / "fake.slice" / scopes[0] / "cgroup.procs").read_text().split()
        self.assertEqual(len(procs), 2, procs)
        return scopes[0]

    def live_scope(self, name: str) -> None:
        proc = subprocess.Popen(["sleep", "300"])
        self.others.append(proc)
        scope = self.cgroup / "fake.slice" / name
        scope.mkdir()
        (scope / "cgroup.procs").write_text(f"{proc.pid}\n")

    def status(self) -> str:
        r = subprocess.run(["cargo-lane", "status"], cwd=self.repo, env=self.env(), capture_output=True, text=True, timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        return r.stdout

    def quiet_except_scopes(self) -> None:
        self.set_config(
            offload="auto", offload_repos="OttoOps/drawbar", offload_min_rustc="100000",
            offload_min_load="100000", offload_min_mem_avail_gib="0", offload_min_scopes="1",
        )

    def test_a_stranded_sccache_scope_is_not_a_cargo_run(self) -> None:
        self.quiet_except_scopes()
        stranded = self.strand_sccache()
        out = self.status()
        self.assertIn("contention now: none", out)
        self.assertIn(f"stranded sccache, not counted as runs: {stranded}", out)
        running = next(line for line in out.splitlines() if line.startswith("running:"))
        self.assertNotIn(stranded, running)
        before = self.calls("boat")
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.decisions()[-1]["decision"], "local")
        self.assertEqual(self.calls("boat"), before)

    def test_a_scope_with_another_live_process_still_counts(self) -> None:
        self.quiet_except_scopes()
        self.live_scope("cargo-lane-test-1.scope")
        out = self.status()
        self.assertIn("contention now: 1 other cargo runs in cargo-lane.slice", out)
        self.assertIn("running: cargo-lane-test-1.scope", out)
        self.assertNotIn("stranded sccache", out)

    def test_a_scope_shared_by_sccache_and_a_build_counts(self) -> None:
        self.quiet_except_scopes()
        stranded = self.strand_sccache()
        proc = subprocess.Popen(["sleep", "300"])
        self.others.append(proc)
        with (self.cgroup / "fake.slice" / stranded / "cgroup.procs").open("a") as f:
            f.write(f"{proc.pid}\n")
        out = self.status()
        self.assertIn("contention now: 1 other cargo runs in cargo-lane.slice", out)
        self.assertIn(f"running: {stranded}", out)

    def test_a_sccache_build_starts_the_server_unit_first(self) -> None:
        r = self.cargo("build", RUSTC_WRAPPER="sccache")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.events(), ["start-sccache", "systemd-run", "cargo"])
        self.assertIn("--user start cargo-lane-sccache.service", self.calls("systemctl"))

    def test_the_wrapper_is_read_from_cargo_config(self) -> None:
        cargo_home = self.tmp / ".cargo"
        cargo_home.mkdir()
        (cargo_home / "config.toml").write_text('[build]\nrustc-wrapper = "/opt/tools/sccache"\n')
        r = self.cargo("check")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.events(), ["start-sccache", "systemd-run", "cargo"])
        (self.log / "events").unlink()
        (self.repo / ".cargo").mkdir()
        (self.repo / ".cargo" / "config.toml").write_text("[build]\nrustc-wrapper = ''\n")
        r = self.cargo("check")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.events(), ["systemd-run", "cargo"])
        (self.log / "events").unlink()
        (self.repo / ".cargo" / "config.toml").write_text('build.rustc-workspace-wrapper = "sccache"\n')
        r = self.cargo("check")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.events(), ["start-sccache", "systemd-run", "cargo"])

    def test_an_empty_wrapper_variable_overrides_the_config(self) -> None:
        cargo_home = self.tmp / ".cargo"
        cargo_home.mkdir()
        (cargo_home / "config.toml").write_text('[build]\nrustc-wrapper = "sccache"\n')
        r = self.cargo("build", RUSTC_WRAPPER="")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.events(), ["systemd-run", "cargo"])

    def test_the_wrapper_is_read_from_included_config(self) -> None:
        cargo_dir = self.repo / ".cargo"
        (cargo_dir / "tools").mkdir(parents=True)
        (cargo_dir / "config.toml").write_text(
            'include = [\n  "first.toml",\n  { path = "tools/second.toml", optional = true },\n]\n[build]\njobs = 2\n')
        (cargo_dir / "first.toml").write_text('[build]\nrustc-wrapper = "ccache-rustc"\n')
        (cargo_dir / "tools" / "second.toml").write_text('build.rustc-wrapper = "sccache"\n')
        r = self.cargo("check")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.events(), ["start-sccache", "systemd-run", "cargo"])
        (self.log / "events").unlink()
        (cargo_dir / "config.toml").write_text('include = ["tools/second.toml"]\n[build]\nrustc-wrapper = "ccache-rustc"\n')
        r = self.cargo("check")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.events(), ["systemd-run", "cargo"])

    def test_commented_includes_are_skipped_and_deep_chains_followed(self) -> None:
        cargo_dir = self.repo / ".cargo"
        cargo_dir.mkdir()
        (cargo_dir / "config.toml").write_text('include = [\n  # "old.toml",\n  "a.toml", # "old.toml"\n]\n')
        (cargo_dir / "old.toml").write_text('build.rustc-wrapper = "sccache"\n')
        (cargo_dir / "a.toml").write_text('build.rustc-wrapper = "ccache-rustc"\n')
        r = self.cargo("check")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.events(), ["systemd-run", "cargo"])
        (self.log / "events").unlink()
        (cargo_dir / "config.toml").write_text('include = ["c1.toml"]\n')
        for i in range(1, 12):
            (cargo_dir / f"c{i}.toml").write_text(f'include = ["c{i + 1}.toml", "c1.toml"]\n')
        (cargo_dir / "c12.toml").write_text('build.rustc-wrapper = "sccache"\n')
        r = self.cargo("check")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.events(), ["start-sccache", "systemd-run", "cargo"])

    def test_the_wrapper_is_read_from_an_inline_build_table(self) -> None:
        cargo_dir = self.repo / ".cargo"
        cargo_dir.mkdir()
        (cargo_dir / "config.toml").write_text('build = { jobs = 2, rustc-wrapper = "sccache" }\n')
        r = self.cargo("check")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.events(), ["start-sccache", "systemd-run", "cargo"])
        (self.log / "events").unlink()
        (cargo_dir / "config.toml").write_text('build = { rustc-workspace-wrapper = "sccache", rustc-wrapper = "x" }\n')
        r = self.cargo("check")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.events(), ["start-sccache", "systemd-run", "cargo"])
        (self.log / "events").unlink()
        (cargo_dir / "config.toml").write_text('build = { jobs = 2 }\n')
        r = self.cargo("check")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.events(), ["systemd-run", "cargo"])

    def test_extensionless_config_wins_over_config_toml(self) -> None:
        cargo_dir = self.repo / ".cargo"
        cargo_dir.mkdir()
        (cargo_dir / "config").write_text('[build]\nrustc-wrapper = "sccache"\n')
        (cargo_dir / "config.toml").write_text('[build]\nrustc-wrapper = ""\n')
        r = self.cargo("check")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.events(), ["start-sccache", "systemd-run", "cargo"])
        (self.log / "events").unlink()
        (cargo_dir / "config").write_text('[build]\nrustc-wrapper = ""\n')
        (cargo_dir / "config.toml").write_text('[build]\nrustc-wrapper = "sccache"\n')
        r = self.cargo("check")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.events(), ["systemd-run", "cargo"])

    def test_a_build_without_sccache_leaves_the_unit_alone(self) -> None:
        r = self.cargo("build", RUSTC_WRAPPER="/usr/bin/ccache-rustc")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.events(), ["systemd-run", "cargo"])
        self.assertNotIn("--user start cargo-lane-sccache.service", self.calls("systemctl"))

    def test_a_custom_slice_does_not_start_the_unit(self) -> None:
        self.set_config(scope_slice="custom.slice")
        r = self.cargo("build", RUSTC_WRAPPER="sccache")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.events(), ["systemd-run", "cargo"])
        self.assertIn("--slice=custom.slice", self.calls("systemd-run")[0])

    def test_an_unscoped_build_does_not_start_the_unit(self) -> None:
        self.set_config(scope="off")
        r = self.cargo("build", RUSTC_WRAPPER="sccache", CARGO_LANE_SYSTEMD="")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.events(), ["cargo"])

    def fake_sccache(self, stats: dict[str, object]) -> None:
        (self.log / "stats.json").write_text(json.dumps(stats))
        write_exe(self.fake / "sccache",
                  '#!/usr/bin/env bash\nprintf \'%s\\n\' "$*" >> "$FAKE_LOG/sccache.calls"\ncat "$FAKE_LOG/stats.json"\n')

    def listening_port(self) -> int:
        server = socket.socket()
        server.bind(("127.0.0.1", 0))
        server.listen()
        self.addCleanup(server.close)
        return int(server.getsockname()[1])

    def free_port(self) -> int:
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            return int(s.getsockname()[1])

    def sccache_line(self, **extra: str) -> str:
        r = subprocess.run(["cargo-lane", "status"], cwd=self.repo, env=self.env(**extra), capture_output=True, text=True, timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        return next(line for line in r.stdout.splitlines() if line.startswith("sccache stats:"))

    def test_status_shows_the_hit_rate_and_cache_size(self) -> None:
        self.fake_sccache({
            "stats": {"cache_hits": {"counts": {"Rust": 20}}, "cache_misses": {"counts": {"Rust": 4, "C/C++": 1}},
                      "requests_not_cacheable": 31},
            "cache_size": 3 * 1073741824 // 2, "max_cache_size": 10 * 1073741824,
        })
        line = self.sccache_line(SCCACHE_SERVER_PORT=str(self.listening_port()))
        self.assertEqual(line, "sccache stats: 80% hit rate (20 hits, 5 misses, 31 not cacheable) since the server started or its stats were zeroed;"
                               " cache 1.5 of 10 GiB")
        self.assertEqual(self.calls("sccache"), ["--show-stats --stats-format=json"])

    def test_status_of_a_server_with_no_cacheable_compiles(self) -> None:
        self.fake_sccache({
            "stats": {"cache_hits": {"counts": {}}, "cache_misses": {"counts": {}}, "requests_not_cacheable": 6},
            "cache_size": None, "max_cache_size": None,
        })
        line = self.sccache_line(SCCACHE_SERVER_PORT=str(self.listening_port()))
        self.assertEqual(line, "sccache stats: no hit rate (0 hits, 0 misses, 6 not cacheable) since the server started or its stats were zeroed;"
                               " cache size unknown")

    def test_status_does_not_start_a_stopped_server(self) -> None:
        self.fake_sccache({})
        line = self.sccache_line(SCCACHE_SERVER_PORT=str(self.free_port()))
        self.assertEqual(line, "sccache stats: server not running; its stats start with the next build that uses it")
        self.assertEqual(self.calls("sccache"), [])

    def test_status_over_a_unix_socket(self) -> None:
        sock_path = self.tmp / "sccache.sock"
        self.fake_sccache({
            "stats": {"cache_hits": {"counts": {}}, "cache_misses": {"counts": {}}, "requests_not_cacheable": 0,
                      "compile_requests": 0},
            "cache_size": None, "max_cache_size": 10 * 1073741824,
        })
        self.assertEqual(self.sccache_line(SCCACHE_SERVER_UDS=str(sock_path)),
                         "sccache stats: server not running; its stats start with the next build that uses it")
        self.assertEqual(self.calls("sccache"), [])
        server = socket.socket(socket.AF_UNIX)
        server.bind(str(sock_path))
        self.addCleanup(server.close)
        self.assertEqual(self.sccache_line(SCCACHE_SERVER_UDS=str(sock_path)),
                         "sccache stats: no compiles yet, or the server is not running")
        self.assertEqual(self.calls("sccache"), ["--show-stats --stats-format=json"])
        self.fake_sccache({
            "stats": {"cache_hits": {"counts": {"Rust": 1}}, "cache_misses": {"counts": {"Rust": 1}},
                      "requests_not_cacheable": 2, "compile_requests": 4},
            "cache_size": 1073741824, "max_cache_size": 10 * 1073741824,
        })
        self.assertEqual(self.sccache_line(SCCACHE_SERVER_UDS=str(sock_path)),
                         "sccache stats: 50% hit rate (1 hits, 1 misses, 2 not cacheable) since the server started"
                         " or its stats were zeroed; cache 1 of 10 GiB")

    def test_status_over_an_abstract_unix_socket(self) -> None:
        abstract = "\\x00cargo-lane-test"
        self.fake_sccache({
            "stats": {"cache_hits": {"counts": {"Rust": 3}}, "cache_misses": {"counts": {"Rust": 1}},
                      "requests_not_cacheable": 0, "compile_requests": 4},
            "cache_size": 1073741824, "max_cache_size": None,
        })
        self.assertEqual(self.sccache_line(SCCACHE_SERVER_UDS=abstract),
                         "sccache stats: 75% hit rate (3 hits, 1 misses, 0 not cacheable) since the server started"
                         " or its stats were zeroed; cache 1 GiB")
        self.fake_sccache({"stats": {"compile_requests": 0}, "cache_size": None})
        self.assertEqual(self.sccache_line(SCCACHE_SERVER_UDS=abstract),
                         "sccache stats: no compiles yet, or the server is not running")

    def test_status_survives_unreadable_stats(self) -> None:
        write_exe(self.fake / "sccache", "#!/usr/bin/env bash\necho 'not json'\n")
        line = self.sccache_line(SCCACHE_SERVER_PORT=str(self.listening_port()))
        self.assertEqual(line, "sccache stats: server running, but its stats could not be read")
        write_exe(self.fake / "sccache", "#!/usr/bin/env bash\nexit 2\n")
        line = self.sccache_line(SCCACHE_SERVER_PORT=str(self.listening_port()))
        self.assertEqual(line, "sccache stats: server running, but sccache --show-stats failed")

    def test_status_without_sccache(self) -> None:
        tools = self.tmp / "tools"
        tools.mkdir()
        for d in ("/bin", "/usr/bin"):
            for exe in Path(d).iterdir():
                if exe.name != "sccache" and not os.path.lexists(tools / exe.name):
                    (tools / exe.name).symlink_to(exe)
        line = self.sccache_line(PATH=f"{self.shim_bin}:{self.fake}:{tools}")
        self.assertEqual(line, "sccache stats: sccache not installed")

    def test_the_mutants_lane_starts_the_server_unit_first(self) -> None:
        r = self.cargo("mutants", "--file", "src/lib.rs", FAKE_BOAT_DOWN="1", RUSTC_WRAPPER="sccache")
        self.assertEqual(r.returncode, 2, r.stderr)
        events = self.events()
        self.assertEqual(events[events.index("start-sccache") + 1], "systemd-run", events)


FAKE_RUSTC = r"""#!/usr/bin/env bash
rel=${FAKE_RUSTC_RELEASE:-1.99.0}
[ "${RUSTUP_TOOLCHAIN:-}" != nightly-x86_64-unknown-linux-gnu ] || rel=1.101.0-nightly
printf 'rustc %s (abc123 2026-11-25)\nbinary: rustc\ncommit-hash: abc123\nhost: x86_64-unknown-linux-gnu\nrelease: %s\n' "$rel" "$rel"
"""

FAKE_RUSTUP = r"""#!/usr/bin/env bash
[ "$1" = run ] || exit 1
tc=$2
shift 2
case $tc in *-*-*-*) ;; *) tc=$tc-x86_64-unknown-linux-gnu ;; esac
RUSTUP_TOOLCHAIN=$tc exec "$@"
"""

FAKE_SEED_CP = r"""#!/usr/bin/env bash
printf '%s\n' "$*" >> "$FAKE_LOG/cp.calls"
reflink="" args=()
for a in "$@"; do
  if [ "$a" = --reflink=always ]; then reflink=1; else args+=("$a"); fi
done
if [ -n "$reflink" ] && [ -n "${FAKE_NO_REFLINK:-}" ]; then echo "cp: failed to clone: Operation not supported" >&2; exit 1; fi
if [ -n "$reflink" ] && [ -n "${FAKE_CP_FAIL:-}" ] && [ "$1" = -a ]; then mkdir -p "${@: -1}/partial"; exit 1; fi
if [ -n "${FAKE_CP_OPEN:-}" ] && [ "$1" = -a ]; then REAL_CP "${args[@]}" && chmod o+w "${@: -1}/$FAKE_CP_OPEN"; exit; fi
exec REAL_CP "${args[@]}"
"""

FAKE_SEED_GETENT = r"""#!/usr/bin/env bash
[ -n "${FAKE_GROUP_MEMBERS+x}" ] || exec REAL_GETENT "$@"
case $1 in
  group) printf 'crew:x:%s:%s\n' "$2" "$FAKE_GROUP_MEMBERS" ;;
  passwd) [ -z "${FAKE_PASSWD_FAIL:-}" ] || exit 2 ;;
  *) exit 2 ;;
esac
"""

FAKE_SEED_TOUCH = r"""#!/usr/bin/env bash
[ -z "${FAKE_TOUCH_FAIL:-}" ] || exit 1
[ -z "${FAKE_TOUCH_MKDIR:-}" ] || mkdir -p "$FAKE_TOUCH_MKDIR"
exec REAL_TOUCH "$@"
"""

FAKE_SEED_RM = r"""#!/usr/bin/env bash
if [ -n "${FAKE_RM_HOLD:-}" ] && [[ ${@: -1} =~ /\.cargo-lane-seed\.[^/]+$ ]]; then
  : > "$FAKE_LOG/rm.held"
  sleep "$FAKE_RM_HOLD"
fi
exec REAL_RM "$@"
"""

FAKE_SEED_STAT = r"""#!/usr/bin/env bash
if [ -n "${FAKE_FOREIGN:-}" ] && [ "${@: -1}" = "$FAKE_FOREIGN" ]; then echo 4242; exit 0; fi
exec REAL_STAT "$@"
"""


@unittest.skipUnless(shutil.which("jq") and shutil.which("flock"), "needs jq and flock")
class CargoLaneSeedTest(LaneHarness):
    def setUp(self) -> None:
        super().setUp()
        write_exe(self.fake / "rustc", FAKE_RUSTC)
        write_exe(self.fake / "rustup", FAKE_RUSTUP)
        self.seed_bin = self.tmp / "seedbin"
        self.seed_bin.mkdir()
        write_exe(self.seed_bin / "cp", FAKE_SEED_CP.replace("REAL_CP", str(shutil.which("cp"))))
        write_exe(self.seed_bin / "stat", FAKE_SEED_STAT.replace("REAL_STAT", str(shutil.which("stat"))))
        write_exe(self.seed_bin / "touch", FAKE_SEED_TOUCH.replace("REAL_TOUCH", str(shutil.which("touch"))))
        write_exe(self.seed_bin / "rm", FAKE_SEED_RM.replace("REAL_RM", str(shutil.which("rm"))))
        write_exe(self.seed_bin / "getent", FAKE_SEED_GETENT.replace("REAL_GETENT", str(shutil.which("getent"))))
        (self.repo / "Cargo.toml").write_text('[package]\nname = "widgets"\nversion = "0.1.0"\n')
        self.git("add", "Cargo.toml")
        self.git("commit", "-q", "-m", "manifest")
        self.locks: list[int] = []

    def tearDown(self) -> None:
        for fd in self.locks:
            os.close(fd)
        super().tearDown()

    def env(self, **extra: str) -> dict[str, str]:
        env = super().env(**extra)
        if "SEED_REAL_CP" not in extra:
            env["PATH"] = f"{self.seed_bin}:{env['PATH']}"
        return env

    def worktree(self, name: str) -> Path:
        path = self.tmp / name
        self.git("worktree", "add", "-q", "--detach", str(path))
        return path

    def sibling(self, name: str, release: str = "1.99.0", age: float = 0, sub: str = "") -> Path:
        tree = self.worktree(name)
        target = tree / sub / "target"
        (target / "debug" / "deps").mkdir(parents=True)
        (target / "debug" / "marker").write_text(name)
        (target / "debug" / ".cargo-lock").write_text("")
        vv = f"rustc {release} (abc123 2026-11-25)\nbinary: rustc\ncommit-hash: abc123\nhost: x86_64-unknown-linux-gnu\nrelease: {release}\n"
        (target / ".rustc_info.json").write_text(json.dumps({"rustc_fingerprint": 1, "outputs": {"1": {"success": True, "status": "", "code": 0, "stdout": vv, "stderr": ""}}}))
        stamp = time.time() - 3600 - age
        for d in sorted([target, *target.rglob("*")], reverse=True):
            os.utime(d, (stamp, stamp))
        return tree

    def build(self, tree: Path, *args: str, **extra: str) -> subprocess.CompletedProcess[str]:
        r = subprocess.run(["cargo", *(args or ("build",))], cwd=tree, env=self.env(**extra), capture_output=True, text=True, timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo")[-1], " ".join(args or ("build",)))
        return r

    def marker(self, tree: Path) -> str | None:
        path = tree / "target" / "debug" / "marker"
        return path.read_text() if path.exists() else None

    def seeds(self) -> list[dict[str, object]]:
        return [d for d in self.decisions() if str(d["decision"]).startswith("seed")]

    def leftovers(self, tree: Path) -> list[str]:
        return [p.name for p in tree.iterdir() if p.name.startswith(".cargo-lane-seed")]

    def test_a_new_worktree_is_seeded_from_the_newest_sibling(self) -> None:
        self.sibling("wt-old", age=600)
        newest = self.sibling("wt-new")
        tree = self.worktree("wt-fresh")
        r = self.build(tree)
        self.assertEqual(self.marker(tree), "wt-new")
        self.assertIn("seeded", r.stderr)
        self.assertEqual(self.seeds()[-1]["decision"], "seeded")
        self.assertEqual(self.seeds()[-1]["from"], str(newest / "target"))
        self.assertEqual(self.leftovers(tree), [])
        self.assertTrue(any("--reflink=always" in c for c in self.calls("cp")))

    def test_a_build_whose_only_decision_is_the_seed_is_recorded(self) -> None:
        self.sibling("wt-src")
        tree = self.worktree("wt-fresh")
        self.build(tree)
        self.assertEqual(self.seeds()[-1]["decision"], "seeded")
        (run,) = self.assert_runs_complete()
        self.assertEqual((run["cmd"], run["outcome"], run["exit"], run["where"]), ("build", "ok", 0, "local"))
        self.assertEqual(run["run"], self.seeds()[-1]["run"])
        self.assertIsInstance(run["cargo_ms"], int)
        self.assertTrue(any("--scope" in c for c in self.calls("systemd-run")))

    def test_the_worktree_is_made_newer_than_the_seeded_artifacts(self) -> None:
        self.sibling("wt-a")
        tree = self.worktree("wt-fresh")
        (tree / "notes.txt").write_text("untracked\n")
        (tree / "debug.log").write_text("ignored\n")
        (tree / ".gitignore").write_text("/target\n*.log\n")
        old = time.time() - 7200
        for f in (tree / "src" / "lib.rs", tree / "notes.txt", tree / "debug.log", tree / ".gitignore"):
            os.utime(f, (old, old))
        start = time.time()
        self.build(tree)
        self.assertEqual(self.marker(tree), "wt-a")
        for f in (tree / "src" / "lib.rs", tree / "notes.txt", tree / ".gitignore"):
            self.assertGreaterEqual(f.stat().st_mtime, start - 1, f)
        self.assertLess((tree / "debug.log").stat().st_mtime, start - 3600)
        self.assertLess((tree / "target" / "debug" / "marker").stat().st_mtime, start - 1)

    def test_path_packages_outside_the_worktrees_git_are_touched(self) -> None:
        self.sibling("wt-a")
        tree = self.worktree("wt-fresh")
        nested = tree / "vendor" / "dep"
        (nested / "src").mkdir(parents=True)
        subprocess.run(["git", "init", "-q"], cwd=nested, check=True)
        (nested / "Cargo.toml").write_text('[package]\nname = "dep"\n')
        (nested / "src" / "lib.rs").write_text("pub fn g() {}\n")
        (nested / "target").mkdir()
        (nested / "target" / "keep").write_text("")
        outside = self.tmp / "shared-dep"
        outside.mkdir()
        (outside / "lib.rs").write_text("")
        old = time.time() - 7200
        for f in (nested / "Cargo.toml", nested / "src" / "lib.rs", nested / "target" / "keep", outside / "lib.rs"):
            os.utime(f, (old, old))
        start = time.time()
        self.build(tree, FAKE_META_PKGS=f"{nested} {outside}")
        self.assertEqual(self.marker(tree), "wt-a")
        self.assertGreaterEqual((nested / "src" / "lib.rs").stat().st_mtime, start - 1)
        self.assertGreaterEqual((nested / "Cargo.toml").stat().st_mtime, start - 1)
        self.assertLess((nested / "target" / "keep").stat().st_mtime, start - 3600)
        self.assertLess((outside / "lib.rs").stat().st_mtime, start - 3600)

    def test_cargo_metadata_resolves_every_feature(self) -> None:
        self.sibling("wt-a")
        tree = self.worktree("wt-fresh")
        self.build(tree, "build", "--features", "opt")
        self.assertEqual(self.marker(tree), "wt-a")
        self.assertTrue(self.calls("metadata")[-1].endswith(" --all-features"), self.calls("metadata"))

    def test_a_path_dependency_cargo_metadata_leaves_out_stops_the_seed(self) -> None:
        cases = {
            "a feature of a non-member": ("gadget", None),
            "a member's dev-dependency": ("app", "dev"),
        }
        for n, (label, (owner, kind)) in enumerate(cases.items()):
            with self.subTest(case=label):
                self.sibling(f"wt-a{n}")
                tree = self.worktree(f"wt-fresh{n}")
                inner = tree / "inner"
                deps = {"app": [{"name": "gadget", "path": str(tree / "gadget"), "kind": None}]}
                deps.setdefault(owner, []).append({"name": "inner", "path": str(inner), "kind": kind})
                self.build(tree, FAKE_META_PKGS=str(tree / "gadget"), FAKE_META_DEPS=json.dumps(deps))
                self.assertFalse((tree / "target").exists())
                self.assertEqual(self.seeds()[-1]["decision"], "seed-skipped")
                self.assertEqual(self.seeds()[-1]["reason"], f"the path package {inner} is not in cargo metadata")
                self.assertEqual(self.leftovers(tree), [])

    def test_a_non_members_dev_dependency_does_not_stop_the_seed(self) -> None:
        self.sibling("wt-a")
        tree = self.worktree("wt-fresh")
        (tree / "gadget").mkdir()
        deps = {
            "app": [{"name": "gadget", "path": str(tree / "gadget"), "kind": None}],
            "gadget": [{"name": "fixtures", "path": str(tree / "fixtures"), "kind": "dev"}],
        }
        self.build(tree, FAKE_META_PKGS=str(tree / "gadget"), FAKE_META_DEPS=json.dumps(deps))
        self.assertEqual(self.marker(tree), "wt-a")
        self.assertEqual(self.seeds()[-1]["decision"], "seeded")

    def test_a_target_dir_only_cargo_knows_is_not_seeded(self) -> None:
        self.sibling("wt-a")
        tree = self.worktree("wt-fresh")
        (tree / ".cargo").mkdir()
        (tree / ".cargo" / "config.toml").write_text('["build"]\ntarget-dir = "out"\n')
        self.build(tree, FAKE_META_TARGET=str(tree / "out"))
        self.assertFalse((tree / "target").exists())
        self.assertEqual(self.calls("cp"), [])

    def test_a_toolchain_override_picks_the_matching_sibling(self) -> None:
        self.sibling("wt-stable")
        self.sibling("wt-nightly", release="1.101.0-nightly", age=600)
        tree = self.worktree("wt-fresh")
        (tree / ".cargo").mkdir()
        (tree / ".cargo" / "config.toml").write_text('[build]\nrustc = "rustc"\n')
        self.build(tree, "+nightly", "build")
        self.assertEqual(self.marker(tree), "wt-nightly")

    def test_siblings_built_within_one_second_are_ordered(self) -> None:
        base = float(int(time.time())) - 3600
        newer = self.sibling("wt-a")
        older = self.sibling("wt-b")
        for tree, stamp in ((newer, base + 0.7), (older, base + 0.2)):
            target = tree / "target"
            for d in sorted([target, *target.rglob("*")], reverse=True):
                os.utime(d, (stamp, stamp))
        tree = self.worktree("wt-fresh")
        self.build(tree)
        self.assertEqual(self.marker(tree), "wt-a")

    def test_a_target_that_appears_during_the_seed_is_kept(self) -> None:
        self.sibling("wt-a")
        tree = self.worktree("wt-fresh")
        self.build(tree, FAKE_TOUCH_MKDIR=str(tree / "target"))
        self.assertTrue((tree / "target").is_dir())
        self.assertEqual(list((tree / "target").iterdir()), [])
        self.assertEqual(self.seeds()[-1]["decision"], "seed-skipped")
        self.assertEqual(self.leftovers(tree), [])

    def test_a_sibling_with_future_dated_files_is_not_a_source(self) -> None:
        future = self.sibling("wt-a")
        ahead = time.time() + 7200
        os.utime(future / "target" / "debug" / "marker", (ahead, ahead))
        tree = self.worktree("wt-fresh")
        stale = tree / ".cargo-lane-seed.Ab12Cd"
        (stale / "target").mkdir(parents=True)
        (stale / ".cargo-lane-seed").write_text("1\n")
        (tree / ".cargo-lane-seed.Ef34Gh").mkdir()
        mine = tree / ".cargo-lane-seed.Ij56Kl"
        mine.mkdir()
        (mine / "notes").write_text("keep\n")
        (tree / ".cargo-lane-seed.notes").mkdir()
        (tree / ".cargo-lane-seed.Mn78Op").write_text("keep\n")
        recent = tree / ".cargo-lane-seed.Qr90St"
        recent.mkdir()
        (recent / ".cargo-lane-seed").write_text("1\n")
        live = tree / ".cargo-lane-seed.Uv12Wx"
        live.mkdir()
        (live / ".cargo-lane-seed").write_text("1\n")
        held = open(live / ".cargo-lane-seed")
        self.addCleanup(held.close)
        fcntl.flock(held, fcntl.LOCK_EX | fcntl.LOCK_NB)
        linked = tree / ".cargo-lane-seed.Yz34Ab"
        linked.mkdir()
        (linked / "notes").write_text("keep\n")
        (linked / ".cargo-lane-seed").symlink_to(self.tmp / "elsewhere")
        (self.tmp / "elsewhere").write_text("x\n")
        old = time.time() - 3600
        for p in tree.iterdir():
            if p.name.startswith(".cargo-lane-seed") and p != recent:
                os.utime(p, (old, old))
        self.build(tree)
        self.assertFalse((tree / "target").exists())
        self.assertIn("future", str(self.seeds()[-1]["reason"]))
        self.assertEqual(
            sorted(self.leftovers(tree)),
            [".cargo-lane-seed.Ef34Gh", ".cargo-lane-seed.Ij56Kl", ".cargo-lane-seed.Mn78Op", ".cargo-lane-seed.Qr90St", ".cargo-lane-seed.Uv12Wx", ".cargo-lane-seed.Yz34Ab", ".cargo-lane-seed.notes"],
        )
        self.assertEqual((mine / "notes").read_text(), "keep\n")

    def test_a_seed_that_outlasts_seed_timeout_is_dropped(self) -> None:
        self.sibling("wt-a")
        tree = self.worktree("wt-fresh")
        self.set_config(seed_timeout="2")
        start = time.time()
        self.build(tree, FAKE_META_SLEEP="30")
        self.assertLess(time.time() - start, 20)
        self.assertFalse((tree / "target").exists())
        self.assertIn("took over 2 s", str(self.seeds()[-1]["reason"]))

    def test_an_interrupt_during_the_seed_stops_the_seed_and_the_run(self) -> None:
        self.sibling("wt-a")
        tree = self.worktree("wt-fresh")
        calls = self.log / "metadata.calls"
        for sig, name, code in ((signal.SIGINT, "INT", 130), (signal.SIGTERM, "TERM", 143), (signal.SIGHUP, "HUP", 129)):
            with self.subTest(signal=name):
                calls.unlink(missing_ok=True)
                proc = subprocess.Popen(
                    ["cargo", "test"], cwd=tree, env=self.env(FAKE_META_SLEEP="30"),
                    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True,
                )
                deadline = time.time() + 20
                while not calls.exists() and time.time() < deadline:
                    time.sleep(0.05)
                start = time.time()
                os.killpg(proc.pid, sig)
                self.assertEqual(proc.wait(timeout=20), code)
                self.assertLess(time.time() - start, 10)
                meta = Path(f"/proc/{int((self.log / 'metadata.pid').read_text())}")
                deadline = time.time() + 5
                while meta.exists() and time.time() < deadline:
                    time.sleep(0.05)
                self.assertFalse(meta.exists(), "the seed outlived its cancelled run")
                self.assertEqual(self.calls("cargo"), [])
                self.assertFalse((tree / "target").exists())
                self.assertEqual((self.runs()[-1]["outcome"], self.runs()[-1]["signal"], self.runs()[-1]["exit"]),
                                 ("cancelled", name, code))

    def test_a_seed_interrupted_after_its_decision_still_records_the_run(self) -> None:
        self.sibling("wt-a")
        tree = self.worktree("wt-fresh")
        proc = subprocess.Popen(
            ["cargo", "build"], cwd=tree, env=self.env(FAKE_RM_HOLD="30"),
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True,
        )
        held = self.log / "rm.held"
        deadline = time.time() + 20
        while not held.exists() and time.time() < deadline:
            time.sleep(0.05)
        self.assertTrue(held.exists())
        os.killpg(proc.pid, signal.SIGTERM)
        self.assertEqual(proc.wait(timeout=20), 143)
        self.assertEqual(self.seeds()[-1]["decision"], "seeded")
        (run,) = self.assert_runs_complete()
        self.assertEqual((run["cmd"], run["outcome"], run["signal"], run["exit"]), ("build", "cancelled", "TERM", 143))
        self.assertEqual(self.calls("cargo"), [])

    def test_cancelling_a_seeded_build_still_stops_cargo(self) -> None:
        self.sibling("wt-a")
        tree = self.worktree("wt-fresh")
        pidfile = self.log / "cargo.pid"
        proc = subprocess.Popen(
            ["cargo", "test"], cwd=tree, env=self.env(FAKE_BUILD_SLEEP="30"),
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        try:
            deadline = time.time() + 20
            while not pidfile.exists() and time.time() < deadline:
                time.sleep(0.05)
            child = int(pidfile.read_text())
            self.assertEqual(self.marker(tree), "wt-a")
            proc.send_signal(signal.SIGTERM)
            self.assertEqual(proc.wait(timeout=10), 143)
            self.assertFalse(Path(f"/proc/{child}").exists(), "cargo outlived its cancelled wrapper")
        finally:
            proc.kill()
            proc.wait()
        self.assertEqual((self.runs()[-1]["outcome"], self.runs()[-1]["signal"], self.runs()[-1]["exit"]),
                         ("cancelled", "TERM", 143))

    def test_the_workspaces_own_fingerprints_are_dropped_from_the_copy(self) -> None:
        sib = self.sibling("wt-a")
        fps = [sib / "target" / "debug" / ".fingerprint", sib / "target" / "x86_64-unknown-linux-gnu" / "release" / ".fingerprint"]
        for fp in fps:
            for d in ("app-1a2b", "app-3c4d", "inner-5e6f", "serde-7a8b", "application-9c0d"):
                (fp / d).mkdir(parents=True)
                (fp / d / "lib-app").write_text("x\n")
        build = sib / "target" / "debug" / "build"
        for d in ("app/1a2b", "app/3c4d", "inner/5e6f", "serde/7a8b", "application/9c0d"):
            (build / d / "fingerprint").mkdir(parents=True)
            (build / d / "out").mkdir()
        tree = self.worktree("wt-fresh")
        (tree / "inner").mkdir()
        self.build(tree, FAKE_META_PKGS=str(tree / "inner"))
        self.assertEqual(self.marker(tree), "wt-a")
        for fp in fps:
            seeded = tree / fp.relative_to(sib)
            self.assertEqual(sorted(p.name for p in seeded.iterdir()), ["application-9c0d", "serde-7a8b"])
            self.assertEqual(len(list(fp.iterdir())), 5)
        seeded = tree / build.relative_to(sib)
        self.assertEqual(sorted(str(p.relative_to(seeded)) for p in seeded.glob("*/*/*")), [
            "app/1a2b/out", "app/3c4d/out", "application/9c0d/fingerprint", "application/9c0d/out",
            "inner/5e6f/out", "serde/7a8b/fingerprint", "serde/7a8b/out",
        ])
        self.assertTrue((build / "app" / "1a2b" / "fingerprint").is_dir())

    def test_a_failed_touch_abandons_the_seed(self) -> None:
        self.sibling("wt-a")
        tree = self.worktree("wt-fresh")
        self.build(tree, FAKE_TOUCH_FAIL="1")
        self.assertFalse((tree / "target").exists())
        self.assertEqual(self.seeds()[-1]["decision"], "seed-skipped")
        self.assertEqual(self.leftovers(tree), [])

    def test_a_workspace_below_the_worktree_root_seeds_its_own_target(self) -> None:
        (self.repo / "rust").mkdir()
        (self.repo / "rust" / "Cargo.toml").write_text('[workspace]\nmembers = []\n')
        self.git("add", "rust/Cargo.toml")
        self.git("commit", "-q", "-m", "workspace")
        self.sibling("wt-a", sub="rust")
        tree = self.worktree("wt-fresh")
        self.build(tree / "rust")
        self.assertEqual((tree / "rust" / "target" / "debug" / "marker").read_text(), "wt-a")
        self.assertFalse((tree / "target").exists())

    def test_an_existing_target_is_left_alone(self) -> None:
        self.sibling("wt-a")
        tree = self.worktree("wt-fresh")
        (tree / "target").mkdir()
        self.build(tree)
        self.assertIsNone(self.marker(tree))
        self.assertEqual(self.calls("metadata"), [])
        self.assertEqual(self.calls("cp"), [])
        self.assertEqual(self.seeds(), [])

    def test_no_seed_when_the_filesystem_cannot_reflink(self) -> None:
        self.sibling("wt-a")
        tree = self.worktree("wt-fresh")
        self.build(tree, FAKE_NO_REFLINK="1")
        self.assertFalse((tree / "target").exists())
        self.assertIn("cannot reflink", str(self.seeds()[-1]["reason"]))
        self.assertEqual(len(self.calls("cp")), 1)
        self.assertEqual(self.leftovers(tree), [])

    def test_a_failed_copy_leaves_nothing_behind(self) -> None:
        self.sibling("wt-a")
        tree = self.worktree("wt-fresh")
        self.build(tree, FAKE_CP_FAIL="1")
        self.assertFalse((tree / "target").exists())
        self.assertEqual(self.seeds()[-1]["decision"], "seed-skipped")
        self.assertEqual(self.leftovers(tree), [])

    def test_only_a_sibling_built_by_the_same_toolchain_seeds(self) -> None:
        self.sibling("wt-other", release="1.98.0")
        tree = self.worktree("wt-fresh")
        self.build(tree)
        self.assertFalse((tree / "target").exists())
        self.assertIn("toolchain", str(self.seeds()[-1]["reason"]))
        self.sibling("wt-same", age=600)
        self.build(tree)
        self.assertEqual(self.marker(tree), "wt-same")

    def test_another_users_tree_is_not_a_source(self) -> None:
        self.sibling("wt-mine", age=600)
        theirs = self.sibling("wt-theirs")
        tree = self.worktree("wt-fresh")
        self.build(tree, FAKE_FOREIGN=str(theirs / "target"))
        self.assertEqual(self.marker(tree), "wt-mine")

    def assert_cold(self, tree: Path, reason: str = "writable by another user") -> None:
        self.assertFalse((tree / "target").exists())
        self.assertEqual(self.seeds()[-1]["decision"], "seed-skipped")
        self.assertIn(reason, str(self.seeds()[-1]["reason"]))
        self.assertEqual(self.leftovers(tree), [])

    def test_a_tree_writable_by_a_shared_group_is_not_a_source(self) -> None:
        sib = self.sibling("wt-a")
        for path in (sib / "target" / "debug" / "marker", sib / "target" / "debug" / "deps", sib, self.tmp):
            with self.subTest(path=path.name):
                mode = path.stat().st_mode
                path.chmod(mode | stat.S_IWGRP)
                try:
                    tree = self.worktree(f"wt-fresh-{path.name}")
                    self.build(tree, FAKE_GROUP_MEMBERS=f"{pwd.getpwuid(os.getuid()).pw_name},mallory")
                    self.assert_cold(tree)
                finally:
                    path.chmod(mode)

    def test_a_group_writable_tree_is_a_source_when_the_group_is_yours_alone(self) -> None:
        sib = self.sibling("wt-a")
        for path in (sib / "target" / "debug" / "marker", sib):
            path.chmod(path.stat().st_mode | stat.S_IWGRP)
        tree = self.worktree("wt-fresh")
        self.build(tree, FAKE_GROUP_MEMBERS=pwd.getpwuid(os.getuid()).pw_name)
        self.assertEqual(self.marker(tree), "wt-a")
        self.assertTrue(os.stat(tree / "target" / "debug" / "marker").st_mode & stat.S_IWGRP)

    def test_a_group_is_shared_when_the_user_list_cannot_be_read(self) -> None:
        sib = self.sibling("wt-a")
        marker = sib / "target" / "debug" / "marker"
        marker.chmod(marker.stat().st_mode | stat.S_IWGRP)
        tree = self.worktree("wt-fresh")
        self.build(tree, FAKE_GROUP_MEMBERS="", FAKE_PASSWD_FAIL="1")
        self.assert_cold(tree)

    def test_a_symlink_out_of_the_tree_is_not_seeded(self) -> None:
        sib = self.sibling("wt-a")
        outside = self.tmp / "proc_macro.so"
        outside.write_text("x")
        deps = sib / "target" / "debug" / "deps"
        (deps / "libinner.so").write_text("x")
        (deps / "libin.so").symlink_to("libinner.so")
        (deps / "libout.so").symlink_to(outside)
        tree = self.worktree("wt-outside")
        self.build(tree)
        self.assert_cold(tree)
        (deps / "libout.so").unlink()
        tree = self.worktree("wt-inside")
        self.build(tree)
        self.assertEqual(self.marker(tree), "wt-a")

    def test_a_tree_writable_by_others_is_not_a_source(self) -> None:
        sib = self.sibling("wt-a")
        for path in (sib / "target" / "debug" / "marker", sib / "target", sib):
            with self.subTest(path=path.name):
                mode = path.stat().st_mode
                path.chmod(mode | stat.S_IWOTH)
                try:
                    tree = self.worktree(f"wt-fresh-{path.name}")
                    self.build(tree)
                    self.assert_cold(tree)
                finally:
                    path.chmod(mode)

    def test_a_sticky_world_writable_parent_is_allowed(self) -> None:
        shared = self.tmp / "shared"
        shared.mkdir()
        shared.chmod(0o1777)
        self.git("worktree", "add", "-q", "--detach", str(shared / "wt-a"))
        target = shared / "wt-a" / "target"
        shutil.copytree(self.sibling("wt-donor") / "target", target)
        (target / "debug" / "marker").write_text("wt-a")
        stamp = time.time() - 3600
        for d in sorted([target, *target.rglob("*")], reverse=True):
            os.utime(d, (stamp, stamp))
        shutil.rmtree(self.tmp / "wt-donor" / "target")
        tree = self.worktree("wt-fresh")
        self.build(tree)
        self.assertEqual(self.marker(tree), "wt-a")

    @unittest.skipUnless(shutil.which("setfacl"), "needs setfacl")
    def test_a_tree_another_user_can_write_through_an_acl_is_not_a_source(self) -> None:
        sib = self.sibling("wt-a")
        other = os.getuid() + 4242
        for path, grant in ((sib / "target" / "debug" / "marker", "rw"), (sib / "target" / "debug", "rwx"), (sib, "rwx")):
            with self.subTest(path=path.name):
                r = subprocess.run(["setfacl", "-m", f"u:{other}:{grant}", str(path)], capture_output=True, text=True)
                if r.returncode != 0:
                    self.skipTest(f"no ACL support here: {r.stderr.strip()}")
                try:
                    tree = self.worktree(f"wt-fresh-{path.name}")
                    self.build(tree, FAKE_GROUP_MEMBERS="")
                    self.assert_cold(tree)
                finally:
                    subprocess.run(["setfacl", "-b", str(path)], check=True)

    def test_a_copy_writable_by_others_is_not_published(self) -> None:
        self.sibling("wt-a")
        tree = self.worktree("wt-fresh")
        self.build(tree, FAKE_CP_OPEN="debug/marker")
        self.assert_cold(tree, "the copy of")

    def test_another_repositorys_tree_is_not_a_source(self) -> None:
        stale = self.sibling("wt-stale")
        shutil.rmtree(stale)
        stale.mkdir()
        subprocess.run(["git", "init", "-q"], cwd=stale, check=True)
        (stale / "target").mkdir()
        shutil.copytree(self.sibling("wt-donor", age=600) / "target", stale / "target", dirs_exist_ok=True)
        (stale / "target" / "debug" / "marker").write_text("foreign")
        tree = self.worktree("wt-fresh")
        self.build(tree)
        self.assertEqual(self.marker(tree), "wt-donor")

    def test_a_sibling_that_is_building_is_passed_over(self) -> None:
        self.sibling("wt-idle", age=600)
        busy = self.sibling("wt-busy")
        fd = os.open(busy / "target" / "debug" / ".cargo-lock", os.O_RDONLY)
        self.locks.append(fd)
        fcntl.flock(fd, fcntl.LOCK_EX)
        tree = self.worktree("wt-fresh")
        self.build(tree)
        self.assertEqual(self.marker(tree), "wt-idle")

    def test_a_custom_target_dir_is_not_seeded(self) -> None:
        self.sibling("wt-a")
        tree = self.worktree("wt-fresh")
        self.build(tree, CARGO_TARGET_DIR=str(self.tmp / "elsewhere"))
        self.build(tree, "build", "--target-dir", str(self.tmp / "elsewhere"))
        self.build(tree, "build", "--manifest-path", "Cargo.toml")
        (tree / ".cargo").mkdir()
        (tree / ".cargo" / "config.toml").write_text('[build]\ntarget-dir = "out"\n')
        self.build(tree)
        self.assertFalse((tree / "target").exists())
        self.assertEqual(self.calls("metadata"), [])
        self.assertEqual(self.seeds(), [])

    def test_seed_target_off_and_install_never_seed(self) -> None:
        self.sibling("wt-a")
        tree = self.worktree("wt-fresh")
        self.build(tree, "install", "--path", ".")
        self.set_config(seed_target="off")
        self.build(tree)
        self.assertFalse((tree / "target").exists())
        self.assertEqual(self.calls("metadata"), [])

    def test_seed_with_the_real_cp(self) -> None:
        self.sibling("wt-a")
        probe = self.tmp / "probe"
        probe.write_text("x")
        reflinks = subprocess.run(["cp", "--reflink=always", str(probe), str(self.tmp / "probe2")], capture_output=True).returncode == 0
        tree = self.worktree("wt-fresh")
        self.build(tree, SEED_REAL_CP="1")
        self.assertEqual(self.marker(tree), "wt-a" if reflinks else None)
        self.assertEqual(self.seeds()[-1]["decision"], "seeded" if reflinks else "seed-skipped")
        self.assertEqual(self.leftovers(tree), [])


def real_toolchain() -> Path | None:
    rustup = shutil.which("rustup")
    if rustup is None:
        return None
    r = subprocess.run([rustup, "which", "cargo"], capture_output=True, text=True)
    bin_dir = Path(r.stdout.strip()).parent
    return bin_dir if r.returncode == 0 and (bin_dir / "rustc").exists() else None


REAL_TOOLCHAIN = real_toolchain()


@unittest.skipUnless(shutil.which("jq") and shutil.which("flock") and REAL_TOOLCHAIN, "needs jq, flock and a rustup toolchain")
class CargoLaneSeedBuildTest(LaneHarness):
    def setUp(self) -> None:
        super().setUp()
        assert REAL_TOOLCHAIN is not None
        self.real = REAL_TOOLCHAIN / "cargo"
        seed_bin = self.tmp / "seedbin"
        seed_bin.mkdir()
        write_exe(seed_bin / "cp", FAKE_SEED_CP.replace("REAL_CP", str(shutil.which("cp"))))
        self.path = f"{self.shim_bin}:{seed_bin}:{self.fake}:{REAL_TOOLCHAIN}:/usr/bin:/bin"
        (self.repo / "Cargo.toml").write_text(textwrap.dedent("""\
            [package]
            name = "widgets"
            version = "0.1.0"
            edition = "2021"

            [features]
            opt = ["dep:gadget"]

            [dependencies]
            gadget = { path = "gadget", optional = true }

            [workspace]
            exclude = ["gadget"]
            """))
        (self.repo / "src" / "lib.rs").unlink()
        (self.repo / "src" / "main.rs").write_text(
            'fn main() {\n    #[cfg(feature = "opt")]\n    println!("{}", gadget::VALUE);\n}\n'
        )
        self.gadget(self.repo, "repo")
        self.run_real(self.repo, "generate-lockfile", "--offline")
        self.git("add", "Cargo.toml", "Cargo.lock", "src")
        self.git("commit", "-q", "-m", "optional path package")

    def env(self, **extra: str) -> dict[str, str]:
        env = super().env(PATH=self.path, CARGO_LANE_REAL=str(self.real), CARGO_HOME=str(self.tmp / "cargo-home"), **extra)
        for key in ("CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR", "RUSTC", "RUSTUP_TOOLCHAIN", "RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "CARGO_BUILD_RUSTFLAGS"):
            env.pop(key, None)
        return env

    def run_real(self, tree: Path, *args: str) -> None:
        r = subprocess.run([str(self.real), *args], cwd=tree, env=self.env(), capture_output=True, text=True, timeout=300)
        self.assertEqual(r.returncode, 0, r.stderr)

    def gadget(self, tree: Path, value: str) -> Path:
        gadget = tree / "gadget"
        (gadget / "src").mkdir(parents=True)
        subprocess.run(["git", "init", "-q"], cwd=gadget, check=True)
        (gadget / ".gitignore").write_text("generated.rs\n")
        (gadget / "Cargo.toml").write_text('[package]\nname = "gadget"\nversion = "0.1.0"\nedition = "2021"\n')
        (gadget / "src" / "lib.rs").write_text('include!("generated.rs");\n')
        (gadget / "src" / "generated.rs").write_text(f'pub const VALUE: &str = "{value}";\n')
        return gadget

    def output(self, binary: Path) -> str:
        return subprocess.run([str(binary)], capture_output=True, text=True, check=True, timeout=60).stdout.strip()

    def test_a_seeded_build_of_an_excluded_optional_path_package_matches_a_clean_build(self) -> None:
        sibling = self.tmp / "wt-a"
        self.git("worktree", "add", "-q", "--detach", str(sibling))
        self.gadget(sibling, "sibling")
        tree = self.tmp / "wt-fresh"
        self.git("worktree", "add", "-q", "--detach", str(tree))
        old = time.time() - 7200
        for f in self.gadget(tree, "fresh").rglob("*"):
            if ".git" not in f.relative_to(tree).parts:
                os.utime(f, (old, old))
        self.run_real(sibling, "build", "--offline", "--features", "opt")
        self.assertEqual(self.output(sibling / "target" / "debug" / "widgets"), "sibling")
        r = subprocess.run(["cargo", "build", "--offline", "--features", "opt"], cwd=tree, env=self.env(), capture_output=True, text=True, timeout=300)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.seeds()[-1]["decision"], "seeded", self.seeds())
        self.run_real(tree, "build", "--offline", "--features", "opt", "--target-dir", str(self.tmp / "clean"))
        clean = self.output(self.tmp / "clean" / "debug" / "widgets")
        self.assertEqual(clean, "fresh")
        self.assertEqual(self.output(tree / "target" / "debug" / "widgets"), clean)

    def seeds(self) -> list[dict[str, object]]:
        return [d for d in self.decisions() if str(d["decision"]).startswith("seed")]


@unittest.skipUnless(shutil.which("jq") and shutil.which("flock"), "needs jq and flock")
class CargoLanePoolTest(LaneHarness):
    def setUp(self) -> None:
        super().setUp()
        write_exe(self.fake / "boat", POOL_BOAT)
        self.set_config(offload="always", offload_repos="OttoOps/drawbar", pool="auto", pool_wait="0")

    def boxes(self) -> dict[str, dict[str, object]]:
        d = self.log / "boxes"
        return {b["name"]: b for b in (json.loads(f.read_text()) for f in d.glob("bx_*"))} if d.exists() else {}

    def seed(self, nn: str, state: str, *, created: float | None = None, stopped: float | None = None,
             last_use: float | None = None, name: str | None = None, raw: dict[str, object] | None = None) -> str:
        d = self.log / "boxes"
        d.mkdir(exist_ok=True)
        box = f"bx_seed{nn}" if name is None else f"bx_other{len(list(d.glob('bx_*')))}"

        def stamp(t: float) -> str:
            return time.strftime("%Y-%m-%dT%H:%M:%S.123Z", time.gmtime(t))

        (d / box).write_text(json.dumps({
            "id": box, "name": name or f"pool-cargo-drawbar-{nn}", "state": state, "hydrated": True,
            "createdAt": stamp(created) if created is not None else "2026-12-04T09:00:00Z",
            "stoppedAt": stamp(stopped) if stopped is not None else None,
            **({"archiveAfter": stamp(min(t for t in (created, last_use, time.time() - 7200) if t is not None) + 3600),
                "ttlSeconds": 3600} if state in ("running", "idle") else {}),
            **(raw or {}),
        }))
        if name is None:
            slot = self.state / "pool" / "drawbar"
            slot.mkdir(parents=True, exist_ok=True)
            record: dict[str, object] = {"id": box, "slug": "OttoOps/drawbar"}
            if last_use is not None:
                record["lastUse"] = int(last_use)
            (slot / f"{nn}.json").write_text(json.dumps(record))
        return box

    def sandbox_tree(self, box: str) -> Path:
        return self.log / f"home-{box}" / "drawbar"

    def offloads(self) -> list[dict[str, object]]:
        return [d for d in self.decisions() if d.get("decision") == "offload"]

    def boat_calls(self, verb: str) -> list[str]:
        return [c for c in self.calls("boat") if c.split(" ", 1)[0] == verb]

    def test_a_running_slot_is_reused_without_a_start(self) -> None:
        for _ in range(2):
            r = self.cargo("test", "--locked", CLAUDECODE="1")
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertIn("ran on boat", r.stdout)
        first, second = self.offloads()
        self.assertEqual((first["sandbox"], first["via"], first["start"]), ("pool-cargo-drawbar-01", "created", True))
        self.assertEqual((second["sandbox"], second["via"], second["start"], second["waited"]), ("pool-cargo-drawbar-01", "running", False, 0))
        new = self.boat_calls("new")
        self.assertEqual(len(new), 1)
        for flag in ("--no-env", "--ttl 7200", "--name pool-cargo-drawbar-01", "--from golden-drawbar", "--type large"):
            self.assertIn(flag, new[0])
        self.assertEqual(len([c for c in self.boat_calls("extend") if "--ttl 3600" in c]), 2)
        self.assertEqual(self.boat_calls("delete"), [])
        self.assertEqual(self.calls("cargo"), [])
        self.assertEqual(self.boxes()["pool-cargo-drawbar-01"]["state"], "running")
        state = json.loads((self.state / "pool" / "drawbar" / "01.json").read_text())
        self.assertEqual(state["id"], self.boxes()["pool-cargo-drawbar-01"]["id"])
        self.assertRegex(state["digest"], r"^[0-9a-f]{64}$")
        self.assertGreater(state["lastUse"], 0)

    def run_concurrently(self, n: int, **extra: str) -> list[subprocess.CompletedProcess[str]]:
        runs = [
            subprocess.Popen(["cargo", "test"], cwd=self.repo, env=self.env(CLAUDECODE="1", **extra),
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            for _ in range(n)
        ]
        out = []
        for run in runs:
            stdout, stderr = run.communicate(timeout=120)
            out.append(subprocess.CompletedProcess(run.args, run.returncode, stdout, stderr))
        return out

    def test_concurrent_runs_never_share_a_slot(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar", pool="auto", pool_wait="60", pool_max="OttoOps/drawbar:3")
        for r in self.run_concurrently(3, FAKE_HOLD="2"):
            self.assertEqual(r.returncode, 0, r.stderr)
        self.assertFalse((self.log / "shared").exists())
        self.assertEqual(sorted(d["sandbox"] for d in self.offloads()),
                         [f"pool-cargo-drawbar-0{i}" for i in (1, 2, 3)])

    def test_a_full_pool_waits_for_a_slot_instead_of_sharing(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar", pool="auto", pool_wait="60", pool_max="OttoOps/drawbar:1")
        self.seed("01", "running")
        for r in self.run_concurrently(2, FAKE_HOLD="3"):
            self.assertEqual(r.returncode, 0, r.stderr)
        self.assertFalse((self.log / "shared").exists())
        offloads = self.offloads()
        self.assertEqual([d["sandbox"] for d in offloads], ["pool-cargo-drawbar-01"] * 2)
        self.assertEqual(sorted(d["waited"] > 0 for d in offloads), [False, True])
        self.assertEqual(self.boat_calls("new"), [])
        self.assertEqual(self.calls("cargo"), [])

    def test_a_run_from_another_worktree_rebuilds_every_changed_file(self) -> None:
        (self.repo / "src" / "same.rs").write_text("pub fn same() {}\n")
        (self.repo / "src" / "a_only.rs").write_text("pub fn a() {}\n")
        (self.repo / "gen.sh").write_text("echo gen\n")
        self.git("add", "gen.sh")
        self.git("commit", "-q", "-m", "gen")
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        box = self.boxes()["pool-cargo-drawbar-01"]["id"]
        tree = self.sandbox_tree(box)
        (tree / "target" / "debug").mkdir(parents=True)
        (tree / "target" / "debug" / "keep").write_text("build\n")
        os.utime(tree / "src" / "same.rs", (1_000_000_000, 1_000_000_000))
        os.utime(tree / "src" / "lib.rs", (1_000_000_000, 1_000_000_000))
        same_mtime = (tree / "src" / "same.rs").stat().st_mtime
        built = time.time()

        other = self.tmp / "worktree-b"
        self.git("worktree", "add", "-q", str(other))
        (other / "src" / "same.rs").write_text("pub fn same() {}\n")
        (other / "src" / "lib.rs").write_text("pub fn f() -> bool { true }\n")
        os.utime(other / "src" / "lib.rs", (946_684_800, 946_684_800))
        (other / "src" / "new.rs").write_text("pub fn n() {}\n")
        (other / "gen.sh").chmod(0o755)
        self.assertFalse(os.access(tree / "gen.sh", os.X_OK))
        r = subprocess.run(["cargo", "test"], cwd=other, env=self.env(CLAUDECODE="1"), capture_output=True, text=True, timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.offloads()[-1]["via"], "running")
        self.assertEqual((tree / "src" / "lib.rs").read_text(), "pub fn f() -> bool { true }\n")
        self.assertGreaterEqual((tree / "src" / "lib.rs").stat().st_mtime, built)
        self.assertGreaterEqual((tree / "src" / "new.rs").stat().st_mtime, built)
        self.assertEqual((tree / "src" / "same.rs").stat().st_mtime, same_mtime)
        self.assertFalse((tree / "src" / "a_only.rs").exists())
        self.assertTrue(os.access(tree / "gen.sh", os.X_OK))
        self.assertEqual((tree / "target" / "debug" / "keep").read_text(), "build\n")

    def test_sync_restores_files_changed_on_the_sandbox(self) -> None:
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        tree = self.sandbox_tree(self.boxes()["pool-cargo-drawbar-01"]["id"])
        (tree / "src" / "lib.rs").write_text("rewritten by a build script\n")
        (tree / "stray.txt").write_text("left by a test\n")
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual((tree / "src" / "lib.rs").read_text(), "pub fn f() -> bool { false }\n")
        self.assertFalse((tree / "stray.txt").exists())

    def test_a_slot_without_a_manifest_hashes_its_tree_first(self) -> None:
        golden = self.tmp / "golden"
        (golden / "src").mkdir(parents=True)
        (golden / "src" / "lib.rs").write_text("pub fn f() -> bool { false }\n")
        (golden / "src" / "old.rs").write_text("pub fn gone() {}\n")
        (golden / ".gitignore").write_text("stale\n")
        (golden / "target").mkdir()
        (golden / "target" / "keep").write_text("built\n")
        for f in ("src/lib.rs", "src/old.rs", ".gitignore"):
            os.utime(golden / f, (1_000_000_000, 1_000_000_000))
        built = time.time()
        r = self.cargo("test", CLAUDECODE="1", FAKE_GOLDEN=str(golden))
        self.assertEqual(r.returncode, 0, r.stderr)
        tree = self.sandbox_tree(self.boxes()["pool-cargo-drawbar-01"]["id"])
        self.assertEqual((tree / "src" / "lib.rs").stat().st_mtime, 1_000_000_000)
        self.assertEqual((tree / ".gitignore").read_text(), "/target\n")
        self.assertGreaterEqual((tree / ".gitignore").stat().st_mtime, built)
        self.assertFalse((tree / "src" / "old.rs").exists())
        self.assertEqual((tree / "target" / "keep").read_text(), "built\n")

    def test_the_start_reserve_blocks_resume_and_create(self) -> None:
        self.seed("01", "stopped")
        r = self.cargo("test", CLAUDECODE="1", FAKE_STARTS_LEFT="60")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["test"])
        self.assertEqual(self.boat_calls("resume") + self.boat_calls("new"), [])
        self.assertIn("no free boat start (60 left today, pool_start_reserve=60)", self.decisions()[-1]["reason"])
        r = self.cargo("test", CLAUDECODE="1", FAKE_STARTS_LEFT="61")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(len(self.boat_calls("resume")), 1)
        self.assertIn("--ttl 7200", self.boat_calls("resume")[0])
        self.assertEqual((self.offloads()[-1]["via"], self.offloads()[-1]["start"]), ("resumed", True))

    def test_the_start_reserve_waits_on_a_busy_slot_then_falls_back(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar", pool="auto", pool_wait="5")
        self.seed("01", "running")
        lock = self.state / "pool" / "drawbar" / "01.lock"
        lock.parent.mkdir(parents=True, exist_ok=True)
        with open(lock, "w") as held:
            fcntl.flock(held, fcntl.LOCK_EX)
            r = self.cargo("test", CLAUDECODE="1", FAKE_STARTS_LEFT="10")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("waiting up to 5 s", r.stderr)
        self.assertEqual(self.calls("cargo"), ["test"])
        self.assertEqual(self.boat_calls("new"), [])
        self.assertIn("stayed busy for 5 s", self.decisions()[-1]["reason"])

    def test_an_expired_snapshot_is_deleted_and_its_slot_recreated(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar", pool="auto", pool_wait="0", pool_max="OttoOps/drawbar:1")
        seeded = self.seed("01", "stopped")
        r = self.cargo("test", CLAUDECODE="1", FAKE_RESUME_ERROR="snapshot_data_expired")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn(f"delete {seeded} --yes --json", self.calls("boat"))
        self.assertEqual((self.offloads()[-1]["via"], self.offloads()[-1]["sandbox"]), ("created", "pool-cargo-drawbar-01"))

    def test_a_rate_limit_moves_on_to_the_local_queue(self) -> None:
        r = self.cargo("test", CLAUDECODE="1", FAKE_NEW_ERROR="rate_limited")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["test"])
        self.assertEqual(self.boat_calls("delete"), [])
        self.assertIn("rate_limited", self.decisions()[-1]["reason"])

    def test_a_failure_before_cargo_retires_the_slot(self) -> None:
        seeded = self.seed("01", "running")
        r = self.cargo("test", CLAUDECODE="1", FAKE_EXTEND_FAILS="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["test"])
        self.assertIn(f"delete {seeded} --yes --json", self.calls("boat"))
        self.assertFalse((self.state / "pool" / "drawbar" / "01.json").exists())
        self.assertIn("could not extend", self.decisions()[-1]["reason"])

    def test_a_busy_run_retries_on_another_slot(self) -> None:
        self.contended(pool="auto", pool_wait="0")
        now = time.time()
        failed = self.seed("01", "running", last_use=now)
        other = self.seed("02", "running", last_use=now - 100)
        r = self.cargo("test", CLAUDECODE="1", FAKE_RUSTC="10", FAKE_EXTEND_FAILS_ON=failed)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("ran on boat", r.stdout)
        self.assertEqual(self.calls("cargo"), [])
        self.assertIn(f"delete {failed} --yes --json", self.calls("boat"))
        self.assertEqual([line.split()[0] for line in (self.log / "boat.exec").read_text().splitlines()], [other])
        retry, offload = self.decisions()
        self.assertEqual((retry["decision"], retry["sandbox_id"]), ("retry", failed))
        self.assertIn("could not extend", retry["reason"])
        self.assertEqual((offload["decision"], offload["sandbox"]), ("offload", "pool-cargo-drawbar-02"))
        (run,) = self.assert_runs_complete()
        self.assertEqual((run["where"], run["sandbox"], run["outcome"]), ("boat", "pool-cargo-drawbar-02", "ok"))
        self.assertIn("could not extend", run["boat_failure"])

    def test_a_retry_never_takes_the_sandbox_that_failed(self) -> None:
        avoided = self.seed("01", "running")
        r = subprocess.run(["boat-cargo", "--", "test"], cwd=self.repo,
                           env=self.env(CARGO_LANE_AVOID_SANDBOX=avoided), capture_output=True, text=True, timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.offloads()[-1]["sandbox"], "pool-cargo-drawbar-02")
        self.assertFalse([c for c in self.calls("boat") if avoided in c and c.split()[0] in ("extend", "exec", "ssh")])
        self.assertEqual(self.boxes()["pool-cargo-drawbar-01"]["state"], "running")

    def test_a_retry_never_takes_a_sandbox_whose_create_failed_without_an_id(self) -> None:
        self.contended(pool="auto", pool_wait="0")
        r = self.cargo("test", CLAUDECODE="1", FAKE_RUSTC="10", FAKE_NEW_BAD_ONCE="orphan")
        self.assertEqual(r.returncode, 0, r.stderr)
        orphan = self.boxes()["pool-cargo-drawbar-01"]["id"]
        used = self.boxes()["pool-cargo-drawbar-02"]["id"]
        self.assertEqual([line.split()[0] for line in (self.log / "boat.exec").read_text().splitlines()], [used])
        self.assertFalse([c for c in self.calls("boat") if orphan in c and c.split()[0] in ("extend", "exec", "ssh")])
        retry, offload = self.decisions()
        self.assertEqual((retry["decision"], retry["sandbox"]), ("retry", "pool-cargo-drawbar-01"))
        self.assertNotIn("sandbox_id", retry)
        self.assertEqual(offload["sandbox"], "pool-cargo-drawbar-02")

    def test_a_retry_after_a_failed_create_names_the_sandbox(self) -> None:
        self.contended(pool="auto", pool_wait="0")
        r = self.cargo("test", CLAUDECODE="1", FAKE_RUSTC="10", FAKE_NEW_BAD_ONCE="created")
        self.assertEqual(r.returncode, 0, r.stderr)
        retry, offload = self.decisions()
        failed = retry["sandbox_id"]
        self.assertEqual((retry["decision"], retry["sandbox"]), ("retry", "pool-cargo-drawbar-01"))
        self.assertIn(f"delete {failed} --yes --json", self.calls("boat"))
        self.assertNotEqual(self.boxes()["pool-cargo-drawbar-01"]["id"], failed)
        self.assertEqual(offload["decision"], "offload")

    def test_a_retry_after_a_failed_resume_names_the_sandbox(self) -> None:
        self.contended(pool="auto", pool_wait="0")
        stopped = self.seed("01", "stopped", stopped=time.time() - 60)
        r = self.cargo("test", CLAUDECODE="1", FAKE_RUSTC="10", FAKE_RESUME_ERROR="internal")
        self.assertEqual(r.returncode, 0, r.stderr)
        retry, offload = self.decisions()
        self.assertEqual((retry["decision"], retry["sandbox"], retry["sandbox_id"]), ("retry", "pool-cargo-drawbar-01", stopped))
        self.assertIn(f"delete {stopped} --yes --json", self.calls("boat"))
        self.assertEqual(offload["decision"], "offload")

    def test_a_busy_run_whose_retry_fails_exits_75_with_its_slot_facts(self) -> None:
        self.contended(pool="auto", pool_wait="0")
        write_exe(self.fake / "df", '#!/usr/bin/env bash\nprintf "Use%%\\n %s%%\\n" "${FAKE_DF:-10}"\n')
        write_exe(self.fake / "sha256sum", '#!/usr/bin/env bash\necho "sha256sum: write error: No space left on device" >&2\nexit 1\n')
        r = self.cargo("test", CLAUDECODE="1", FAKE_RUSTC="10", FAKE_DF="95")
        self.assertEqual(r.returncode, 75, r.stderr)
        self.assertIn("still busy", r.stderr)
        self.assertEqual(self.calls("cargo"), [])
        deleted = [c.split()[1] for c in self.boat_calls("delete")]
        self.assertEqual(len(deleted), 2)
        self.assertNotEqual(deleted[0], deleted[1])
        retry, busy = self.decisions()
        self.assertEqual((retry["decision"], retry["sandbox_id"]), ("retry", deleted[0]))
        self.assertEqual((busy["decision"], busy["reason"]), ("busy", "10 rustc processes running"))
        self.assertIn("could not sync", busy["boat_failure"])
        (run,) = self.assert_runs_complete()
        self.assertEqual((run["outcome"], run["exit"]), ("busy", 75))
        self.assertIn("No space left on device", run["stderr_tail"])
        self.assertEqual(run["slot_start"]["disk_pct"], 95)
        self.assertNotIn("where", run)
        self.assertNotIn("infra_reason", run)

    def sync_fails_once(self) -> None:
        write_exe(self.fake / "df", '#!/usr/bin/env bash\nprintf "Use%%\\n %s%%\\n" "${FAKE_DF:-10}"\n')
        write_exe(self.fake / "sha256sum", '#!/usr/bin/env bash\n'
                  'case $HOME in "$FAKE_LOG"/home-*) [ -e "$FAKE_LOG/sha.failed" ] || { : > "$FAKE_LOG/sha.failed"; '
                  'echo "sha256sum: write error: No space left on device" >&2; exit 1; } ;; esac\n'
                  'exec /usr/bin/sha256sum "$@"\n')

    def test_a_failed_retry_keeps_only_its_own_slot_facts(self) -> None:
        self.contended(pool="auto", pool_wait="0")
        self.sync_fails_once()
        now = time.time()
        self.seed("01", "running", last_use=now)
        second = self.seed("02", "running", last_use=now - 100)
        r = self.cargo("test", CLAUDECODE="1", FAKE_RUSTC="10", FAKE_DF="95", FAKE_EXTEND_FAILS_ON=second)
        self.assertEqual(r.returncode, 75, r.stderr)
        retry, busy = self.decisions()
        self.assertIn("could not sync", retry["reason"])
        self.assertIn("could not extend", busy["boat_failure"])
        (run,) = self.assert_runs_complete()
        self.assertIn("could not extend", run["boat_failure"])
        for field in ("stderr_tail", "slot_start", "slot_end"):
            self.assertNotIn(field, run)

    def test_a_successful_retry_keeps_the_failed_attempts_slot_facts(self) -> None:
        self.contended(pool="auto", pool_wait="0")
        self.sync_fails_once()
        now = time.time()
        self.seed("01", "running", last_use=now)
        self.seed("02", "running", last_use=now - 100)
        r = self.cargo("test", CLAUDECODE="1", FAKE_RUSTC="10", FAKE_DF="95")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("ran on boat", r.stdout)
        (run,) = self.assert_runs_complete()
        self.assertEqual((run["outcome"], run["sandbox"]), ("ok", "pool-cargo-drawbar-02"))
        self.assertIn("could not sync", run["boat_failure"])
        self.assertIn("No space left on device", run["stderr_tail"])
        self.assertEqual(run["slot_start"]["disk_pct"], 95)

    def test_a_slot_failure_runs_locally_once_the_machine_is_quiet(self) -> None:
        self.contended(pool="auto", pool_wait="0")
        r = self.cargo("test", CLAUDECODE="1", FAKE_RUSTC="10 0", FAKE_EXTEND_FAILS="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["test"])
        self.assertEqual(len(self.boat_calls("new")), 2)
        self.assertEqual([d["decision"] for d in self.decisions()], ["retry", "local"])
        self.assertIn("no longer busy", self.decisions()[-1]["reason"])

    def test_a_busy_run_with_no_slot_to_take_is_not_retried(self) -> None:
        self.contended(pool="auto", pool_wait="0")
        r = self.cargo("test", CLAUDECODE="1", FAKE_RUSTC="10", FAKE_STARTS_LEFT="10")
        self.assertEqual(r.returncode, 75, r.stderr)
        self.assertEqual(self.calls("cargo"), [])
        self.assertEqual(self.boat_calls("new"), [])
        (busy,) = self.decisions()
        self.assertEqual(busy["decision"], "busy")
        self.assertIn("no pool sandbox", busy["boat_failure"])

    def test_concurrent_starts_keep_the_reserve(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar", pool="auto", pool_wait="0", pool_max="OttoOps/drawbar:2")
        for r in self.run_concurrently(2, FAKE_STARTS_LEFT="61", FAKE_NEW_DELAY="1"):
            self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(len(self.boat_calls("new")), 1)
        self.assertEqual(self.calls("cargo"), ["test"])

    def test_a_short_pool_wait_is_an_upper_bound(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar", pool="auto", pool_wait="1")
        self.seed("01", "running")
        lock = self.state / "pool" / "drawbar" / "01.lock"
        lock.parent.mkdir(parents=True, exist_ok=True)
        with open(lock, "w") as held:
            fcntl.flock(held, fcntl.LOCK_EX)
            began = time.monotonic()
            r = self.cargo("test", CLAUDECODE="1", FAKE_STARTS_LEFT="10")
            took = time.monotonic() - began
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertLess(took, 4)

    def test_a_pool_note_before_the_ready_event_still_runs_and_releases_the_sandbox(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar", pool="off")
        r = self.cargo("test", CLAUDECODE="1", FAKE_NEW_POOL_NOTE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertNotIn("no ready event", r.stderr)
        self.assertTrue(any("--name cargo-lane-run-drawbar-" in c for c in self.boat_calls("new")))
        self.assertTrue(any(c.startswith("exec bx_") for c in self.calls("boat")))
        self.assertEqual(self.boxes(), {})

    def test_repositories_sharing_a_name_skip_the_pool(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar acme/drawbar", pool="auto", pool_wait="0")
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual([n for n in self.boxes() if n.startswith("pool-cargo-")], [])
        self.assertTrue(any("--name cargo-lane-run-drawbar-" in c for c in self.boat_calls("new")))
        self.assertNotIn("pool sandbox", r.stderr)
        self.assertEqual(self.offloads()[-1]["via"], "one-shot")

    def test_direct_boat_cargo_outside_offload_repos_skips_the_pool(self) -> None:
        self.set_config(offload_repos="", pool="auto")
        r = subprocess.run(["boat-cargo", "--", "test"], cwd=self.repo, env=self.env(), capture_output=True, text=True, timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual([n for n in self.boxes() if n.startswith("pool-cargo-")], [])

    def test_a_stale_retire_mark_spares_the_replacement(self) -> None:
        current = self.seed("01", "running")
        slot = self.state / "pool" / "drawbar"
        slot.mkdir(parents=True, exist_ok=True)
        (slot / "01.json").write_text(json.dumps({"id": "bx_gone", "retire": True, "slug": "OttoOps/drawbar"}))
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.boat_calls("delete"), [])
        self.assertEqual(self.offloads()[-1]["via"], "running")
        self.assertEqual(json.loads((slot / "01.json").read_text())["id"], current)

    def test_a_create_that_never_gets_ready_is_deleted(self) -> None:
        r = self.cargo("test", CLAUDECODE="1", FAKE_NEW_NOT_READY="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["test"])
        self.assertEqual(len(self.boat_calls("delete")), 1)
        self.assertEqual(self.boxes(), {})

    def test_an_exec_rejected_before_cargo_runs_locally(self) -> None:
        seeded = self.seed("01", "running")
        r = self.cargo("test", CLAUDECODE="1", FAKE_EXEC_REJECT="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["test"])
        self.assertIn(f"delete {seeded} --yes --json", self.calls("boat"))
        self.assertIn("result could not be read", self.decisions()[-1]["reason"])

    def test_a_failed_hash_leaves_the_tree_and_falls_back(self) -> None:
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        tree = self.sandbox_tree(self.boxes()["pool-cargo-drawbar-01"]["id"])
        (self.repo / "src" / "lib.rs").write_text("pub fn f() -> bool { true }\n")
        r = self.cargo("test", CLAUDECODE="1", FAKE_SHA_FAILS="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["test"])
        self.assertEqual((tree / "src" / "lib.rs").read_text(), "pub fn f() -> bool { false }\n")

    def test_a_full_slot_disk_removes_target_before_the_sync(self) -> None:
        write_exe(self.fake / "df", '#!/usr/bin/env bash\nprintf "Use%%\\n %s%%\\n" "${FAKE_DF:-10}"\n')
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        tree = self.sandbox_tree(self.boxes()["pool-cargo-drawbar-01"]["id"])
        stale = tree / "target" / "debug" / "stale"
        stale.parent.mkdir(parents=True, exist_ok=True)
        stale.write_text("old build\n")
        r = self.cargo("test", CLAUDECODE="1", FAKE_DF="69")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue(stale.exists())
        self.assertNotIn("starts cold", r.stderr)
        r = self.cargo("test", CLAUDECODE="1", FAKE_DF="70")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertFalse(stale.exists())
        self.assertIn("disk is 70% full (limit 70%); removed ~/drawbar/target, so this build starts cold", r.stderr)
        self.assertEqual((tree / "src" / "lib.rs").read_text(), "pub fn f() -> bool { false }\n")
        stale.parent.mkdir(parents=True, exist_ok=True)
        stale.write_text("old build\n")
        self.set_config(offload="always", offload_repos="OttoOps/drawbar", pool="auto", pool_wait="0",
                        pool_disk_wipe_pct="0")
        r = self.cargo("test", CLAUDECODE="1", FAKE_DF="99")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue(stale.exists())

    def test_sync_stops_a_leftover_run_first(self) -> None:
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        home = self.log / f"home-{self.boxes()['pool-cargo-drawbar-01']['id']}"
        left = subprocess.Popen(["setsid", "sleep", "60"], env={**os.environ, "CARGO_LANE_RUN": "1-2"})
        try:
            (home / ".cargo-lane" / "runs" / "1-2").write_text(f"{left.pid}\n")
            r = self.cargo("test", CLAUDECODE="1")
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertIsNotNone(left.wait(timeout=5))
            self.assertEqual(self.offloads()[-1]["via"], "running", r.stderr + str(self.offloads()))
            self.assertFalse((home / ".cargo-lane" / "runs" / "1-2").exists())
        finally:
            left.kill()
            left.wait()

    def test_a_record_whose_group_id_was_reused_is_dropped(self) -> None:
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        home = self.log / f"home-{self.boxes()['pool-cargo-drawbar-01']['id']}"
        stranger = subprocess.Popen(["setsid", "sleep", "60"])
        try:
            record = home / ".cargo-lane" / "runs" / "3-4"
            record.write_text(f"{stranger.pid}\n")
            r = self.cargo("test", CLAUDECODE="1")
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertEqual(self.calls("cargo"), [])
            self.assertEqual(self.offloads()[-1]["via"], "running", r.stderr + str(self.offloads()))
            self.assertNotIn("cannot be confirmed", r.stderr)
            self.assertFalse(record.exists())
            self.assertIsNone(stranger.poll())
        finally:
            stranger.kill()
            stranger.wait()

    def test_a_record_whose_group_id_another_user_took_is_dropped(self) -> None:
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        home = self.log / f"home-{self.boxes()['pool-cargo-drawbar-01']['id']}"
        record = home / ".cargo-lane" / "runs" / "5-7"
        record.write_text("1\n")
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertNotIn("cannot be confirmed", r.stderr)
        self.assertEqual(self.offloads()[-1]["via"], "running", r.stderr + str(self.offloads()))
        self.assertFalse(record.exists())

    def test_a_finished_run_leaves_no_run_record(self) -> None:
        for code in (0, 101):
            run = subprocess.Popen(["cargo", "test"], cwd=self.repo,
                                   env=self.env(CLAUDECODE="1", FAKE_HOLD="2", FAKE_REMOTE_EXIT=str(code)),
                                   stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            try:
                deadline = time.monotonic() + 20
                while time.monotonic() < deadline and not list(self.log.glob("home-*/.cargo-lane/runs/*")):
                    time.sleep(0.05)
                self.assertTrue(list(self.log.glob("home-*/.cargo-lane/runs/*")))
                _, err = run.communicate(timeout=60)
                self.assertEqual(run.returncode, code, err)
            finally:
                if run.poll() is None:
                    run.kill()
                    run.communicate()
            self.assertEqual(list(self.log.glob("home-*/.cargo-lane/runs/*")), [])
        self.assertEqual(self.calls("cargo"), [])

    def test_a_rewrite_that_keeps_size_and_mtime_is_restored(self) -> None:
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        lib = self.sandbox_tree(self.boxes()["pool-cargo-drawbar-01"]["id"]) / "src" / "lib.rs"
        before = lib.stat()
        lib.write_text("pub fn f() -> bool { fals_ }\n")
        os.utime(lib, ns=(before.st_atime_ns, before.st_mtime_ns))
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(lib.read_text(), "pub fn f() -> bool { false }\n")

    def test_a_retargeted_symlink_touches_its_new_target(self) -> None:
        (self.repo / "src" / "a.rs").write_text("pub fn a() {}\n")
        (self.repo / "src" / "b.rs").write_text("pub fn b() {}\n")
        (self.repo / "src" / "m.rs").symlink_to("a.rs")
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        tree = self.sandbox_tree(self.boxes()["pool-cargo-drawbar-01"]["id"])
        os.utime(tree / "src" / "b.rs", (1_000_000_000, 1_000_000_000))
        (self.repo / "src" / "m.rs").unlink()
        (self.repo / "src" / "m.rs").symlink_to("b.rs")
        built = time.time()
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(os.readlink(tree / "src" / "m.rs"), "b.rs")
        self.assertGreaterEqual((tree / "src" / "b.rs").stat().st_mtime, built)

    def test_a_slot_of_another_owner_is_never_reused(self) -> None:
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        first = self.boxes()["pool-cargo-drawbar-01"]["id"]
        (self.log / f"home-{first}" / ".cargo-lane" / "drawbar.owner").unlink()
        self.git("remote", "set-url", "origin", "https://github.com/acme/drawbar.git")
        self.set_config(offload="always", offload_repos="acme/drawbar", pool="auto", pool_wait="0")
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn(f"delete {first} --yes --json", self.calls("boat"))
        self.assertIn("is not recorded as acme/drawbar's", r.stderr)
        self.assertEqual(len(self.boat_calls("new")), 2)
        self.assertNotEqual(self.boxes()["pool-cargo-drawbar-01"]["id"], first)

    def test_the_sandbox_refuses_a_slot_marked_for_another_owner(self) -> None:
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        first = self.boxes()["pool-cargo-drawbar-01"]["id"]
        self.git("remote", "set-url", "origin", "https://github.com/acme/drawbar.git")
        self.set_config(offload="always", offload_repos="acme/drawbar", pool="auto", pool_wait="0")
        (self.state / "pool" / "drawbar" / "01.json").write_text(json.dumps({"id": first, "slug": "acme/drawbar"}))
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn(f"delete {first} --yes --json", self.calls("boat"))
        self.assertEqual(self.calls("cargo"), ["test"])
        self.assertIn("holds OttoOps/drawbar, not acme/drawbar", r.stderr)

    def test_the_next_sync_stops_what_a_run_left_behind(self) -> None:
        r = self.cargo("test", CLAUDECODE="1", FAKE_SPAWN="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        spawned = int((self.log / "spawned.pid").read_text())
        try:
            self.assertTrue(Path(f"/proc/{spawned}").exists())
            self.assertEqual(list(self.log.glob("home-*/.cargo-lane/runs/*")), [])
            r = self.cargo("test", CLAUDECODE="1")
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertEqual(list(self.log.glob("home-*/.cargo-lane/runs/*")), [])
            deadline = time.monotonic() + 5
            while Path(f"/proc/{spawned}").exists() and time.monotonic() < deadline:
                time.sleep(0.1)
            state = Path(f"/proc/{spawned}/stat")
            self.assertTrue(not state.exists() or state.read_text().split()[2] == "Z")
        finally:
            try:
                os.kill(spawned, 9)
            except ProcessLookupError:
                pass

    def test_the_next_sync_stops_a_run_that_left_its_group(self) -> None:
        r = self.cargo("test", CLAUDECODE="1", FAKE_SPAWN="1", FAKE_SPAWN_WITH="setsid")
        self.assertEqual(r.returncode, 0, r.stderr)
        spawned = int((self.log / "spawned.pid").read_text())
        try:
            self.assertTrue(Path(f"/proc/{spawned}").exists())
            self.assertEqual(list(self.log.glob("home-*/.cargo-lane/runs/*")), [])
            r = self.cargo("test", CLAUDECODE="1")
            self.assertEqual(r.returncode, 0, r.stderr)
            deadline = time.monotonic() + 5
            while Path(f"/proc/{spawned}").exists() and time.monotonic() < deadline:
                time.sleep(0.1)
            state = Path(f"/proc/{spawned}/stat")
            self.assertTrue(not state.exists() or state.read_text().split()[2] == "Z")
        finally:
            try:
                os.kill(spawned, 9)
            except ProcessLookupError:
                pass

    def test_terminating_boat_cargo_stops_the_remote_run(self) -> None:
        run = subprocess.Popen(["boat-cargo", "--", "test"], cwd=self.repo, env=self.env(FAKE_HOLD="30"),
                               stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        try:
            deadline = time.monotonic() + 20
            pgid = None
            while time.monotonic() < deadline:
                homes = list(self.log.glob("home-*/.cargo-lane/runs/*"))
                if homes and homes[0].read_text().strip():
                    pgid = int(homes[0].read_text().split()[0])
                    break
                time.sleep(0.1)
            self.assertIsNotNone(pgid)
            began = time.monotonic()
            run.terminate()
            run.wait(timeout=15)
            self.assertEqual(run.returncode, 130)
            self.assertLess(time.monotonic() - began, 10)
            deadline = time.monotonic() + 5
            while group_alive(pgid) and time.monotonic() < deadline:
                time.sleep(0.1)
            self.assertFalse(group_alive(pgid))
        finally:
            run.kill()
            run.communicate()

    def test_a_rejected_exec_falls_back_even_when_the_probe_fails(self) -> None:
        seeded = self.seed("01", "running")
        r = self.cargo("test", CLAUDECODE="1", FAKE_EXEC_REJECT="1", FAKE_PROBE_FAILS="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["test"])
        self.assertIn(f"delete {seeded} --yes --json", self.calls("boat"))

    def test_a_stderr_warning_does_not_hide_a_failed_create(self) -> None:
        r = self.cargo("test", CLAUDECODE="1", FAKE_NEW_NOT_READY="1", FAKE_NEW_WARN="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["test"])
        self.assertEqual(self.boxes(), {})

    def test_provisioning_is_not_counted_as_waiting(self) -> None:
        r = self.cargo("test", CLAUDECODE="1", FAKE_NEW_DELAY="2")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.offloads()[-1]["waited"], 0)

    def test_a_symlink_to_a_name_ending_in_a_newline_touches_it(self) -> None:
        (self.repo / "src" / "b").write_text("pub fn b() {}\n")
        (self.repo / "src" / "b\n").write_text("pub fn bn() {}\n")
        (self.repo / "src" / "m.rs").symlink_to("b")
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        tree = self.sandbox_tree(self.boxes()["pool-cargo-drawbar-01"]["id"])
        for name in ("b", "b\n"):
            os.utime(tree / "src" / name, (1_000_000_000, 1_000_000_000))
        (self.repo / "src" / "m.rs").unlink()
        (self.repo / "src" / "m.rs").symlink_to("b\n")
        built = time.time()
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertGreaterEqual((tree / "src" / "b\n").stat().st_mtime, built)
        self.assertEqual((tree / "src" / "b").stat().st_mtime, 1_000_000_000)

    def test_a_cargo_failure_stands_even_when_the_probe_fails(self) -> None:
        r = self.cargo("test", CLAUDECODE="1", FAKE_REMOTE_EXIT="101", FAKE_PROBE_FAILS="1")
        self.assertEqual(r.returncode, 101, r.stderr)
        self.assertEqual(self.calls("cargo"), [])
        self.assertEqual(self.boat_calls("delete"), [])
        self.assertNotIn("cargo-lane-started", r.stdout + r.stderr)

    def test_a_split_start_marker_is_found_and_hidden(self) -> None:
        r = self.cargo("test", CLAUDECODE="1", FAKE_REMOTE_EXIT="101", FAKE_PROBE_FAILS="1", FAKE_SPLIT="1")
        self.assertEqual(r.returncode, 101, r.stderr)
        self.assertEqual(self.calls("cargo"), [])
        self.assertIn("ran on boat", r.stdout)
        self.assertIn("warning: slow network\n", r.stdout)
        self.assertNotIn("cargo-lane-", r.stdout)

    def test_a_member_whose_environment_cannot_be_read_stops_the_cleanup(self) -> None:
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        home = self.log / f"home-{self.boxes()['pool-cargo-drawbar-01']['id']}"
        hidden = subprocess.Popen(
            ["setsid", sys.executable, "-c", "import ctypes, time; ctypes.CDLL(None).prctl(4, 0, 0, 0, 0); time.sleep(60)"],
            env={**os.environ, "CARGO_LANE_RUN": "9-10"},
        )
        try:
            deadline = time.monotonic() + 5
            hid = False
            while not hid and time.monotonic() < deadline:
                try:
                    Path(f"/proc/{hidden.pid}/environ").read_bytes()
                    time.sleep(0.05)
                except PermissionError:
                    hid = True
            self.assertTrue(hid)
            (home / ".cargo-lane" / "runs" / "9-10").write_text(f"{hidden.pid}\n")
            r = self.cargo("test", CLAUDECODE="1")
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertIn("cannot be confirmed as part of run 9-10", r.stderr)
            self.assertIsNone(hidden.poll())
        finally:
            hidden.kill()
            hidden.wait()

    def test_a_process_joining_the_group_without_the_token_is_left_running(self) -> None:
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        home = self.log / f"home-{self.boxes()['pool-cargo-drawbar-01']['id']}"
        ours = subprocess.Popen(
            ["setsid", "bash", "-c", "trap '' TERM; sleep 0.7; env -i sleep 60 & wait"],
            env={**os.environ, "CARGO_LANE_RUN": "5-6"},
        )
        try:
            (home / ".cargo-lane" / "runs" / "5-6").write_text(f"{ours.pid}\n")
            r = self.cargo("test", CLAUDECODE="1")
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertNotIn("cannot be confirmed", r.stderr)
            self.assertEqual(self.calls("cargo"), [])
            self.assertIsNotNone(ours.wait(timeout=5))
            self.assertTrue(group_alive(ours.pid))
            self.assertFalse((home / ".cargo-lane" / "runs" / "5-6").exists())
        finally:
            try:
                os.killpg(ours.pid, 9)
            except ProcessLookupError:
                pass
            ours.wait()

    def test_the_one_shot_fallback_keeps_the_start_reserve(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar acme/drawbar", pool="auto", pool_wait="0")
        r = self.cargo("test", CLAUDECODE="1", FAKE_STARTS_LEFT="60")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["test"])
        self.assertEqual(self.boat_calls("new"), [])

    def test_an_unmarked_golden_clone_of_another_owner_is_not_adopted(self) -> None:
        golden = self.tmp / "golden"
        (golden / "src").mkdir(parents=True)
        subprocess.run(["git", "init", "-q", str(golden)], check=True)
        subprocess.run(["git", "-C", str(golden), "remote", "add", "origin", "https://github.com/acme/drawbar"], check=True)
        r = self.cargo("test", CLAUDECODE="1", FAKE_GOLDEN=str(golden))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("holds acme/drawbar, not OttoOps/drawbar", r.stderr)
        self.assertEqual(self.calls("cargo"), ["test"])

    def test_an_unmarked_clone_without_an_origin_is_not_adopted(self) -> None:
        golden = self.tmp / "golden"
        (golden / "src").mkdir(parents=True)
        subprocess.run(["git", "init", "-q", str(golden)], check=True)
        r = self.cargo("test", CLAUDECODE="1", FAKE_GOLDEN=str(golden))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("holds an unknown repository", r.stderr)
        self.assertEqual(self.calls("cargo"), ["test"])

    def test_an_unwritable_start_lock_falls_back_on_the_one_shot_path(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar acme/drawbar", pool="auto", pool_wait="0")
        self.state.mkdir(parents=True, exist_ok=True)
        (self.state / "pool").write_text("not a directory\n")
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["test"])
        self.assertEqual(self.boat_calls("new"), [])

    def test_an_unusable_pool_directory_falls_back_without_waiting(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar", pool="auto", pool_wait="600")
        (self.state / "pool").mkdir(parents=True)
        (self.state / "pool" / "drawbar").write_text("not a directory\n")
        began = time.monotonic()
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertLess(time.monotonic() - began, 30)
        self.assertEqual(self.calls("cargo"), ["test"])
        self.assertEqual(self.boat_calls("new"), [])

    def test_a_foreign_origin_is_not_echoed(self) -> None:
        golden = self.tmp / "golden"
        (golden / "src").mkdir(parents=True)
        subprocess.run(["git", "init", "-q", str(golden)], check=True)
        subprocess.run(["git", "-C", str(golden), "remote", "add", "origin",
                        "https://user:s3cret@git.example.com/acme/drawbar.git"], check=True)
        r = self.cargo("test", CLAUDECODE="1", FAKE_GOLDEN=str(golden))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("holds an unknown repository", r.stderr)
        self.assertNotIn("s3cret", r.stdout + r.stderr)

    def test_a_slot_numbered_above_99_is_reused(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar", pool="auto", pool_wait="0",
                        pool_max="OttoOps/drawbar:100")
        self.seed("100", "running")
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.boat_calls("new"), [])
        self.assertEqual(self.offloads()[-1]["sandbox"], "pool-cargo-drawbar-100")

    def test_a_tracked_file_named_target_is_synced(self) -> None:
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        tree = self.sandbox_tree(self.boxes()["pool-cargo-drawbar-01"]["id"])
        (tree / "target").mkdir(exist_ok=True)
        (tree / "target" / "old").write_text("build output\n")
        (self.repo / ".gitignore").write_text("")
        (self.repo / "target").write_text("tracked\n")
        self.git("add", ".")
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual((tree / "target").read_text(), "tracked\n")

    def test_a_leftover_special_file_is_removed(self) -> None:
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        tree = self.sandbox_tree(self.boxes()["pool-cargo-drawbar-01"]["id"])
        (tree / "src" / "sock").mkdir()
        os.mkfifo(tree / "src" / "sock" / "fifo")
        (tree / "target").mkdir(exist_ok=True)
        os.mkfifo(tree / "target" / "kept")
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertFalse((tree / "src" / "sock").exists())
        self.assertTrue((tree / "target" / "kept").exists())

    def test_a_permission_change_on_the_slot_is_restored(self) -> None:
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        tree = self.sandbox_tree(self.boxes()["pool-cargo-drawbar-01"]["id"])
        (tree / "src" / "lib.rs").chmod(0o444)
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual((tree / "src" / "lib.rs").stat().st_mode & 0o777,
                         (self.repo / "src" / "lib.rs").stat().st_mode & 0o777)

    def test_the_one_shot_fallback_checks_every_start_limit(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar acme/drawbar", pool="auto", pool_wait="0")
        r = self.cargo("test", CLAUDECODE="1", FAKE_HOUR_LEFT="0")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["test"])
        self.assertEqual(self.boat_calls("new"), [])

    def test_a_slot_without_cargo_falls_back(self) -> None:
        seeded = self.seed("01", "running")
        r = self.cargo("test", CLAUDECODE="1", FAKE_NO_CARGO="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["test"])
        self.assertIn(f"delete {seeded} --yes --json", self.calls("boat"))

    def test_an_unheld_provisioning_slot_is_waited_for(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar", pool="auto", pool_wait="2",
                        pool_max="OttoOps/drawbar:1")
        self.seed("01", "pending")
        began = time.monotonic()
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertGreaterEqual(time.monotonic() - began, 2)
        self.assertIn("waiting up to 2 s", r.stderr)
        self.assertEqual(self.boat_calls("new"), [])

    def test_a_cached_id_renamed_away_is_not_a_slot(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar", pool="auto", pool_wait="0",
                        pool_max="OttoOps/drawbar:1")
        moved = self.seed("01", "running")
        box = self.log / "boxes" / moved
        box.write_text(json.dumps({**json.loads(box.read_text()), "name": "renamed"}))
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(len(self.boat_calls("new")), 1)
        self.assertEqual(self.offloads()[-1]["sandbox"], "pool-cargo-drawbar-01")

    def test_a_copy_without_git_never_enters_a_slot(self) -> None:
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        copy = self.tmp / "claims-drawbar"
        (copy / "src").mkdir(parents=True)
        (copy / "Cargo.toml").write_text(
            "[package]\nname = 'drawbar'\nrepository = 'https://github.com/OttoOps/drawbar'\n"
        )
        (copy / "src" / "lib.rs").write_text("pub fn f() {}\n")
        (copy / ".gitignore").write_text("/target\n")
        r = subprocess.run(
            ["cargo", "test"], cwd=copy, env=self.env(CLAUDECODE="1", FAKE_HOUR_LEFT="0"),
            capture_output=True, text=True, timeout=60,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("cannot use the sandbox pool here", r.stderr)
        self.assertEqual([o["via"] for o in self.offloads()], ["created", "one-shot"])
        self.assertEqual(len(self.boat_calls("extend")), 1)
        self.assertEqual(self.calls("cargo"), ["test"])

    def test_a_member_that_cleared_its_token_is_left_running(self) -> None:
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        home = self.log / f"home-{self.boxes()['pool-cargo-drawbar-01']['id']}"
        ours = subprocess.Popen(
            ["setsid", "bash", "-c", "env -i sleep 60 & wait"],
            env={**os.environ, "CARGO_LANE_RUN": "7-8"},
        )
        try:
            deadline = time.monotonic() + 5
            cleared = False
            while not cleared and time.monotonic() < deadline:
                try:
                    kids = Path(f"/proc/{ours.pid}/task/{ours.pid}/children").read_text().split()
                    cleared = bool(kids) and b"CARGO_LANE_RUN" not in Path(f"/proc/{kids[0]}/environ").read_bytes()
                except OSError:
                    pass
                time.sleep(0.05)
            self.assertTrue(cleared)
            (home / ".cargo-lane" / "runs" / "7-8").write_text(f"{ours.pid}\n")
            r = self.cargo("test", CLAUDECODE="1")
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertNotIn("cannot be confirmed", r.stderr)
            self.assertEqual(self.calls("cargo"), [])
            self.assertIsNotNone(ours.wait(timeout=5))
            self.assertTrue(group_alive(ours.pid))
            self.assertFalse((home / ".cargo-lane" / "runs" / "7-8").exists())
        finally:
            try:
                os.killpg(ours.pid, 9)
            except ProcessLookupError:
                pass
            ours.wait()

    def test_an_origin_off_github_is_not_an_owner(self) -> None:
        golden = self.tmp / "golden"
        (golden / "src").mkdir(parents=True)
        subprocess.run(["git", "init", "-q", str(golden)], check=True)
        subprocess.run(["git", "-C", str(golden), "remote", "add", "origin",
                        "https://notgithub.com/OttoOps/drawbar"], check=True)
        r = self.cargo("test", CLAUDECODE="1", FAKE_GOLDEN=str(golden))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("holds an unknown repository", r.stderr)
        self.assertEqual(self.calls("cargo"), ["test"])

    def test_a_forged_manifest_is_not_trusted(self) -> None:
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        home = self.log / f"home-{self.boxes()['pool-cargo-drawbar-01']['id']}"
        tree = home / "drawbar"
        lib = tree / "src" / "lib.rs"
        lib.write_text("pub fn f() -> bool { true }\n")
        live = subprocess.run(["find", "src/lib.rs", "-printf", "%s:%T@:%C@:%m"], cwd=tree,
                              capture_output=True, text=True, check=True).stdout
        manifest = home / ".cargo-lane" / "drawbar.manifest"
        records = []
        for rec in manifest.read_bytes().split(b"\0"):
            if rec.endswith(b" src/lib.rs"):
                rec = rec.split(b" ", 1)[0] + b" " + live.encode() + b" src/lib.rs"
            records.append(rec)
        manifest.write_bytes(b"\0".join(records))
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(lib.read_text(), (self.repo / "src" / "lib.rs").read_text())

    def test_a_lost_exec_result_is_read_from_the_slot(self) -> None:
        r = self.cargo("test", CLAUDECODE="1", FAKE_EXEC_LOSES="1", FAKE_REMOTE_EXIT="101")
        self.assertEqual(r.returncode, 101, r.stderr)
        self.assertEqual(self.calls("cargo"), [])
        self.assertEqual(self.boat_calls("delete"), [])

    def test_a_lost_exec_result_that_cannot_be_read_falls_back(self) -> None:
        r = self.cargo("test", CLAUDECODE="1", FAKE_EXEC_LOSES="1", FAKE_PROBE_FAILS="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["test"])
        self.assertEqual(len(self.boat_calls("delete")), 1)

    def test_a_manifest_tmp_symlink_is_not_followed(self) -> None:
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        home = self.log / f"home-{self.boxes()['pool-cargo-drawbar-01']['id']}"
        lib = home / "drawbar" / "src" / "lib.rs"
        (home / ".cargo-lane" / "drawbar.manifest.tmp").symlink_to(lib)
        (home / ".cargo-lane" / "current").unlink()
        (home / ".cargo-lane" / "current").symlink_to(lib)
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(lib.read_text(), (self.repo / "src" / "lib.rs").read_text())
        self.assertFalse((home / ".cargo-lane" / "drawbar.manifest").is_symlink())

    def test_a_locked_source_directory_is_reopened(self) -> None:
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        src = self.sandbox_tree(self.boxes()["pool-cargo-drawbar-01"]["id"]) / "src"
        src.chmod(0o555)
        try:
            r = self.cargo("test", CLAUDECODE="1")
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertTrue(src.stat().st_mode & 0o200)
        finally:
            src.chmod(0o755)

    def test_a_slot_that_is_still_hydrating_is_waited_for(self) -> None:
        seeded = self.seed("01", "running")
        box = self.log / "boxes" / seeded
        box.write_text(json.dumps({**json.loads(box.read_text()), "hydrated": False}))
        r = self.cargo("test", CLAUDECODE="1", FAKE_SLOW_HYDRATE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("ran on boat", r.stdout)
        self.assertEqual(self.calls("cargo"), [])
        self.assertEqual(self.boat_calls("delete"), [])

    def test_a_sandbox_whose_info_fails_is_not_waited_on(self) -> None:
        seeded = self.seed("01", "running")
        box = self.log / "boxes" / seeded
        box.write_text(json.dumps({**json.loads(box.read_text()), "hydrated": False}))
        began = time.monotonic()
        r = self.cargo("test", CLAUDECODE="1", FAKE_INFO_FAILS="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertLess(time.monotonic() - began, 60)
        self.assertEqual(self.calls("cargo"), ["test"])

    def test_an_unreadable_sandbox_list_is_not_an_empty_pool(self) -> None:
        r = self.cargo("test", CLAUDECODE="1", FAKE_LIST_BAD="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["test"])
        self.assertEqual(self.boat_calls("new"), [])

    def test_a_slot_above_a_lowered_pool_max_is_deleted(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar", pool="auto", pool_wait="0",
                        pool_max="OttoOps/drawbar:2")
        self.seed("01", "running")
        extra = self.seed("03", "running")
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.boat_calls("delete"), [f"delete {extra} --yes --json"])
        self.assertEqual(self.offloads()[-1]["sandbox"], "pool-cargo-drawbar-01")

    def test_a_repository_named_like_the_state_directory_skips_the_pool(self) -> None:
        self.git("remote", "set-url", "origin", "https://github.com/OttoOps/.cargo-lane.git")
        self.set_config(offload="always", offload_repos="OttoOps/.cargo-lane", pool="auto", pool_wait="0")
        r = self.cargo("test", CLAUDECODE="1", FAKE_HOUR_LEFT="0")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("cannot use the sandbox pool here", r.stderr)
        self.assertEqual(self.boxes(), {})

    def test_a_cargo_failure_keeps_the_slot(self) -> None:
        r = self.cargo("test", CLAUDECODE="1", FAKE_REMOTE_EXIT="101")
        self.assertEqual(r.returncode, 101, r.stderr)
        self.assertEqual(self.boat_calls("delete"), [])
        self.assertEqual(self.boxes()["pool-cargo-drawbar-01"]["state"], "running")

    def cargo_lane(self, *args: str, **extra: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            ["cargo-lane", *args], cwd=self.tmp, env=self.env(**extra), capture_output=True, text=True, timeout=60
        )

    def hold(self, nn: str) -> None:
        slot = self.state / "pool" / "drawbar"
        slot.mkdir(parents=True, exist_ok=True)
        fd = os.open(slot / f"{nn}.lock", os.O_WRONLY | os.O_CREAT)
        self.addCleanup(os.close, fd)
        fcntl.flock(fd, fcntl.LOCK_EX)

    def test_the_reaper_stops_free_idle_slots_only(self) -> None:
        now = time.time()
        idle = self.seed("01", "idle", created=now - 3600, last_use=now - 200)
        self.seed("02", "running", created=now - 3600, last_use=now - 200)
        self.hold("02")
        self.seed("03", "running", created=now - 3600, last_use=now - 60)
        self.seed("04", "running", created=now - 60)
        self.seed("", "running", created=now - 86400, name="pool-any-c900edac-01")
        self.seed("", "running", created=now - 86400, name="cargo-lane-run-drawbar-1-2")
        self.seed("", "running", created=now - 86400, name="pool-cargo-drawbar-x1")
        self.seed("", "running", created=now - 86400, name="pool-cargo-drawbar-07")
        r = self.cargo_lane("pool", "reap", FAKE_TRUST="/opt/bin/cargo-lane")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.boat_calls("stop"), [f"stop {idle} --json"])
        self.assertEqual(self.boat_calls("delete"), [])
        boxes = self.boxes()
        self.assertEqual(boxes["pool-cargo-drawbar-01"]["state"], "stopped")
        for name in ("pool-cargo-drawbar-02", "pool-cargo-drawbar-03", "pool-cargo-drawbar-04",
                     "pool-any-c900edac-01", "cargo-lane-run-drawbar-1-2", "pool-cargo-drawbar-x1",
                     "pool-cargo-drawbar-07"):
            self.assertEqual(boxes[name]["state"], "running", name)
        record = json.loads((self.state / "pool" / "drawbar" / "01.json").read_text())
        self.assertGreaterEqual(record["reaped"], int(now))
        self.assertEqual([(d["decision"], d["sandbox"]) for d in self.decisions()], [("stop", "pool-cargo-drawbar-01")])

    def test_the_reaper_retires_slots_by_age_and_by_stopped_time(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar", pool="auto", pool_wait="0",
                        pool_retire_age=str(20 * 86400))
        now = time.time()
        day = 86400.0
        old = self.seed("01", "stopped", created=now - 21 * day, stopped=now - 60)
        long_stopped = self.seed("02", "stopped", created=now - 15 * day, stopped=now - 660)
        self.seed("03", "stopped", created=now - 19 * day, stopped=now - 540)
        self.seed("04", "running", created=now - 30 * day, last_use=now - 10)
        self.seed("05", "stopped", created=now - 30 * day, stopped=now - 20 * day)
        self.hold("05")
        orphan = self.seed("", "stopped", created=now - 25 * day, stopped=now - day, name="pool-cargo-drawbar-06")
        self.seed("", "stopped", created=now - 30 * day, stopped=now - 20 * day, name="pool-any-98e2d014-01")
        r = self.cargo_lane("pool", "reap")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(sorted(self.boat_calls("delete")),
                         sorted(f"delete {b} --yes --json" for b in (old, long_stopped, orphan)))
        self.assertEqual(sorted(self.boxes()), ["pool-any-98e2d014-01", "pool-cargo-drawbar-03",
                                                "pool-cargo-drawbar-04", "pool-cargo-drawbar-05"])
        slot = self.state / "pool" / "drawbar"
        self.assertFalse((slot / "01.json").exists())
        self.assertFalse((slot / "02.json").exists())
        self.assertTrue((slot / "03.json").exists())

    def test_the_stopped_retirement_period_is_configurable(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar", pool="auto", pool_wait="0",
                        pool_stopped_retire="3600")
        now = time.time()
        stale = self.seed("01", "stopped", created=now - 5 * 3600, stopped=now - 2 * 3600)
        self.seed("02", "stopped", created=now - 5 * 3600, stopped=now - 1800)
        r = self.cargo_lane("pool", "status")
        self.assertIn("retire after 1d00h, or 1h00m stopped", r.stdout)
        r = self.cargo_lane("pool", "reap")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.boat_calls("delete"), [f"delete {stale} --yes --json"])
        self.assertEqual(sorted(self.boxes()), ["pool-cargo-drawbar-02"])

    def test_a_stopped_slot_retires_when_the_free_resume_window_closes(self) -> None:
        now = time.time()
        warm = self.seed("01", "stopped", created=now - 3600, stopped=now - 9 * 60)
        cold = self.seed("02", "stopped", created=now - 3600, stopped=now - 11 * 60)
        r = self.cargo_lane("pool", "status")
        self.assertIn("retire after 1d00h, or 10m00s stopped", r.stdout)
        r = self.cargo_lane("pool", "reap")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.boat_calls("delete"), [f"delete {cold} --yes --json"])
        self.assertEqual(self.boxes()["pool-cargo-drawbar-01"]["id"], warm)
        self.assertNotIn("pool-cargo-drawbar-02", self.boxes())
        self.assertIn("stopped 11m", [d["reason"] for d in self.decisions() if d["decision"] == "delete"][0])

    def test_the_old_day_keys_are_unknown(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar", pool="auto",
                        pool_retire_days="7", pool_stopped_retire_days="13")
        r = self.cargo_lane("pool", "status")
        self.assertIn("ignoring unknown config key 'pool_retire_days'", r.stderr)
        self.assertIn("ignoring unknown config key 'pool_stopped_retire_days'", r.stderr)
        self.assertIn("retire after 1d00h, or 10m00s stopped", r.stdout)

    def test_the_reaper_deletes_orphaned_one_shot_sandboxes(self) -> None:
        now = time.time()
        old = self.seed("", "stopped", created=now - 7200, stopped=now - 3600, name="cargo-lane-run-inspan-1796703797-1167207")
        self.seed("", "stopped", created=now - 900, stopped=now - 300, name="cargo-lane-run-inspan-1796703798-1167208")
        self.seed("", "running", created=now - 7200, name="cargo-lane-run-inspan-1796703799-1167209")
        self.seed("", "stopped", created=now - 7200, stopped=now - 3600, name="cargo-lane-run-notes")
        r = self.cargo_lane("pool", "reap")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.boat_calls("delete"), [f"delete {old} --yes --json"])
        self.assertIn("deleted one-shot sandbox cargo-lane-run-inspan-1796703797-1167207", r.stderr)
        self.assertEqual(sorted(self.boxes()), ["cargo-lane-run-inspan-1796703798-1167208",
                                                "cargo-lane-run-inspan-1796703799-1167209", "cargo-lane-run-notes"])

    def test_the_reaper_rechecks_a_one_shot_sandbox_before_deleting_it(self) -> None:
        now = time.time()
        boxes = [self.seed("", "stopped", created=now - 7200, stopped=now - 3600,
                           name=f"cargo-lane-run-inspan-179670380{n}-116721{n}") for n in range(4)]
        renamed, resumed, gone, restopped = boxes
        r = self.cargo_lane("pool", "reap", FAKE_RENAMED=renamed, FAKE_INFO_STOPPING=resumed,
                            FAKE_INFO_GONE=gone, FAKE_INFO_RESTOPPED=restopped)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.boat_calls("delete"), [])
        self.assertEqual(r.stderr.count("changed since the list"), 4)

    def test_the_reaper_drops_state_boat_no_longer_lists(self) -> None:
        now = time.time()
        self.seed("01", "running", created=now - 60)
        slot = self.state / "pool" / "drawbar"
        (slot / "02.json").write_text(json.dumps({"id": "bx_gone", "slug": "OttoOps/drawbar"}))
        (slot / "03.json").write_text(json.dumps({"id": "bx_held", "slug": "OttoOps/drawbar"}))
        self.hold("03")
        (slot / "04.json").write_text(json.dumps({"name": "pool-cargo-drawbar-04", "slug": "OttoOps/drawbar"}))
        (slot / "05.json").write_text(json.dumps({"id": "bx_new", "lastUse": int(now) + 600}))
        other = self.state / "pool" / "inspan"
        other.mkdir()
        (other / "01.json").write_text(json.dumps({"id": "bx_inspan_gone"}))
        r = self.cargo_lane("pool", "reap")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(sorted(f.name for f in slot.glob("*.json")), ["01.json", "03.json", "05.json"])
        self.assertEqual(list(other.glob("*.json")), [])
        self.assertEqual(self.boat_calls("stop") + self.boat_calls("delete"), [])

    def test_the_reaper_touches_nothing_when_the_list_is_unreadable(self) -> None:
        now = time.time()
        self.seed("01", "running", created=now - 3600, last_use=now - 3600)
        (self.state / "pool" / "drawbar" / "02.json").write_text(json.dumps({"id": "bx_gone"}))
        r = self.cargo_lane("pool", "reap", FAKE_LIST_BAD="1")
        self.assertEqual(r.returncode, 1)
        self.assertIn("leaving every slot alone", r.stderr)
        self.assertEqual(self.boat_calls("stop"), [])
        self.assertTrue((self.state / "pool" / "drawbar" / "02.json").exists())

    def test_a_failed_stop_fails_the_reap(self) -> None:
        now = time.time()
        self.seed("01", "running", created=now - 3600, last_use=now - 3600)
        r = self.cargo_lane("pool", "reap", FAKE_STOP_FAILS="1")
        self.assertEqual(r.returncode, 1)
        self.assertIn("could not stop", r.stderr)
        record = json.loads((self.state / "pool" / "drawbar" / "01.json").read_text())
        self.assertGreaterEqual(record["reaped"], int(now))

    def test_a_slot_the_reaper_stopped_after_the_list_is_not_used_as_running(self) -> None:
        box = self.seed("01", "running", created=time.time() - 3600)
        record = self.state / "pool" / "drawbar" / "01.json"
        record.write_text(json.dumps({**json.loads(record.read_text()), "reaped": int(time.time()) + 600}))
        r = self.cargo("test", CLAUDECODE="1", FAKE_INFO_STOPPING=box)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual((self.offloads()[-1]["sandbox"], self.offloads()[-1]["via"]), ("pool-cargo-drawbar-02", "created"))
        self.assertFalse(any(line.startswith(box) for line in (self.log / "boat.exec").read_text().splitlines()))
        self.assertEqual(self.boat_calls("resume"), [])
        self.assertIn("reaped", json.loads(record.read_text()))

    def test_a_reaped_slot_boat_reports_stopping_is_busy(self) -> None:
        box = self.seed("01", "idle", created=time.time() - 3600)
        record = self.state / "pool" / "drawbar" / "01.json"
        record.write_text(json.dumps({**json.loads(record.read_text()), "reaped": int(time.time()) - 600}))
        r = self.cargo("test", CLAUDECODE="1", FAKE_INFO_STOPPING=box)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.offloads()[-1]["sandbox"], "pool-cargo-drawbar-02")
        self.assertFalse(any(line.startswith(box) for line in (self.log / "boat.exec").read_text().splitlines()))

    def test_a_reaped_slot_boat_still_runs_is_reused(self) -> None:
        self.seed("01", "idle", created=time.time() - 3600)
        record = self.state / "pool" / "drawbar" / "01.json"
        record.write_text(json.dumps({**json.loads(record.read_text()), "reaped": int(time.time()) - 5}))
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual((self.offloads()[-1]["sandbox"], self.offloads()[-1]["via"]), ("pool-cargo-drawbar-01", "running"))
        self.assertNotIn("reaped", json.loads(record.read_text()))

    def test_a_reaped_slot_renamed_since_the_list_is_not_used(self) -> None:
        box = self.seed("01", "idle", created=time.time() - 3600)
        record = self.state / "pool" / "drawbar" / "01.json"
        record.write_text(json.dumps({**json.loads(record.read_text()), "reaped": int(time.time()) - 5}))
        r = self.cargo("test", CLAUDECODE="1", FAKE_RENAMED=box)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.offloads()[-1]["sandbox"], "pool-cargo-drawbar-02")
        self.assertFalse(any(line.startswith(box) for line in (self.log / "boat.exec").read_text().splitlines()))

    def test_the_reaper_rechecks_the_auto_stop_time_before_it_acts(self) -> None:
        now = time.time()
        idle = self.seed("01", "idle", created=now - 7200, last_use=now - 3600)
        marked = self.seed("02", "idle", created=now - 7200, last_use=now - 3600)
        record = self.state / "pool" / "drawbar" / "02.json"
        record.write_text(json.dumps({**json.loads(record.read_text()), "retire": True}))
        r = self.cargo_lane("pool", "reap", FAKE_INFO_TOUCHED=f"{idle} {marked}")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.boat_calls("stop") + self.boat_calls("delete"), [])
        self.assertIn("extended after its last use", r.stderr)

    def test_a_replacement_without_a_last_use_is_left_alone(self) -> None:
        old = self.seed("01", "stopped", created=time.time() - 3600)
        record = self.state / "pool" / "drawbar" / "01.json"
        record.write_text(json.dumps({"id": "bx_replacement", "slug": "OttoOps/drawbar", "retire": True}))
        r = self.cargo("test", CLAUDECODE="1", FAKE_INFO_GONE=old)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.boat_calls("resume"), [])
        self.assertEqual(json.loads(record.read_text()), {"id": "bx_replacement", "slug": "OttoOps/drawbar", "retire": True})

    def test_the_reaper_leaves_a_slot_extended_after_its_recorded_use(self) -> None:
        now = time.time()
        extended = self.seed("01", "idle", created=now - 7200, last_use=now - 3600,
                             raw={"archiveAfter": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(now - 30 + 3600))})
        unknown = self.seed("02", "idle", created=now - 7200, last_use=now - 3600, raw={"archiveAfter": None})
        r = self.cargo_lane("pool", "reap")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.boat_calls("stop"), [])
        self.assertIn("extended after its last use", r.stderr)
        self.assertIn("no auto-stop time", r.stderr)
        self.assertTrue(extended and unknown)

    def test_a_failed_recheck_never_authorizes_a_delete(self) -> None:
        now = time.time()
        self.seed("01", "stopped", created=now - 30 * 86400, stopped=now - 86400)
        r = self.cargo_lane("pool", "reap", FAKE_INFO_ERRS="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.boat_calls("delete"), [])

    def test_taking_a_slot_clears_the_reaper_mark(self) -> None:
        self.seed("01", "stopped", created=time.time() - 3600)
        record = self.state / "pool" / "drawbar" / "01.json"
        record.write_text(json.dumps({**json.loads(record.read_text()), "reaped": int(time.time()) - 60}))
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.offloads()[-1]["via"], "resumed")
        self.assertNotIn("reaped", json.loads(record.read_text()))

    def test_the_reaper_acts_only_on_known_timestamps(self) -> None:
        now = time.time()
        day = 86400.0
        self.seed("01", "stopped", stopped=now - 60, raw={"createdAt": None})
        offset = self.seed("02", "stopped", stopped=now - 60, raw={
            "createdAt": time.strftime("%Y-%m-%dT%H:%M:%S+00:00", time.gmtime(now - 8 * day))})
        self.seed("03", "running", raw={"createdAt": None})
        r = self.cargo_lane("pool", "reap")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.boat_calls("delete"), [f"delete {offset} --yes --json"])
        self.assertEqual(self.boat_calls("stop"), [])

    def test_the_reaper_treats_a_blank_list_as_unreadable(self) -> None:
        self.seed("01", "running", created=time.time() - 60)
        r = self.cargo_lane("pool", "reap", FAKE_LIST_EMPTY="1")
        self.assertEqual(r.returncode, 1)
        self.assertTrue((self.state / "pool" / "drawbar" / "01.json").exists())

    def test_the_reaper_rechecks_a_slot_before_it_acts(self) -> None:
        now = time.time()
        idle = self.seed("01", "running", created=now - 3600, last_use=now - 3600)
        old = self.seed("02", "stopped", created=now - 30 * 86400, stopped=now - 86400)
        r = self.cargo_lane("pool", "reap", FAKE_RENAMED=f"{idle} {old}")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.boat_calls("stop") + self.boat_calls("delete"), [])
        self.assertIn("changed since the list", r.stderr)

    def test_a_slot_replaced_after_the_list_is_left_to_its_new_owner(self) -> None:
        old = self.seed("01", "stopped", created=time.time() - 3600)
        record = self.state / "pool" / "drawbar" / "01.json"
        record.write_text(json.dumps({"id": "bx_replacement", "slug": "OttoOps/drawbar", "retire": True,
                                      "lastUse": int(time.time()) + 600}))
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertNotIn(f"resume {old} --ttl 7200 --json", self.boat_calls("resume"))
        self.assertEqual(json.loads(record.read_text())["id"], "bx_replacement")
        self.assertTrue(json.loads(record.read_text())["retire"])
        self.assertEqual(self.offloads()[-1]["sandbox"], "pool-cargo-drawbar-02")

    def test_pool_status_lists_slots_and_todays_starts(self) -> None:
        now = time.time()
        self.seed("01", "idle", created=now - 3600, last_use=now - 125)
        self.seed("02", "stopped", created=now - 7200, stopped=now - 600)
        self.hold("02")
        self.seed("", "running", name="pool-any-c900edac-01")
        (self.state / "pool" / "drawbar" / "03.json").write_text(json.dumps({"id": "bx_gone"}))
        (self.log / "starts.used").write_text("7\n")
        r = self.cargo_lane("pool", "status")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("boat starts today: 7 used, 493 left (pool_start_reserve=60)", r.stdout)
        lines = {line.split()[0]: line for line in r.stdout.splitlines() if line.startswith("pool-")}
        self.assertEqual(sorted(lines), ["pool-cargo-drawbar-01", "pool-cargo-drawbar-02", "pool-cargo-drawbar-03"])
        self.assertRegex(lines["pool-cargo-drawbar-01"], r"bx_seed01 +idle +free +idle 2m0[5-9]s +last use \d{4}-")
        self.assertRegex(lines["pool-cargo-drawbar-02"], r"stopped +held +idle - +last use -")
        self.assertIn("not in boat list", lines["pool-cargo-drawbar-03"])

    def test_a_blank_or_bad_retirement_period_keeps_the_default(self) -> None:
        now = time.time()
        self.seed("01", "stopped", created=now - 3600, stopped=now - 60)
        for value in ("", "soon", "-1", "0", "9999999999999999999"):
            with self.subTest(pool_retire_age=value):
                self.set_config(offload="always", offload_repos="OttoOps/drawbar", pool="auto",
                                pool_retire_age=value, pool_stopped_retire=value, pool_hot_idle="",
                                pool_ttl="x", pool_wait="1e3", pool_start_reserve=" ")
                r = self.cargo_lane("pool", "status")
                self.assertIn("hot idle 180 s  retire after 1d00h, or 10m00s stopped", r.stdout)
                self.assertIn("pool_start_reserve=60", r.stdout)
                self.assertIn(f"pool_retire_age needs a whole number of at least 1, not '{value}'", r.stderr)
                self.assertIn(f"pool_stopped_retire needs a whole number of at least 1, not '{value}'",
                              r.stderr)
                self.assertIn("pool_ttl needs a whole number", r.stderr)
                r = self.cargo_lane("pool", "reap")
                self.assertEqual(r.returncode, 0, r.stderr)
                self.assertEqual(self.boat_calls("delete"), [])
                self.assertIn("pool-cargo-drawbar-01", self.boxes())

    def test_a_retirement_period_with_a_leading_zero_is_decimal(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar", pool="auto", pool_retire_age="0900")
        now = time.time()
        self.seed("01", "stopped", created=now - 800, stopped=now - 60)
        r = self.cargo_lane("pool", "reap")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.boat_calls("delete"), [])
        self.assertIn("pool-cargo-drawbar-01", self.boxes())

    def test_a_bad_pool_max_entry_keeps_the_default_size(self) -> None:
        for value in ("OttoOps/drawbar:", "OttoOps/drawbar:-1", "OttoOps/drawbar:x 1"):
            with self.subTest(pool_max=value):
                self.set_config(offload="always", offload_repos="OttoOps/drawbar", pool="auto", pool_wait="0",
                                pool_max=value)
                (self.log / "boxes").mkdir(exist_ok=True)
                for f in (self.log / "boxes").glob("bx_*"):
                    f.unlink()
                shutil.rmtree(self.state / "pool", ignore_errors=True)
                for nn in range(1, 9):
                    self.seed(f"{nn:02d}", "running")
                r = self.cargo("test", CLAUDECODE="1")
                self.assertEqual(r.returncode, 0, r.stderr)
                self.assertIn("ignoring pool_max entry", r.stderr)
                self.assertEqual(self.boat_calls("delete"), [])
                self.assertEqual(len(self.boxes()), 8)
                self.assertEqual(self.offloads()[-1]["via"], "running")

    def test_each_pool_run_logs_its_slot_path_and_timings(self) -> None:
        for _ in range(2):
            r = self.cargo("test", CLAUDECODE="1", FAKE_REMOTE_EXIT="101")
            self.assertEqual(r.returncode, 101, r.stderr)
        first, second = self.assert_runs_complete()
        self.assertEqual((first["where"], first["path"], first["snapshot"], first["sandbox"]),
                         ("boat", "golden", "golden-drawbar", "pool-cargo-drawbar-01"))
        self.assertEqual((second["where"], second["path"]), ("boat", "running"))
        for run in (first, second):
            self.assertEqual((run["cmd"], run["outcome"], run["exit"]), ("test", "test-failure", 101))
            self.assertNotIn("stderr_tail", run)
            self.assertNotIn("slot_start", run)
            self.assertGreaterEqual(run["ready_ms"], 0)
            self.assertGreaterEqual(run["cargo_ms"], 0)
        offloads = self.offloads()
        self.assertEqual([d["run"] for d in offloads], [first["run"], second["run"]])

    def test_a_resumed_slot_is_logged_as_resumed(self) -> None:
        self.seed("01", "stopped")
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        (run,) = self.assert_runs_complete()
        self.assertEqual((run["where"], run["path"], run["outcome"]), ("boat", "resumed", "ok"))
        self.assertNotIn("snapshot", run)

    def record_starts(self, resumed: int, golden: int, *, resumed_ms: int = 120_000, golden_ms: int = 40_000,
                      age: float = 3600, repo: str = "drawbar") -> None:
        self.state.mkdir(parents=True, exist_ok=True)
        t = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() - age))
        with open(self.state / "runs.jsonl", "a") as f:
            for i, (path, ms) in enumerate([("resumed", resumed_ms)] * resumed + [("golden", golden_ms)] * golden):
                f.write(json.dumps({"t": t, "run": f"seeded-{path}-{i}-{repo}-{age}", "cmd": "test", "outcome": "done",
                                    "exit": 0, "where": "boat", "path": path,
                                    "sandbox": f"pool-cargo-{repo}-0{i % 9 + 1}", "ready_ms": ms + i,
                                    "cargo_ms": 1000}) + "\n")

    def test_a_slower_resume_creates_from_golden_in_a_free_slot(self) -> None:
        seeded = self.seed("01", "stopped")
        self.record_starts(5, 5)
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("creating from golden instead of resuming", r.stderr)
        self.assertEqual(self.boat_calls("resume"), [])
        (new,) = self.boat_calls("new")
        self.assertIn("--from golden-drawbar", new)
        self.assertIn("--name pool-cargo-drawbar-02", new)
        self.assertEqual(self.boxes()["pool-cargo-drawbar-01"]["id"], seeded)
        self.assertEqual(self.boxes()["pool-cargo-drawbar-01"]["state"], "stopped")
        offload = self.offloads()[-1]
        self.assertEqual((offload["sandbox"], offload["via"], offload["start"]), ("pool-cargo-drawbar-02", "created", True))
        check = offload["resume_check"]
        self.assertEqual((check["choice"], check["reason"], check["resumed_runs"], check["golden_runs"]),
                         ("golden", "resumes slower", 5, 5))
        self.assertEqual((check["resumed_p50_ms"], check["golden_p50_ms"], check["hours"]), (120_002, 40_007, 168))
        run = self.runs()[-1]
        self.assertEqual((run["path"], run["resume_check"]), ("golden", check))

    def test_a_pool_of_stopped_slots_replaces_the_least_recently_used(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar", pool="auto", pool_wait="0",
                        pool_max="OttoOps/drawbar:2")
        now = time.time()
        recent = self.seed("01", "stopped", last_use=now - 100)
        oldest = self.seed("02", "stopped", last_use=now - 1000)
        self.record_starts(6, 5)
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.boat_calls("resume"), [])
        self.assertEqual(self.boat_calls("delete"), [f"delete {oldest} --yes --json"])
        (new,) = self.boat_calls("new")
        self.assertIn("--name pool-cargo-drawbar-02 --json", new)
        self.assertIn("--from golden-drawbar", new)
        self.assertEqual(self.boxes()["pool-cargo-drawbar-01"]["id"], recent)
        self.assertNotEqual(self.boxes()["pool-cargo-drawbar-02"]["id"], oldest)
        self.assertEqual((self.log / "starts.used").read_text().strip(), "1")
        offload = self.offloads()[-1]
        self.assertEqual((offload["sandbox"], offload["via"], offload["resume_check"]["choice"]),
                         ("pool-cargo-drawbar-02", "created", "golden"))
        record = json.loads((self.state / "pool" / "drawbar" / "02.json").read_text())
        self.assertEqual(record["id"], self.boxes()["pool-cargo-drawbar-02"]["id"])
        self.assertNotIn("retire", record)

    def test_a_full_pool_of_slots_marked_for_deletion_creates_in_a_freed_number(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar", pool="auto", pool_wait="0",
                        pool_max="OttoOps/drawbar:2")
        retired = self.seed("01", "stopped")
        record = self.state / "pool" / "drawbar" / "01.json"
        record.write_text(json.dumps({**json.loads(record.read_text()), "retire": True}))
        foreign = self.seed("02", "stopped")
        record = self.state / "pool" / "drawbar" / "02.json"
        record.write_text(json.dumps({**json.loads(record.read_text()), "slug": "acme/widgets"}))
        self.record_starts(5, 5)
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("ran on boat", r.stdout)
        self.assertEqual(self.calls("cargo"), [])
        self.assertEqual(self.boat_calls("resume"), [])
        self.assertEqual(sorted(self.boat_calls("delete")), sorted([f"delete {retired} --yes --json", f"delete {foreign} --yes --json"]))
        (new,) = self.boat_calls("new")
        self.assertIn("--from golden-drawbar", new)
        offload = self.offloads()[-1]
        self.assertEqual((offload["via"], offload["resume_check"]["choice"]), ("created", "golden"))

    def test_a_failed_replacement_delete_resumes_the_slot(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar", pool="auto", pool_wait="0",
                        pool_max="OttoOps/drawbar:1")
        seeded = self.seed("01", "stopped")
        self.record_starts(5, 5)
        r = self.cargo("test", CLAUDECODE="1", FAKE_DELETE_FAILS="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("resuming it instead", r.stderr)
        self.assertEqual(self.calls("cargo"), [])
        self.assertEqual(self.boat_calls("delete"), [f"delete {seeded} --yes --json"])
        self.assertEqual(self.boat_calls("resume"), [f"resume {seeded} --ttl 7200 --json"])
        self.assertEqual(self.boat_calls("new"), [])
        offload = self.offloads()[-1]
        self.assertEqual((offload["sandbox"], offload["via"], offload["resume_check"]["choice"]),
                         ("pool-cargo-drawbar-01", "resumed", "golden"))
        record = json.loads((self.state / "pool" / "drawbar" / "01.json").read_text())
        self.assertEqual(record["id"], seeded)
        self.assertNotIn("retire", record)

    def test_too_few_or_faster_resumes_keep_resuming(self) -> None:
        cases = {
            "too few resumes": (dict(resumed=4, golden=9), {}, "fewer than 5 runs of each"),
            "too few creates": (dict(resumed=9, golden=4), {}, "fewer than 5 runs of each"),
            "resumes faster": (dict(resumed=5, golden=5, resumed_ms=30_000), {}, "resumes not slower"),
            "resumes as fast": (dict(resumed=5, golden=5, resumed_ms=40_000), {}, "resumes not slower"),
            "outside the window": (dict(resumed=5, golden=5, age=169 * 3600), {}, "fewer than 5 runs of each"),
            "another repository": (dict(resumed=5, golden=5, repo="inspan"), {}, "fewer than 5 runs of each"),
            "no golden snapshot": (dict(resumed=5, golden=5), {"FAKE_NO_GOLDEN": "1"}, "no golden snapshot"),
        }
        for name, (records, env, reason) in cases.items():
            with self.subTest(name):
                shutil.rmtree(self.log / "boxes", ignore_errors=True)
                shutil.rmtree(self.state, ignore_errors=True)
                (self.log / "boat.calls").unlink(missing_ok=True)
                seeded = self.seed("01", "stopped")
                self.record_starts(**records)
                r = self.cargo("test", CLAUDECODE="1", **env)
                self.assertEqual(r.returncode, 0, r.stderr)
                self.assertEqual(self.boat_calls("resume"), [f"resume {seeded} --ttl 7200 --json"])
                self.assertEqual(self.boat_calls("new") + self.boat_calls("delete"), [])
                offload = self.offloads()[-1]
                self.assertEqual((offload["via"], offload["resume_check"]["choice"], offload["resume_check"]["reason"]),
                                 ("resumed", "resume", reason))
                self.assertEqual(self.runs()[-1]["resume_check"], offload["resume_check"])

    def test_a_zero_window_turns_the_comparison_off(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar", pool="auto", pool_wait="0",
                        pool_resume_window_hours="0")
        seeded = self.seed("01", "stopped")
        self.record_starts(5, 5)
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.boat_calls("resume"), [f"resume {seeded} --ttl 7200 --json"])
        self.assertNotIn("resume_check", self.offloads()[-1])
        self.assertNotIn("resume_check", self.runs()[-1])

    def test_golden_first_keeps_the_start_reserve(self) -> None:
        for size in ("1", "2"):
            with self.subTest(pool_max=size):
                self.set_config(offload="always", offload_repos="OttoOps/drawbar", pool="auto", pool_wait="0",
                                pool_max=f"OttoOps/drawbar:{size}")
                shutil.rmtree(self.log / "boxes", ignore_errors=True)
                shutil.rmtree(self.state, ignore_errors=True)
                (self.log / "boat.calls").unlink(missing_ok=True)
                (self.log / "cargo.calls").unlink(missing_ok=True)
                seeded = self.seed("01", "stopped")
                self.record_starts(5, 5)
                r = self.cargo("test", CLAUDECODE="1", FAKE_STARTS_LEFT="60")
                self.assertEqual(r.returncode, 0, r.stderr)
                self.assertEqual(self.calls("cargo"), ["test"])
                self.assertEqual(self.boat_calls("resume") + self.boat_calls("new") + self.boat_calls("delete"), [])
                self.assertEqual(self.boxes()["pool-cargo-drawbar-01"]["id"], seeded)
                self.assertIn("no free boat start (60 left today, pool_start_reserve=60)", self.decisions()[-1]["reason"])

    def test_an_unreadable_result_is_logged_with_the_local_fallback(self) -> None:
        self.seed("01", "running")
        r = self.cargo("test", CLAUDECODE="1", FAKE_EXEC_REJECT="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        (run,) = self.assert_runs_complete()
        self.assertEqual((run["where"], run["path"], run["outcome"], run["exit"]), ("local", "local", "ok", 0))
        self.assertIn("cargo's result could not be read", run["boat_failure"])
        self.assertNotIn("sandbox", run)
        self.assertNotIn("snapshot", run)

    def test_a_failure_to_pack_is_logged_with_the_local_fallback(self) -> None:
        write_exe(self.fake / "tar", "#!/usr/bin/env bash\nexit 1\n")
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        (run,) = self.assert_runs_complete()
        self.assertEqual(run["where"], "local")
        self.assertIn("could not pack", run["boat_failure"])

    def test_cancelling_a_pool_run_writes_its_completion(self) -> None:
        run = subprocess.Popen(["cargo", "test"], cwd=self.repo, env=self.env(CLAUDECODE="1", FAKE_HOLD="30"),
                               stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        try:
            deadline = time.monotonic() + 20
            while time.monotonic() < deadline and not list(self.log.glob("home-*/.cargo-lane/runs/*")):
                time.sleep(0.1)
            time.sleep(0.3)
            run.terminate()
            run.wait(timeout=20)
        finally:
            run.kill()
            run.communicate()
        (done,) = self.assert_runs_complete()
        self.assertEqual((done["outcome"], done["signal"], done["where"], done["path"]),
                         ("cancelled", "TERM", "boat", "golden"))
        self.assertEqual(done["exit"], 130)
        self.assertEqual(self.calls("cargo"), [])

    def test_a_direct_boat_cargo_run_logs_its_completion(self) -> None:
        r = subprocess.run(["boat-cargo", "--", "test", "--locked"], cwd=self.repo, env=self.env(),
                           capture_output=True, text=True, timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        (run,) = self.assert_runs_complete()
        self.assertEqual((run["cmd"], run["where"], run["path"]), ("test", "boat", "golden"))

    def test_status_shows_the_boat_starts_left(self) -> None:
        (self.log / "starts.used").write_text("7\n")
        r = self.cargo_lane("status", FAKE_HOUR_LEFT="40")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("boat starts left: 493 today, 40 this hour, 10 this minute; 433 before pool_start_reserve=60",
                      r.stdout)

    def test_pool_status_reports_an_unreadable_list(self) -> None:
        r = self.cargo_lane("pool", "status", FAKE_LIST_BAD="1")
        self.assertEqual(r.returncode, 1)
        self.assertIn("slots: unknown", r.stdout)

    def test_enospc_inside_a_slot_records_infra_stderr_and_disk_pct(self) -> None:
        write_exe(self.fake / "df", '#!/usr/bin/env bash\nprintf "Use%%\\n %s%%\\n" "${FAKE_DF:-10}"\n')
        fake_gh = "gh" + "p_" + "1234567890abcdefghij1234567890abcd"
        err = (
            "compiling drawbar v0.1.0\n"
            "Authorization: Bearer supersecretvalue123456\n"
            f"token={fake_gh}\n"
            "url=https://alice:hunter2@example.com/repo\n"
            "error: failed to write target/debug/deps/lib.rlib: No space left on device (os error 28)\n"
        )
        r = self.cargo("test", CLAUDECODE="1", FAKE_REMOTE_EXIT="101", FAKE_REMOTE_STDERR=err,
                       FAKE_DF="65", FAKE_DF_END="99")
        self.assertEqual(r.returncode, 101, r.stderr)
        (run,) = self.assert_runs_complete()
        self.assertEqual((run["where"], run["sandbox"], run["outcome"], run["infra_reason"], run["exit"]),
                         ("boat", "pool-cargo-drawbar-01", "infra", "enospc", 101))
        self.assertIn("No space left on device", run["stderr_tail"])
        self.assertNotIn("supersecretvalue123456", run["stderr_tail"])
        self.assertNotIn(fake_gh[:14], run["stderr_tail"])
        self.assertNotIn("hunter2", run["stderr_tail"])
        self.assertIn("[REDACTED]", run["stderr_tail"])
        self.assertEqual(run["slot_start"]["disk_pct"], 65)
        self.assertEqual(run["slot_end"]["disk_pct"], 99)
        self.assertIsInstance(run["slot_start"]["mem_pct"], int)
        self.assertIsInstance(run["slot_end"]["mem_pct"], int)

    def test_oom_and_signal_inside_a_slot_record_infra(self) -> None:
        cases = (
            ("sigkill exit", "137", "Killed\n", "oom-or-sigkill"),
            ("rustc sigkill", "101", "error: could not compile `app` (signal: 9, SIGKILL: kill)\n", "oom"),
            ("sigsegv", "139", "Segmentation fault\n", "signal"),
        )
        for name, code, err, reason in cases:
            with self.subTest(name):
                r = self.cargo("test", CLAUDECODE="1", FAKE_REMOTE_EXIT=code, FAKE_REMOTE_STDERR=err)
                self.assertEqual(r.returncode, int(code), r.stderr)
                run = self.runs()[-1]
                self.assertEqual((run["outcome"], run["infra_reason"], run["exit"]), ("infra", reason, int(code)))
                self.assertIn("stderr_tail", run)
                self.assertIn("disk_pct", run["slot_start"])
                self.assertIn("disk_pct", run["slot_end"])
        self.assert_runs_complete()

    def test_sync_enospc_on_direct_boat_cargo_records_infra_and_disk_pct(self) -> None:
        write_exe(self.fake / "df", '#!/usr/bin/env bash\nprintf "Use%%\\n %s%%\\n" "${FAKE_DF:-10}"\n')
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        write_exe(self.fake / "sha256sum", '#!/usr/bin/env bash\necho "sha256sum: write error: No space left on device" >&2\nexit 1\n')
        r = subprocess.run(["boat-cargo", "--", "test"], cwd=self.repo,
                           env=self.env(FAKE_DF="95"), capture_output=True, text=True, timeout=60)
        self.assertEqual(r.returncode, 75, r.stderr)
        run = self.runs()[-1]
        self.assertEqual((run["outcome"], run["infra_reason"], run["where"], run["sandbox"]),
                         ("infra", "enospc", "boat", "pool-cargo-drawbar-01"))
        self.assertIn("No space left on device", run["stderr_tail"])
        self.assertEqual(run["slot_start"]["disk_pct"], 95)
        self.assertEqual(run["slot_end"]["disk_pct"], 95)

    def test_stderr_tail_is_bounded_and_strips_pem_keys_and_ansi(self) -> None:
        body = "".join(f"line {i:03d}: " + ("x" * 120) + "\n" for i in range(60))
        pem_head = "-----" + "BEGIN TEST PRIVATE KEY" + "-----"
        pem_tail = "-----" + "END TEST PRIVATE KEY" + "-----"
        fake_api = "sk-" + "ant-" + "1234567890abcdefghijklmnop"
        err = (
            body
            + f"\x1b[31m{pem_head}\n"
            + "synthetic-key-material-line-should-vanish\n"
            + f"{pem_tail}\x1b[0m\n"
            + f"API_KEY={fake_api}\r"
            + "error: No space left on device (os error 28)\n"
        )
        r = self.cargo("test", CLAUDECODE="1", FAKE_REMOTE_EXIT="101", FAKE_REMOTE_STDERR=err)
        self.assertEqual(r.returncode, 101, r.stderr)
        (run,) = self.assert_runs_complete()
        self.assertEqual(run["outcome"], "infra")
        tail = run["stderr_tail"]
        self.assertLessEqual(len(tail.encode("utf-8")), 4096)
        self.assertLessEqual(len(tail.splitlines()), 40)
        self.assertNotIn("synthetic-key-material", tail)
        self.assertNotIn(fake_api[:14], tail)
        self.assertNotIn("\x1b", tail)
        self.assertIn("[REDACTED PRIVATE KEY]", tail)
        self.assertIn("No space left on device", tail)

    def test_transport_strings_in_test_stderr_and_recovered_zero_do_not_mark_infra(self) -> None:
        r = self.cargo("test", CLAUDECODE="1", FAKE_REMOTE_EXIT="101",
                       FAKE_REMOTE_STDERR="test net::reset ... FAILED: Connection reset by peer\nBroken pipe\n")
        self.assertEqual(r.returncode, 101, r.stderr)
        r_ok = self.cargo("test", CLAUDECODE="1", FAKE_EXEC_LOSES="1", FAKE_REMOTE_EXIT="0",
                          FAKE_BOAT_STDERR="Connection reset by peer\n")
        self.assertEqual(r_ok.returncode, 0, r_ok.stderr)
        first, second = self.assert_runs_complete()
        self.assertEqual((first["outcome"], first["exit"]), ("test-failure", 101))
        self.assertNotIn("infra_reason", first)
        self.assertNotIn("stderr_tail", first)
        self.assertEqual((second["outcome"], second["exit"]), ("ok", 0))
        self.assertNotIn("infra_reason", second)
        self.assertNotIn("stderr_tail", second)


@unittest.skipUnless(shutil.which("jq") and shutil.which("flock"), "needs jq and flock")
class CargoLaneRunLogTest(LaneHarness):
    def test_a_local_run_logs_where_it_ran_and_how_it_ended(self) -> None:
        r = self.cargo("test", FAKE_EXIT="101")
        self.assertEqual(r.returncode, 101, r.stderr)
        (run,) = self.assert_runs_complete()
        self.assertEqual((run["cmd"], run["outcome"], run["exit"], run["where"], run["path"]),
                         ("test", "test-failure", 101, "local", "local"))
        self.assertEqual(run["run"], self.decisions()[-1]["run"])
        self.assertIsInstance(run["ready_ms"], int)
        self.assertIsInstance(run["cargo_ms"], int)

    def test_a_one_shot_boat_run_logs_its_path(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar")
        r = self.cargo("test", CLAUDECODE="1", FAKE_REMOTE_EXIT="101")
        self.assertEqual(r.returncode, 101, r.stderr)
        (run,) = self.assert_runs_complete()
        self.assertEqual((run["where"], run["path"], run["snapshot"], run["exit"]), ("boat", "one-shot", "rust-base", 101))

    def test_no_starts_left_is_logged_with_the_local_run(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar")
        r = self.cargo("test", CLAUDECODE="1", FAKE_BOAT_NO_STARTS="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        (run,) = self.assert_runs_complete()
        self.assertEqual((run["where"], run["outcome"]), ("local", "ok"))
        self.assertEqual(run["boat_failure"], "boat has no sandbox starts left until 2026-12-04T22:56:19Z")

    def test_a_one_shot_exec_that_never_started_cargo_is_an_error(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar")
        r = self.cargo("test", CLAUDECODE="1", FAKE_REMOTE_EXIT="255", FAKE_NOT_STARTED="1")
        self.assertEqual(r.returncode, 255, r.stderr)
        (run,) = self.assert_runs_complete()
        self.assertEqual((run["outcome"], run["where"], run["path"], run["ready_ms"], run["cargo_ms"]),
                         ("infra", "boat", "one-shot", None, None))
        r = self.cargo("test", CLAUDECODE="1", FAKE_REMOTE_EXIT="101")
        self.assertEqual((self.runs()[-1]["outcome"], self.runs()[-1]["exit"]), ("test-failure", 101))

    def test_a_mutants_run_boat_cannot_start_keeps_the_reason(self) -> None:
        r = self.cargo("mutants", FAKE_MUTANTS="100", FAKE_BOAT_NO_STARTS="1")
        self.assertEqual(r.returncode, 2, r.stderr)
        (run,) = self.assert_runs_complete()
        self.assertEqual((run["where"], run["outcome"]), ("local", "test-failure"))
        self.assertEqual(run["boat_failure"], "boat has no sandbox starts left until 2026-12-04T22:56:19Z")

    def test_a_completion_that_cannot_be_written_is_kept_for_later(self) -> None:
        self.state.mkdir(parents=True)
        (self.state / "runs.jsonl").mkdir()
        r = self.cargo("test", FAKE_EXIT="101")
        self.assertEqual(r.returncode, 101, r.stderr)
        (left,) = list((self.state / "runs.d").glob("*"))
        self.assertTrue(left.name.endswith(".final.101.none"), left.name)
        (self.state / "runs.jsonl").rmdir()
        abandoned = self.state / "runs.d" / "999999999-7.done.999999999"
        abandoned.write_text('owner\t999999999\nt0\t1\ncmd\t"test"\n')
        r = subprocess.run(["cargo-lane", "status"], cwd=self.tmp, env=self.env(), capture_output=True, text=True,
                           timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        runs = {run["run"]: run for run in self.runs()}
        self.assertEqual(list((self.state / "runs.d").glob("*")), [])
        run_id = left.name.split(".")[0]
        self.assertEqual((runs[run_id]["outcome"], runs[run_id]["exit"]), ("test-failure", 101))
        self.assertEqual(self.decisions()[-1]["run"], run_id)
        self.assertEqual(len(self.runs()), 2)
        self.assertEqual((runs["999999999-7"]["outcome"], runs["999999999-7"]["exit"]), ("infra", None))

    def test_a_claim_left_after_its_record_is_not_replayed(self) -> None:
        r = self.cargo("test")
        self.assertEqual(r.returncode, 0, r.stderr)
        (run,) = self.runs()
        (self.state / "runs.d" / f"{run['run']}.done.999999999").write_text('owner\t1\nt0\t1\ncmd\t"test"\n')
        r = subprocess.run(["cargo-lane", "status"], cwd=self.tmp, env=self.env(), capture_output=True, text=True,
                           timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.assert_runs_complete(), [run])

    def test_a_torn_record_does_not_count_as_written(self) -> None:
        pending = self.state / "runs.d"
        pending.mkdir(parents=True)
        (self.state / "runs.jsonl").write_text('{"t":"x","pid":1,"cwd":"/w","run":"999999999-9","cmd":"te')
        (pending / "999999999-9.done.999999999").write_text(
            'owner\t999999999\nt0\t1\ncmd\t"test"\nwhere\t"local"\npath\t"local"\ncargo_start\t5\ncargo_end\t9\n'
        )
        r = subprocess.run(["cargo-lane", "status"], cwd=self.tmp, env=self.env(), capture_output=True, text=True,
                           timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        lines = (self.state / "runs.jsonl").read_text().splitlines()
        self.assertEqual(len(lines), 2)
        run = json.loads(lines[-1])
        self.assertRegex(r.stdout, r"local/local +1 runs")
        self.assertEqual((run["run"], run["where"], run["ready_ms"], run["cargo_ms"]), ("999999999-9", "local", 4, 4))
        self.assertEqual(list(pending.glob("*")), [])

    def test_a_state_directory_named_like_a_claim_keeps_the_run_id(self) -> None:
        self.state = self.tmp / "segment.done.name" / "state"
        r = self.cargo("test", CARGO_LANE_STATE=str(self.state))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assert_runs_complete()

    def test_a_pool_off_boat_failure_falls_back_with_its_reason(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar")
        r = self.cargo("test", CLAUDECODE="1", FAKE_BOAT_NEW_FAILS="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        (run,) = self.assert_runs_complete()
        self.assertEqual((run["where"], run["path"]), ("local", "local"))
        self.assertEqual(run["boat_failure"], "could not start a sandbox")
        self.assertNotIn("snapshot", run)

    def test_a_run_that_finds_no_slot_is_logged_as_busy(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar", local_slots="1", local_slot_wait="0")
        self.state.mkdir(parents=True, exist_ok=True)
        held = os.open(self.state / "local-slot.1.lock", os.O_WRONLY | os.O_CREAT)
        fcntl.flock(held, fcntl.LOCK_EX)
        try:
            r = self.cargo("test", CLAUDECODE="1", FAKE_BOAT_NO_STARTS="1")
        finally:
            os.close(held)
        self.assertEqual(r.returncode, 75, r.stderr)
        (run,) = self.assert_runs_complete()
        self.assertEqual((run["outcome"], run["exit"], run["ready_ms"], run["cargo_ms"]), ("busy", 75, None, None))
        self.assertNotIn("where", run)

    def test_cancelling_a_local_run_writes_its_completion(self) -> None:
        pidfile = self.log / "cargo.pid"
        write_exe(self.fake / "cargo", "#!/usr/bin/env bash\necho $$ > \"$FAKE_LOG/cargo.pid\"\nexec sleep 30\n")
        for sig, name, code in ((signal.SIGTERM, "TERM", 143), (signal.SIGINT, "INT", 130), (signal.SIGHUP, "HUP", 129)):
            with self.subTest(signal=name):
                pidfile.unlink(missing_ok=True)
                run = subprocess.Popen(["cargo", "test"], cwd=self.repo, env=self.env(),
                                       stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
                try:
                    deadline = time.monotonic() + 20
                    while not pidfile.exists() and time.monotonic() < deadline:
                        time.sleep(0.05)
                    child = int(pidfile.read_text())
                    run.send_signal(sig)
                    run.wait(timeout=10)
                    self.assertFalse(Path(f"/proc/{child}").exists(), "cargo outlived its cancelled wrapper")
                finally:
                    run.kill()
                    run.communicate()
                self.assertEqual((self.runs()[-1]["outcome"], self.runs()[-1]["signal"], self.runs()[-1]["exit"]),
                                 ("cancelled", name, code))
        self.assert_runs_complete()

    def test_mutants_runs_log_their_outcome(self) -> None:
        write_exe(self.lane / "bin" / "mutants-remote", FAKE_MUTANTS_REMOTE)
        self.assertEqual(self.cargo("mutants", "--file", "src/lib.rs").returncode, 2)
        self.assertEqual(self.cargo("mutants", "--file", "src/lib.rs").returncode, 2)
        self.assertEqual(self.cargo("mutants", FAKE_MUTANTS="100").returncode, 2)
        self.assertEqual(self.cargo("mutants", FAKE_MUTANTS="100", FAKE_REMOTE_EXIT="75", CARGO_LANE_FORCE="1").returncode, 2)
        self.set_config(mutants_seconds_per_mutant="drawbar=45")
        self.assertEqual(self.cargo("mutants", FAKE_MUTANTS="2000", CARGO_LANE_FORCE="1").returncode, 75)
        runs = self.assert_runs_complete()
        self.assertEqual([(r["outcome"], r.get("where"), r.get("path"), r["exit"]) for r in runs], [
            ("test-failure", "local", "local", 2),
            ("cached", "cache", "cache", 2),
            ("test-failure", "boat", "shards", 2),
            ("test-failure", "local", "local", 2),
            ("refused", None, None, 75),
        ])
        self.assertEqual(runs[3]["boat_failure"], "boat run failed before grading")

    def test_sharded_mutants_time_cargo_from_the_first_shard(self) -> None:
        r = self.cargo("mutants", FAKE_MUTANTS="100", FAKE_GH_OK="1", FAKE_NEW_SLEEP="1")
        self.assertEqual(r.returncode, 2, r.stderr)
        (run,) = self.assert_runs_complete()
        self.assertEqual((run["outcome"], run["where"], run["path"]), ("test-failure", "boat", "shards"))
        self.assertGreaterEqual(run["ready_ms"], 1000)

    def test_sharded_mutants_keep_the_exact_boat_failure(self) -> None:
        write_exe(self.fake / "tar", "#!/usr/bin/env bash\nexit 1\n")
        r = self.cargo("mutants", FAKE_MUTANTS="100")
        self.assertEqual(r.returncode, 2, r.stderr)
        (run,) = self.assert_runs_complete()
        self.assertEqual((run["where"], run["path"]), ("local", "local"))
        self.assertIn("could not pack", run["boat_failure"])

    def test_only_the_run_owner_opens_its_facts_file(self) -> None:
        self.state.mkdir(parents=True)
        script = f'. {self.lane}/lib/common.sh; cl_run_note where \'"boat"\''
        env = self.env(CARGO_LANE_RUN_ID="1-1", CARGO_LANE_RUN_PID="1", CARGO_LANE_RUN_T0="0")
        subprocess.run(["bash", "-c", script], env=env, check=True)
        self.assertFalse((self.state / "runs.d" / "1-1").exists())

    def test_cancelling_a_one_shot_run_does_not_wait_for_boat_exec(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar")
        run = subprocess.Popen(["cargo", "test"], cwd=self.repo, env=self.env(CLAUDECODE="1", FAKE_EXEC_HOLD="30"),
                               stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        try:
            deadline = time.monotonic() + 20
            while time.monotonic() < deadline and not (self.log / "exec.held").exists():
                time.sleep(0.05)
            started = time.monotonic()
            run.terminate()
            run.wait(timeout=10)
            self.assertLess(time.monotonic() - started, 5)
        finally:
            run.kill()
            run.communicate()
        (done,) = self.assert_runs_complete()
        self.assertEqual((done["outcome"], done["signal"], done["path"]), ("cancelled", "TERM", "one-shot"))
        self.assertIn("list --all --json", self.calls("boat"))

    def test_a_scope_that_cannot_start_cargo_is_an_error(self) -> None:
        r = self.cargo("test", FAKE_SYSTEMD_DOWN="1")
        self.assertEqual(r.returncode, 1, r.stderr)
        self.assertEqual(self.calls("cargo"), [])
        (run,) = self.assert_runs_complete()
        self.assertEqual((run["outcome"], run["where"], run["ready_ms"], run["cargo_ms"]), ("infra", "local", None, None))

    def test_scoped_run_marker_reaches_cargo_unexpanded(self) -> None:
        r = self.cargo("test")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["test"])
        (run,) = self.assert_runs_complete()
        self.assertEqual(run["outcome"], "ok")
        self.assertIsNotNone(run["ready_ms"])
        self.assertIsNotNone(run["cargo_ms"])
        self.assertIn("--expand-environment=no", self.calls("systemd-run")[-1])
        self.assertIn("EPOCHREALTIME", self.calls("systemd-run")[-1])

    def test_scoped_run_marker_on_systemd_without_expansion_flag(self) -> None:
        r = self.cargo("test", FAKE_SYSTEMD_OLD="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertNotIn("--expand-environment", self.calls("systemd-run")[-1])
        self.assertEqual(self.calls("cargo"), ["test"])
        (run,) = self.assert_runs_complete()
        self.assertIsNotNone(run["ready_ms"])

    def test_local_mutants_lane_keeps_systemd_from_expanding(self) -> None:
        self.cargo("mutants", "--in-diff", "x.diff")
        scope = [c for c in self.calls("systemd-run") if "cargo-lane-mutants-" in c]
        self.assertEqual(len(scope), 1, self.calls("systemd-run"))
        self.assertIn("--expand-environment=no", scope[0])

    def test_status_counts_a_run_killed_before_cargo_started_as_lost(self) -> None:
        dead = subprocess.Popen(["true"])
        dead.wait()
        pending = self.state / "runs.d"
        pending.mkdir(parents=True)
        (pending / f"{dead.pid}-1").write_text(f'owner\t{dead.pid}\nt0\t1000\ncmd\t"test"\ndecisions\ttrue\n')
        r = subprocess.run(["cargo-lane", "status"], cwd=self.tmp, env=self.env(), capture_output=True, text=True,
                           timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        (run,) = self.runs()
        self.assertEqual((run["outcome"], run["ready_ms"]), ("lost", None))

    def test_a_scoped_build_writes_no_run_records(self) -> None:
        r = self.cargo("build")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.decisions(), [])
        self.assertEqual(self.runs(), [])
        self.assertNotIn("CARGO_LANE_RUN_ID", (self.log / "cargo.env").read_text())

    def test_an_unscoped_build_completes_the_run_it_logged(self) -> None:
        runtime = self.tmp / "run"
        runtime.mkdir()
        r = self.cargo("build", CARGO_LANE_SYSTEMD="", XDG_RUNTIME_DIR=str(runtime), FAKE_EXIT="3")
        self.assertEqual(r.returncode, 3, r.stderr)
        (run,) = self.assert_runs_complete()
        self.assertEqual((run["cmd"], run["outcome"], run["exit"], run["where"]), ("build", "test-failure", 3, "local"))

    def test_local_sigkill_records_infra_outcome(self) -> None:
        r = self.cargo("test", FAKE_EXIT="137")
        self.assertEqual(r.returncode, 137, r.stderr)
        (run,) = self.assert_runs_complete()
        self.assertEqual((run["outcome"], run["infra_reason"], run["exit"], run["where"]),
                         ("infra", "oom-or-sigkill", 137, "local"))

    def test_one_shot_upload_failure_preserves_exit_code_and_falls_back(self) -> None:
        self.set_config(offload="always", offload_repos="OttoOps/drawbar")
        remote_home = self.tmp / "oneshot-home"
        remote_home.mkdir()
        fail_tar = self.tmp / "fail-tar"
        fail_tar.mkdir()
        write_exe(fail_tar / "tar", "#!/usr/bin/env bash\necho 'tar: No space left on device' >&2\nexit 2\n")
        write_exe(self.fake / "boat", FAKE_BOAT.replace(
            'cat > "$FAKE_LOG/upload.tar.gz"',
            f'shift 3; PATH="{fail_tar}:/usr/bin:/bin" HOME="{remote_home}" bash -c "$*"',
        ))
        r = self.cargo("test", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls("cargo"), ["test"])
        (run,) = self.assert_runs_complete()
        self.assertEqual((run["where"], run["outcome"]), ("local", "ok"))
        self.assertIn("could not copy the worktree", run["boat_failure"])
        self.assertIn("No space left on device", run["stderr_tail"])
        self.assertIn("disk_pct", run["slot_start"])

    def test_abandoned_record_with_cargo_end_and_null_exit_is_lost(self) -> None:
        dead = subprocess.Popen(["true"])
        dead.wait()
        pending = self.state / "runs.d"
        pending.mkdir(parents=True)
        (pending / f"{dead.pid}-3").write_text(
            f'owner\t{dead.pid}\nt0\t1000\ncmd\t"test"\ncwd\t"/w"\nwhere\t"local"\npath\t"local"\n'
            'cargo_start\t1100\ncargo_end\t2100\n',
            encoding="utf-8",
        )
        r = subprocess.run(["cargo-lane", "status"], cwd=self.tmp, env=self.env(), capture_output=True, text=True,
                           timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        (run,) = self.runs()
        self.assertEqual((run["run"], run["outcome"], run["exit"]), (f"{dead.pid}-3", "lost", None))

    def test_status_counts_a_run_whose_owner_died_as_lost(self) -> None:
        dead = subprocess.Popen(["true"])
        dead.wait()
        pending = self.state / "runs.d"
        pending.mkdir(parents=True)
        (pending / f"{dead.pid}-1").write_text(
            f'owner\t{dead.pid}\nt0\t1000\ncmd\t"test"\ncwd\t"/w"\ndecisions\ttrue\nwhere\t"boat"\n'
            'path\t"running"\ncargo_start\t3000\n'
        )
        (pending / f"{os.getpid()}-2").write_text(f'owner\t{os.getpid()}\nt0\t1000\ncmd\t"test"\n')
        r = subprocess.run(["cargo-lane", "status"], cwd=self.tmp, env=self.env(), capture_output=True, text=True,
                           timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        (run,) = self.runs()
        self.assertEqual((run["run"], run["outcome"], run["exit"], run["ready_ms"], run["cargo_ms"]),
                         (f"{dead.pid}-1", "lost", None, 2000, None))
        self.assertTrue((pending / f"{os.getpid()}-2").exists())

    def test_status_prints_per_path_percentiles_for_the_last_day(self) -> None:
        self.state.mkdir(parents=True)
        now = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
        old = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() - 2 * 86400))
        rows = [{"t": now, "run": f"r{i}", "cmd": "test", "outcome": "done", "exit": 0, "where": "boat",
                 "path": "running", "ready_ms": i * 1000, "cargo_ms": i * 10000} for i in range(1, 11)]
        rows.append({"t": now, "run": "c", "cmd": "test", "outcome": "cancelled", "exit": 143, "where": "local",
                     "path": "local", "ready_ms": 500, "cargo_ms": None, "boat_failure": "could not pack /w"})
        rows.append({"t": old, "run": "o", "cmd": "test", "outcome": "done", "exit": 0, "where": "boat",
                     "path": "created", "ready_ms": 1, "cargo_ms": 1})
        (self.state / "runs.jsonl").write_text("".join(json.dumps(r) + "\n" for r in rows) + '{"t":"trunc')
        r = subprocess.run(["cargo-lane", "status"], cwd=self.tmp, env=self.env(), capture_output=True, text=True,
                           timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        lines = r.stdout.splitlines()
        self.assertIn("runs in the last day (seconds, p50/p90):", lines)
        boat = next(line for line in lines if line.strip().startswith("boat/running"))
        self.assertRegex(boat, r"10 runs +ready 5/9 +cargo 50/90 +10 done")
        local = next(line for line in lines if line.strip().startswith("local/local"))
        self.assertRegex(local, r"1 runs +ready 0\.5/0\.5 +cargo -/- +1 cancelled")
        self.assertIn("    1 x could not pack /w", lines)
        self.assertFalse(any("created" in line for line in lines))

    def test_status_degrades_without_boat_limits(self) -> None:
        r = subprocess.run(["cargo-lane", "status"], cwd=self.tmp, env=self.env(FAKE_BOAT_DOWN="1"),
                           capture_output=True, text=True, timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("boat starts left: unknown (boat limits failed)", r.stdout)
        self.assertIn("runs in the last day: none", r.stdout)
        (self.fake / "boat").unlink()
        r = subprocess.run(["cargo-lane", "status"], cwd=self.tmp, env=self.env(), capture_output=True, text=True,
                           timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("boat starts left: unknown (boat CLI not found)", r.stdout)
        write_exe(self.fake / "boat", "#!/usr/bin/env bash\necho '{\"canStart\":true}'\n")
        r = subprocess.run(["cargo-lane", "status"], cwd=self.tmp, env=self.env(), capture_output=True, text=True,
                           timeout=60)
        self.assertIn("boat starts left: unknown (boat limits gave no daily start count)", r.stdout)


@unittest.skipUnless(shutil.which("jq") and shutil.which("flock"), "needs jq and flock")
class CargoLaneDriftAndDoctorTest(LaneHarness):
    def setUp(self) -> None:
        super().setUp()
        self.src_repo = self.tmp / "src-repo"
        self.src_lane = self.src_repo / "contrib" / "cargo-lane"
        shutil.copytree(SRC, self.src_lane)
        (self.src_repo / "README.md").write_text("hi\n", encoding="utf-8")
        subprocess.run(["git", "init", "-q", "-b", "main"], cwd=self.src_repo, check=True)
        subprocess.run(["git", "config", "user.name", "Test"], cwd=self.src_repo, check=True)
        subprocess.run(["git", "config", "user.email", "test@example.com"], cwd=self.src_repo, check=True)
        subprocess.run(["git", "add", "."], cwd=self.src_repo, check=True)
        subprocess.run(["git", "commit", "-q", "-m", "init"], cwd=self.src_repo, check=True)
        self.prefix = self.tmp / "installed" / "cargo-lane"
        self.bindir = self.tmp / "installed" / "bin"
        self.units = self.tmp / "installed" / "units"
        write_exe(self.fake / "boat", POOL_BOAT)

    def install_copy(self) -> str:
        env = self.env(
            XDG_CONFIG_HOME=str(self.tmp / ".config"),
            CARGO_LANE_UNIT_DIR=str(self.units),
            PATH=f"{self.bindir}:{self.fake}:/usr/bin:/bin",
        )
        r = subprocess.run(
            ["bash", str(self.src_lane / "install.sh"), "--prefix", str(self.prefix), "--bin", str(self.bindir)],
            env=env, capture_output=True, text=True, timeout=60,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        return subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=self.src_repo, text=True).strip()

    def installed_env(self, **extra: str) -> dict[str, str]:
        env = self.env(**extra)
        env["PATH"] = f"{self.bindir}:{self.fake}:/usr/bin:/bin"
        return env

    def test_install_records_source_commit_and_detects_drift(self) -> None:
        first_sha = self.install_copy()
        marker = (self.prefix / ".cargo-lane-install").read_text()
        self.assertIn(f"source={self.src_lane}", marker)
        self.assertIn(f"commit={first_sha}", marker)
        self.assertIn("dirty=0", marker)

        st = subprocess.run([str(self.bindir / "cargo-lane"), "status"], cwd=self.tmp, env=self.installed_env(),
                            capture_output=True, text=True, timeout=60)
        self.assertEqual(st.returncode, 0, st.stderr)
        self.assertIn(f"{first_sha[:9]} from {self.src_lane} (up to date)", st.stdout)
        self.assertNotIn("warning:", st.stdout)

        doc = subprocess.run([str(self.bindir / "cargo-lane"), "doctor"], cwd=self.tmp, env=self.installed_env(),
                             capture_output=True, text=True, timeout=60)
        self.assertEqual(doc.returncode, 0, doc.stdout + doc.stderr)
        self.assertIn("ok    install.drift:", doc.stdout)

        (self.src_repo / "README.md").write_text("unrelated\n", encoding="utf-8")
        subprocess.run(["git", "commit", "-q", "-am", "unrelated"], cwd=self.src_repo, check=True)
        st = subprocess.run([str(self.bindir / "cargo-lane"), "status"], cwd=self.tmp, env=self.installed_env(),
                            capture_output=True, text=True, timeout=60)
        self.assertEqual(st.returncode, 0, st.stderr)
        self.assertNotIn("warning:", st.stdout)

        with open(self.src_lane / "lib" / "common.sh", "a", encoding="utf-8") as f:
            f.write("\n# drift\n")
        subprocess.run(["git", "commit", "-q", "-am", "update cargo-lane"], cwd=self.src_repo, check=True)
        second_sha = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=self.src_repo, text=True).strip()

        st = subprocess.run([str(self.bindir / "cargo-lane"), "status"], cwd=self.tmp, env=self.installed_env(),
                            capture_output=True, text=True, timeout=60)
        self.assertEqual(st.returncode, 0, st.stderr)
        self.assertIn("warning: installed copy differs from source", st.stdout)
        self.assertIn(first_sha[:9], st.stdout)
        self.assertIn(second_sha[:9], st.stdout)

        doc = subprocess.run([str(self.bindir / "cargo-lane"), "doctor"], cwd=self.tmp, env=self.installed_env(),
                             capture_output=True, text=True, timeout=60)
        self.assertEqual(doc.returncode, 1, doc.stdout)
        self.assertIn("warn  install.drift:", doc.stdout)
        self.assertIn(f"fix: run {self.src_lane}/install.sh", doc.stdout)

    def test_empty_marker_and_missing_source_warn(self) -> None:
        self.install_copy()
        (self.prefix / ".cargo-lane-install").write_text("", encoding="utf-8")
        st = subprocess.run([str(self.bindir / "cargo-lane"), "status"], cwd=self.tmp, env=self.installed_env(),
                            capture_output=True, text=True, timeout=60)
        self.assertIn("warning: installed copy", st.stdout)
        self.assertIn("no source record", st.stdout)

        self.install_copy()
        shutil.rmtree(self.src_repo)
        doc = subprocess.run([str(self.bindir / "cargo-lane"), "doctor"], cwd=self.tmp, env=self.installed_env(),
                             capture_output=True, text=True, timeout=60)
        self.assertEqual(doc.returncode, 1)
        self.assertIn("warn  install.drift:", doc.stdout)
        self.assertIn("missing source", doc.stdout)

    def test_pool_reap_logs_drift_warning_once_a_day(self) -> None:
        self.install_copy()
        with open(self.src_lane / "lib" / "common.sh", "a", encoding="utf-8") as f:
            f.write("\n# drift\n")

        first = subprocess.run([str(self.bindir / "cargo-lane"), "pool", "reap"], cwd=self.tmp,
                               env=self.installed_env(), capture_output=True, text=True, timeout=60)
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertIn("warning: installed copy differs from source", first.stderr)
        drift_logs = [d for d in self.decisions() if d.get("decision") == "drift"]
        self.assertEqual(len(drift_logs), 1)
        self.assertEqual(drift_logs[0]["cmd"], "pool-reap")

        second = subprocess.run([str(self.bindir / "cargo-lane"), "pool", "reap"], cwd=self.tmp,
                                env=self.installed_env(), capture_output=True, text=True, timeout=60)
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertNotIn("warning: installed copy differs", second.stderr)
        self.assertEqual(len([d for d in self.decisions() if d.get("decision") == "drift"]), 1)

        (self.state / "drift-warned").write_text(f"{int(time.time()) - 90000}\n", encoding="utf-8")
        third = subprocess.run([str(self.bindir / "cargo-lane"), "pool", "reap"], cwd=self.tmp,
                               env=self.installed_env(), capture_output=True, text=True, timeout=60)
        self.assertEqual(third.returncode, 0, third.stderr)
        self.assertIn("warning: installed copy differs from source", third.stderr)
        self.assertEqual(len([d for d in self.decisions() if d.get("decision") == "drift"]), 2)

        self.install_copy()
        fourth = subprocess.run([str(self.bindir / "cargo-lane"), "pool", "reap"], cwd=self.tmp,
                                env=self.installed_env(), capture_output=True, text=True, timeout=60)
        self.assertEqual(fourth.returncode, 0, fourth.stderr)
        self.assertFalse((self.state / "drift-warned").exists())

    def test_drift_check_disables_optional_locks_and_fsmonitor_and_skips_status_when_clean(self) -> None:
        self.install_copy()
        git_log = self.log / "git.calls"
        real_git = shutil.which("git")
        assert real_git is not None
        wrap = self.tmp / "git-wrap"
        wrap.mkdir()
        write_exe(wrap / "git", f'#!/usr/bin/env bash\nprintf "%s\\n" "$*" >> "{git_log}"\nexec "{real_git}" "$@"\n')
        env = self.installed_env()
        env["PATH"] = f"{wrap}:{env['PATH']}"
        r = subprocess.run([str(self.bindir / "cargo-lane"), "pool", "reap"], cwd=self.tmp, env=env,
                           capture_output=True, text=True, timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        calls = git_log.read_text(encoding="utf-8").splitlines()
        self.assertTrue(calls)
        for line in calls:
            self.assertIn("--no-optional-locks", line)
            self.assertIn("-c core.fsmonitor=false", line)
            self.assertNotIn(" status ", f" {line} ")


@unittest.skipUnless(shutil.which("jq") and shutil.which("flock"), "needs jq and flock")
class CargoLaneRunsCommandTest(LaneHarness):
    def test_runs_filters_by_since_and_failed_and_prints_infra_details(self) -> None:
        self.state.mkdir(parents=True, exist_ok=True)
        now = time.time()
        fmt = lambda dt: time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(now - dt))
        rows = [
            {"t": fmt(5 * 3600), "pid": 100, "cwd": "/w/old", "run": "100-1", "cmd": "test",
             "outcome": "infra", "infra_reason": "enospc", "exit": 101, "where": "boat", "path": "running",
             "sandbox": "pool-cargo-drawbar-09", "ready_ms": 1000, "cargo_ms": 5000,
             "stderr_tail": "old enospc"},
            {"t": fmt(30 * 60), "pid": 101, "cwd": "/w/ok", "run": "101-1", "cmd": "clippy",
             "outcome": "ok", "exit": 0, "where": "local", "path": "local", "ready_ms": 200, "cargo_ms": 1200},
            {"t": fmt(20 * 60), "pid": 102, "cwd": "/w/fail", "run": "102-1", "cmd": "test",
             "outcome": "test-failure", "exit": 101, "where": "boat", "path": "resumed",
             "sandbox": "pool-cargo-drawbar-02", "ready_ms": 3400, "cargo_ms": 42000},
            {"t": fmt(10 * 60), "pid": 103, "cwd": "/w/infra", "run": "103-1", "cmd": "test",
             "outcome": "infra", "infra_reason": "enospc", "exit": 101, "where": "boat", "path": "running",
             "sandbox": "pool-cargo-drawbar-06", "ready_ms": 1500, "cargo_ms": 80000,
             "slot_start": {"disk_pct": 88, "disk_used_mib": 140000, "disk_total_mib": 160000, "mem_pct": 25},
             "slot_end": {"disk_pct": 100, "disk_used_mib": 160000, "disk_total_mib": 160000, "mem_pct": 60},
             "stderr_tail": "error: No space left on device (os error 28)"},
        ]
        (self.state / "runs.jsonl").write_text("".join(json.dumps(r) + "\n" for r in rows), encoding="utf-8")
        bypass = {"t": fmt(5 * 60), "pid": 200, "cwd": "/w/infra", "cmd": "test",
                  "decision": "bypass", "reason": "CARGO_LANE=off", "in_slice": False}
        (self.state / "decisions.jsonl").write_text(json.dumps(bypass) + "\n", encoding="utf-8")

        all_recent = subprocess.run(["cargo-lane", "runs", "--since", "2h"], cwd=self.tmp, env=self.env(),
                                    capture_output=True, text=True, timeout=60)
        self.assertEqual(all_recent.returncode, 0, all_recent.stderr)
        self.assertNotIn("pool-cargo-drawbar-09", all_recent.stdout)
        self.assertIn("clippy", all_recent.stdout)
        self.assertIn("test-failure", all_recent.stdout)
        self.assertIn("pool-cargo-drawbar-06", all_recent.stdout)
        self.assertIn("[enospc]", all_recent.stdout)
        self.assertIn("disk 88% (140000/160000 MiB) -> 100% (160000/160000 MiB)", all_recent.stdout)
        self.assertIn("No space left on device", all_recent.stdout)
        self.assertIn("bypasses in window: 1 (1 outside cargo-lane.slice)", all_recent.stdout)

        failed = subprocess.run(["cargo-lane", "runs", "--since=2h", "--failed"], cwd=self.tmp, env=self.env(),
                                capture_output=True, text=True, timeout=60)
        self.assertEqual(failed.returncode, 0, failed.stderr)
        self.assertNotIn("clippy", failed.stdout)
        self.assertIn("test-failure", failed.stdout)
        self.assertIn("pool-cargo-drawbar-06", failed.stdout)

        as_json = subprocess.run(["cargo-lane", "runs", "--since", "2h", "--failed", "--json"], cwd=self.tmp,
                                 env=self.env(), capture_output=True, text=True, timeout=60)
        self.assertEqual(as_json.returncode, 0, as_json.stderr)
        parsed = [json.loads(line) for line in as_json.stdout.splitlines() if line.strip()]
        self.assertEqual([r["run"] for r in parsed], ["102-1", "103-1"])

    def test_runs_handles_empty_log_and_bad_args(self) -> None:
        r = subprocess.run(["cargo-lane", "runs", "--failed"], cwd=self.tmp, env=self.env(),
                           capture_output=True, text=True, timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("no failed runs in the last 24h", r.stdout)

        bad = subprocess.run(["cargo-lane", "runs", "--since", "bogus"], cwd=self.tmp, env=self.env(),
                             capture_output=True, text=True, timeout=60)
        self.assertEqual(bad.returncode, 2)
        self.assertIn("invalid --since", bad.stderr)


def group_alive(pgid: int) -> bool:
    for stat in Path("/proc").glob("[0-9]*/stat"):
        try:
            fields = stat.read_text().rsplit(") ", 1)[1].split()
        except (OSError, IndexError):
            continue
        if int(fields[2]) == pgid and fields[0] != "Z":
            return True
    return False


if __name__ == "__main__":
    unittest.main()
