# shellcheck shell=bash
# shellcheck disable=SC2034
# Sourced by the cargo-lane scripts. Nothing here runs on its own.

CL_STATE=${CARGO_LANE_STATE:-${XDG_STATE_HOME:-$HOME/.local/state}/cargo-lane}
CL_RUN_MARK=()
CL_SCOPE=()

cl_defaults() {
  mutants_lane_memory_max=12G
  mutants_lane_build_jobs=4
  mutants_lane_max_jobs=2
  mutants_lane_wait=0
  mutants_local_max=40
  mutants_cache_hours=6
  mutants_remote=auto
  mutants_remote_type=large
  mutants_remote_shards=8
  mutants_remote_per_shard=40
  mutants_remote_ttl=14400
  mutants_remote_max_dollars=0.50
  mutants_seconds_per_mutant="default=10 drawbar=6.5 inspan=45 t3-codemode=45"
  mutants_local_hard_max=200
  offload=auto
  offload_repos=""
  offload_min_rustc=8
  offload_min_load=1.25
  offload_min_mem_avail_gib=6
  offload_min_scopes=2
  offload_type=large
  offload_ttl=3600
  local_slots=2
  local_slot_wait=1800
  pool=auto
  pool_disk_wipe_pct=70
  pool_start_reserve=60
  pool_resume_window_hours=168
  pool_resume_min_runs=5
  snapshot_base=rust-base
  golden_repos=""
  scope=auto
  scope_slice=cargo-lane.slice
  status_post=auto
  seed_target=auto
  seed_timeout=120
  browser_repos=""
  browser_type=default
  browser_ttl=3600
  browser_workers=4
}

cl_agent_session() {
  [ "${DRAWBAR_AGENT_POLICY:-standard}" != standard ] || [ -n "${T3CODE_THREAD_ID:-}" ] || [ -n "${CLAUDECODE:-}" ] || [ -n "${CODEX_THREAD_ID:-}" ]
}

cl_boat_only() { [ "${DRAWBAR_AGENT_POLICY:-}" = boat ]; }

cl_require_cargo_repo() {
  local item
  [ "${DRAWBAR_AGENT_POLICY:-standard}" != standard ] || return 0
  cl_valid_slug "$1" || cl_refuse_local "$2" "${3:-This repository} has no GitHub origin. Check drawbar agents status"
  for item in $offload_repos; do
    [ "${item%%:*}" != "$1" ] || return 0
  done
  cl_refuse_local "$2" "${3:-This repository} is not approved for Cargo uploads. Check drawbar agents status"
}

cl_refuse_local() {
  cl_log "\"cmd\":$(cl_json "$1"),\"decision\":\"local-refused\",\"reason\":$(cl_json "$2")"
  cl_run_note outcome '"refused"'
  cl_say "$2. The owner requires boat for agent work. Nothing ran locally or was uploaded."
  exit 77
}

cl_load_config() {
  cl_defaults
  [ -z "${CARGO_LANE_SETTINGS+x}" ] || cl_read_settings
}

cl_known_key() {
  case $1 in
    mutants_lane_memory_max|mutants_lane_build_jobs|mutants_lane_max_jobs|mutants_lane_wait|\
    mutants_local_max|mutants_cache_hours|mutants_remote|mutants_remote_type|mutants_remote_shards|\
    mutants_remote_per_shard|mutants_remote_ttl|mutants_remote_max_dollars|mutants_seconds_per_mutant|\
    mutants_local_hard_max|golden_repos|offload|offload_repos|offload_min_rustc|offload_min_load|\
    offload_min_mem_avail_gib|offload_min_scopes|offload_type|offload_ttl|snapshot_base|status_post|\
    local_slots|local_slot_wait|scope|scope_slice|pool|pool_disk_wipe_pct|pool_start_reserve|pool_resume_window_hours|\
    pool_resume_min_runs|seed_target|seed_timeout|browser_repos|browser_type|browser_ttl|browser_workers) return 0 ;;
  esac
  return 1
}

cl_read_settings() {
  local line key
  while IFS= read -r line; do
    key=${line%%=*}
    [ "$key" != "$line" ] && cl_known_key "$key" && printf -v "$key" '%s' "${line#*=}"
  done <<<"$CARGO_LANE_SETTINGS"
  [ -n "${CARGO_LANE_REFUSED:-}" ] && [ -z "${CARGO_LANE_OVERRIDE_REPORTED:-}" ] || return 0
  while IFS= read -r line; do
    [ -n "$line" ] || continue
    cl_say "$line"
    cl_log "\"cmd\":\"config\",\"decision\":\"override-refused\",\"reason\":$(cl_json "$line")"
  done <<<"$CARGO_LANE_REFUSED"
  export CARGO_LANE_OVERRIDE_REPORTED=1
}

cl_config_source() {
  if [ -n "${CARGO_LANE_SETTINGS+x}" ]; then
    printf '%s\n' "${CARGO_LANE_SOURCE:-the settings drawbar passed}"
  else
    printf 'defaults (drawbar passed no settings)\n'
  fi
}

cl_scope_ok() {
  export XDG_RUNTIME_DIR=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
  case ${CARGO_LANE_SYSTEMD:-$scope} in
    off|0) return 1 ;;
    on|1) command -v systemd-run >/dev/null 2>&1 ;;
    *) command -v systemd-run >/dev/null 2>&1 && [ -S "$XDG_RUNTIME_DIR/bus" ] \
         && systemd-run --user --scope --quiet --collect -- true >/dev/null 2>&1 ;;
  esac
}

cl_scope_runner() {
  [ "${#CL_SCOPE[@]}" -eq 0 ] || return 0
  CL_SCOPE=(systemd-run --user --scope --quiet --collect)
  case $(systemd-run --help 2>/dev/null) in
    *--expand-environment=*) CL_SCOPE+=(--expand-environment=no) ;;
  esac
}

cl_scope_exec() {
  local name=$1 scoped=""; shift
  if cl_scope_ok; then
    scoped=1
    cl_sccache_server
  elif [ "${DRAWBAR_AGENT_POLICY:-standard}" != standard ]; then
    cl_refuse_local "$name" "The local resource limits are unavailable. Check drawbar doctor"
  fi
  cl_seed_target "$name" "$@"
  export CARGO_LANE_ACTIVE=1
  if [ -n "$scoped" ]; then
    cl_run_marker
    cl_scope_runner
    cl_run_exec "${CL_SCOPE[@]}" --slice="$scope_slice" --unit="cargo-lane-$name-$$" -- "${CL_RUN_MARK[@]}" "$@"
  fi
  cl_log_unscoped "$name"
  cl_run_exec "$@"
}

cl_log_unscoped() {
  case ${CARGO_LANE_SYSTEMD:-$scope} in off|0) return 0 ;; esac
  cl_log "\"cmd\":\"$1\",\"decision\":\"unscoped\",\"reason\":\"no systemd user bus\""
}

cl_sccache_server() {
  [ "$scope_slice" = cargo-lane.slice ] && cl_wraps_sccache || return 0
  systemctl --user start cargo-lane-sccache.service >/dev/null 2>&1 || true
}

