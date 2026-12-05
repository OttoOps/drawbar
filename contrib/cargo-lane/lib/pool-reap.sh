# shellcheck shell=bash
# shellcheck disable=SC2034,SC2154
# Sourced by cargo-lane: the pool reaper and pool status (ADR 0019).

# shellcheck source=pool.sh
. "$here/../lib/pool.sh"

PR_STOPPED_DAYS=13

pool_rows() {
  local out
  PR_ROWS=""
  out=$(timeout -k 10 20 boat list --all --json 2>/dev/null) || { PL_WHY="boat list failed"; return 1; }
  PR_ROWS=$(jq -r '
      def epoch: if type == "string" then (sub("\\.[0-9]+"; "") | try fromdateiso8601 catch "") else "" end;
      if (.sandboxes | type) != "array" then error("no sandbox list") else .sandboxes[] end
      | select((.name | type) == "string" and (.name | startswith("pool-cargo-")))
      | (.name | capture("^pool-cargo-(?<repo>[A-Za-z0-9._-]+)-(?<nn>[0-9]{2,})$")) as $m
      | select($m.repo != "." and $m.repo != "..")
      | if (.id | type) != "string" or (.state | type) != "string" then error("incomplete entry") else . end
      | [$m.repo, $m.nn, .id, .state, (.createdAt | epoch), (.stoppedAt | epoch)] | @tsv' <<<"$out" 2>/dev/null) \
    || { PL_WHY="boat list returned JSON cargo-lane cannot read"; return 1; }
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

pool_reap_one() {
  local nn=$2 id=$3 state=$4 created=$5 stopped=$6 last mine="" now why=""
  pool_use_repo "$1"
  mkdir -p "$PL_DIR" 2>/dev/null || { cl_say "cannot use $PL_DIR; leaving $(pool_name "$nn") alone"; return 1; }
  pool_lock "$nn" || return 0
  [ "$(pool_json_get "$nn" .id)" = "$id" ] && mine=1
  last=$(pool_last_use "$nn" "$id")
  if [ -n "$last" ] && [ "$last" -ge "$PR_LISTED" ]; then pool_unlock; return 0; fi
  now=$(date +%s)
  case $(pool_state_kind "$state") in
    running)
      if [ -n "$mine" ] && [ "$(pool_json_get "$nn" .retire)" = true ]; then
        why="marked for deletion"
      else
        last=$(pool_since "$last" "$created")
        if [ $((now - last)) -gt "$pool_hot_idle" ]; then
          if timeout -k 10 300 boat stop "$id" --json >/dev/null 2>&1; then
            [ -z "$mine" ] || pool_json_set "$nn" --argjson now "$(date +%s)" '.reaped = $now' || true
            cl_say "stopped pool sandbox $(pool_name "$nn") ($id), idle $(pool_dur $((now - last)))"
            pool_reap_log stop "$nn" "$id" "idle $((now - last)) s"
          else
            cl_say "could not stop pool sandbox $(pool_name "$nn") ($id)"
            pool_unlock
            return 1
          fi
        fi
      fi ;;
    stopped)
      if [ -n "$mine" ] && [ "$(pool_json_get "$nn" .retire)" = true ]; then
        why="marked for deletion"
      elif [ -n "$created" ] && [ $((now - created)) -gt $((pool_retire_days * 86400)) ]; then
        why="created $(pool_dur $((now - created))) ago"
      elif [ -n "$stopped" ] && [ $((now - stopped)) -gt $((PR_STOPPED_DAYS * 86400)) ]; then
        why="stopped $(pool_dur $((now - stopped))) ago"
      fi ;;
  esac
  if [ -n "$why" ]; then
    if { [ -n "$mine" ] && pool_retire "$nn" "$id"; } \
        || { [ -z "$mine" ] && timeout -k 10 60 boat delete "$id" --yes --json >/dev/null 2>&1; }; then
      [ -n "$mine" ] || cl_say "deleted pool sandbox $(pool_name "$nn") ($id)"
      pool_reap_log delete "$nn" "$id" "$why"
    else
      cl_say "could not delete pool sandbox $(pool_name "$nn") ($id, $why)"
      pool_unlock
      return 1
    fi
  fi
  pool_unlock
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

pool_reap() {
  local fd rc=0 repo nn id state created stopped d
  if ! { mkdir -p "$CL_STATE/pool" && exec {fd}>"$CL_STATE/pool/reap.lock"; }; then
    cl_say "cannot open the reaper lock in $CL_STATE/pool"
    return 1
  fi
  flock -n "$fd" || { cl_say "another pool reap is running"; return 0; }
  PR_LISTED=$(date +%s)
  pool_rows || { cl_say "pool reap: $PL_WHY; leaving every slot alone"; return 1; }
  while IFS=$'\t' read -r -u 3 repo nn id state created stopped; do
    [ -n "$id" ] || continue
    pool_reap_one "$repo" "$nn" "$id" "$state" "$created" "$stopped" </dev/null || rc=1
  done 3<<<"$PR_ROWS"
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
  echo "pool: $pool  max [$pool_max]  hot idle ${pool_hot_idle} s  retire after ${pool_retire_days} days"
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
      last=$(pool_since "$last" "$created")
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
