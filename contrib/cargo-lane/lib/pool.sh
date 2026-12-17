# shellcheck shell=bash
# shellcheck disable=SC2034,SC2154
# Sourced by boat-cargo: the warm sandbox pool (ADR 0019).

pool_slots_for() {
  local slug=${1,,} item repo n def=4 bad=""
  for item in $pool_max; do
    n=${item##*:} repo=${item%:*}
    if ! [[ $n =~ ^[0-9]{1,4}$ ]]; then
      cl_say "ignoring pool_max entry '$item': the slot count needs a whole number"
      [ "${repo,,}" != "$slug" ] || bad=1
      continue
    fi
    case $item in
      *:*) [ "${repo,,}" = "$slug" ] && { printf '%s\n' "$((10#$n))"; return; } ;;
      *) def=$((10#$n)) ;;
    esac
  done
  if [ -n "$bad" ]; then
    for item in $(cl_defaults; printf '%s' "$pool_max"); do
      repo=${item%:*}
      [ "${repo,,}" = "$slug" ] && { printf '%s\n' "${item##*:}"; return; }
    done
  fi
  printf '%s\n' "$def"
}

pool_init() {
  PL_REPO=$1 PL_SLUG=$2
  PL_DIR=$CL_STATE/pool/$PL_REPO
  PL_MAX=$(pool_slots_for "$PL_SLUG")
  PL_FD="" PL_SFD="" PL_NN="" PL_ID="" PL_VIA="" PL_FROM="" PL_START=false PL_WAITED=0 PL_WHY="" PL_HYDRATED=false PL_HELD=()
  PL_CHECK="" PL_CHECKED="" PL_FAILED_ID="" PL_FAILED_SLOT="" PL_AVOID_ID=${CARGO_LANE_AVOID_SANDBOX:-} PL_AVOID_SLOT=${CARGO_LANE_AVOID_SLOT:-}
  declare -gA B_ID=() B_STATE=() B_HYD=() B_CREATED=()
  mkdir -p "$PL_DIR" 2>/dev/null && [ -w "$PL_DIR" ]
}

pool_name() { printf 'pool-cargo-%s-%s\n' "$PL_REPO" "$1"; }

pool_json_get() {
  jq -r "$2 // empty" "$PL_DIR/$1.json" 2>/dev/null
}

pool_json_set() {
  local nn=$1 f=$PL_DIR/$1.json tmp
  shift
  tmp=$(mktemp "$PL_DIR/.$nn.json.XXXXXX") || return 1
  { [ -s "$f" ] && cat "$f" || echo '{}'; } | jq "$@" > "$tmp" 2>/dev/null && mv -f "$tmp" "$f" || { rm -f "$tmp"; return 1; }
}

pool_lock() {
  local fd
  exec {fd}>"$PL_DIR/$1.lock" || return 1
  if flock -n "$fd"; then PL_FD=$fd; return 0; fi
  exec {fd}>&-
  return 1
}

pool_unlock() {
  [ -n "$PL_FD" ] || return 0
  exec {PL_FD}>&-
  PL_FD=""
}

pool_is_held() {
  local fd held=0
  exec {fd}>"$PL_DIR/$1.lock" || return 0
  flock -n "$fd" && held=1
  exec {fd}>&-
  return $held
}

pool_boat_list() {
  PL_OUT=$(timeout -k 10 20 boat list --all --json 2>/dev/null) || { PL_WHY="boat list failed"; return 1; }
  jq -se 'length == 1 and (.[0].sandboxes | type) == "array"' >/dev/null 2>&1 <<<"$PL_OUT" \
    || { PL_WHY="boat list returned JSON cargo-lane cannot read"; return 1; }
}

pool_list() {
  local out rows nn id state hyd created cached
  B_ID=() B_STATE=() B_HYD=() B_CREATED=()
  PL_LISTED=$(date +%s)
  pool_boat_list || return 1
  out=$PL_OUT
  rows=$(jq -r --arg p "pool-cargo-$PL_REPO-" '
      if (.sandboxes | type) != "array" then error("no sandbox list") else .sandboxes[] end
      | select((.name // "") | startswith($p))
      | (.name | ltrimstr($p)) as $n | select($n | test("^[0-9]{2,}$"))
      | if (.id | type) != "string" or (.state | type) != "string" then error("incomplete entry") else . end
      | [$n, .id, .state, (.hydrated | tostring), (.createdAt // "")] | @tsv' <<<"$out" 2>/dev/null) \
    || { PL_WHY="boat list returned JSON cargo-lane cannot read"; return 1; }
  while IFS=$'\t' read -r nn id state hyd created; do
    [ -n "$nn" ] || continue
    cached=$(pool_json_get "$nn" .id)
    if [ -n "${B_ID[$nn]:-}" ] && [ "${B_ID[$nn]}" = "$cached" ]; then continue; fi
    B_ID[$nn]=$id B_STATE[$nn]=$state B_HYD[$nn]=$hyd
    B_CREATED[$nn]=$(date -d "$created" +%s 2>/dev/null || date +%s)
  done < <(sort -t $'\t' -k5,5 <<<"$rows")
}

pool_state_kind() {
  case $1 in
    ready|idle|running) echo running ;;
    stopped|archived) echo stopped ;;
    *) echo busy ;;
  esac
}

pool_by_last_use() {
  local nn t
  for nn in "$@"; do
    t=$(pool_json_get "$nn" .lastUse)
    [[ $t =~ ^[0-9]+$ ]] || t=0
    printf '%s %s\n' "$t" "$nn"
  done | sort -k1,1nr -k2,2 | cut -d' ' -f2
}

pool_can_start() {
  local fd lim
  exec {fd}>"$CL_STATE/pool/starts.lock" || { PL_WHY="cannot open the start lock"; return 1; }
  if ! flock -n "$fd"; then
    exec {fd}>&-
    PL_STARTING=1 PL_WHY="another run is starting a sandbox"
    return 1
  fi
  PL_SFD=$fd
  lim=$(timeout -k 10 20 boat limits --json 2>/dev/null) || { pool_start_done; PL_WHY="boat limits failed"; return 1; }
  cl_start_allowed "$lim" || { pool_start_done; PL_WHY=$CL_WHY; return 1; }
}

pool_start_done() {
  [ -n "$PL_SFD" ] || return 0
  exec {PL_SFD}>&-
  PL_SFD=""
}

pool_retire() {
  local nn=$1 id=$2
  pool_json_set "$nn" --arg id "$id" '.id = $id | .retire = true' || true
  if timeout -k 10 60 boat delete "$id" --yes --json >/dev/null 2>&1; then
    rm -f "$PL_DIR/$nn.json"
    unset 'B_ID[$nn]' 'B_CREATED[$nn]'
    cl_say "deleted pool sandbox $(pool_name "$nn") ($id)"
    return 0
  fi
  return 1
}

pool_retired() {
  local nn=$1
  [ "$(pool_json_get "$nn" .retire)" = true ] || return 1
  if [ "$(pool_json_get "$nn" .id)" != "${B_ID[$nn]}" ]; then
    pool_json_set "$nn" 'del(.retire, .id)' || rm -f "$PL_DIR/$nn.json"
    return 1
  fi
  pool_retire "$nn" "${B_ID[$nn]}" || true
  return 0
}

pool_foreign() {
  [ "$(pool_json_get "$1" .slug)" != "$PL_SLUG" ] || return 1
  cl_say "pool sandbox $(pool_name "$1") is not recorded as $PL_SLUG's; deleting it"
  pool_retire "$1" "${B_ID[$1]}" || true
}

pool_info() {
  local out row="" archive ttl
  PI_NAME="" PI_STATE="" PI_TOUCHED="" PI_STOPPED=""
  out=$(timeout -k 10 20 boat info "$1" --json 2>/dev/null) || return 1
  row=$(jq -r --arg id "$1" '.sandbox | select(.id == $id)
      | [(.name // "-"), (.state // "-"), (.archiveAfter // "-"),
         (if (.ttlSeconds | type) == "number" then .ttlSeconds | floor | tostring else "-" end),
         (.stoppedAt // "-")] | @tsv' <<<"$out" 2>/dev/null) || return 1
  [ -n "$row" ] || return 1
  IFS=$'\t' read -r PI_NAME PI_STATE archive ttl PI_STOPPED <<<"$row"
  if [[ $ttl =~ ^[0-9]+$ ]] && archive=$(date -d "$archive" +%s 2>/dev/null); then PI_TOUCHED=$((archive - ttl)); fi
}

pool_stale() {
  local rec
  rec=$(pool_json_get "$1" .id)
  { [ -n "$rec" ] && [ "$rec" != "$2" ]; } || return 1
  [ "$(pool_json_get "$1" .lastUse)" -ge "$PL_LISTED" ] 2>/dev/null && return 0
  ! { pool_info "$2" && [ "$PI_NAME" = "$(pool_name "$1")" ]; }
}

pool_reaped() {
  [ -n "$(pool_json_get "$1" .reaped)" ] || return 1
  ! { pool_info "$2" && [ "$PI_NAME" = "$(pool_name "$1")" ] && [ "$(pool_state_kind "$PI_STATE")" = running ]; }
}

pool_soft_error() {
  case $1 in *rate_limited*|*limit_reached*|*no_ready_machine*) return 0 ;; esac
  return 1
}

pool_take() {
  local now
  now=$(date +%s)
  PL_NN=$1 PL_ID=$2 PL_VIA=$3
  case $3 in running) PL_START=false ;; *) PL_START=true ;; esac
  pool_json_set "$1" --arg id "$2" --arg name "$(pool_name "$1")" --arg slug "$PL_SLUG" --argjson now "$now" \
    --argjson created "${B_CREATED[$1]:-$now}" \
    '.id = $id | .name = $name | .slug = $slug | .created = (.created // $created) | .lastUse = $now | del(.retire, .reaped)' || true
}

# Whether recent golden creates got cargo started sooner than recent resumes, from the completion
# records in runs.jsonl. Sets PL_CHECK to the comparison, as JSON, once per acquire.
pool_golden_first() {
  local f=$CL_STATE/runs.jsonl since
  if [ -z "$PL_CHECKED" ]; then
    PL_CHECKED=1 PL_CHECK=""
    [ "$pool_resume_window_hours" -gt 0 ] || return 1
    since=$(date -u -d "$pool_resume_window_hours hours ago" +%FT%TZ) || return 1
    PL_CHECK=$({ [ ! -s "$f" ] || tail -n 50000 "$f"; } | jq -Rnc --arg since "$since" --arg p "pool-cargo-$PL_REPO-" \
        --argjson min "$pool_resume_min_runs" --argjson h "$pool_resume_window_hours" '
      def med: if length == 0 then null else sort | .[(length / 2 | ceil) - 1] end;
      [inputs | fromjson? | objects
        | select((.t | type) == "string" and .t >= $since and (.ready_ms | type) == "number"
            and (.sandbox | type) == "string" and (.sandbox | startswith($p))
            and (.sandbox | ltrimstr($p) | test("^[0-9]{2,}$")))] as $r
      | [$r[] | select(.path == "resumed") | .ready_ms] as $a
      | [$r[] | select(.path == "golden") | .ready_ms] as $g
      | {hours: $h, resumed_runs: ($a | length), resumed_p50_ms: ($a | med),
         golden_runs: ($g | length), golden_p50_ms: ($g | med)}
      | if .resumed_runs < $min or .golden_runs < $min then .choice = "resume" | .reason = "fewer than \($min) runs of each"
        elif .resumed_p50_ms > .golden_p50_ms then .choice = "golden" | .reason = "resumes slower"
        else .choice = "resume" | .reason = "resumes not slower" end' 2>/dev/null) || PL_CHECK=""
    [ -n "$PL_CHECK" ] || return 1
    if [ "$(jq -r .choice <<<"$PL_CHECK")" = golden ] && [ "$(cl_snapshot_for "$PL_SLUG")" = "$snapshot_base" ]; then
      PL_CHECK=$(jq -c '.choice = "resume" | .reason = "no golden snapshot"' <<<"$PL_CHECK")
    fi
    if [ "$(jq -r .choice <<<"$PL_CHECK")" = golden ]; then
      cl_say "$(jq -r '"in the last \(.hours) h, resumed slots started cargo in a median \(.resumed_p50_ms / 1000 | round) s (\(.resumed_runs) runs) and golden creates in \(.golden_p50_ms / 1000 | round) s (\(.golden_runs) runs); creating from golden instead of resuming"' <<<"$PL_CHECK")"
    fi
  fi
  [ -n "$PL_CHECK" ] && [ "$(jq -r .choice <<<"$PL_CHECK")" = golden ]
}

# 0: still a stopped slot of ours, locked; 1: skip it; 3: another run resumed it after the list, taken.
pool_lock_stopped() {
  local nn=$1 id=${B_ID[$1]:-} state
  [ -n "$id" ] || return 1
  pool_lock "$nn" || { PL_HELD+=("$nn"); return 1; }
  if pool_stale "$nn" "$id"; then pool_unlock; PL_HELD+=("$nn"); return 1; fi
  if pool_retired "$nn" || pool_foreign "$nn"; then pool_unlock; return 1; fi
  if [ "$(pool_json_get "$nn" .lastUse || echo 0)" -ge "$PL_LISTED" ] 2>/dev/null; then
    state=$(timeout -k 10 20 boat info "$id" --json 2>/dev/null | jq -r '.sandbox.state // empty')
    if [ "$(pool_state_kind "$state")" = running ]; then
      pool_take "$nn" "$id" running
      return 3
    fi
  fi
}

# 0: got a slot; 1: nothing now; 2: a failure that ends the offload; 3: no free slot number.
pool_try_create() {
  local nn id i rc
  for ((i = 1; i <= PL_MAX; i++)); do
    printf -v nn '%02d' "$i"
    [ -z "${B_ID[$nn]:-}" ] || continue
    pool_lock "$nn" || { PL_HELD+=("$nn"); continue; }
    id=$(pool_json_get "$nn" .id)
    if [ -n "$id" ] && [ "$(pool_json_get "$nn" .retire)" != true ] \
        && [ -n "$(timeout -k 10 20 boat info "$id" --json 2>/dev/null \
          | jq -r --arg n "$(pool_name "$nn")" 'select(.sandbox.name == $n) | .sandbox.id // empty' 2>/dev/null)" ]; then
      pool_unlock; continue
    fi
    rm -f "$PL_DIR/$nn.json"
    pool_can_start || { pool_unlock; return 1; }
    pool_create "$nn"
    rc=$?
    pool_start_done
    case $rc in 0) return 0 ;; 1) pool_unlock; return 1 ;; esac
    return 2
  done
  return 3
}

# Deletes the least recently used stopped slot and creates its number again from golden, under one
# budgeted start. Same codes as pool_try_create; 3: no stopped slot could be replaced.
pool_replace_stopped() {
  local nn id rc
  for nn in $(pool_by_last_use "$@" | tac); do
    pool_lock_stopped "$nn"
    case $? in 1) continue ;; 3) return 0 ;; esac
    id=${B_ID[$nn]}
    pool_can_start || { pool_unlock; return 1; }
    cl_say "replacing stopped pool sandbox $(pool_name "$nn") ($id) with a golden create"
    if ! pool_retire "$nn" "$id"; then
      cl_say "could not delete $(pool_name "$nn") ($id); resuming it instead"
      pool_json_set "$nn" 'del(.retire)' || true
      pool_start_done
      pool_unlock
      return 3
    fi
    pool_create "$nn"
    rc=$?
    pool_start_done
    case $rc in 0) return 0 ;; 1) pool_unlock; return 1 ;; esac
    return 2
  done
  return 3
}