cl_seed_target() {
  local name=$1 real=$2 a root code
  local -a tc=()
  shift 2
  [ "$seed_target" = auto ] && [ "$name" != install ] || return 0
  [ -z "${CARGO_TARGET_DIR+x}${CARGO_BUILD_TARGET_DIR+x}" ] || return 0
  case ${1:-} in +*) tc=("$1") ;; esac
  for a in "$@"; do
    case $a in
      --) break ;;
      --target-dir|--target-dir=*|--manifest-path|--manifest-path=*|--config|--config=*|-C|-C?*) return 0 ;;
    esac
  done
  root=$(cl_cargo_root .) || return 0
  { [ -e "$root/target" ] || [ -L "$root/target" ]; } && return 0
  cl_cargo_build_setting target-dir >/dev/null && return 0
  CL_SEED_LOG_SIZE=$(stat -c %s -- "$CL_STATE/decisions.jsonl" 2>/dev/null) || CL_SEED_LOG_SIZE=0
  # shellcheck disable=SC2016
  timeout -k 5 "$seed_timeout" bash -c '. "$0" && cl_seed_into "$@"' "${BASH_SOURCE[0]}" "$name" "$real" "${tc[@]}" </dev/null &
  CL_SEED_PID=$!
  CL_SEED_TRAPS=$(trap -p INT TERM HUP)
  trap 'cl_seed_stop INT' INT
  trap 'cl_seed_stop TERM' TERM
  trap 'cl_seed_stop HUP' HUP
  wait "$CL_SEED_PID"
  code=$?
  cl_seed_noted
  cl_seed_traps
  case $code in
    124|137) cl_log "\"cmd\":\"$name\",\"decision\":\"seed-skipped\",\"reason\":$(cl_json "the seed took over $seed_timeout s")" ;;
  esac
  return 0
}

cl_seed_stop() {
  kill -TERM -- "-$CL_SEED_PID" 2>/dev/null || kill -TERM "$CL_SEED_PID" 2>/dev/null
  wait "$CL_SEED_PID" 2>/dev/null
  cl_seed_noted
  cl_seed_traps
  kill -s "$1" "$$"
}

cl_seed_noted() {
  [ -n "${CARGO_LANE_RUN_ID:-}" ] || return 0
  tail -c "+$((CL_SEED_LOG_SIZE + 1))" -- "$CL_STATE/decisions.jsonl" 2>/dev/null \
    | grep -qF "\"run\":$(cl_json "$CARGO_LANE_RUN_ID")," || return 0
  cl_run_note decisions true
}

cl_seed_traps() {
  trap - INT TERM HUP
  eval "$CL_SEED_TRAPS"
}

cl_seed_into() {
  local name=$1 real=$2 meta root top rel common rustc vv line src t code why
  local -a tc=("${@:3}") found=() pkgs=()
  CL_SEED_CMD=$name CL_SEED_TMP=""
  trap 'rm -rf -- "$CL_SEED_TMP"' EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM
  command -v jq >/dev/null 2>&1 || exit 0
  meta=$("$real" "${tc[@]}" metadata --format-version 1 --offline --locked --all-features 2>/dev/null) || exit 0
  root=$(jq -r .workspace_root <<<"$meta") && root=$(realpath -e -- "$root" 2>/dev/null) || exit 0
  { [ -e "$root/target" ] || [ -L "$root/target" ]; } && exit 0
  [ "$(realpath -m -- "$(jq -r .target_directory <<<"$meta")")" = "$root/target" ] || exit 0
  mapfile -d '' pkgs < <(jq -j '.packages[] | select(.source == null) | (.manifest_path | rtrimstr("Cargo.toml")) + "\u0000"' <<<"$meta")
  mapfile -d '' CL_SEED_NAMES < <(jq -j '.packages[] | select(.source == null) | .name + "\u0000"' <<<"$meta")
  line=$(cl_seed_unlisted <<<"$meta") || exit 0
  [ -z "$line" ] || cl_seed_skip "the path package $line is not in cargo metadata"
  top=$(git -C "$root" rev-parse --show-toplevel 2>/dev/null) || exit 0
  top=$(realpath -e -- "$top") || exit 0
  case $root/ in "$top"/*) rel=${root#"$top"} ;; *) cl_seed_skip "the workspace root is outside its git worktree" ;; esac
  common=$(git -C "$top" rev-parse --path-format=absolute --git-common-dir 2>/dev/null) || cl_seed_skip "no git common dir"
  rustc=$(cl_cargo_build_setting rustc) || rustc=""
  [ -n "$rustc" ] || rustc=rustc
  if [ ${#tc[@]} -gt 0 ]; then vv=$(rustup run "${tc[0]#+}" "$rustc" -vV 2>/dev/null); else vv=$("$rustc" -vV 2>/dev/null); fi \
    || cl_seed_skip "rustc -vV failed"
  while IFS= read -r -d '' line; do
    case $line in "worktree "*) ;; *) continue ;; esac
    src=$(cl_seed_source "${line#worktree }" "$rel" "$top" "$common" "$vv") || continue
    t=$(find "$src" -maxdepth 3 -type d -printf '%T@\n' 2>/dev/null | sort -rn | head -n 1)
    found+=("${t:-0} $src")
  done < <(git -C "$top" worktree list --porcelain -z 2>/dev/null)
  [ ${#found[@]} -gt 0 ] || cl_seed_skip "no sibling worktree has a target/ built by this toolchain"
  why="every candidate sibling is building"
  while IFS= read -r line; do
    src=${line#* }
    cl_seed_copy "$src" "$root/target" "$top" "${pkgs[@]}"
    code=$?
    case $code in
      0) exit 0 ;;
      1) continue ;;
      5) why="every candidate sibling is building or writable by another user"; continue ;;
      2) cl_seed_skip "the filesystem cannot reflink $src into $root" ;;
      4) cl_seed_skip "$src has files dated in the future" ;;
      6) cl_seed_skip "the copy of $src is writable by another user" ;;
      *) cl_seed_skip "copying $src failed" ;;
    esac
  done < <(printf '%s\n' "${found[@]}" | sort -rn)
  cl_seed_skip "$why"
}

cl_seed_skip() {
  cl_log "\"cmd\":\"$CL_SEED_CMD\",\"decision\":\"seed-skipped\",\"reason\":$(cl_json "$1")"
  exit 0
}

cl_seed_unlisted() {
  jq -r '(.workspace_members // []) as $members
    | [.packages[] | select(.source == null)] as $local
    | [$local[] | .manifest_path | rtrimstr("Cargo.toml")] as $dirs
    | first($local[] | .id as $id | .dependencies[]?
        | select(.path != null and (.kind != "dev" or any($members[]; . == $id)))
        | select((.path + "/") as $p | any($dirs[]; . == $p) | not) | .path) // empty'
}

cl_seed_source() {
  local sib=$1 rel=$2 top=$3 common=$4 vv=$5 src me
  case $sib in *$'\n'*) return 1 ;; esac
  sib=$(realpath -e -- "$sib" 2>/dev/null) || return 1
  [ "$sib" != "$top" ] || return 1
  src=$sib$rel/target
  [ -d "$src" ] && [ "$(realpath -e -- "$src" 2>/dev/null)" = "$src" ] || return 1
  me=$(id -u)
  [ "$(stat -c %u -- "$sib")" = "$me" ] && [ "$(stat -c %u -- "$src")" = "$me" ] || return 1
  [ "$(git -C "$sib" rev-parse --path-format=absolute --show-toplevel --git-common-dir 2>/dev/null)" = "$sib"$'\n'"$common" ] \
    || return 1
  jq -e --arg vv "$vv" 'any(.outputs[]?; (.stdout | rtrimstr("\n")) == $vv)' "$src/.rustc_info.json" >/dev/null 2>&1 || return 1
  printf '%s\n' "$src"
}

cl_seed_copy() {
  local src=$1 dest=$2 top=$3 lock fd start=$SECONDS
  local -a fds=()
  shift 3
  for lock in "$src"/*/.cargo-lock "$src"/*/*/.cargo-lock; do
    [ -f "$lock" ] || continue
    exec {fd}<"$lock" || continue
    fds+=("$fd")
    if ! flock -n "$fd"; then
      for fd in "${fds[@]}"; do exec {fd}<&-; done
      return 1
    fi
  done
  if cl_seed_exposed "$src"; then
    for fd in "${fds[@]}"; do exec {fd}<&-; done
    return 5
  fi
  cl_seed_sweep "$(dirname -- "$dest")"
  CL_SEED_TMP=$(mktemp -d "$(dirname -- "$dest")/.cargo-lane-seed.XXXXXX") || return 3
  exec {CL_SEED_LOCK}>"$CL_SEED_TMP/.cargo-lane-seed" && flock -n "$CL_SEED_LOCK" || return 3
  cp --reflink=always -- "$src/.rustc_info.json" "$CL_SEED_TMP/probe" 2>/dev/null || return 2
  cp -a --reflink=always -- "$src" "$CL_SEED_TMP/target" 2>/dev/null || return 3
  : > "$CL_SEED_TMP/now" || return 3
  [ -z "$(find "$CL_SEED_TMP/target" -newer "$CL_SEED_TMP/now" -print -quit)" ] || return 4
  cl_seed_forget "$CL_SEED_TMP/target" || return 3
  cl_seed_touch "$top" "$@" || return 3
  ! cl_seed_exposed "$CL_SEED_TMP/target" || return 6
  mv -n -T -- "$CL_SEED_TMP/target" "$dest" 2>/dev/null
  [ ! -e "$CL_SEED_TMP/target" ] || return 3
  cl_say "seeded $dest from $src by reflink in $((SECONDS - start)) s"
  cl_log "\"cmd\":\"$CL_SEED_CMD\",\"decision\":\"seeded\",\"from\":$(cl_json "$src"),\"seconds\":$((SECONDS - start))"
}

