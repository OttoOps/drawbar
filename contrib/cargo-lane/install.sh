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
units=(cargo-lane-golden.service cargo-lane-golden.timer cargo-lane-pool.service cargo-lane-pool.timer cargo-lane.slice)
unit=${CARGO_LANE_UNIT_DIR:-$HOME/.config/systemd/user}
sctl() { [ -n "${CARGO_LANE_UNIT_DIR:-}" ] || systemctl --user "$@" 2>/dev/null || true; }

owned() { [ -f "$prefix/$marker" ]; }
if [ -e "$prefix" ] && ! owned && [ -n "$(ls -A "$prefix" 2>/dev/null)" ]; then
  echo "install.sh: $prefix exists and is not a cargo-lane install; pick another --prefix" >&2; exit 1
fi

if [ $uninstall = 1 ]; then
  if [ -z "${CARGO_LANE_UNIT_DIR:-}" ] && [ -e "$unit/cargo-lane-pool.service" ] && systemctl --user show-environment >/dev/null 2>&1; then
    timer=$(systemctl --user is-active cargo-lane-pool.timer 2>/dev/null || true)
    quiesce=(cargo-lane-pool.service)
    [ ! -e "$unit/cargo-lane-pool.timer" ] || quiesce=(cargo-lane-pool.timer cargo-lane-pool.service)
    if ! systemctl --user stop "${quiesce[@]}"; then
      [ "$timer" != active ] || systemctl --user start cargo-lane-pool.timer 2>/dev/null || true
      echo "install.sh: could not stop cargo-lane-pool.service; stop it, then run --uninstall again" >&2; exit 1
    fi
  fi
  sctl disable --now cargo-lane-golden.timer cargo-lane-pool.timer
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
  *[\"\\]*|*$'\n'*) echo "install.sh: systemd cannot run a unit from a prefix with a quote, backslash or newline in it; pick another --prefix" >&2; exit 1 ;;
esac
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
: > "$stage/$marker"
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
for u in cargo-lane-golden.service cargo-lane-pool.service; do
  service=$(<"$src/systemd/$u")
  printf '%s\n' "${service//@PREFIX@/"$exec_prefix"}" > "$unit/$u"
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
