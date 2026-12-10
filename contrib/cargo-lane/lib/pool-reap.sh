# shellcheck shell=bash
# shellcheck disable=SC2034,SC2154
# Sourced by cargo-lane: the pool reaper and pool status (ADR 0019).

# shellcheck source=pool.sh
. "$here/../lib/pool.sh"

pool_rows() {
  PR_ROWS=""
  pool_boat_list || return 1
  PR_ROWS=$(jq -r '
      def stamp: if type == "string" and length > 0 then . else "-" end;
      .sandboxes[]
      | select((.name | type) == "string" and (.name | startswith("pool-cargo-")))
      | (.name | capture("^pool-cargo-(?<repo>[A-Za-z0-9._-]+)-(?<nn>[0-9]{2,})$")) as $m
      | select($m.repo != "." and $m.repo != "..")
      | if (.id | type) != "string" or (.id | length) == 0 or (.state | type) != "string" or (.state | length) == 0
        then error("incomplete entry") else . end
      | [$m.repo, $m.nn, .id, .state, (.createdAt | stamp), (.stoppedAt | stamp), (.archiveAfter | stamp),
         (if (.ttlSeconds | type) == "number" then .ttlSeconds | floor | tostring else "-" end)] | @tsv' <<<"$PL_OUT" 2>/dev/null) \
    || { PL_WHY="boat list returned JSON cargo-lane cannot read"; return 1; }
}

pool_epoch() {
  [ "$1" != - ] && date -d "$1" +%s 2>/dev/null
}

pool_use_repo() {
  PL_REPO=$1 PL_DIR=$CL_STATE/pool/$1 PL_FD=""
  declare -gA B_ID=()
}

pool_last_use() {
  local last
  [ "$(pool_json_get "$1" .id)" = "$2" ] || return 0
  last=$(pool_json_get "$1" .lastUse)
  [[ $last =~ ^[0-9]+$ ]] && printf '%s\n' "$last"
}

pool_since() {
  local a=${1:-0} b=${2:-0}
  [ "$a" -ge "$b" ] && printf '%s\n' "$a" || printf '%s\n' "$b"
}

pool_dur() {
  local s=$1
  if [ "$s" -lt 60 ]; then printf '%ds\n' "$s"
  elif [ "$s" -lt 3600 ]; then printf '%dm%02ds\n' $((s / 60)) $((s % 60))
  elif [ "$s" -lt 86400 ]; then printf '%dh%02dm\n' $((s / 3600)) $((s % 3600 / 60))
  else printf '%dd%02dh\n' $((s / 86400)) $((s % 86400 / 3600))
  fi
}

pool_reap_log() {
  cl_log "\"cmd\":\"pool-reap\",\"decision\":\"$1\",\"sandbox\":$(cl_json "$(pool_name "$2")"),\"id\":$(cl_json "$3"),\"reason\":$(cl_json "$4")"
}

pool_unseen() {
  if [ -z "$2" ]; then
    cl_say "boat reports no auto-stop time for $(pool_name "$1"); leaving it to its auto-stop"
  elif [ "$2" -gt $(($3 + 60)) ]; then
    cl_say "$(pool_name "$1") was extended after its last use here, so a run this reaper cannot see may hold it; leaving it to its auto-stop"
  else
    return 1
  fi
}

pool_still() {
  local nn=$1 id=$2 kind=$3 since=${4:-}
  if ! { pool_info "$id" && [ "$PI_NAME" = "$(pool_name "$nn")" ] && [ "$(pool_state_kind "$PI_STATE")" = "$kind" ]; }; then
    cl_say "pool sandbox $(pool_name "$nn") ($id) changed since the list; leaving it for the next reap"
    return 1
  fi
  [ -z "$since" ] || ! pool_unseen "$nn" "$PI_TOUCHED" "$since"
}

pool_reap_stop() {
  local nn=$1 id=$2 idle=$3 ok=0
  pool_json_set "$nn" --argjson now "$(date +%s)" '.reaped = $now' || { cl_say "cannot mark $(pool_name "$nn") as reaped"; return 1; }
  timeout -k 10 300 boat stop "$id" --json >/dev/null 2>&1 || ok=1
  pool_json_set "$nn" --argjson now "$(date +%s)" '.reaped = $now' || true
  if [ "$ok" != 0 ]; then
    cl_say "could not stop pool sandbox $(pool_name "$nn") ($id)"
    return 1
  fi
  cl_say "stopped pool sandbox $(pool_name "$nn") ($id), idle $(pool_dur "$idle")"
  pool_reap_log stop "$nn" "$id" "idle $idle s"
}

pool_reap_one() {
  local nn=$2 id=$3 state=$4 created stopped touched="" last="" mine="" now why="" kind rc=0
  created=$(pool_epoch "$5") stopped=$(pool_epoch "$6")
  if [[ $8 =~ ^[0-9]+$ ]] && touched=$(pool_epoch "$7"); then touched=$((touched - $8)); else touched=""; fi
  pool_use_repo "$1"
  mkdir -p "$PL_DIR" 2>/dev/null || { cl_say "cannot use $PL_DIR; leaving $(pool_name "$nn") alone"; return 1; }
  pool_lock "$nn" || return 0
  if [ "$(pool_json_get "$nn" .id)" = "$id" ]; then mine=1 last=$(pool_last_use "$nn" "$id"); fi
  if [ -n "$last" ] && [ "$last" -ge "$PR_LISTED" ]; then pool_unlock; return 0; fi
  now=$(date +%s)
  kind=$(pool_state_kind "$state")
  last=$(pool_since "$last" "$created")
  if [ -n "$mine" ] && [ "$kind" != busy ] && [ "$(pool_json_get "$nn" .retire)" = true ]; then
    why="marked for deletion"
  elif [ "$kind" = running ] && [ -n "$mine" ]; then
    if [ "$last" != 0 ] && [ $((now - last)) -gt "$pool_hot_idle" ] && ! pool_unseen "$nn" "$touched" "$last" \
        && pool_still "$nn" "$id" running "$last"; then
      pool_reap_stop "$nn" "$id" $((now - last)) || rc=1
    fi
  elif [ "$kind" = stopped ]; then
    if [ -n "$created" ] && [ $((now - created)) -gt "$pool_retire_age" ]; then
      why="created $(pool_dur $((now - created))) ago"
    elif [ -n "$stopped" ] && [ $((now - stopped)) -gt "$pool_stopped_retire" ]; then
      why="stopped $(pool_dur $((now - stopped))) ago"
    fi
  fi
  local since=""
  [ "$kind" != running ] || since=$last
  if [ -n "$why" ] && { [ "$kind" != running ] || ! pool_unseen "$nn" "$touched" "$last"; } && pool_still "$nn" "$id" "$kind" "$since"; then
    if { [ -n "$mine" ] && pool_retire "$nn" "$id"; } \
        || { [ -z "$mine" ] && timeout -k 10 60 boat delete "$id" --yes --json >/dev/null 2>&1; }; then
      [ -n "$mine" ] || cl_say "deleted pool sandbox $(pool_name "$nn") ($id)"
      pool_reap_log delete "$nn" "$id" "$why"
    else
      cl_say "could not delete pool sandbox $(pool_name "$nn") ($id, $why)"
      rc=1
    fi
  fi
  pool_unlock
  return $rc
}

pool_forget() {
  local repo=$1 ids=$2 f nn id last
  pool_use_repo "$repo"
  for f in "$PL_DIR"/*.json; do
    [ -f "$f" ] || continue
    nn=${f##*/}; nn=${nn%.json}
    [[ $nn =~ ^[0-9]{2,}$ ]] || continue
    id=$(pool_json_get "$nn" .id)
    [ -z "$id" ] || ! grep -qxF "$id" <<<"$ids" || continue
    pool_lock "$nn" || continue
    id=$(pool_json_get "$nn" .id)
    last=$(pool_json_get "$nn" .lastUse)
    if { [ -z "$id" ] || ! grep -qxF "$id" <<<"$ids"; } && ! { [[ $last =~ ^[0-9]+$ ]] && [ "$last" -ge "$PR_LISTED" ]; }; then
      rm -f "$f"
      cl_say "forgot pool slot $(pool_name "$nn")${id:+ ($id)}, which boat no longer lists"
      pool_reap_log forget "$nn" "$id" "not in boat list"
    fi
    pool_unlock
  done
}