cl_seed_exposed() {
  local tree=$1 dir me out link
  local -a up=()
  dir=$tree
  while [ "$dir" != / ]; do
    dir=${dir%/*}
    dir=${dir:-/}
    up+=("$dir")
  done
  me=$(id -u) || return 0
  out=$(find "${up[@]}" -maxdepth 0 ! -uid 0 ! -uid "$me" -print -quit 2>/dev/null) || return 0
  [ -z "$out" ] || return 0
  out=$(find "$tree" ! -uid 0 ! -uid "$me" -print -quit 2>/dev/null) || return 0
  [ -z "$out" ] || return 0
  while IFS= read -r -d '' link; do
    dir=$(realpath -m -- "$link") || return 0
    case $dir/ in "$tree"/*) ;; *) return 0 ;; esac
  done < <(find "$tree" -type l -print0 2>/dev/null)
  cl_seed_writable "${up[@]}" -maxdepth 0 ! -perm -1000 || cl_seed_writable "$tree" ! -type l
}

cl_seed_writable() {
  local out gid
  out=$(find "$@" -perm -o+w -print -quit 2>/dev/null) || return 0
  [ -z "$out" ] || return 0
  out=$(find "$@" -perm -g+w -printf '%G\n' 2>/dev/null) || return 0
  [ -n "$out" ] || return 1
  while read -r gid; do
    cl_seed_private_group "$gid" || return 0
  done < <(sort -u <<<"$out")
  find "$@" -perm -g+w -print0 2>/dev/null | xargs -0 -r ls -ld -- 2>/dev/null | cut -c11 | grep -qF +
}

cl_seed_private_group() {
  local gid=$1 me uid line member users
  local -a members=()
  me=$(id -un) && uid=$(id -u) && line=$(getent group "$gid") && users=$(getent passwd) || return 1
  IFS=, read -ra members <<<"${line##*:}"
  for member in "${members[@]}"; do
    [ "$member" = "$me" ] || return 1
  done
  awk -F: -v g="$gid" -v u="$uid" '$4 == g && $3 != u && $3 != 0 { other = 1 } END { exit other }' <<<"$users"
}

cl_seed_sweep() {
  local dir fd
  while IFS= read -r -d '' dir; do
    [ -f "$dir/.cargo-lane-seed" ] && [ ! -L "$dir/.cargo-lane-seed" ] || continue
    exec {fd}<"$dir/.cargo-lane-seed" || continue
    flock -n "$fd" && rm -rf -- "$dir"
    exec {fd}<&-
  done < <(find "$1" -mindepth 1 -maxdepth 1 -type d -user "$(id -u)" -name '.cargo-lane-seed.??????' -mmin +10 -print0 2>/dev/null)
}

cl_seed_forget() {
  local dir name
  while IFS= read -r -d '' dir; do
    for name in "${CL_SEED_NAMES[@]}"; do
      case $name in ''|*[!A-Za-z0-9_-]*) continue ;; esac
      if [ "${dir##*/}" = .fingerprint ]; then
        rm -rf -- "$dir/$name"-* || return 1
      else
        rm -rf -- "$dir/$name"/*/fingerprint || return 1
      fi
    done
  done < <(find "$1" -maxdepth 3 -type d \( -name .fingerprint -o -name build \) -print0)
}

cl_seed_touch() {
  local top=$1 dir
  shift
  (
    set -o pipefail
    cd "$top" || exit 1
    git ls-files -z --cached --others --exclude-standard -- . \
        ':(exclude,glob)**/target/**' ':(exclude,glob)**/.cargo-lane-seed.*/**' \
      | xargs -0 -r touch -c -h -m --
  ) || return 1
  for dir in "$@"; do
    dir=$(realpath -e -- "$dir" 2>/dev/null) || return 1
    case $dir/ in "$top"/) continue ;; "$top"/*) ;; *) continue ;; esac
    find "$dir" \( -name target -o -name .git -o -name '.cargo-lane-seed.*' \) -prune -o -type f -print0 \
      | xargs -0 -r touch -c -h -m -- || return 1
  done
}

cl_wraps_sccache() {
  local key wrapper
  for key in rustc-wrapper rustc-workspace-wrapper; do
    wrapper=$(cl_cargo_build_setting "$key") || continue
    case ${wrapper##*/} in sccache|sccache.exe) return 0 ;; esac
  done
  return 1
}

cl_cargo_build_setting() {
  local key=$1 var vars="" d f
  case $key in
    rustc-wrapper) vars="RUSTC_WRAPPER CARGO_BUILD_RUSTC_WRAPPER" ;;
    rustc-workspace-wrapper) vars="RUSTC_WORKSPACE_WRAPPER CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER" ;;
    target-dir) vars="CARGO_TARGET_DIR CARGO_BUILD_TARGET_DIR" ;;
    rustc) vars="RUSTC CARGO_BUILD_RUSTC" ;;
  esac
  for var in $vars; do
    if [ -n "${!var+x}" ]; then printf '%s\n' "${!var}"; return 0; fi
  done
  d=$PWD
  while :; do
    f=$(cl_cargo_config_file "$d/.cargo") && cl_cargo_config_key "$f" "$key" && return 0
    [ "$d" = / ] && break
    d=$(dirname "$d")
  done
  f=$(cl_cargo_config_file "${CARGO_HOME:-$HOME/.cargo}") && cl_cargo_config_key "$f" "$key"
}

