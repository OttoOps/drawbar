#!/usr/bin/env bash
set -euo pipefail

REPO=OttoOps/drawbar
RELEASES="${DRAWBAR_RELEASES_URL:-https://github.com/$REPO/releases}"
BIN_DIR="$HOME/.local/bin"
INSTALLED="$HOME/.local/opt/drawbar/drawbar"

usage() {
  cat <<EOF
usage: $0 [--version vX.Y.Z] [--target TRIPLE] [--force] [--adopt-legacy] [--timers] [--drawbard] [--prune-worktrees]
       $0 --archive FILE --sums SHA256SUMS [--force] [--adopt-legacy] [--timers] [--drawbard] [--prune-worktrees]
       $0 --uninstall

Installs drawbar as ~/.local/bin/git and ~/.local/bin/drawbar, and on Linux
the cargo lane as ~/.local/bin/cargo. By default it
downloads the latest release from $REPO and checks it against the release's
SHA256SUMS, and with gh signed in, its build provenance too. Then it runs
drawbar install from the unpacked archive, which copies the binary to
~/.local/opt/drawbar and links it.

  --version vX.Y.Z   install that release instead of the latest
  --target TRIPLE    release build to fetch (default: musl on Linux, the Mac's own arch)
  --archive, --sums  install a release archive already on disk, checked against SHA256SUMS
  --force            passed to drawbar install: replace a ~/.local/bin/git,
                     ~/.local/bin/drawbar or cargo lane link that drawbar did
                     not make
  --adopt-legacy     passed to drawbar install: replace the agent-git wrapper's link
  --timers           passed to drawbar install: install and enable the systemd
                     user timers (Linux only)
  --drawbard         passed to drawbar install: install, enable and restart the
                     drawbard systemd user service (Linux only)
  --prune-worktrees  passed to drawbar install: install and enable the daily
                     systemd user timer that removes merged worktrees and
                     their gone branches (Linux only)
  --uninstall        run drawbar uninstall: remove what drawbar install added and
                     put back what it replaced

DRAWBAR_RELEASES_URL replaces https://github.com/$REPO/releases as the
download base (https, or plain http on 127.0.0.1 or localhost).
EOF
}

die() {
  echo "install.sh: $*" >&2
  exit 1
}

case "$(uname -s)" in
  Linux) OS=linux ;;
  Darwin) OS=macos ;;
  *) die "unsupported OS $(uname -s); drawbar runs on Linux and macOS" ;;
esac

MODE=install VERSION="" TARGET="" ARCHIVE="" SUMS=""
PASS=()
need() { if [ "$#" -lt 2 ] || [ -z "$2" ]; then die "$1 needs a value"; fi; }
older_than() {
  case "$1" in
    [0-9]*.[0-9]*.[0-9]*) ;;
    *) return 0 ;;
  esac
  local IFS=. i
  local -a have want
  read -r -a have <<<"$1"
  read -r -a want <<<"$2"
  for i in 0 1 2; do
    if [ "$((10#${have[i]}))" -ne "$((10#${want[i]}))" ]; then
      [ "$((10#${have[i]}))" -lt "$((10#${want[i]}))" ]
      return
    fi
  done
  return 1
}
while [ "$#" -gt 0 ]; do
  case "$1" in
    --version) need "$@"; VERSION="$2"; shift 2 ;;
    --target) need "$@"; TARGET="$2"; shift 2 ;;
    --archive) need "$@"; ARCHIVE="$2"; shift 2 ;;
    --sums) need "$@"; SUMS="$2"; shift 2 ;;
    --force | --adopt-legacy | --timers | --drawbard | --prune-worktrees) PASS+=("$1"); shift ;;
    --uninstall) MODE=uninstall; shift ;;
    -h | --help) usage; exit 0 ;;
    *) usage >&2; exit 2 ;;
  esac
done
if [ "$MODE" = uninstall ] && [ -n "$VERSION$TARGET$ARCHIVE$SUMS${PASS[*]:-}" ]; then
  die "--uninstall takes no other option"
