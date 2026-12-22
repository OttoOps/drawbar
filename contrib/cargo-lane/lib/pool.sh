# shellcheck shell=bash
# shellcheck disable=SC2034,SC2154
# Sourced by boat-cargo: the lane's warm slots, drawn from the machine-wide pool (ADR 0019, ADR 0045).

pool_init() {
  PL_REPO=$1 PL_SLUG=$2
  PL_LEASE="" PL_ID="" PL_NAME="" PL_VIA="" PL_FROM="" PL_START=false PL_WAITED=0 PL_WHY="" PL_HYDRATED=false PL_MANIFEST=""
  PL_CHECK="" PL_CHECKED="" PL_FAILED_ID="" PL_FAILED_SLOT="" PL_AVOID_ID=${CARGO_LANE_AVOID_SANDBOX:-} PL_AVOID_SLOT=${CARGO_LANE_AVOID_SLOT:-}
  PL_DRAWBAR=$(cl_drawbar) || PL_DRAWBAR=""
}

pool_slot_prefix() {
  local LC_ALL=C s=${1,,} out="" c i
  for ((i = 0; i < ${#s}; i++)); do
    c=${s:i:1}
    case $c in
      [a-z0-9]) out+=$c ;;
      /) out+=-- ;;
      -) out+=-d ;;
      .) out+=-p ;;
      _) out+=-u ;;
      *) printf -v c -- '-x%02x' "'$c"; out+=$c ;;
    esac
  done
  printf 'pool-cargo-%s-\n' "$out"
}

# Whether recent golden creates got cargo started sooner than recent resumes, from the completion
# records in runs.jsonl. Sets PL_CHECK to the comparison, as JSON, once per acquire.
pool_golden_first() {
  local f=$CL_STATE/runs.jsonl since
  if [ -z "$PL_CHECKED" ]; then
    PL_CHECKED=1 PL_CHECK=""
    [ "$pool_resume_window_hours" -gt 0 ] || return 1
    since=$(date -u -d "$pool_resume_window_hours hours ago" +%FT%TZ) || return 1
    PL_CHECK=$({ [ ! -s "$f" ] || tail -n 50000 "$f"; } | jq -Rnc --arg since "$since" --arg p "$(pool_slot_prefix "$PL_SLUG")" \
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
    if [ "$(jq -r .choice <<<"$PL_CHECK")" = golden ] && [ "$PL_FROM" = "$snapshot_base" ]; then
      PL_CHECK=$(jq -c '.choice = "resume" | .reason = "no golden snapshot"' <<<"$PL_CHECK")
    fi
    if [ "$(jq -r .choice <<<"$PL_CHECK")" = golden ]; then
      cl_say "$(jq -r '"in the last \(.hours) h, resumed slots started cargo in a median \(.resumed_p50_ms / 1000 | round) s (\(.resumed_runs) runs) and golden creates in \(.golden_p50_ms / 1000 | round) s (\(.golden_runs) runs); creating from golden instead of resuming"' <<<"$PL_CHECK")"
    fi
  fi
  [ -n "$PL_CHECK" ] && [ "$(jq -r .choice <<<"$PL_CHECK")" = golden ]
}

# Draws one of the repository's slots from the pool for a run of TTL seconds.
# 0: got a slot; 1: nothing now; 2: boat failed on a sandbox, so another may serve a retry.
pool_acquire() {
  local ttl=$1 out rc row
  local -a args
  [ -n "$PL_DRAWBAR" ] || { PL_WHY="drawbar is not installed, and the pool hands out every sandbox"; return 1; }
  cl_snapshot_for "$PL_SLUG"
  PL_FROM=$CL_FROM
  args=(acquire cargo --repo "$PL_SLUG" --from "$PL_FROM" --ttl "$ttl" --holder-pid "$$")
  [ -z "$PL_AVOID_ID" ] || args+=(--avoid-id "$PL_AVOID_ID")
  [ -z "$PL_AVOID_SLOT" ] || args+=(--avoid-slot "$PL_AVOID_SLOT")
  ! pool_golden_first || args+=(--prefer-create)
  cl_pool_call "$PL_DRAWBAR" "${args[@]}"
  rc=$?
  out=$CL_OUT
  if [ "$rc" != 0 ]; then
    PL_WHY=$(jq -r '.error // empty' <<<"$out" 2>/dev/null)
    [ -n "$PL_WHY" ] || PL_WHY="drawbar pool acquire failed with exit $rc"
    [ "$rc" != 77 ] || return 77
    [ "$rc" = 75 ] && [ "$(jq -r .retry <<<"$out" 2>/dev/null)" = true ] || return 1
    PL_FAILED_ID=$(jq -r '.sandbox // empty' <<<"$out" 2>/dev/null)
    PL_FAILED_SLOT=$(jq -r '.slot // empty' <<<"$out" 2>/dev/null)
    return 2
  fi
  row=$(jq -r '[.lease, .id, .name, .via, (.start == true | tostring), (.waited // 0 | tostring),
      (.hydrated == true | tostring), (.from // ""), (.manifest // "")] | join("\u001f")' <<<"$out" 2>/dev/null)
  IFS=$'\x1f' read -r PL_LEASE PL_ID PL_NAME PL_VIA PL_START PL_WAITED PL_HYDRATED PL_FROM PL_MANIFEST <<<"$row"
  if [ -z "$PL_LEASE" ] || [ -z "$PL_ID" ] || [ "$PL_LEASE" = null ]; then
    PL_LEASE=""
    PL_WHY="drawbar pool acquire gave JSON cargo-lane cannot read"
    return 1
  fi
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
      [ "$fails" -lt 3 ] || return 2
    fi
    left=$((deadline - SECONDS))
    [ "$left" -gt 0 ] || return 1
    sleep $((left < 2 ? left : 2))
  done
}

pool_note() {
  "$PL_DRAWBAR" pool note "$PL_LEASE" --manifest "$1" >/dev/null
}

# Hands the slot back to the pool; with --retire, deletes it.
pool_release() {
  local lease=$PL_LEASE
  PL_LEASE=""
  cl_release "$lease" "$@"
}