cl_cargo_config_file() {
  if [ -f "$1/config" ]; then printf '%s\n' "$1/config"; elif [ -f "$1/config.toml" ]; then printf '%s\n' "$1/config.toml"; else return 1; fi
}

cl_cargo_config_key() {
  local f=$1 key=$2 seen=${3:-} real inc i value
  local -a incs=()
  real=$(readlink -f -- "$f") || return 1
  case $seen in *$'\n'"$real"$'\n'*) return 1 ;; esac
  seen=${seen:-$'\n'}$real$'\n'
  if value=$(cl_toml_build_key "$f" "$key"); then
    case $key:$value in target-dir:|target-dir:/*) ;; target-dir:*) value=$(dirname "$(dirname "$f")")/$value ;; esac
    printf '%s\n' "$value"
    return 0
  fi
  while IFS= read -r inc; do
    case $inc in /*) ;; *) inc=$(dirname "$f")/$inc ;; esac
    incs+=("$inc")
  done < <(cl_toml_includes "$f")
  for ((i = ${#incs[@]} - 1; i >= 0; i--)); do
    [ -f "${incs[$i]}" ] && cl_cargo_config_key "${incs[$i]}" "$key" "$seen" && return 0
  done
  return 1
}

cl_toml_includes() {
  awk '
    !open && /^[[:space:]]*\[/ { exit }
    !open && /^[[:space:]]*include[[:space:]]*=/ { open = 1; sub(/^[^=]*=/, "") }
    open {
      line = $0; rest = ""
      while (match(line, /"[^"]*"|\047[^\047]*\047|#/)) {
        if (substr(line, RSTART, 1) == "#") { line = substr(line, 1, RSTART - 1); break }
        path = substr(line, RSTART + 1, RLENGTH - 2)
        rest = rest substr(line, 1, RSTART - 1)
        line = substr(line, RSTART + RLENGTH)
        if (path ~ /\.toml$/) print path
      }
      rest = rest line
      depth += gsub(/\[/, "", rest) - gsub(/\]/, "", rest)
      if (depth <= 0) exit
    }' "$1"
}

cl_toml_build_key() {
  awk -v want="$2" '
    /^[[:space:]]*\[/ { section = $0; gsub(/[[:space:]]|#.*/, "", section); next }
    {
      line = $0; sub(/^[[:space:]]+/, "", line)
      key = line; sub(/[[:space:]]*=.*/, "", key); gsub(/["\047]/, "", key)
      value = line; sub(/^[^=]*=[[:space:]]*/, "", value)
      if (section == "" && key == "build" && value ~ /^\{/) {
        if (!match(value, "[{,][[:space:]]*[\"\047]?" want "[\"\047]?[[:space:]]*=[[:space:]]*")) next
        value = substr(value, RSTART + RLENGTH)
      } else if (!(section == "[build]" && key == want) && !(section == "" && key == "build." want)) next
      quote = substr(value, 1, 1)
      if (quote == "\"" || quote == "\047") { value = substr(value, 2); sub(quote ".*", "", value) }
      print value; found = 1; exit
    }
    END { exit !found }' "$1"
}

cl_lane_scopes() {
  local cg f
  cg=$(systemctl --user show -P ControlGroup "$scope_slice" 2>/dev/null)
  [ -n "$cg" ] || return 0
  for f in "${CARGO_LANE_CGROUP_ROOT:-/sys/fs/cgroup}$cg"/cargo-lane-*.scope; do
    [ -d "$f" ] || continue
    if cl_only_sccache "$f"; then printf 'sccache %s\n' "${f##*/}"; else printf 'run %s\n' "${f##*/}"; fi
  done
}

cl_only_sccache() {
  local pid comm seen=0
  [ -r "$1/cgroup.procs" ] || return 1
  while read -r pid; do
    comm=$(cat "/proc/$pid/comm" 2>/dev/null) || continue
    [ "$comm" = sccache ] || return 1
    seen=1
  done < "$1/cgroup.procs"
  [ "$seen" = 1 ]
}

cl_active_scopes() {
  cl_lane_scopes | grep -c '^run ' || true
}

cl_rate() {
  case $1 in small) echo 0.018 ;; default) echo 0.036 ;; large) echo 0.072 ;; xlarge) echo 0.20 ;; *) echo 0.072 ;; esac
}

cl_spm() {
  local repo=$1 item def=10
  for item in $mutants_seconds_per_mutant; do
    case $item in default=*) def=${item#default=} ;; "$repo"=*) printf '%s\n' "${item#*=}"; return ;; esac
  done
  printf '%s\n' "$def"
}

cl_say() { printf 'cargo-lane: %s\n' "$*" >&2; }

cl_log() {
  mkdir -p "$CL_STATE" 2>/dev/null || return 0
  local now run=""; now=$(date -u +%FT%TZ)
  if [ -n "${CARGO_LANE_RUN_ID:-}" ]; then
    run="\"run\":$(cl_json "$CARGO_LANE_RUN_ID"),"
    cl_run_note decisions true
  fi
  printf '{"t":"%s","pid":%d,"cwd":%s,%s%s}\n' "$now" "$$" "$(cl_json "$PWD")" "$run" "$*" >> "$CL_STATE/decisions.jsonl" 2>/dev/null || true
}

cl_in_slice() {
  local slice=${1:-${CARGO_LANE_SLICE:-cargo-lane.slice}} f=${CARGO_LANE_PROC_CGROUP:-/proc/$$/cgroup} line
  [ -r "$f" ] || return 1
  while IFS= read -r line; do
    case $line in *"/$slice/"*|*"/$slice") return 0 ;; esac
  done < "$f"
  return 1
}

cl_lane_local() {
  case ${CARGO_LANE:-} in off|local) return 0 ;; esac
  return 1
}

cl_log_bypass() {
  local cmd=$1 reason=$2 in_slice=false now
  mkdir -p "$CL_STATE" 2>/dev/null || return 0
  cl_in_slice && in_slice=true
  TZ=UTC printf -v now '%(%FT%TZ)T' -1
  printf '{"t":"%s","pid":%d,"cwd":%s,"cmd":%s,"decision":"bypass","reason":%s,"in_slice":%s}\n' \
    "$now" "$$" "$(cl_json "$PWD")" "$(cl_json "$cmd")" "$(cl_json "$reason")" "$in_slice" \
    >> "$CL_STATE/decisions.jsonl" 2>/dev/null || true
}

