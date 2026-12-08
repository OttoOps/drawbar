# shellcheck shell=bash
# shellcheck disable=SC2034
# Sourced by the cargo-lane scripts. Nothing here runs on its own.

CL_STATE=${CARGO_LANE_STATE:-${XDG_STATE_HOME:-$HOME/.local/state}/cargo-lane}
CL_MACHINE_CONFIG=${XDG_CONFIG_HOME:-$HOME/.config}/cargo-lane/config
CL_CONFIG=${CARGO_LANE_CONFIG:-$CL_MACHINE_CONFIG}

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
  mutants_remote_start_reserve=250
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
  pool_max="OttoOps/inspan:12 OttoOps/drawbar:8"
  pool_hot_idle=180
  pool_ttl=7200
  pool_retire_days=7
  pool_stopped_retire_days=13
  pool_start_reserve=60
  pool_wait=600
  snapshot_base=rust-base
  golden_repos=""
  scope=auto
  scope_slice=cargo-lane.slice
  min_plan_hours=40
  status_post=auto
}

cl_agent_session() {
  [ -n "${T3CODE_THREAD_ID:-}" ] || [ -n "${CLAUDECODE:-}" ] || [ -n "${CODEX_THREAD_ID:-}" ]
}

cl_load_config() {
  cl_defaults
  if cl_agent_session && [ -r "$CL_MACHINE_CONFIG" ] \
     && [ "$(readlink -f -- "$CL_CONFIG")" != "$(readlink -f -- "$CL_MACHINE_CONFIG")" ]; then
    cl_read_config "$CL_MACHINE_CONFIG"
    cl_read_config "$CL_CONFIG" tighten
  else
    cl_read_config "$CL_CONFIG"
  fi
  cl_pool_numbers
}

cl_read_config() {
  local file=$1 mode=${2:-} key value
  [ -r "$file" ] || return 0
  while IFS='=' read -r key value; do
    key=${key//[[:space:]]/}
    case $key in ''|\#*) continue ;; esac
    value=${value%%#*}
    value=${value#"${value%%[![:space:]]*}"}
    value=${value%"${value##*[![:space:]]}"}
    value=${value#\"}; value=${value%\"}
    case $key in
      mutants_lane_memory_max|mutants_lane_build_jobs|mutants_lane_max_jobs|mutants_lane_wait|\
      mutants_local_max|mutants_cache_hours|mutants_remote|mutants_remote_type|mutants_remote_shards|\
      mutants_remote_per_shard|mutants_remote_ttl|mutants_remote_max_dollars|mutants_remote_start_reserve|mutants_seconds_per_mutant|\
      mutants_local_hard_max|golden_repos|offload|offload_repos|offload_min_rustc|offload_min_load|\
      offload_min_mem_avail_gib|offload_min_scopes|offload_type|offload_ttl|snapshot_base|min_plan_hours|status_post|\
      local_slots|local_slot_wait|scope|scope_slice|pool|pool_max|pool_hot_idle|pool_ttl|pool_retire_days|pool_stopped_retire_days|\
      pool_start_reserve|pool_wait)
        if [ "$mode" = tighten ] && ! cl_config_tightens "$key" "$value"; then
          if [ -z "${CARGO_LANE_OVERRIDE_REPORTED:-}" ]; then
            cl_say "ignoring $key=$value from $file: an agent session's config can only tighten $CL_MACHINE_CONFIG ($key=${!key})"
            cl_log "\"cmd\":\"config\",\"decision\":\"override-refused\",\"reason\":$(cl_json "$key=$value from $file")"
          fi
          continue
        fi
        printf -v "$key" '%s' "$value" ;;
      *) cl_say "ignoring unknown config key '$key' in $file" ;;
    esac
  done < "$file"
  [ "$mode" = tighten ] && export CARGO_LANE_OVERRIDE_REPORTED=1
  return 0
}

cl_mode_rank() {
  case $1:$2 in
    offload:off|scope:off|scope:0) echo 0 ;;
    offload:always|scope:on|scope:1) echo 2 ;;
    mutants_remote:auto) echo 1 ;;
    mutants_remote:*) echo 0 ;;
    *) echo 1 ;;
  esac
}

