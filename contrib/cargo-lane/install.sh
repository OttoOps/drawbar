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
tools=(cargo cargo-lane mutants-remote boat-cargo)
unit=${CARGO_LANE_UNIT_DIR:-$HOME/.config/systemd/user}
sctl() { [ -n "${CARGO_LANE_UNIT_DIR:-}" ] || systemctl --user "$@" 2>/dev/null || true; }

if [ $uninstall = 1 ]; then
  for t in "${tools[@]}"; do
    if [ -L "$bin/$t" ] && [ "$(readlink "$bin/$t")" = "$prefix/bin/$t" ]; then rm -f "$bin/$t" && echo "removed $bin/$t"; fi
  done
  sctl disable --now cargo-lane-golden.timer
  rm -f "$unit/cargo-lane-golden."{service,timer} "$unit/cargo-lane.slice"
  sctl daemon-reload
  rm -rf "$prefix"
  echo "cargo-lane uninstalled; config and state are left in ~/.config/cargo-lane and ~/.local/state/cargo-lane"
  exit 0
fi

for t in "${tools[@]}"; do
  if [ -e "$bin/$t" ] && [ ! -L "$bin/$t" ]; then
    echo "install.sh: $bin/$t exists and is not a link; move it away first" >&2; exit 1
  fi
  if [ -L "$bin/$t" ] && [ "$(readlink "$bin/$t")" != "$prefix/bin/$t" ]; then
    echo "install.sh: $bin/$t links to $(readlink "$bin/$t"), not cargo-lane; move it away first" >&2; exit 1
  fi
done

rm -rf "$prefix.new"
mkdir -p "$prefix.new" "$bin"
cp -r "$src/bin" "$src/lib" "$src/systemd" "$prefix.new/"
chmod +x "$prefix.new"/bin/*
rm -rf "$prefix" && mv "$prefix.new" "$prefix"
for t in "${tools[@]}"; do ln -sfn "$prefix/bin/$t" "$bin/$t"; done

cfg=${XDG_CONFIG_HOME:-$HOME/.config}/cargo-lane/config
if [ ! -e "$cfg" ]; then
  mkdir -p "$(dirname "$cfg")"
  cp "$src/config.example" "$cfg"
  echo "wrote $cfg"
fi

mkdir -p "$unit"
sed "s|@PREFIX@|$prefix|g" "$src/systemd/cargo-lane-golden.service" > "$unit/cargo-lane-golden.service"
cp "$src/systemd/cargo-lane-golden.timer" "$unit/cargo-lane-golden.timer"
cp "$src/systemd/cargo-lane.slice" "$unit/cargo-lane.slice"
sctl daemon-reload

case ":$PATH:" in
  *":$bin:"*) ;;
  *) echo "warning: $bin is not on PATH" ;;
esac
first=$(type -P cargo || true)
[ "$(readlink -f "$first")" = "$prefix/bin/cargo" ] || echo "warning: 'cargo' on PATH is $first, not the cargo-lane shim; put $bin before ~/.cargo/bin"
echo "installed cargo-lane to $prefix; check it with: cargo-lane status"
echo "enable the daily golden-snapshot refresh with: systemctl --user enable --now cargo-lane-golden.timer"