# Steps 1 to 3 of acquire. 0: got a slot; 1: nothing now; 2: a failure that ends the offload.
pool_try() {
  local nn id out kind rc
  local -a running=() stopped=()
  PL_LIMITS="" PL_HELD=() PL_STARTING="" PL_FAILED_ID="" PL_FAILED_SLOT=""
  pool_list || return 2
  for nn in "${!B_ID[@]}"; do
    [ "$((10#$nn))" -gt "$PL_MAX" ] || continue
    pool_lock "$nn" || continue
    cl_say "pool sandbox $(pool_name "$nn") is above pool_max=$PL_MAX; deleting it"
    pool_retire "$nn" "${B_ID[$nn]}" || true
    pool_unlock
  done
  for nn in "${!B_ID[@]}"; do
    [ "$((10#$nn))" -le "$PL_MAX" ] || continue
    [ "${B_ID[$nn]}" != "$PL_AVOID_ID" ] && [ "$(pool_name "$nn")" != "$PL_AVOID_SLOT" ] || continue
    kind=$(pool_state_kind "${B_STATE[$nn]}")
    case $kind in
      running) running+=("$nn") ;;
      stopped) stopped+=("$nn") ;;
      *) PL_HELD+=("$nn") ;;
    esac
  done

  for nn in $(pool_by_last_use "${running[@]}"); do
    pool_lock "$nn" || { PL_HELD+=("$nn"); continue; }
    if pool_stale "$nn" "${B_ID[$nn]}" || pool_reaped "$nn" "${B_ID[$nn]}"; then pool_unlock; PL_HELD+=("$nn"); continue; fi
    if pool_retired "$nn" || pool_foreign "$nn"; then pool_unlock; continue; fi
    PL_HYDRATED=${B_HYD[$nn]}
    pool_take "$nn" "${B_ID[$nn]}" running
    return 0
  done

  if [ ${#stopped[@]} -gt 0 ] && pool_golden_first; then
    pool_try_create
    rc=$?
    [ "$rc" = 3 ] || return "$rc"
    pool_replace_stopped "${stopped[@]}"
    rc=$?
    [ "$rc" = 3 ] || return "$rc"
    pool_try_create
    rc=$?
    [ "$rc" = 3 ] || return "$rc"
  fi

  for nn in $(pool_by_last_use "${stopped[@]}"); do
    pool_lock_stopped "$nn"
    case $? in 1) continue ;; 3) return 0 ;; esac
    id=${B_ID[$nn]}
    pool_can_start || { pool_unlock; break; }
    if out=$(timeout -k 10 600 boat resume "$id" --ttl "$pool_ttl" --json 2>&1); then
      pool_start_done
      pool_take "$nn" "$id" resumed
      return 0
    fi
    pool_start_done
    case $out in
      *snapshot_data_expired*)
        cl_say "pool sandbox $(pool_name "$nn") lost its snapshot; deleting it"
        pool_retire "$nn" "$id"; pool_unlock; continue ;;
    esac
    if pool_soft_error "$out"; then
      PL_WHY="boat resume: $(tail -1 <<<"$out")"; pool_unlock; break
    fi
    PL_WHY="boat resume of $id failed: $(tail -1 <<<"$out")" PL_FAILED_ID=$id PL_FAILED_SLOT=$(pool_name "$nn")
    pool_retire "$nn" "$id"; pool_unlock
    return 2
  done

  pool_try_create
  rc=$?
  [ "$rc" = 3 ] && return 1
  return "$rc"
}

