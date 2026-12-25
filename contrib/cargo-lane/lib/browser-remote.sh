# shellcheck shell=bash
# Runs inside a sandbox of the browser lane as: bash -c SCRIPT browser-lane STEP ARGS...
set -uo pipefail
meta=$HOME/.browser-lane
step=$1; shift
[ ! -s "$HOME/.nvm/nvm.sh" ] || . "$HOME/.nvm/nvm.sh" >/dev/null 2>&1

fail() { echo "browser-lane: $*" >&2; exit 1; }

# The snapshot was saved from a --no-env sandbox, so boat puts none of the account's logins in here.
no_logins() {
  local v
  for v in GH_TOKEN GITHUB_TOKEN ANTHROPIC_API_KEY CLAUDE_CODE_OAUTH_TOKEN OPENAI_API_KEY CHATGPT_ACCOUNT_ID BOAT_CLI_TOKEN; do
    [ -z "${!v:-}" ] || fail "this sandbox holds $v; save its snapshot again with: browser-lane golden"
  done
  for v in .config/gh/hosts.yml .git-credentials .codex/auth.json .claude/.credentials.json .config/ascii/boat/config.json; do
    [ ! -e "$HOME/$v" ] || fail "this sandbox holds ~/$v; save its snapshot again with: browser-lane golden"
  done
}

stop_leftovers() {
  local e pid n sig=TERM left
  for n in {1..20}; do
    left=""
    for e in /proc/[0-9]*/environ; do
      pid=${e#/proc/}; pid=${pid%/environ}
      grep -qz "^BROWSER_LANE_RUN=$meta/" "$e" 2>/dev/null || continue
      left=1
      kill "-$sig" "$pid" 2>/dev/null
    done
    [ -n "$left" ] || return 0
    [ "$n" -lt 8 ] || sig=KILL
    sleep 0.25
  done
  fail "a process of an earlier run did not stop"
}

# Installs the npm packages of the project in the current directory, and their Playwright's browser,
# unless the last install was for the same lock file.
install_packages() {
  local want
  [ -f package-lock.json ] || return 0
  want=$(sha256sum < package-lock.json)
  [ "$(cat node_modules/.browser-lane 2>/dev/null)" != "$want" ] || return 0
  npm ci --no-audit --no-fund --silent || fail "npm ci failed in $PWD"
  if [ -d node_modules/playwright-core ]; then
    npx playwright install --with-deps chromium-headless-shell > "$meta/install.log" 2>&1 \
      || { tail -n 20 "$meta/install.log" >&2; fail "playwright install failed"; }
  fi
  printf '%s\n' "$want" > node_modules/.browser-lane
}

take_tree() {
  cat > "$meta/tree.bundle"
  cd "$HOME/$1" || fail "no ~/$1"
  git fetch -q --no-tags "$meta/tree.bundle" refs/lane/run || fail "could not read the worktree"
  rm -f "$meta/tree.bundle"
  [ "$(git rev-parse FETCH_HEAD)" = "$2" ] || fail "the sandbox got another commit than $2"
  find . -name node_modules -prune -o -type d ! -perm -u=rwx -exec chmod u+rwx {} \;
  git -c advice.detachedHead=false checkout -q -f --detach "$2" || fail "could not check out the worktree"
  git clean -ffdxq -e node_modules || fail "could not clear old files"
  [ -z "$(git status --porcelain)" ] || fail "the sandbox's tree is not the worktree"
}

mkdir -p "$meta"
case $step in
  check) no_logins ;;
  begin)
    no_logins
    stop_leftovers
    find "$meta" -type d ! -perm -u=rwx -exec chmod u+rwx {} \;
    rm -rf "$meta/out" "$meta/with" "$meta"/result.* || fail "could not clear an earlier run's files"
    mkdir -p "$meta/out" "$meta/with"
    [ -d "$HOME/$1/.git" ] || git init -q "$HOME/$1"
    git -C "$HOME/$1" for-each-ref --format='%(objectname) %(contents:subject)' refs/lane refs/heads
    ;;
  sync)
    repo=$1 rel=$2 sha=$3
    take_tree "$repo" "$sha"
    cd "$rel" || fail "no $rel in the worktree"
    while [ ! -f package-lock.json ] && [ "$PWD" != "$HOME/$repo" ]; do cd ..; done
    install_packages
    ln -sfn "$PWD/node_modules" "$meta/node_modules"
    ;;
  with)
    tar xf - --no-same-owner -C "$meta/with" || fail "could not read the --with directory"
    ;;
  run|vite)
    repo=$1 rel=$2 token=$3; shift 3
    cd "$HOME/$repo/$rel" || exit 75
    export BROWSER_LANE_RUN=$meta/$token
    args=()
    for a in "$@"; do
      case $a in
        @out|@out/*|@with|@with/*) a=$meta/${a#@} ;;
        *=@out|*=@out/*|*=@with|*=@with/*) a=${a%%=@*}=$meta/${a#*=@} ;;
      esac
      args+=("$a")
    done
    if [ "$step" = vite ]; then
      # Vite removes this file exactly when its effective build empties dist.
      [ ! -L dist ] && mkdir -p dist && touch "dist/.drawbar-$token" || fail "could not prepare dist"
    fi
    "${args[@]}"
    code=$?
    if [ "$step" = vite ] && [ "$code" = 0 ]; then
      [ ! -L dist ] && mv -T -- dist "$meta/out" || fail "could not collect dist"
    fi
    echo "$code" > "$meta/result.$token"
    exit "$code"
    ;;
  fonts)
    d=$(mktemp -d) && tar xzf - -C "$d" || fail "could not read the fonts"
    mkdir -p "$HOME/.local/share/fonts/lane" "$HOME/.config/fontconfig" || exit 1
    cp "$d"/files/* "$HOME/.local/share/fonts/lane/" && cp "$d/fonts.conf" "$HOME/.config/fontconfig/fonts.conf" || exit 1
    fc-cache -f >/dev/null 2>&1
    fc-match system-ui
    ;;
  golden_tree)
    no_logins
    rm -rf "${HOME:?}/$1"
    git init -q "$HOME/$1" || fail "could not make ~/$1"
    # The sandbox has no login to fetch LFS files with, so their pointers stay.
    export GIT_LFS_SKIP_SMUDGE=1
    take_tree "$1" "$2"
    git update-ref refs/lane/golden "$2" || fail "could not keep the commit of the snapshot"
    ;;
  clone)
    no_logins
    rm -rf "${HOME:?}/$2"
    GIT_TERMINAL_PROMPT=0 git clone -q --depth 1 "https://github.com/$1" "$HOME/$2" || exit 1
    ;;
  prepare_golden)
    slug=$1 repo=$2
    no_logins
    cd "$HOME/$repo" || exit 1
    while IFS= read -r -d '' lock; do
      found=1
      grep -Eq '"node_modules/(playwright-core|vite|vitest)"' "$lock" || continue
      echo "installing $(dirname "$lock")"
      ( cd "$(dirname "$lock")" && install_packages ) || exit 1
    done < <(git ls-files -z 'package-lock.json' '**/package-lock.json')
    [ -n "${found:-}" ] || fail "no package-lock.json in $slug"
    git log -1 --format='%h %s'
    ;;
  *) fail "unknown step $step" ;;
esac