cl_config_tightens() {
  local key=$1 new=$2 old=${!1}
  [ "$new" = "$old" ] && return 0
  case $key in
    offload|mutants_remote|scope) [ "$(cl_mode_rank "$key" "$new")" -ge "$(cl_mode_rank "$key" "$old")" ] ;;
    local_slots|offload_min_rustc|offload_min_scopes|mutants_lane_build_jobs|mutants_lane_max_jobs|\
    mutants_local_max|mutants_local_hard_max)
      [[ $new =~ ^[0-9]{1,9}$ && $old =~ ^[0-9]{1,9}$ ]] && [ "$((10#$new))" -le "$((10#$old))" ] ;;
    offload_min_load) awk -v n="$new" -v o="$old" 'BEGIN{exit !(n ~ /^[0-9]+(\.[0-9]+)?$/ && n + 0 <= o + 0)}' ;;
    offload_min_mem_avail_gib) awk -v n="$new" -v o="$old" 'BEGIN{exit !(n ~ /^[0-9]+(\.[0-9]+)?$/ && n + 0 >= o + 0)}' ;;
    scope_slice|offload_repos|mutants_lane_memory_max) return 1 ;;
  esac
}

cl_pool_numbers() {
  local key min value
  for key in pool_hot_idle:0 pool_ttl:1 pool_retire_days:1 pool_stopped_retire_days:1 pool_start_reserve:0 pool_wait:0; do
    min=${key#*:} key=${key%:*} value=${!key}
    if [[ $value =~ ^[0-9]{1,9}$ ]] && [ "$((10#$value))" -ge "$min" ]; then
      printf -v "$key" '%d' "$((10#$value))"
    else
      printf -v "$key" '%s' "$(cl_defaults; printf '%s' "${!key}")"
      cl_say "$key needs a whole number of at least $min, not '$value'; using the default ${!key}"
    fi
  done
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

cl_scope_exec() {
  local name=$1; shift
  export CARGO_LANE_ACTIVE=1
  if cl_scope_ok; then
    cl_sccache_server
    exec systemd-run --user --scope --quiet --collect --slice="$scope_slice" --unit="cargo-lane-$name-$$" -- "$@"
  fi
  cl_log_unscoped "$name"
  exec "$@"
}

cl_log_unscoped() {
  case ${CARGO_LANE_SYSTEMD:-$scope} in off|0) return 0 ;; esac
  cl_log "\"cmd\":\"$1\",\"decision\":\"unscoped\",\"reason\":\"no systemd user bus\""
}

cl_sccache_server() {
  [ "$scope_slice" = cargo-lane.slice ] && cl_wraps_sccache || return 0
  systemctl --user start cargo-lane-sccache.service >/dev/null 2>&1 || true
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
  local f=$1 key=$2 seen=${3:-} real inc i
  local -a incs=()
  real=$(readlink -f -- "$f") || return 1
  case $seen in *$'\n'"$real"$'\n'*) return 1 ;; esac
  seen=${seen:-$'\n'}$real$'\n'
  cl_toml_build_key "$f" "$key" && return 0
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
  local now; now=$(date -u +%FT%TZ)
  printf '{"t":"%s","pid":%d,"cwd":%s,%s}\n' "$now" "$$" "$(cl_json "$PWD")" "$*" >> "$CL_STATE/decisions.jsonl" 2>/dev/null || true
}

