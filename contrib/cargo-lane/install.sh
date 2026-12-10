#!/usr/bin/env bash
# usage: install.sh [--prefix DIR] [--bin DIR] [--uninstall]   (CARGO_LANE_UNIT_DIR overrides the systemd unit dir and skips systemctl)
# Copies cargo-lane to PREFIX (default ~/.local/opt/cargo-lane) and links cargo, cargo-lane,
# mutants-remote and boat-cargo into BIN (default ~/.local/bin). BIN must come before ~/.cargo/bin on PATH.
set -euo pipefail
src=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
prefix=$HOME/.local/opt/cargo-lane
bin=$HOME/.local/bin
uninstall=0
while [ $# -gt 0 ]; do
  case $1 in
    --prefix) prefix=$2; shift 2 ;;
    --bin) bin=$2; shift 2 ;;
    --uninstall) uninstall=1; shift ;;
    *) echo "install.sh: unknown arg $1" >&2; exit 2 ;;
  esac
done
prefix=$(realpath -m -- "$prefix" && echo .)
prefix=${prefix%$'\n.'}
bin=$(realpath -m -- "$bin" && echo .)
bin=${bin%$'\n.'}
marker=.cargo-lane-install
tools=(cargo cargo-lane mutants-remote boat-cargo)
units=(cargo-lane-golden.service cargo-lane-golden.timer cargo-lane-pool.service cargo-lane-pool.timer cargo-lane-sccache.service cargo-lane.slice)
unit=${CARGO_LANE_UNIT_DIR:-$HOME/.config/systemd/user}
sctl() { [ -n "${CARGO_LANE_UNIT_DIR:-}" ] || systemctl --user "$@" 2>/dev/null || true; }

owned() { [ -f "$prefix/$marker" ]; }
if [ -e "$prefix" ] && ! owned && [ -n "$(ls -A "$prefix" 2>/dev/null)" ]; then
  echo "install.sh: $prefix exists and is not a cargo-lane install; pick another --prefix" >&2; exit 1
fi

if [ $uninstall = 1 ]; then
  if [ -z "${CARGO_LANE_UNIT_DIR:-}" ] && [ -e "$unit/cargo-lane-pool.service" ]; then
    if ! systemctl --user show-environment >/dev/null 2>&1; then
      echo "install.sh: cannot reach the systemd user manager to stop cargo-lane-pool.service, so nothing was removed; run --uninstall again where systemctl --user works, or with CARGO_LANE_UNIT_DIR=$unit if this machine runs no user manager" >&2; exit 1
    fi
    timer=$(systemctl --user is-active cargo-lane-pool.timer 2>/dev/null || true)
    quiesce=(cargo-lane-pool.service)
    [ ! -e "$unit/cargo-lane-pool.timer" ] || quiesce=(cargo-lane-pool.timer cargo-lane-pool.service)
    if ! systemctl --user stop "${quiesce[@]}"; then
      [ "$timer" != active ] || systemctl --user start cargo-lane-pool.timer 2>/dev/null || true
      echo "install.sh: could not stop cargo-lane-pool.service; stop it, then run --uninstall again" >&2; exit 1
    fi
  fi
  sctl disable --now cargo-lane-golden.timer cargo-lane-pool.timer
  if [ -z "${CARGO_LANE_UNIT_DIR:-}" ] && [ -e "$unit/cargo-lane-sccache.service" ] \
     && ! systemctl --user stop cargo-lane-sccache.service 2>/dev/null; then
    echo "warning: could not stop cargo-lane-sccache.service; its sccache server exits on its own at sccache's idle timeout"
  fi
  for t in "${tools[@]}"; do
    if [ -L "$bin/$t" ] && [ "$(readlink "$bin/$t")" = "$prefix/bin/$t" ]; then rm -f "$bin/$t" && echo "removed $bin/$t"; fi
  done
  for u in "${units[@]}"; do rm -f "$unit/$u"; done
  rm -f "$unit/cargo-lane.slice.d/50-cargo-lane-cpu.conf"
  rmdir "$unit/cargo-lane.slice.d" 2>/dev/null || true
  sctl daemon-reload
  if owned; then rm -rf "$prefix"; fi
  echo "cargo-lane uninstalled; config and state are left in ~/.config/cargo-lane and ~/.local/state/cargo-lane"
  exit 0
fi