fi
if [ -n "$ARCHIVE$SUMS" ]; then
  if [ -z "$ARCHIVE" ] || [ -z "$SUMS" ]; then die "--archive and --sums go together"; fi
  if [ -n "$VERSION$TARGET" ]; then die "--archive cannot be combined with --version or --target"; fi
fi
if [ "$OS" = macos ]; then
  for flag in --timers --drawbard --prune-worktrees; do
    if [[ " ${PASS[*]:-} " == *" $flag "* ]]; then
      die "$flag installs systemd user units, which macOS does not have"
    fi
  done
fi

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

detect_target() {
  local arch
  case "$(uname -m)" in
    x86_64 | amd64) arch=x86_64 ;;
    aarch64 | arm64) arch=aarch64 ;;
    *) die "no release build for $(uname -m)" ;;
  esac
  case "$OS" in
    linux) echo "$arch-unknown-linux-musl" ;;
    macos)
      if [ "$arch" = x86_64 ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null)" = 1 ]; then
        arch=aarch64
      fi
      echo "$arch-apple-darwin"
      ;;
  esac
}

fetch() {
  curl -fsSL --proto-redir "=${RELEASES%%:*}" -o "$2" "$1" || die "download failed: $1"
}

latest_tag() {
  local url
  url="$(curl -fsSLI --proto-redir "=${RELEASES%%:*}" -o /dev/null -w '%{url_effective}' "$RELEASES/latest")" \
    || die "could not reach $RELEASES/latest"
  case "${url##*/}" in
    v[0-9]*) echo "${url##*/}" ;;
    *) die "no published release at $RELEASES yet" ;;
  esac
}

sha256() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  else
    shasum -a 256 "$1" | awk '{print $1}'
  fi
}

verify_sum() {
  local name want got
  name="$(basename "$1")"
  want="$(awk -v n="$name" '{ f = $2; sub(/^\*/, "", f) } f == n { print $1; exit }' "$2")"
  [ -n "$want" ] || die "$name is not listed in $2"
  got="$(sha256 "$1")"
  [ "$got" = "$want" ] || die "checksum mismatch for $name: SHA256SUMS says $want, the file is $got"
  echo "Checksum OK: $name"
}

verify_provenance() {
  if ! command -v gh >/dev/null 2>&1 || ! gh auth status >/dev/null 2>&1; then
    echo "gh is missing or not signed in; skipped the provenance check (gh attestation verify)."
    return
  fi
  gh attestation verify "$1" -R "$REPO" >/dev/null || die "gh attestation verify failed for $(basename "$1")"
  echo "Provenance OK: $(basename "$1") has a build attestation from $REPO"
}