cl_ms() {
  local t=${EPOCHREALTIME//[!0-9]/}
  printf '%s\n' "$((10#$t / 1000))"
}

cl_run_begin() {
  CARGO_LANE_RUN_ID=$$-${EPOCHREALTIME//[!0-9]/}
  CARGO_LANE_RUN_PID=$$
  CARGO_LANE_RUN_T0=$(cl_ms)
  CARGO_LANE_RUN_CMD=$1
  export CARGO_LANE_RUN_ID CARGO_LANE_RUN_PID CARGO_LANE_RUN_T0 CARGO_LANE_RUN_CMD
  CL_RUN_OWNER=1 CL_RUN_SIGNAL="" CL_RUN_CHILD=""
  trap cl_run_end EXIT
  trap 'cl_run_signal TERM 143' TERM
  trap 'cl_run_signal HUP 129' HUP
  trap 'cl_run_signal INT 130' INT
}

cl_run_joined() {
  [ -n "${CARGO_LANE_RUN_ID:-}" ] && [ "${CARGO_LANE_RUN_PID:-}" = "$PPID" ]
}

cl_run_forget() {
  trap - EXIT TERM HUP INT
  unset CARGO_LANE_RUN_ID CARGO_LANE_RUN_PID CARGO_LANE_RUN_T0 CARGO_LANE_RUN_CMD CL_RUN_OWNER
}

cl_run_signal() {
  CL_RUN_SIGNAL=$1
  if [ -n "$CL_RUN_CHILD" ] && kill -0 "$CL_RUN_CHILD" 2>/dev/null; then
    kill -"$1" "$CL_RUN_CHILD" 2>/dev/null
    return 0
  fi
  exit "$2"
}

cl_run_file() { printf '%s\n' "$CL_STATE/runs.d/$CARGO_LANE_RUN_ID"; }

cl_run_note() {
  [ -n "${CARGO_LANE_RUN_ID:-}" ] || return 0
  local f
  f=$(cl_run_file)
  if [ ! -e "$f" ]; then
    [ "${CARGO_LANE_RUN_PID:-}" = "$$" ] || return 0
    mkdir -p "$CL_STATE/runs.d" 2>/dev/null || return 0
    printf 'owner\t%s\nt0\t%s\ncmd\t%s\ncwd\t%s\n' "${CARGO_LANE_RUN_PID:-$$}" "${CARGO_LANE_RUN_T0:-$(cl_ms)}" \
      "$(cl_json "${CARGO_LANE_RUN_CMD:-}")" "$(cl_json "$PWD")" >> "$f" 2>/dev/null || return 0
  fi
  printf '%s\t%s\n' "$1" "$2" >> "$f" 2>/dev/null || true
}

cl_run_get() {
  [ -n "${CARGO_LANE_RUN_ID:-}" ] || return 0
  awk -F'\t' -v k="$1" '$1 == k { v = $2 } END { printf "%s", v }' "$(cl_run_file)" 2>/dev/null
}

cl_run_has() { [ -n "$(cl_run_get "$1")" ]; }

cl_run_marker() {
  CL_RUN_MARK=()
  [ -n "${CL_RUN_OWNER:-}" ] && [ -e "$(cl_run_file)" ] || return 0
  local mark='f=$1; shift; t=${EPOCHREALTIME//[!0-9]/}; [ ! -e "$f" ] || printf "cargo_start\t%s\n" "$((10#$t / 1000))" >> "$f"; exec "$@"'
  CL_RUN_MARK=(bash -c "$mark" cargo-lane-start "$(cl_run_file)")
}

cl_run_reset() {
  local k
  for k in where path sandbox snapshot resume_check cargo_start cargo_end outcome infra_reason; do cl_run_note "$k" ""; done
}

cl_run_child() {
  local code late
  ( trap - INT QUIT; exec "$@" ) 8>&- 0<&0 &
  CL_RUN_CHILD=$!
  while :; do
    wait "$CL_RUN_CHILD"
    code=$?
    kill -0 "$CL_RUN_CHILD" 2>/dev/null && continue
    wait "$CL_RUN_CHILD" 2>/dev/null
    late=$?
    [ "$late" = 127 ] || code=$late
    break
  done
  CL_RUN_CHILD=""
  return "$code"
}

cl_run_local() {
  local code
  cl_run_note where '"local"'
  cl_run_note path '"local"'
  [ "${#CL_RUN_MARK[@]}" -gt 0 ] || cl_run_note cargo_start "$(cl_ms)"
  CL_RUN_MARK=()
  cl_run_child "$@"
  code=$?
  ! cl_run_has cargo_start || cl_run_note cargo_end "$(cl_ms)"
  return "$code"
}

cl_run_exec() {
  if [ -z "${CL_RUN_OWNER:-}" ] || [ ! -e "$(cl_run_file)" ]; then
    cl_run_forget
    exec "$@"
  fi
  cl_run_local "$@"
  exit $?
}

cl_run_end() {
  local code=$?
  [ -n "${CL_RUN_OWNER:-}" ] || return 0
  CL_RUN_OWNER=""
  cl_run_record "$(cl_run_file)" "$code" "$CL_RUN_SIGNAL"
  cl_run_reap_lost
}

cl_exit_is_infra() {
  case $1 in
    126|127|255) return 0 ;;
    ''|*[!0-9]*) return 1 ;;
  esac
  [ "$1" -ge 129 ] && [ "$1" -le 192 ]
}

cl_exit_infra_reason() {
  case $1 in
    137) echo oom-or-sigkill ;;
    126|127) echo cargo-not-found ;;
    255) echo boat-lost ;;
    *) echo signal ;;
  esac
}