pool_create() {
  local nn=$1 name out err id rc
  name=$(pool_name "$nn")
  pool_json_set "$nn" --arg name "$name" --arg slug "$PL_SLUG" '.name = $name | .slug = $slug' || { PL_WHY="cannot record $name"; return 1; }
  err=$(mktemp "$PL_DIR/.new.XXXXXX")
  PL_FROM=$(cl_snapshot_for "$PL_SLUG")
  out=$(timeout -k 10 600 boat new --from "$PL_FROM" --type large --ttl "$pool_ttl" --no-env --name "$name" --json 2>"$err")
  rc=$?
  out=$out$'\n'$(cat "$err"); rm -f "$err"
  id=$(jq -Rr 'fromjson? | select(type == "object" and (.id | type) == "string") | .id' <<<"$out" 2>/dev/null | head -1)
  if [ "$rc" != 0 ] || ! jq -Re 'fromjson? | select(type == "object" and .event == "ready")' >/dev/null 2>&1 <<<"$out"; then
    [ -z "$id" ] || pool_retire "$nn" "$id" || true
    if pool_soft_error "$out"; then PL_WHY="boat new: $(grep -v '^$' <<<"$out" | tail -1)"; return 1; fi
    PL_WHY="boat new failed: $(grep -v '^$' <<<"$out" | tail -1)" PL_FAILED_ID=$id PL_FAILED_SLOT=$name
    pool_unlock
    return 2
  fi
  pool_take "$nn" "$id" created
  PL_HYDRATED=false
  return 0
}