case $prefix in
  *[\"\\[:cntrl:]]*) echo "install.sh: systemd cannot run a unit from a prefix with a quote, backslash or control character in it; pick another --prefix" >&2; exit 1 ;;
esac
unit_dir_ok() { case $1 in ''|*[\"\\:[:cntrl:]]*) return 1 ;; esac; }
if ! unit_dir_ok "$bin"; then
  echo "install.sh: the services' PATH cannot hold a --bin with a quote, backslash, colon or control character in it; pick another --bin" >&2; exit 1
fi
path_dirs=("${bin//%/%%}")
boat_cmd=$(type -P boat || true)
boat_dir=""
[ -z "$boat_cmd" ] || boat_dir=$(cd "$(dirname "$boat_cmd")" && pwd) || boat_dir=""
if [ -z "$boat_dir" ]; then
  echo "warning: boat is not on PATH; the reaper finds it only in $bin, ~/.local/bin, ~/.cargo/bin, /usr/local/bin, /usr/bin or /bin"
elif unit_dir_ok "$boat_dir"; then
  path_dirs+=("${boat_dir//%/%%}")
else
  echo "warning: boat is in $boat_dir, which the services' PATH cannot hold; the reaper will not find it there"
fi
path_dirs+=(%h/.local/bin %h/.cargo/bin /usr/local/bin /usr/bin /bin)
sccache_cmd=$(type -P sccache || true)
sccache_dir=""
[ -z "$sccache_cmd" ] || sccache_dir=$(cd "$(dirname "$sccache_cmd")" && pwd) || sccache_dir=""
if [ -n "$sccache_dir" ] && unit_dir_ok "$sccache_dir"; then
  path_dirs+=("${sccache_dir//%/%%}")
elif [ -n "$sccache_dir" ]; then
  echo "warning: sccache is in $sccache_dir, which the services' PATH cannot hold; cargo-lane-sccache.service will not find it there"
fi
for t in "${tools[@]}"; do
  if [ -e "$bin/$t" ] && [ ! -L "$bin/$t" ]; then
    echo "install.sh: $bin/$t exists and is not a link; move it away first" >&2; exit 1
  fi
  if [ -L "$bin/$t" ] && [ "$(readlink "$bin/$t")" != "$prefix/bin/$t" ]; then
    echo "install.sh: $bin/$t links to $(readlink "$bin/$t"), not cargo-lane; move it away first" >&2; exit 1
  fi
done

mkdir -p "$(dirname "$prefix")" "$bin"
stage=$(mktemp -d "$(dirname "$prefix")/.cargo-lane-stage.XXXXXX")
trap 'rm -rf "$stage"' EXIT
cp -r "$src/bin" "$src/lib" "$src/systemd" "$stage/"
chmod +x "$stage"/bin/*
src_real=$(realpath -e -- "$src" 2>/dev/null || printf '%s\n' "$src")
src_commit=$(git -C "$src_real" --no-optional-locks -c core.fsmonitor=false rev-parse HEAD 2>/dev/null || true)
src_dirty=0
if [ -n "$src_commit" ] && [ -n "$(git -C "$src_real" --no-optional-locks -c core.fsmonitor=false status --porcelain -- "$src_real" 2>/dev/null || true)" ]; then
  src_dirty=1
fi
{
  case $src_real in *$'\n'*) ;; *) printf 'source=%s\n' "$src_real" ;; esac
  [ -z "$src_commit" ] || printf 'commit=%s\n' "$src_commit"
  printf 'dirty=%s\n' "$src_dirty"
  printf 'installed_at=%s\n' "$(date -u +%FT%TZ)"
} > "$stage/$marker"
if owned; then rm -rf "$prefix"; else rmdir "$prefix" 2>/dev/null || true; fi
mv "$stage" "$prefix"
trap - EXIT
for t in "${tools[@]}"; do ln -sfn "$prefix/bin/$t" "$bin/$t"; done

cfg=${XDG_CONFIG_HOME:-$HOME/.config}/cargo-lane/config
if [ ! -e "$cfg" ]; then
  mkdir -p "$(dirname "$cfg")"
  cp "$src/config.example" "$cfg"
  echo "wrote $cfg"
fi

mkdir -p "$unit"
exec_prefix=${prefix//%/%%}
service_path=""
for d in "${path_dirs[@]}"; do
  case ":$service_path:" in *":$d:"*) ;; *) service_path=${service_path:+$service_path:}$d ;; esac
done
for u in cargo-lane-golden.service cargo-lane-pool.service cargo-lane-sccache.service; do
  service=$(<"$src/systemd/$u")
  service=${service//@PREFIX@/"$exec_prefix"}
  printf '%s\n' "${service//@PATH@/"$service_path"}" > "$unit/$u"
done
cp "$src/systemd/cargo-lane-golden.timer" "$src/systemd/cargo-lane-pool.timer" "$src/systemd/cargo-lane.slice" "$unit/"
mkdir -p "$unit/cargo-lane.slice.d"
printf '[Slice]\nCPUQuota=%d%%\n' $(( $(nproc) * 50 )) > "$unit/cargo-lane.slice.d/50-cargo-lane-cpu.conf"
sctl daemon-reload

case ":$PATH:" in
  *":$bin:"*) ;;
  *) echo "warning: $bin is not on PATH" ;;
esac
first=$(type -P cargo || true)
[ "$(readlink -f "$first")" = "$prefix/bin/cargo" ] || echo "warning: 'cargo' on PATH is $first, not the cargo-lane shim; put $bin before ~/.cargo/bin"
echo "installed cargo-lane to $prefix; check it with: cargo-lane status"
echo "enable the daily golden-snapshot refresh with: systemctl --user enable --now cargo-lane-golden.timer"
echo "enable the pool reaper, which stops idle sandboxes every minute, with: systemctl --user enable --now cargo-lane-pool.timer"