cl_classify_infra() {
  local code=$1 err=${2:-} out=${3:-} ctx=${4:-}
  local files=()
  [ "$code" != 0 ] || return 1
  [ -z "$err" ] || [ ! -s "$err" ] || files+=("$err")
  [ -z "$out" ] || [ ! -s "$out" ] || files+=("$out")
  if [ ${#files[@]} -gt 0 ] && grep -Eiq 'No space left on device|os error 28|\bENOSPC\b|Disk quota exceeded|\bEDQUOT\b' "${files[@]}"; then
    echo enospc; return 0
  fi
  if [ -n "$err" ] && [ -s "$err" ] && grep -Eiq 'Cannot allocate memory|os error 12|Out of memory|memory allocation of [0-9]+ bytes failed|signal: 9, SIGKILL|killed by signal 9|terminated with signal 9|signal: 7, SIGBUS' "$err"; then
    echo oom; return 0
  fi
  if [[ $code =~ ^[0-9]+$ ]] && [ "$code" -ge 129 ] && [ "$code" -le 192 ]; then
    cl_exit_infra_reason "$code"; return 0
  fi
  if [ "$code" = 255 ] || [ "$ctx" = no-result ]; then
    echo boat-lost; return 0
  fi
  if [ "$ctx" != cargo ] && [ -n "$err" ] && [ -s "$err" ] && grep -Eiq 'sandbox_unavailable|sandbox not found|Connection reset by peer|Connection closed by remote host|closed by remote host|Broken pipe|ssh: connect to host|kex_exchange_identification|client_loop: send disconnect' "$err"; then
    echo boat-lost; return 0
  fi
  if [ "$ctx" = sync ]; then
    echo sync-failure; return 0
  fi
  if [ "$code" = 126 ] || [ "$code" = 127 ]; then
    echo cargo-not-found; return 0
  fi
  return 1
}

cl_sanitize_stderr() {
  local token=${1:-}
  shift || true
  local files=() f
  for f in "$@"; do
    [ -n "$f" ] && [ -s "$f" ] && files+=("$f")
  done
  [ ${#files[@]} -gt 0 ] || return 0
  cat "${files[@]}" \
    | awk -v tok="$token" '
        {
          gsub(/\r/, "\n")
          n = split($0, lines, "\n")
          for (i = 1; i <= n; i++) {
            line = lines[i]
            if (tok != "" && line == "cargo-lane-started " tok) continue
            gsub(/\033\][^\007\033]*(\007|\033\\)/, "", line)
            gsub(/\033\[[0-9;?]*[ -\/]*[@-~]/, "", line)
            gsub(/[\000-\010\013-\037\177]/, "", line)
            if (line ~ /-----BEGIN [^-\n]*PRIVATE KEY-----/) { in_key = 1; print "[REDACTED PRIVATE KEY]"; continue }
            if (in_key) { if (line ~ /-----END [^-\n]*PRIVATE KEY-----/) in_key = 0; continue }
            print line
          }
        }' \
    | sed -E \
        -e 's/gh[pousr]_[A-Za-z0-9_]{20,}/[REDACTED]/g' \
        -e 's/github_pat_[A-Za-z0-9_]{20,}/[REDACTED]/g' \
        -e 's/sk-(ant-|proj-)?[A-Za-z0-9_-]{20,}/[REDACTED]/g' \
        -e 's/(AKIA|ASIA)[0-9A-Z]{16}/[REDACTED]/g' \
        -e 's/xox[baprs]-[A-Za-z0-9-]{10,}/[REDACTED]/g' \
        -e 's/AIza[0-9A-Za-z_-]{30,}/[REDACTED]/g' \
        -e 's/cio[A-Za-z0-9]{20,}/[REDACTED]/g' \
        -e 's/npm_[A-Za-z0-9]{20,}/[REDACTED]/g' \
        -e 's/pypi-[A-Za-z0-9_-]{20,}/[REDACTED]/g' \
        -e 's/hf_[A-Za-z0-9]{20,}/[REDACTED]/g' \
        -e 's/boat_[A-Za-z0-9_-]{16,}/[REDACTED]/g' \
        -e 's/eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}/[REDACTED]/g' \
        -e 's/([Aa]uthorization|[Pp]roxy-[Aa]uthorization)([[:space:]]*:[[:space:]]*(Bearer|Basic|Token|Digest)[[:space:]]+)[^[:space:]"'\'']+/\1\2[REDACTED]/g' \
        -e 's/(Bearer[[:space:]]+)[A-Za-z0-9._~+\/=-]{12,}/\1[REDACTED]/g' \
        -e 's/([xX]-[Aa][Pp][Ii]-[Kk][Ee][Yy]|[Aa][Pp][Ii]-[Kk][Ee][Yy])([[:space:]]*:[[:space:]]*)[^[:space:]"'\'']+/\1\2[REDACTED]/g' \
        -e 's/([a-zA-Z][a-zA-Z0-9+.-]*:\/\/)[^[:space:]\/:@"'\''<>]+:[^[:space:]\/@"'\''<>]+@/\1[REDACTED]@/g' \
        -e 's/([A-Za-z0-9_.-]*(SECRET|TOKEN|PASSWORD|PASSWD|API_KEY|APIKEY|ACCESS_KEY|PRIVATE_KEY|CREDENTIAL|secret|token|password|passwd|api_key|apikey|access_key|private_key|credential)[A-Za-z0-9_.-]*[[:space:]]*=[[:space:]]*["'\'']?)[^[:space:]"'\'',;\}]{4,}/\1[REDACTED]/g' \
        -e 's/("[^"]*(SECRET|TOKEN|PASSWORD|PASSWD|API_KEY|APIKEY|ACCESS_KEY|PRIVATE_KEY|CREDENTIAL|secret|token|password|passwd|api_key|apikey|access_key|private_key|credential)[^"]*"[[:space:]]*:[[:space:]]*")[^"]{4,}/\1[REDACTED]/g' \
    | tail -n 40 \
    | tail -c 4096
}

cl_run_note_stderr() {
  local token=$1 tail
  shift || true
  tail=$(cl_sanitize_stderr "$token" "$@")
  [ -n "$tail" ] || return 0
  if command -v jq >/dev/null 2>&1; then
    cl_run_note stderr_tail "$(printf '%s' "$tail" | jq -Rsc . 2>/dev/null || cl_json "$tail")"
  else
    cl_run_note stderr_tail "$(cl_json "$tail")"
  fi
}

cl_slot_stats_json() {
  local dp="" du="" dt="" mp="" mu="" mt="" out=""
  read -r dp du dt mp mu mt <<<"${1:-}"
  [[ $dp =~ ^[0-9]+$ ]] && out+="${out:+,}\"disk_pct\":$dp"
  [[ $du =~ ^[0-9]+$ ]] && out+="${out:+,}\"disk_used_mib\":$du"
  [[ $dt =~ ^[0-9]+$ ]] && out+="${out:+,}\"disk_total_mib\":$dt"
  [[ $mp =~ ^[0-9]+$ ]] && out+="${out:+,}\"mem_pct\":$mp"
  [[ $mu =~ ^[0-9]+$ ]] && out+="${out:+,}\"mem_used_mib\":$mu"
  [[ $mt =~ ^[0-9]+$ ]] && out+="${out:+,}\"mem_total_mib\":$mt"
  [ -n "$out" ] && printf '{%s}\n' "$out"
}

cl_run_record() {
  local f=$1 code=$2 sig=$3 abandoned=${4:-} dir name claim outcome k v ready="" took="" extra=""
  local -A F=()
  dir=${f%/*} name=${f##*/}
  name=${name%%.*}
  claim=$dir/$name.done.$$
  mv -f "$f" "$claim" 2>/dev/null || return 0
  while IFS=$'\t' read -r k v; do [ -n "$k" ] && F[$k]=$v; done < "$claim"
  if [ -n "$sig" ]; then outcome=cancelled
  elif [ -n "${F[outcome]:-}" ]; then outcome=${F[outcome]//\"/}
  elif [ -n "${F[cargo_end]:-}" ]; then
    if [ "$code" = 0 ]; then outcome=ok
    elif [ -z "$code" ] || [ "$code" = null ]; then outcome=lost
    elif cl_exit_is_infra "$code"; then
      outcome=infra
      [ -n "${F[infra_reason]:-}" ] || F[infra_reason]=$(cl_json "$(cl_exit_infra_reason "$code")")
    else outcome=test-failure
    fi
  elif [ -n "${F[cargo_start]:-}" ] || [ -n "$abandoned" ]; then outcome=lost
  else outcome=infra
  fi
  [ -z "${F[cargo_start]:-}" ] || ready=$(( F[cargo_start] - F[t0] ))
  [ -z "${F[cargo_start]:-}" ] || [ -z "${F[cargo_end]:-}" ] || took=$(( F[cargo_end] - F[cargo_start] ))
  for k in where path sandbox snapshot resume_check boat_failure infra_reason stderr_tail slot_start slot_end; do
    [ -z "${F[$k]:-}" ] || extra+=",\"$k\":${F[$k]}"
  done
  [ -z "$sig" ] || extra+=",\"signal\":\"$sig\""
  local lead=""
  [ ! -s "$CL_STATE/runs.jsonl" ] || [ -z "$(tail -c 1 "$CL_STATE/runs.jsonl" 2>/dev/null)" ] || lead=$'\n'
  if mkdir -p "$CL_STATE" 2>/dev/null && printf '%s{"t":"%s","pid":%d,"cwd":%s,"run":%s,"cmd":%s,"outcome":"%s","exit":%s%s,"ready_ms":%s,"cargo_ms":%s}\n' \
      "$lead" "$(date -u +%FT%TZ)" "${F[owner]:-0}" "${F[cwd]:-null}" "$(cl_json "$name")" "${F[cmd]:-null}" "$outcome" \
      "${code:-null}" "$extra" "${ready:-null}" "${took:-null}" >> "$CL_STATE/runs.jsonl" 2>/dev/null; then
    rm -f "$claim"
  else
    mv -f "$claim" "$dir/$name.final.${code:-null}.${sig:-none}" 2>/dev/null
  fi
}

cl_run_reap_lost() {
  local f n owner claimer final abandoned
  for f in "$CL_STATE"/runs.d/*; do
    [ -f "$f" ] || continue
    n=${f##*/} abandoned=""
    case $n in
      *.final.*)
        final=${n#*.final.}
        [[ $final =~ ^([0-9]+|null)\.([A-Z]+|none)$ ]] || continue
        [ "${BASH_REMATCH[2]}" != none ] || BASH_REMATCH[2]=""
        cl_run_record "$f" "${BASH_REMATCH[1]}" "${BASH_REMATCH[2]}"
        continue ;;
      *.done.*)
        claimer=${n##*.done.}
        [[ $claimer =~ ^[0-9]+$ ]] || continue
        ! kill -0 "$claimer" 2>/dev/null || continue
        if grep -qE "^\{.*\"run\":\"${n%%.*}\",.*\}$" "$CL_STATE/runs.jsonl" 2>/dev/null; then
          rm -f "$f"
          continue
        fi ;;
      *)
        owner=$(sed -n '1s/^owner\t//p' "$f" 2>/dev/null)
        if ! [[ $owner =~ ^[0-9]+$ ]]; then
          [ -z "$(find "$f" -mmin +60 2>/dev/null)" ] || rm -f "$f"
          continue
        fi
        if kill -0 "$owner" 2>/dev/null && [ -z "$(find "$f" -mmin +2880 2>/dev/null)" ]; then continue; fi
        abandoned=1 ;;
    esac
    cl_run_record "$f" null "" "$abandoned"
  done
}

cl_json() {
  local s=$1
  s=${s//\\/\\\\}; s=${s//\"/\\\"}; s=${s//$'\n'/\\n}; s=${s//$'\t'/\\t}; s=${s//$'\r'/\\r}
  printf '"%s"' "$s"
}

cl_is_real_cargo() {
  local c=$1 first
  [ -x "$c" ] && [ ! -d "$c" ] || return 1
  case ":${CARGO_LANE_SHIM:-}:" in *":$(readlink -f -- "$c"):"*) return 1 ;; esac
  IFS= read -r -n 2 first < "$c" 2>/dev/null
  if [ "$first" = '#!' ] && grep -q '^cargo_lane_shim=1$' "$c" 2>/dev/null; then return 1; fi
  return 0
}

cl_find_real_cargo() {
  if [ -n "${CARGO_LANE_REAL:-}" ] && cl_is_real_cargo "$CARGO_LANE_REAL"; then
    printf '%s\n' "$CARGO_LANE_REAL"; return 0
  fi
  local self=${1:-} dir c
  local IFS=:
  for dir in $PATH; do
    [ -n "$dir" ] || continue
    c=$dir/cargo
    [ -x "$c" ] || continue
    if [ -n "$self" ] && [ "$(readlink -f "$c")" = "$self" ]; then continue; fi
    cl_is_real_cargo "$c" && { printf '%s\n' "$c"; return 0; }
  done
  return 1
}

cl_in_git() { git -C "${1:-.}" rev-parse --git-dir >/dev/null 2>&1; }

cl_repo_slug() {
  local url
  url=$(git -C "${1:-.}" remote get-url origin 2>/dev/null) || return 1
  cl_github_slug "$url"
}

cl_manifest_repo() {
  local root url
  root=$(cl_cargo_root "${1:-.}") || return 1
  url=$(sed -nE "s/^repository[[:space:]]*=[[:space:]]*[\"']([^\"']*)[\"'].*/\\1/p" "$root/Cargo.toml" | head -1)
  [ -n "$url" ] && cl_github_slug "${url%/}"
}

cl_cargo_root() {
  local d nearest=""
  d=$(realpath "${1:-.}" 2>/dev/null) || return 1
  while :; do
    if [ -f "$d/Cargo.toml" ]; then
      grep -q '^\[workspace\]' "$d/Cargo.toml" && { printf '%s\n' "$d"; return 0; }
      [ -n "$nearest" ] || nearest=$d
    fi
    [ "$d" = / ] && break
    d=$(dirname "$d")
  done
  [ -n "$nearest" ] && printf '%s\n' "$nearest"
}

cl_github_slug() {
  local url=${1%.git}
  case $url in
    git@github.com:*) printf '%s\n' "${url#git@github.com:}" ;;
    https://github.com/*) printf '%s\n' "${url#https://github.com/}" ;;
    ssh://git@github.com/*) printf '%s\n' "${url#ssh://git@github.com/}" ;;
    *) return 1 ;;
  esac
}

