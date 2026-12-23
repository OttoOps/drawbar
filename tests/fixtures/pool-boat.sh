#!/bin/sh
D=$FAKE_BOAT_DIR
printf '%s\n' "$*" >> "$D/calls"
mkdir -p "$D/boxes"
stamp() { date -u -d "@$1" +%Y-%m-%dT%H:%M:%SZ; }
now=$(date +%s)
box_json() {
  b=$D/boxes/$1
  stopped=null
  [ -s "$b/stopped" ] && stopped="\"$(cat "$b/stopped")\""
  ttl=$(cat "$b/ttl")
  printf '{"id":"%s","name":"%s","state":"%s","hydrated":true,"createdAt":"%s","stoppedAt":%s,"archiveAfter":"%s","ttlSeconds":%s}' \
    "$1" "$(cat "$b/name")" "$(cat "$b/state")" "$(cat "$b/created")" "$stopped" "$(stamp $(( $(cat "$b/touched") + ttl )))" "$ttl"
}
arg_after() {
  want=$1; shift
  while [ $# -gt 0 ]; do [ "$1" = "$want" ] && { printf '%s' "$2"; return; }; shift; done
}
spend() { echo $(( $(cat "$D/used" 2>/dev/null || echo 0) + 1 )) > "$D/used"; }
case $1 in
  limits)
    used=$(cat "$D/used" 2>/dev/null || echo 0)
    left=$(cat "$D/starts_left" 2>/dev/null || echo 500)
    printf '{"canStart":true,"startWindowFull":null,"planIncluded":%s,"starts":{"day":{"used":%s,"remaining":%s,"limit":%s},"hour":%s,"minute":{"remaining":%s}}}\n' "$(cat "$D/plan" 2>/dev/null || echo '{"vmHoursRemaining":500}')" "$used" $((left - used)) "$(cat "$D/day_limit" 2>/dev/null || echo null)" "$(cat "$D/hour" 2>/dev/null || echo '{"remaining":100}')" "$(cat "$D/minute" 2>/dev/null || echo 10)" ;;
  list)
    printf '{"sandboxes":['
    sep=""
    for b in "$D"/boxes/*; do
      [ -d "$b" ] || continue
      printf '%s' "$sep"; box_json "${b##*/}"; sep=","
    done
    printf ']}\n' ;;
  info)
    [ -d "$D/boxes/$2" ] || { echo '{"error":"not_found"}'; exit 1; }
    printf '{"sandbox":'; box_json "$2"; printf '}\n' ;;
  new)
    if [ -s "$D/new_fails" ]; then cat "$D/new_fails"; exit 1; fi
    [ ! -s "$D/new_sleep" ] || sleep "$(cat "$D/new_sleep")"
    spend
    seq=$(( $(cat "$D/seq" 2>/dev/null || echo 0) + 1 )); echo $seq > "$D/seq"
    id=bx_$seq
    mkdir -p "$D/boxes/$id"
    arg_after --name "$@" > "$D/boxes/$id/name"
    echo running > "$D/boxes/$id/state"
    stamp "$now" > "$D/boxes/$id/created"
    : > "$D/boxes/$id/stopped"
    echo "$now" > "$D/boxes/$id/touched"
    arg_after --ttl "$@" > "$D/boxes/$id/ttl"
    if [ -e "$D/new_lost" ]; then echo 'connection lost' >&2; exit 1; fi
    if [ -e "$D/new_partial" ]; then printf '{"event":"created","id":"%s"}\n{"error":"setup_failed"}\n' "$id"; exit 1; fi
    printf '{"event":"created","id":"%s"}\n{"event":"ready","id":"%s"}\n' "$id" "$id" ;;
  resume)
    [ -d "$D/boxes/$2" ] || { echo '{"error":"not_found"}'; exit 1; }
    if [ -s "$D/resume_fails" ]; then cat "$D/resume_fails"; exit 1; fi
    spend
    echo running > "$D/boxes/$2/state"; : > "$D/boxes/$2/stopped"
    echo "$now" > "$D/boxes/$2/touched"; arg_after --ttl "$@" > "$D/boxes/$2/ttl"
    echo '{"event":"resumed"}' ;;
  extend)
    [ -d "$D/boxes/$2" ] && [ ! -e "$D/extend_fails" ] || exit 1
    echo "$now" > "$D/boxes/$2/touched"; arg_after --ttl "$@" > "$D/boxes/$2/ttl" ;;
  stop)
    [ -d "$D/boxes/$2" ] || exit 1
    echo stopped > "$D/boxes/$2/state"; stamp "$now" > "$D/boxes/$2/stopped" ;;
  delete)
    rc=0
    [ -d "$D/boxes/$2" ] && [ ! -e "$D/delete_fails" ] && rm -r "$D/boxes/$2" || rc=1
    if [ -e "$D/hold_delete" ]; then
      : > "$D/deleting"
      while [ -e "$D/hold_delete" ] && [ -d "/proc/$PPID" ]; do sleep 0.05; done
    fi
    exit "$rc" ;;
  snapshot)
    [ "$(cat "$D/boxes/$2/state" 2>/dev/null)" = stopped ] && [ ! -e "$D/snapshot_fails" ] || exit 1
    echo "$3" >> "$D/snapshots" ;;
  snapshots)
    [ "${XDG_CONFIG_HOME:-}" = "$(cat "$D/snapshots_home" 2>/dev/null)" ] || { echo '{"error":"forbidden"}'; exit 1; }
    printf '{"named":[{"name":"rust-base"}],"saved":['
    sep=""
    while read -r name; do printf '%s{"name":"%s"}' "$sep" "$name"; sep=","; done < "$D/snapshots" 2>/dev/null
    printf ']}\n' ;;
  *) exit 2 ;;
esac