cl_json() {
  local s=$1
  s=${s//\\/\\\\}; s=${s//\"/\\\"}; s=${s//$'\n'/\\n}; s=${s//$'\t'/\\t}
  printf '"%s"' "$s"
}

cl_is_real_cargo() {
  local c=$1 first
  [ -x "$c" ] && [ ! -d "$c" ] || return 1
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

cl_boat_ready() {
  command -v boat >/dev/null 2>&1 || { cl_say "boat CLI not found"; return 1; }
  command -v jq >/dev/null 2>&1 || { cl_say "jq not found"; return 1; }
  local lim
  lim=$(timeout -k 10 20 boat limits --json 2>/dev/null) || { cl_say "boat limits failed (signed out or API down)"; return 1; }
  cl_limits_ready "$lim"
}

cl_limits_ready() {
  local lim=$1 left
  jq -e '.canStart == true' >/dev/null <<<"$lim" || { cl_say "boat says no sandbox can start now: $(jq -r '.startBlockedReason // .blockedReason // "unknown"' <<<"$lim")"; return 1; }
  jq -e '.startWindowFull == null and (.starts.day.remaining // 1) > 0' >/dev/null <<<"$lim" || {
    cl_say "boat has no sandbox starts left until $(jq -r '.startWindowFull.freesAt // "later"' <<<"$lim")"; return 1; }
  left=$(jq -r '.planIncluded.vmHoursRemaining // 0' <<<"$lim")
  if awk -v l="$left" -v m="$min_plan_hours" 'BEGIN{exit !(l < m)}'; then
    cl_say "only ${left} included boat hours left (min_plan_hours=$min_plan_hours); not starting sandboxes"
    return 1
  fi
  return 0
}

cl_start_allowed() {
  local lim=$1 left
  left=$(jq -r '.starts.day.remaining // 0' <<<"$lim" 2>/dev/null)
  if ! jq -e --argjson r "$pool_start_reserve" '.canStart == true and .startWindowFull == null
      and (.starts.day.remaining // 0) > $r and (.starts.hour.remaining // 0) > 0
      and (.starts.minute.remaining // 0) > 0' >/dev/null 2>&1 <<<"$lim"; then
    CL_WHY="no free boat start (${left:-0} left today, pool_start_reserve=$pool_start_reserve)"
    return 1
  fi
  left=$(jq -r '.planIncluded.vmHoursRemaining // 0' <<<"$lim")
  if awk -v l="$left" -v m="$min_plan_hours" 'BEGIN{exit !(l < m)}'; then
    CL_WHY="only ${left} included boat hours left (min_plan_hours=$min_plan_hours)"
    return 1
  fi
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

cl_snapshot_for() {
  local slug=$1 name list
  name=golden-${slug##*/}
  list=$(timeout -k 10 20 boat snapshots --json 2>/dev/null) || { printf '%s\n' "$snapshot_base"; return; }
  if jq -e --arg n "$name" '[.named[]?, .saved[]?] | map(.name) | index($n)' >/dev/null 2>&1 <<<"$list"; then
    printf '%s\n' "$name"
  else
    printf '%s\n' "$snapshot_base"
  fi
}

cl_tar_worktree() {
  local top=$1 out=$2 gd="" rc
  local -a list=(git -C "$top" ls-files -z --cached --others --exclude-standard) locks=()
  if ! cl_in_git "$top"; then
    [ -f "$top/.gitignore" ] || { cl_say "$top has neither .git nor .gitignore, so ignored files cannot be left out"; return 1; }
    gd=$(mktemp -d) || return 1
    git init -q --bare "$gd" || { rm -rf "$gd"; return 1; }
    list=(git --git-dir="$gd" --work-tree="$top" -c core.bare=false ls-files -z --others --exclude-standard)
    locks=(git --git-dir="$gd" --work-tree="$top" -c core.bare=false ls-files -z --others --ignored --exclude-standard
           -- ':(glob)**/Cargo.lock' ':(glob,exclude)**/target/**')
  fi
  ( cd "$top" && { "${list[@]}"; [ ${#locks[@]} = 0 ] || "${locks[@]}"; } \
      | grep -z -v -E '(^|/)(\.env[^/]*|[^/]*\.pem|credentials[^/]*)$|/$|(^|/)mutants\.out(\.old)?/' \
      | while IFS= read -r -d '' f; do if [ -e "$f" ] || [ -L "$f" ]; then printf '%s\0' "$f"; fi; done \
      | sort -z -u | tar --null -T - -czf "$out" )
  rc=$?
  [ -z "$gd" ] || rm -rf "$gd"
  return $rc
}

cl_new_sandbox() {
  local id
  id=$(cl_create_sandbox "$@") && cl_wait_hydrated "$id"
}

cl_create_sandbox() {
  local name=$1 type=$2 ttl=$3 from=$4 out id
  out=$(timeout -k 10 600 boat new --from "$from" --type "$type" --ttl "$ttl" --no-env --name "$name" --json 2>&1) || {
    cl_say "boat new failed: $(tail -1 <<<"$out")"; return 1; }
  id=$(jq -r 'select(.event=="ready") | .id' <<<"$out" 2>/dev/null | head -1)
  [ -n "$id" ] || { cl_say "boat new gave no ready event: $(tail -1 <<<"$out")"; return 1; }
  printf '%s\n' "$id"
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

cl_delete_named() {
  local prefix=$1
  timeout -k 10 60 boat list --all --json 2>/dev/null | jq -r --arg p "$prefix" '.sandboxes[] | select(.name | startswith($p)) | .id' \
    | while read -r i; do timeout -k 10 60 boat delete "$i" --yes --json >/dev/null 2>&1 && cl_say "deleted sandbox $i"; done
}