cl_valid_slug() {
  case $1 in ./*|../*|*/.|*/..) return 1 ;; esac
  [[ $1 =~ ^[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$ ]]
}

cl_boat_ready() {
  local class=${1:-cargo} drawbar status why
  command -v boat >/dev/null 2>&1 || { cl_why "boat CLI not found"; return 1; }
  command -v jq >/dev/null 2>&1 || { cl_why "jq not found"; return 1; }
  drawbar=$(cl_drawbar) || { cl_why "drawbar is not installed, and the pool hands out every sandbox"; return 1; }
  cl_pool_call --limit 90 "$drawbar" status --json 2>/dev/null
  status=$CL_OUT
  why=$(jq -er --arg c "$class" 'first(.classes[]? | select(.class == $c) | if .mayStart then "" else (.why // "the pool may not start one") end)' <<<"$status" 2>/dev/null) \
    || { cl_why "drawbar pool status gave no answer"; return 1; }
  [ -z "$why" ] || { cl_why "$why"; return 1; }
}

cl_why() {
  CL_WHY=$*
  cl_say "$*"
}

cl_local_slot() {
  local i waited=0
  mkdir -p "$CL_STATE"
  while :; do
    for ((i = 1; i <= local_slots; i++)); do
      exec 8>"$CL_STATE/local-slot.$i.lock"
      if flock -n 8; then
        printf 'pid %d %s since %s in %s\n' "$$" "$1" "$(date -u +%FT%TZ)" "$PWD" > "$CL_STATE/local-slot.$i.holder"
        return 0
      fi
    done
    exec 8>&-
    [ "$waited" -ge "$local_slot_wait" ] && return 1
    [ "$waited" = 0 ] && cl_say "$local_slots local cargo runs are already going; waiting up to ${local_slot_wait} s for one to finish"
    sleep 5
    waited=$((waited + 5))
  done
}

