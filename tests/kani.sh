#!/usr/bin/env bash
set -euo pipefail

if [[ $(uname -sm) != "Linux x86_64" ]]; then
  echo "The pool proofs need x86_64 Linux." >&2
  exit 1
fi
for tool in cargo rustup curl sha256sum tar jq; do
  command -v "$tool" >/dev/null || { echo "The pool proofs need $tool on PATH." >&2; exit 1; }
done

cd "$(dirname "$0")/.."
umask 077
work=$(mktemp -d "${TMPDIR:-/var/tmp}/drawbar-kani.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
export RUSTUP_HOME="$work/rustup" CARGO_HOME="$work/cargo" KANI_HOME="$work/kani"
export CARGO_TARGET_DIR="$work/target" TMPDIR="$work"
unset RUSTFLAGS CARGO_ENCODED_RUSTFLAGS RUSTC RUSTC_WRAPPER RUSTC_WORKSPACE_WRAPPER

release=kani-0.68.0
digest=32e2b484d73ede0bbf64a2cf0879c4259422497d8aec4ee67d448de9ae7843d3
bundle="$work/$release"
curl -fsSL --retry 2 -o "$work/kani.tar.gz" \
  "https://github.com/model-checking/kani/releases/download/$release/$release-x86_64-unknown-linux-gnu.tar.gz"
echo "$digest  $work/kani.tar.gz" | sha256sum --check
tar -xzf "$work/kani.tar.gz" -C "$work"

RUSTUP_TOOLCHAIN=$(<"$bundle/rust-toolchain-version")
export RUSTUP_TOOLCHAIN
rustup toolchain install "$RUSTUP_TOOLCHAIN" --profile minimal --no-self-update
ln -s "$RUSTUP_HOME/toolchains/$RUSTUP_TOOLCHAIN" "$bundle/toolchain"
ln -s kani-driver "$bundle/bin/cargo-kani"
export PATH="$bundle/bin:$PATH"

cargo fetch --locked --quiet
CARGO_NET_OFFLINE=true cargo kani --lib --harness pool::budget::proofs:: \
  --output-format terse -Z unstable-options --export-json "$work/results.json"

jq -e '
  .verification_results.results
  | (map(.harness_id) | sort) == ["pool::budget::proofs::daily_budget", "pool::budget::proofs::starts_during_limits_read"]
    and ([.[].checks[] | select(.category == "cover")] | length == 7 and all(.status == "Satisfied"))
' "$work/results.json" >/dev/null || {
  echo "Expected both pool proofs and all seven boundary cases to be reachable." >&2
  jq -r '.verification_results.results[].checks[] | select(.category == "cover" and .status != "Satisfied")
         | "\(.description) (\(.status))"' "$work/results.json" >&2
  exit 1
}