install_release() {
  local archive sums name dir tag rc=0
  if [ -n "$ARCHIVE" ]; then
    archive="$ARCHIVE" sums="$SUMS"
  else
    if [[ ! "$RELEASES" =~ ^(https://|http://(127\.0\.0\.1|localhost)(:[0-9]+)?(/|$)) ]]; then
      die "DRAWBAR_RELEASES_URL must be https (plain http only on 127.0.0.1 or localhost): $RELEASES"
    fi
    tag="${VERSION:-$(latest_tag)}"
    case "$tag" in v*) ;; *) tag="v$tag" ;; esac
    name="drawbar-${tag#v}-${TARGET:-$(detect_target)}.tar.gz"
    fetch "$RELEASES/download/$tag/$name" "$WORK/$name"
    fetch "$RELEASES/download/$tag/SHA256SUMS" "$WORK/SHA256SUMS"
    archive="$WORK/$name" sums="$WORK/SHA256SUMS"
  fi
  verify_sum "$archive" "$sums"
  if [ -n "$ARCHIVE" ]; then
    echo "Local archive: provenance not checked; run gh attestation verify $archive -R $REPO for a release download."
  else
    verify_provenance "$archive"
  fi
  name="$(basename "$archive")"
  case "$name" in
    drawbar-*.tar.gz) ;;
    *) die "$name is not a drawbar release archive (drawbar-<version>-<target>.tar.gz)" ;;
  esac
  mkdir "$WORK/x"
  tar -xzf "$archive" -C "$WORK/x"
  dir="$WORK/x/${name%.tar.gz}"
  [ -f "$dir/drawbar" ] || die "$name has no ${name%.tar.gz}/drawbar"
  "$dir/drawbar" --version >/dev/null 2>&1 || die "the drawbar in $name does not run on this machine; is it the right target?"
  help=""
  taken=""
  displaced="$(dirname "$INSTALLED")/displaced"
  units="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
  if [ -d "$displaced/units" ]; then
    while IFS= read -r -d '' kept; do
      [ "$kept" -ef "$units/${kept#"$displaced/units/"}" ] || taken=1
    done < <(find "$displaced/units" -type f -print0)
  fi
  for tool in cargo cargo-lane boat-cargo mutants-remote; do
    kept="$displaced/$tool"
    if [ -L "$kept" ] && [ ! "$kept" -ef "$BIN_DIR/$tool" ]; then
      target="$(readlink -f "$kept" || true)"
      if [ -n "$target" ] && [ -f "$(dirname "$(dirname "$target")")/.cargo-lane-install" ]; then
        taken=1
      fi
    fi
  done
  local policy=${INSTALLED%/*}/boat-only
  if [ "$BIN_DIR/boat" -ef "$INSTALLED" ] || [ "$BIN_DIR/cargo" -ef "$INSTALLED" ] || [ -n "$taken" ] || [ -e "$policy" ] || [ -L "$policy" ]; then
    help="$("$dir/drawbar" install --help 2>/dev/null || true)"
  fi
  if [ -e "$policy" ] || [ -L "$policy" ]; then
    case "$help" in
      *"drawbar agents enable"*) ;;
      *) die "the drawbar in $name cannot preserve Boat-only agent routing. Kept the installed version" ;;
    esac
  fi
  if [ "$BIN_DIR/cargo" -ef "$INSTALLED" ]; then
    release="$("$dir/drawbar" --version 2>/dev/null || true)"
    release="${release##* }"
    lane=""
    case "$help" in
      *"/.local/bin/cargo"*) older_than "${release%%[-+]*}" 0.31.0 || lane=1 ;;
    esac
    if [ -z "$lane" ]; then
      die "the drawbar in $name cannot run as the cargo lane that $BIN_DIR/cargo is; set enabled = false under [lane] in the drawbar config and run drawbar install first"
    fi
  fi
  if [ -n "$taken" ]; then
    case "$help" in
      *"units it replaces for uninstall to put back"*) ;;
      *) die "the drawbar in $name cannot put back the cargo lane drawbar took over from contrib/cargo-lane/install.sh; set enabled = false under [lane] in the drawbar config and run drawbar install first" ;;
    esac
  fi
  if [ "$BIN_DIR/boat" -ef "$INSTALLED" ]; then
    case "$help" in
      *"/.local/bin/boat"*) ;;
      *) die "the drawbar in $name cannot run as the boat shim that $BIN_DIR/boat is; set pool.enabled = false in the drawbar config and run drawbar install first" ;;
    esac
  fi
  "$dir/drawbar" install ${PASS[@]+"${PASS[@]}"} || rc=$?
  [ "$rc" -eq 0 ] || exit "$rc"
  echo "$("$BIN_DIR/drawbar" --version) installed. Remove it with: $0 --uninstall"
  hash -r
  if [ ! "$(type -P git || true)" -ef "$BIN_DIR/git" ]; then
    echo "git on this PATH is not $BIN_DIR/git; put $BIN_DIR ahead of /usr/bin on PATH so git runs through drawbar."
  fi
}

uninstall_all() {
  local rc=0
  if [ ! -x "$INSTALLED" ]; then
    echo "drawbar is not installed: $INSTALLED is missing."
    return
  fi
  "$INSTALLED" uninstall || rc=$?
  [ "$rc" -eq 0 ] || exit "$rc"
  echo "drawbar removed."
}

case "$MODE" in
  install) install_release ;;
  uninstall) uninstall_all ;;
esac
