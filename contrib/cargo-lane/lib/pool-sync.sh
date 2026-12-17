# shellcheck shell=bash disable=SC2034
# Runs inside a pool sandbox as: bash -c SCRIPT pool-sync REPO OWNER/REPO RUN-TOKEN [MANIFEST-SHA [WIPE-PCT]] < worktree.tar.gz
# Stops what is left of an earlier run, then brings ~/REPO to exactly the tarball's tree. Files whose
# content or mode changed, and the files a changed symlink points at, get the current time as their
# mtime; unchanged files keep theirs; target/ is touched only when the disk is WIPE-PCT percent full, and then removed. The manifest of the last sync is trusted only
# when its sha256 is MANIFEST-SHA, as the desktop recorded it. Prints "digest <sha256>" and "manifest <sha256>".
set -euo pipefail
repo=$1 slug=$2 token=$3 expect=${4:-} wipe=${5:-0}
dir=$HOME/$repo
meta=$HOME/.cargo-lane
manifest=$meta/$repo.manifest
[ "$dir" != "$meta" ] || { echo "a repository named .cargo-lane cannot use a pool slot" >&2; exit 1; }
for d in "$dir" "$meta"; do
  [ ! -L "$d" ] || { echo "$d is a symlink" >&2; exit 1; }
done
mkdir -p "$dir" "$meta"
slot_stats() {
  local dline dp du dt mline mp mu mt
  dline=$(df -BM --output=pcent,used,size -- "$HOME" 2>/dev/null | awk 'NR>1{gsub(/[^0-9]/,"",$1);gsub(/[^0-9]/,"",$2);gsub(/[^0-9]/,"",$3);p=$1;u=$2;t=$3}END{printf "%s %s %s",length(p)?p:"-",length(u)?u:"-",length(t)?t:"-"}')
  read -r dp du dt <<<"${dline:-- - -}"
  mline=$(awk '/^MemTotal:/{t=$2}/^MemAvailable:/{a=$2;ha=1}/^MemFree:/{f=$2}END{if(!ha)a=f;if(t>0){u=t-a;if(u<0)u=0;printf "%d %d %d",int((u*100+t/2)/t),int(u/1024),int(t/1024)}else printf "- - -"}' /proc/meminfo 2>/dev/null || printf -- '- - -')
  read -r mp mu mt <<<"${mline:-- - -}"
  printf '%s %s %s %s %s %s %s\n' "$1" "$dp" "$du" "$dt" "$mp" "$mu" "$mt"
}
work=""
sync_exit() {
  local rc=$?
  [ "$rc" = 0 ] || slot_stats stats_end || true
  [ -z "$work" ] || rm -rf "$work"
}
trap sync_exit EXIT
slot_stats stats_start
put() {
  local t
  t=$(mktemp "$meta/.put.XXXXXX") && printf '%s\n' "$2" > "$t" && mv -fT -- "$t" "$1"
}
owner=$(cat "$meta/$repo.owner" 2>/dev/null || true)
if [ -z "$owner" ] && [ -e "$dir/.git" ]; then
  owner=$(git -C "$dir" remote get-url origin 2>/dev/null || true)
  owner=${owner%.git}
  case $owner in
    git@github.com:*) owner=${owner#git@github.com:} ;;
    https://github.com/*) owner=${owner#https://github.com/} ;;
    ssh://git@github.com/*) owner=${owner#ssh://git@github.com/} ;;
    *) owner="" ;;
  esac
  [[ $owner =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]] || owner="an unknown repository"
fi
if [ -n "$owner" ] && [ "$owner" != "$slug" ]; then
  echo "this sandbox holds $owner, not $slug" >&2
  exit 1
fi
put "$meta/$repo.owner" "$slug"
work=$(mktemp -d "$meta/sync.XXXXXX")
stage=$work/stage
mkdir "$stage"

group_members() {
  ps -e -o pid=,pgid=,stat= | awk -v g="$1" '$2 == g && $3 !~ /^Z/ {print $1; n++} END {exit !n}'
}

process_id() {
  local stat
  local -a fields
  stat=$(cat "/proc/$1/stat" 2>/dev/null) || return 1
  read -r -a fields <<<"${stat##*) }"
  [ "${fields[0]}" != Z ] || return 1
  [ -z "$2" ] || [ "${fields[2]}" = "$2" ] || return 1
  printf '%s:%s\n' "$1" "${fields[19]}"
}

has_token() {
  grep -qzx "CARGO_LANE_RUN=$2" "/proc/$1/environ" 2>/dev/null
}