pool_reap_oneshots() {
  local listed=$1 id name stopped now rc=0
  now=$(date +%s)
  while IFS=$'\t' read -r id name stopped; do
    [ -n "$id" ] || continue
    stopped=$(pool_epoch "$stopped") || continue
    [ $((now - stopped)) -gt "$pool_stopped_retire" ] || continue
    if ! { pool_info "$id" && [ "$PI_NAME" = "$name" ] && [ "$PI_STATE" = stopped ] \
        && stopped=$(pool_epoch "$PI_STOPPED") && [ $((now - stopped)) -gt "$pool_stopped_retire" ]; }; then
      cl_say "one-shot sandbox $name ($id) changed since the list; leaving it for the next reap"
      continue
    fi
    if timeout -k 10 60 boat delete "$id" --yes --json >/dev/null 2>&1; then
      cl_say "deleted one-shot sandbox $name ($id), stopped $(pool_dur $((now - stopped))) ago"
      cl_log "\"cmd\":\"pool-reap\",\"decision\":\"delete\",\"sandbox\":$(cl_json "$name"),\"id\":$(cl_json "$id"),\"reason\":$(cl_json "one-shot stopped $((now - stopped)) s")"
    else
      cl_say "could not delete one-shot sandbox $name ($id)"
      rc=1
    fi
  done < <(jq -r '.sandboxes[]
      | select((.name | type) == "string" and (.name | test("^cargo-lane-run-[A-Za-z0-9._-]+-[0-9]+-[0-9]+$"))
          and .state == "stopped" and (.id | type) == "string" and (.stoppedAt | type) == "string")
      | [.id, .name, .stoppedAt] | @tsv' <<<"$listed" 2>/dev/null)
  return $rc
}

pool_reap() {
  local listed fd rc=0 repo nn id state created stopped d
  if ! { mkdir -p "$CL_STATE/pool" && exec {fd}>"$CL_STATE/pool-reap.lock"; }; then
    cl_say "cannot open the reaper lock $CL_STATE/pool-reap.lock"
    return 1
  fi
  flock -n "$fd" || { cl_say "another pool reap is running"; return 0; }
  cl_drift_daily_check "$(dirname "$here")"
  PR_LISTED=$(date +%s)
  pool_rows || { cl_say "pool reap: $PL_WHY; leaving every slot alone"; return 1; }
  listed=$PL_OUT
  while IFS=$'\t' read -r -u 3 repo nn id state created stopped archive ttl; do
    [ -n "$id" ] || continue
    pool_reap_one "$repo" "$nn" "$id" "$state" "$created" "$stopped" "$archive" "$ttl" </dev/null || rc=1
  done 3<<<"$PR_ROWS"
  pool_reap_oneshots "$listed" || rc=1
  for d in "$CL_STATE"/pool/*/; do
    [ -d "$d" ] || continue
    repo=$(basename "$d")
    pool_forget "$repo" "$(awk -F'\t' -v r="$repo" '$1 == r {print $3}' <<<"$PR_ROWS")"
  done
  return $rc
}

pool_status() {
  local lim rc=0 repo nn id state created stopped now last held use idle seen=""
  now=$(date +%s)
  echo "pool: $pool  max [$pool_max]  hot idle ${pool_hot_idle} s  retire after $(pool_dur "$pool_retire_age"), or $(pool_dur "$pool_stopped_retire") stopped"
  if [ "$pool_resume_window_hours" -gt 0 ]; then
    echo "golden create over a slower resume: medians of the last ${pool_resume_window_hours} h, at least ${pool_resume_min_runs} runs of each"
  else
    echo "golden create over a slower resume: off (pool_resume_window_hours=0)"
  fi
  if lim=$(timeout -k 10 20 boat limits --json 2>/dev/null) \
      && jq -e '.starts.day.remaining | numbers' >/dev/null 2>&1 <<<"$lim"; then
    jq -r --argjson r "$pool_start_reserve" \
      '"boat starts today: \(.starts.day.used // "?") used, \(.starts.day.remaining) left (pool_start_reserve=\($r))"' <<<"$lim"
  else
    echo "boat starts today: unknown (boat limits failed)"
    rc=1
  fi
  if ! pool_rows; then
    echo "slots: unknown ($PL_WHY)"
    return 1
  fi
  [ -n "$PR_ROWS" ] || echo "slots: none"
  while IFS=$'\t' read -r repo nn id state created stopped; do
    [ -n "$id" ] || continue
    pool_use_repo "$repo"
    seen+="$repo/$id"$'\n'
    held=free
    [ -e "$PL_DIR/$nn.lock" ] && pool_is_held "$nn" && held=held
    last=$(pool_last_use "$nn" "$id")
    use=-
    [ -z "$last" ] || use=$(date -u -d "@$last" +%FT%TZ)
    idle=-
    if [ "$held" = free ]; then
      last=$(pool_since "$last" "$(pool_epoch "$created")")
      [ "$last" = 0 ] || idle=$(pool_dur $((now - last)))
    fi
    printf '%-28s %-12s %-9s %-5s idle %-8s last use %s\n' "$(pool_name "$nn")" "$id" "$state" "$held" "$idle" "$use"
  done < <(sort -t $'\t' -k1,1 -k2,2 <<<"$PR_ROWS")
  for repo in "$CL_STATE"/pool/*/*.json; do
    [ -f "$repo" ] || continue
    id=$(jq -r '.id // empty' "$repo" 2>/dev/null)
    nn=${repo##*/}; nn=${nn%.json}
    pool_use_repo "$(basename "$(dirname "$repo")")"
    grep -qxF "$PL_REPO/$id" <<<"$seen" && continue
    printf '%-28s %-12s %s\n' "$(pool_name "$nn")" "${id:--}" "not in boat list (the reaper forgets it)"
  done
  return $rc
}