pool_acquire() {
  local rc nn freed said="" start=$SECONDS left nap
  while :; do
    PL_WHY=""
    pool_try
    rc=$?
    [ "$rc" = 1 ] || return "$rc"
    [ -n "$PL_WHY" ] || PL_WHY="no pool sandbox for $PL_SLUG is usable now"
    { [ ${#PL_HELD[@]} -gt 0 ] || [ -n "$PL_STARTING" ]; } && [ "$PL_WAITED" -lt "$pool_wait" ] || return 1
    [ -n "$said" ] || cl_say "every usable pool sandbox for $PL_SLUG is busy; waiting up to ${pool_wait} s for one"
    said=1 freed=""
    while [ -z "$freed" ]; do
      left=$((pool_wait - (SECONDS - start)))
      [ "$left" -gt 0 ] || break
      nap=5
      [ -z "$PL_STARTING" ] || nap=1
      [ "$left" -ge "$nap" ] || nap=$left
      sleep "$nap"
      PL_WAITED=$((PL_WAITED + nap))
      [ -z "$PL_STARTING" ] || { freed=1; break; }
      for nn in "${PL_HELD[@]}"; do pool_is_held "$nn" || { freed=1; break; }; done
    done
    [ -n "$freed" ] || { PL_WHY="every pool sandbox stayed busy for ${pool_wait} s"; return 1; }
  done
}

pool_wait_hydrated() {
  local deadline=$((SECONDS + 600)) left out hyd fails=0
  [ "$PL_HYDRATED" = true ] && return 0
  while :; do
    left=$((deadline - SECONDS))
    [ "$left" -gt 0 ] || return 1
    if out=$(timeout -k 10 "$((left < 20 ? left : 20))" boat info "$PL_ID" --json 2>/dev/null) \
        && hyd=$(jq -er --arg id "$PL_ID" 'select(.sandbox.id == $id) | .sandbox.hydrated | booleans | tostring' <<<"$out" 2>/dev/null); then
      fails=0
      [ "$hyd" = true ] && return 0
    else
      fails=$((fails + 1))
      [ "$fails" -lt 3 ] || return 1
    fi
    left=$((deadline - SECONDS))
    [ "$left" -gt 0 ] || return 1
    sleep $((left < 2 ? left : 2))
  done
}

pool_release() {
  [ -n "$PL_NN" ] || return 0
  pool_json_set "$PL_NN" --argjson now "$(date +%s)" '.lastUse = $now' || true
  pool_unlock
  PL_NN=""
}