runs_as_me() {
  local key uid _
  while read -r key uid _; do
    [ "$key" != Uid: ] || { [ "$uid" = "$UID" ]; return; }
  done 2>/dev/null < "/proc/$1/status"
  return 1
}

stop_run() {
  local pg=$1 tok=$2 pid id members rc n=0 sig=TERM
  local -A live=()
  while members=$(group_members "$pg"); do
    live=()
    for pid in $members; do
      id=$(process_id "$pid" "$pg") || continue
      rc=0
      has_token "$pid" "$tok" || rc=$?
      if [ "$rc" = 0 ]; then
        live[$id]=1
      elif [ "$rc" != 1 ] && [ "$(process_id "$pid" "$pg")" = "$id" ] && runs_as_me "$pid"; then
        echo "process $pid in group $pg cannot be confirmed as part of run $tok" >&2
        exit 1
      fi
    done
    [ ${#live[@]} -gt 0 ] || return 0
    [ "$n" -lt 20 ] || sig=KILL
    for id in "${!live[@]}"; do
      [ "$(process_id "${id%%:*}" "$pg")" != "$id" ] || kill "-$sig" "${id%%:*}" 2>/dev/null || true
    done
    n=$((n + 1))
    [ "$n" -gt 60 ] && { echo "an earlier cargo run on this sandbox did not stop" >&2; exit 1; }
    sleep 0.5
  done
}

stop_strays() {
  local e pid id n=0 sig=TERM
  local -A live=()
  while :; do
    live=()
    for e in /proc/[0-9]*/environ; do
      pid=${e#/proc/}; pid=${pid%/environ}
      [ "$pid" != "$$" ] || continue
      grep -qz '^CARGO_LANE_RUN=' "$e" 2>/dev/null || continue
      grep -qzxF "HOME=$HOME" "$e" 2>/dev/null || continue
      ! has_token "$pid" "$token" || continue
      id=$(process_id "$pid" "") || continue
      live[$id]=1
    done
    [ ${#live[@]} -gt 0 ] || return 0
    [ "$n" -lt 20 ] || sig=KILL
    for id in "${!live[@]}"; do
      [ "$(process_id "${id%%:*}" "")" != "$id" ] || kill "-$sig" "${id%%:*}" 2>/dev/null || true
    done
    n=$((n + 1))
    [ "$n" -gt 60 ] && { echo "a process left by an earlier cargo run on this sandbox did not stop" >&2; exit 1; }
    sleep 0.5
  done
}

put "$meta/current" "$token"
for d in runs cancelled; do [ ! -L "$meta/$d" ] || rm -f -- "$meta/$d"; done
mkdir -p "$meta/runs"
rm -f -- "$meta"/result.* "$meta"/stats.*
for f in "$meta"/runs/*; do
  [ -f "$f" ] || continue
  pg=$(cat "$f" 2>/dev/null || true)
  [[ $pg =~ ^[0-9]+$ ]] && stop_run "$pg" "${f##*/}"
  rm -f "$f"
done
stop_strays

if [[ $wipe =~ ^[0-9]+$ ]] && [ "$wipe" -gt 0 ] && [ -d "$dir/target" ] && [ ! -L "$dir/target" ]; then
  used=$(df --output=pcent -- "$HOME" 2>/dev/null | tail -n 1 | tr -dc 0-9)
  if [ -n "$used" ] && [ "$used" -ge "$wipe" ]; then
    rm -rf -- "$dir/target"
    echo "this sandbox's disk is ${used}% full (limit ${wipe}%); removed ~/$repo/target, so this build starts cold" >&2
    slot_stats stats_start
  fi
fi

find "$dir" -mindepth 1 \( -path "$dir/target" -prune \) -o -type d ! -perm -u=rwx -exec chmod u+rwx {} +
chmod u+rwx "$dir"
tar xzpf - -C "$stage"
if [ -d "$stage/target" ] && [ ! -L "$stage/target" ]; then rm -rf "$stage/target"; fi

declare -A old_hash=() old_stat=() cur=() new=()

if [ -n "$expect" ] && [ -f "$manifest" ] && [ "$(sha256sum < "$manifest" | cut -c1-64)" = "$expect" ]; then
  while IFS= read -r -d '' rec; do
    h=${rec%% *}; rest=${rec#* }
    st=${rest%% *}; p=${rest#* }
    old_hash[$p]=$h; old_stat[$p]=$st
  done < "$manifest"
fi

tree_stat() {
  (cd "$1" && find . -mindepth 1 \( -path ./target -type d -prune \) -o \( -type f -o -type l \) -printf '%s:%T@:%C@:%m %P\0') > "$2"
}

hash_into() {
  local root=$1 p h line n=0
  local -n into=$2
  local -A mode=()
  local -a files=() links=()
  shift 2
  for p in "$@"; do
    if [ -L "$root/$p" ]; then links+=("$p"); else files+=("$p"); fi
  done
  if [ ${#files[@]} -gt 0 ]; then
    printf '%s\0' "${files[@]}" > "$work/list"
    (cd "$root" && xargs -0 sha256sum -z -- < "$work/list") > "$work/sums"
    (cd "$root" && xargs -0 stat --printf '%a %n\0' -- < "$work/list") > "$work/modes"
    while IFS= read -r -d '' line; do mode[${line#* }]=${line%% *}; done < "$work/modes"
    while IFS= read -r -d '' line; do
      p=${line:66}
      [ -n "${mode[$p]-}" ] || { echo "no mode for $root/$p" >&2; exit 1; }
      into[$p]=${line:0:64}m${mode[$p]}
      n=$((n + 1))
    done < "$work/sums"
    [ "$n" = ${#files[@]} ] || { echo "hashed $n of ${#files[@]} files under $root" >&2; exit 1; }
  fi
  for p in "${links[@]}"; do
    h=$( { printf 'symlink:'; readlink -- "$root/$p"; } | sha256sum)
    into[$p]=${h:0:64}l
  done
}

tree_stat "$dir" "$work/live"
stale=()
while IFS= read -r -d '' rec; do
  st=${rec%% *}; p=${rec#* }
  if [ "${old_stat[$p]-}" = "$st" ]; then cur[$p]=${old_hash[$p]}; else stale+=("$p"); fi
done < "$work/live"
hash_into "$dir" cur "${stale[@]}"

tree_stat "$stage" "$work/staged"
all=()
while IFS= read -r -d '' rec; do all+=("${rec#* }"); done < "$work/staged"
hash_into "$stage" new "${all[@]}"

removed=0 changed=0 links=()
for p in "${!cur[@]}"; do
  [ -n "${new[$p]+x}" ] && continue
  rm -f -- "${dir:?}/$p"
  removed=$((removed + 1))
done
for p in "${!new[@]}"; do
  [ "${cur[$p]-}" = "${new[$p]}" ] && continue
  case $p in */*) d=${p%/*} ;; *) d=. ;; esac
  [ "$d" = . ] || { [ -d "$dir/$d" ] && [ ! -L "$dir/$d" ]; } || { rm -rf -- "${dir:?}/$d"; mkdir -p -- "$dir/$d"; }
  if [ -d "$dir/$p" ] && [ ! -L "$dir/$p" ]; then rm -rf -- "${dir:?}/$p"; fi
  cp -P --preserve=mode --remove-destination -- "$stage/$p" "$dir/$p"
  touch -h -- "$dir/$p"
  [ ! -L "$dir/$p" ] || links+=("$p")
  changed=$((changed + 1))
done
real=$(realpath -- "$dir")
for p in "${links[@]}"; do
  t=""
  IFS= read -r -d '' t < <(realpath -ez -- "$dir/$p" 2>/dev/null) || continue
  case $t in
    "$real"/target|"$real"/target/*) ;;
    "$real"/*) find "$t" -type f -exec touch -- {} + ;;
  esac
done
(cd "$dir" && find . -mindepth 1 \( -path ./target -type d -prune \) -o \( ! -type d ! -type f ! -type l -exec rm -f -- {} + \))
find "$dir" -mindepth 1 -maxdepth 1 ! -name target -type d -exec find {} -depth -type d -empty -delete \;

tree_stat "$dir" "$work/after"
tmp=$(mktemp "$meta/.manifest.XXXXXX")
while IFS= read -r -d '' rec; do
  st=${rec%% *}; p=${rec#* }
  [ -n "${new[$p]+x}" ] || continue
  printf '%s %s %s\0' "${new[$p]}" "$st" "$p" >> "$tmp"
done < "$work/after"
mv -fT -- "$tmp" "$manifest"
digest=$(for p in "${!new[@]}"; do printf '%s %s\0' "${new[$p]}" "$p"; done | sort -z | sha256sum)
printf 'synced %d changed, %d removed\n' "$changed" "$removed" >&2
printf 'digest %s\n' "${digest:0:64}"
printf 'manifest %s\n' "$(sha256sum < "$manifest" | cut -c1-64)"