# Sets CL_FROM to the snapshot a sandbox for SLUG starts from: its golden snapshot once the pool's
# boat lists it, else snapshot_base.
cl_snapshot_for() {
  local name=golden-${1##*/} drawbar
  CL_FROM=$snapshot_base
  drawbar=$(cl_drawbar) || return 0
  cl_pool_call --limit 30 "$drawbar" snapshots 2>/dev/null || return 0
  if jq -e --arg n "$name" '.snapshots | index($n)' >/dev/null 2>&1 <<<"$CL_OUT"; then CL_FROM=$name; fi
}

# Prints the submodules checked out in the worktree at TOP, and those inside them, each NUL-terminated.
cl_submodules() {
  local top=$1 pre=${2:-} rec sub inside
  while IFS= read -r -d '' rec; do
    [[ $rec == 160000\ * ]] || continue
    sub=$pre${rec#*$'\t'}
    [ ! -L "$top/$sub" ] && [ -e "$top/$sub/.git" ] || continue
    inside=$(git -C "$top/$sub" rev-parse --show-prefix 2>/dev/null) && [ -z "$inside" ] || continue
    printf '%s\0' "$sub"
    cl_submodules "$top" "$sub/"
  done < <(git -C "$top/$pre" ls-files -s -z)
}

# Exits 77 under an agent policy when a checked-out submodule's own repository is not approved.
cl_tar_worktree() {
  local top=$1 out=$2 gd="" rc sub f
  local -a subs=()
  local -a list=(git -C "$top" ls-files -z --cached --others --exclude-standard) locks=()
  if ! cl_in_git "$top"; then
    [ -f "$top/.gitignore" ] || { cl_say "$top has neither .git nor .gitignore, so ignored files cannot be left out"; return 1; }
    gd=$(mktemp -d) || return 1
    git init -q --bare "$gd" || { rm -rf "$gd"; return 1; }
    list=(git --git-dir="$gd" --work-tree="$top" -c core.bare=false ls-files -z --others --exclude-standard)
    locks=(git --git-dir="$gd" --work-tree="$top" -c core.bare=false ls-files -z --others --ignored --exclude-standard
           -- ':(glob)**/Cargo.lock' ':(glob,exclude)**/target/**')
  else
    mapfile -d '' -t subs < <(cl_submodules "$top")
    for sub in ${subs[@]+"${subs[@]}"}; do
      cl_require_cargo_repo "$(cl_repo_slug "$top/$sub")" "${CARGO_LANE_SUB:-cargo}" "The repository of submodule $sub"
    done
  fi
  ( cd "$top" && {
        "${list[@]}"
        [ ${#locks[@]} = 0 ] || "${locks[@]}"
        for sub in ${subs[@]+"${subs[@]}"}; do
          git -C "$sub" ls-files -z --cached --others --exclude-standard \
            | while IFS= read -r -d '' f; do printf '%s\0' "$sub/$f"; done
        done
      } \
      | grep -z -v -E '(^|/)(\.env[^/]*|[^/]*\.pem|credentials[^/]*)$|/$|(^|/)mutants\.out(\.old)?/' \
      | while IFS= read -r -d '' f; do if [ -e "$f" ] || [ -L "$f" ]; then printf '%s\0' "$f"; fi; done \
      | sort -z -u | tar --null --no-recursion -T - -czf "$out" )
  rc=$?
  [ -z "$gd" ] || rm -rf "$gd"
  return $rc
}

cl_drawbar() {
  local shim IFS=:
  for shim in ${CARGO_LANE_SHIM:-}; do
    [ -x "$shim" ] && [ ! -d "$shim" ] && { printf '%s\n' "$shim"; return 0; }
  done
  command -v drawbar
}

# Runs DRAWBAR pool ARGS... in the background and reads its answer with a builtin, so a trapped
# signal stops the wait at once; drawbar sees its holder gone and gives back what it got. With
# --limit SECS, drawbar is stopped after SECS. Sets CL_OUT to its answer.
cl_pool_call() {
  local -a limit=()
  if [ "$1" = --limit ]; then
    limit=(timeout -k 10 "$2")
    shift 2
  fi
  local drawbar=$1 fd pid
  shift
  exec {fd}< <(exec ${limit[@]+"${limit[@]}"} "$drawbar" pool "$@")
  pid=$!
  IFS= read -r -d '' CL_OUT <&"$fd"
  exec {fd}<&-
  CL_OUT=${CL_OUT%$'\n'}
  wait "$pid"
}

# Draws a fresh sandbox from the pool for one run, held by this shell until cl_release hands it back
# (ADR 0045). With BATCH, it takes one of the starts that mutants batch counted. Sets CL_LEASE and
# CL_ID; on failure CL_WHY, CL_RETRY when another sandbox may serve, and CL_FAILED_ID.
cl_oneshot() {
  local name=$1 from=$2 type=$3 ttl=$4 batch=${5:-} drawbar out rc
  local -a args=(acquire oneshot --name "$name" --from "$from" --type "$type" --ttl "$ttl" --holder-pid "$BASHPID")
  CL_LEASE="" CL_ID="" CL_WHY="" CL_RETRY="" CL_FAILED_ID=""
  drawbar=$(cl_drawbar) || { CL_WHY="drawbar is not installed, and the pool hands out every sandbox"; return 1; }
  [ -z "$batch" ] || args+=(--batch "$batch")
  cl_pool_call "$drawbar" "${args[@]}"
  rc=$?
  out=$CL_OUT
  if [ "$rc" != 0 ]; then
    CL_WHY=$(jq -r '.error // empty' <<<"$out" 2>/dev/null)
    [ -n "$CL_WHY" ] || CL_WHY="drawbar pool acquire failed with exit $rc"
    [ "$(jq -r .retry <<<"$out" 2>/dev/null)" != true ] || CL_RETRY=1
    CL_FAILED_ID=$(jq -r '.sandbox // empty' <<<"$out" 2>/dev/null)
    return 1
  fi
  CL_LEASE=$(jq -r '.lease // empty' <<<"$out" 2>/dev/null)
  CL_ID=$(jq -r '.id // empty' <<<"$out" 2>/dev/null)
  if [ -z "$CL_LEASE" ] || [ -z "$CL_ID" ]; then
    CL_LEASE="" CL_ID="" CL_WHY="drawbar pool acquire gave JSON cargo-lane cannot read"
    return 1
  fi
}

# Hands back what LEASE holds: with --retire, deletes it; with --snapshot NAME, saves it first.
# Passes on what drawbar says only when the release, or the delete it asked for, failed.
cl_release() {
  local lease=$1 drawbar out rc
  shift
  [ -n "$lease" ] || return 0
  drawbar=$(cl_drawbar) || { cl_say "drawbar is not installed; the pool's reaper deletes the sandbox of lease $lease"; return 1; }
  out=$("$drawbar" pool release "$lease" "$@" 2>&1)
  rc=$?
  if [ "$rc" != 0 ] || { [ "${1:-}" = --retire ] && [[ $out != *'"retired":true'* ]]; }; then
    grep -v '^{' <<<"$out" >&2
  fi
  return "$rc"
}

cl_wait_hydrated() {
  local id=$1 n=0
  until [ "$(boat info "$id" --json 2>/dev/null | jq -r .sandbox.hydrated)" = true ]; do
    n=$((n+1))
    if [ $n -gt 300 ]; then cl_say "sandbox $id did not finish hydrating in 10 min"; return 1; fi
    sleep 2
  done
  printf '%s\n' "$id"
}
