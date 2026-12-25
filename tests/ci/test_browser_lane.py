from __future__ import annotations

import json
import os
import shutil
import signal
import subprocess
import time
import unittest
from pathlib import Path

from test_cargo_lane import DRAWBAR, POOL_BOAT, LaneHarness, write_exe

SANDBOX_BOAT = r"""#!/usr/bin/env bash
in_sandbox() {
  local fd home=$FAKE_LOG/home-$1; shift
  mkdir -p "$home"
  for fd in /proc/$BASHPID/fd/*; do fd=${fd##*/}; [ "$fd" -le 2 ] || eval "exec $fd>&-"; done
  exec env -i HOME="$home" PATH="$FAKE_SANDBOX:/usr/bin:/bin" FAKE_LOG="$FAKE_LOG" GIT_CONFIG_GLOBAL="$FAKE_SANDBOX/gitconfig" \
    ${FAKE_LOGIN:+GH_TOKEN="$FAKE_LOGIN"} bash -c "$*"
}
case $1 in
  snapshots)
    printf '%s\n' "$*" >> "$FAKE_LOG/boat.calls"
    if [ -n "${FAKE_NO_GOLDEN:-}" ]; then echo '{"named":[],"saved":[]}'; else echo '{"named":[{"name":"web-golden-ottoops--drawbar"}],"saved":[]}'; fi ;;
  ssh)
    printf 'ssh %s\n' "$2" >> "$FAKE_LOG/boat.calls"
    id=$2; shift 3
    [[ -z ${FAKE_LIST_LOST:-} || "$*" != *"; echo end; }" ]] || { in_sandbox "$id" "${*%% && *}"; exit 255; }
    [[ -z ${FAKE_COPY_LOST:-} || "$*" != *"tar cf - -C $FAKE_COPY_LOST ."* ]] || { head -c 700 /dev/zero; exit 255; }
    if [[ -n ${FAKE_COPY_LATE:-} && "$*" == *"tar cf - -C ~/.browser-lane/out ."* ]]; then
      in_sandbox "$id" "$*; exit 255"
    fi
    in_sandbox "$id" "$*" ;;
  exec)
    printf 'exec %s\n' "$2" >> "$FAKE_LOG/boat.calls"
    id=$2
    while [ "$1" != -- ]; do shift; done
    shift
    [ -z "${FAKE_EXEC_LOST:-}" ] || { echo "connection lost" >&2; exit 255; }
    exec 3>&1
    ( in_sandbox "$id" "$*" ) > >(jq -Rc --unbuffered '{type:"stdout",data:(. + "\n")}' >&3) 2> >(jq -Rc --unbuffered '{type:"stderr",data:(. + "\n")}' >&3)
    code=$?
    sleep 0.2
    exit "$code" ;;
  *) exec "$FAKE_POOL_BOAT" "$@" ;;
esac
"""

SANDBOX_NPM = r"""#!/usr/bin/env bash
printf '%s %s\n' "${PWD##*/}" "$*" >> "$FAKE_LOG/npm.calls"
[ ! -e "$FAKE_LOG/npm.fails" ] || exit 1
mkdir -p node_modules
if [ -f prepare.build ]; then mkdir -p dist; fi
if grep -q '"node_modules/playwright-core"' package-lock.json; then mkdir -p node_modules/playwright-core; fi
"""

SANDBOX_NPX = r"""#!/usr/bin/env bash
printf '%s\n' "$*" >> "$FAKE_LOG/npx.calls"
if [[ $1 = vite && " $* " == *" build "* ]]; then
  [ ! -e fail.build ] || exit 1
  [ ! -e empty.build ] || exit 0
  dest=dist
  [[ " $* " != *" --outDir "* ]] || dest=${!#}
  if [[ " $* " == *" --emptyOutDir "* ]] || ! grep -qzsE 'emptyOutDir:[[:space:]]*false' vite.config.ts; then
    rm -f -- "$dest"/.drawbar-*
  fi
  mkdir -p "$dest/assets" && printf 'remote assets' > "$dest/index.html" || exit 1
  touch "$dest/assets/$(cat asset.name 2>/dev/null || echo index.js)" || exit 1
  [ ! -e linked.build ] || ln -s /tmp "$dest/linked"
  exit $?
fi
[ "$1 $2" = "playwright test" ] || exit 0
echo "playwright ran $*"
mkdir -p test-results && echo trace > test-results/trace.zip
[ -z "${REPORT:-}" ] || echo "${*: -1}" | tee "$REPORT" > test-results/trace.zip
[[ " $* " != *" --shard=1/"* ]] || sleep 1.5
if [[ " $* " == *" --shard=2/"* ]]; then
  printf '  1) [desktop] › a.spec.ts:2:1 › breaks\n\n    Error: no\n\n  1 failed\n    [desktop] › a.spec.ts:2:1 › breaks ───\n  3 passed (2.0s)\n'
  exit 1
fi
[ ! -e fail.spec.ts ] || exit 1
"""

LOCK = json.dumps({"packages": {"node_modules/playwright-core": {"version": "1.0.0"}}})


@unittest.skipUnless(shutil.which("jq") and shutil.which("flock"), "needs jq and flock")
class BrowserLaneTest(LaneHarness):
    def setUp(self) -> None:
        super().setUp()
        (self.shim_bin / "browser-lane").symlink_to(self.lane / "bin" / "browser-lane")
        self.pool_boat = self.tmp / "pool-boat"
        write_exe(self.pool_boat, POOL_BOAT)
        write_exe(self.fake / "boat", SANDBOX_BOAT)
        font = self.tmp / "Acme-Regular.ttf"
        font.write_text("font")
        write_exe(self.fake / "fc-match", f'#!/usr/bin/env bash\n[[ $2 == *file* ]] && printf %s "{font}" || printf "Acme & Sons"\n')
        self.sandbox = self.tmp / "sandbox"
        self.sandbox.mkdir()
        write_exe(self.sandbox / "npm", SANDBOX_NPM)
        write_exe(self.sandbox / "npx", SANDBOX_NPX)
        write_exe(self.sandbox / "fc-cache", "#!/usr/bin/env bash\n")
        write_exe(self.sandbox / "fc-match", "#!/usr/bin/env bash\necho Acme-Regular.ttf\n")
        (self.sandbox / "gitconfig").write_text(
            f'[url "{self.repo}"]\n\tinsteadOf = https://github.com/OttoOps/drawbar\n[safe]\n\tdirectory = *\n'
        )
        self.web = self.repo / "web"
        self.web.mkdir()
        (self.web / "package-lock.json").write_text(LOCK)
        (self.web / "a.spec.ts").write_text("one\n")
        (self.web / "gone.spec.ts").write_text("two\n")
        (self.repo / ".gitignore").write_text("/target\nnode_modules/\ndist/\ntest-results/\n.env*\n")
        self.git("add", ".")
        self.git("commit", "-q", "-m", "web")
        self.set_config(browser_repos="acme/other OttoOps/drawbar", scope="off")

    def set_config(self, **values: str) -> None:
        super().set_config(**values)
        with (self.tmp / ".config" / "drawbar" / "config.toml").open("a", encoding="utf-8") as config:
            config.write("[pool.agent]\nwait_secs = 0\n")

    def lane_env(self, **extra: str) -> dict[str, str]:
        env = self.env(FAKE_SANDBOX=str(self.sandbox), FAKE_POOL_BOAT=str(self.pool_boat), **extra)
        for name in ("BROWSER_LANE", "BROWSER_LANE_RUN", "BROWSER_LANE_SHARD"):
            if name not in extra:
                env.pop(name, None)
        return env

    def browser(self, *args: str, cwd: Path | None = None, **extra: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(["browser-lane", *args], cwd=cwd or self.web, env=self.lane_env(**extra),
                              capture_output=True, text=True, check=False, timeout=60)

    def vite(self, *args: str, **extra: str) -> subprocess.CompletedProcess[str]:
        return self.browser("--npm-command", "vite", "build", *args, cwd=self.web, T3CODE_THREAD_ID="agent",
                            DRAWBAR_AGENT_POLICY="boat", DRAWBAR_NPM_PATH=os.environ["PATH"], **extra)

    def test_vite_does_not_replace_the_parent_build_for_a_different_root(self) -> None:
        (self.web / "app").mkdir()
        (self.web / "app/index.html").touch()
        (self.web / "dist").mkdir()
        previous = self.web / "dist/index.html"
        previous.write_text("parent")
        for args in [("app",), ("--mode", "production", "app")]:
            result = self.vite(*args)
            self.assertEqual(result.returncode, 77, result.stderr)
            self.assertIn("--out", result.stderr)
            self.assertEqual(previous.read_text(), "parent")
        self.assertEqual(self.calls("boat"), [])

    def test_vite_follows_the_active_builds_output_policy(self) -> None:
        (self.web / "dist").mkdir()
        stale = self.web / "dist/old.js"
        stale.touch()
        active = self.web / "vite.config.ts"
        active.write_text("export default { build: { emptyOutDir: true } }")
        (self.web / "vite.config.legacy.ts").write_text("export default { build: { emptyOutDir: false } }")
        self.assertEqual(self.vite("--mode", "production").returncode, 0)
        self.assertFalse(stale.exists())
        stale.touch()
        active.write_text("export default { build: { emptyOutDir:\n  false } }")
        self.assertEqual(self.vite().returncode, 0)
        self.assertTrue(stale.exists())
        self.assertEqual(self.vite("--emptyOutDir").returncode, 0)
        self.assertFalse(stale.exists())
        self.assertFalse(list((self.web / "dist").glob(".drawbar-*")))

    def test_vite_accepts_dist_from_prepare_and_separated_option_values(self) -> None:
        (self.web / "prepare.build").touch()
        r = self.vite()
        self.assertEqual(r.returncode, 0, r.stderr)
        for args in [("--minify", "terser"), ("--sourcemap", "hidden"), ("--logLevel", "silent")]:
            r = self.vite(*args)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertIn("vite build " + " ".join(args), self.calls("npx"))
        self.assertEqual(self.vite("--sourcemap", "app").returncode, 77)

    def test_vite_publishes_atomically_without_mv_exchange(self) -> None:
        dist = self.web / "dist"
        dist.mkdir()
        (dist / "old").touch()
        write_exe(self.fake / "mv", """#!/bin/sh
if [ "$1" = --help ]; then echo 'mv OLD NEW'; exit 0; fi
echo "$*" >> "$FAKE_LOG/moves.calls"
exec /usr/bin/mv "$@"
""")
        r = self.vite()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue((dist / "index.html").exists())
        self.assertFalse((dist / "old").exists())
        self.assertEqual(self.calls("moves"), [])

    def test_automatic_vite_replaces_only_a_complete_ignored_tree(self) -> None:
        dist = self.web / "dist"
        (dist / "assets").mkdir(parents=True)
        stale = dist / "assets/index-old.js"
        stale.write_text("old")
        (dist / "index.html").write_text("previous")
        for env in ({"FAKE_COPY_LOST": "~/.browser-lane/out"}, {"FAKE_COPY_LATE": "yes"}):
            with self.subTest(env=env):
                r = self.vite(**env)
                self.assertEqual(r.returncode, 75, r.stderr)
                self.assertEqual((dist / "index.html").read_text(), "previous")
                self.assertEqual(stale.read_text(), "old")
        write_exe(self.fake / "mv", """#!/bin/sh
if [ "$1" = --help ]; then echo 'mv --exchange'; exit 0; fi
case "$*" in */new*) exit 1 ;; esac
exec /usr/bin/mv "$@"
""")
        self.assertEqual(self.vite().returncode, 75)
        self.assertEqual((dist / "index.html").read_text(), "previous")
        self.assertEqual(stale.read_text(), "old")
        (self.fake / "mv").unlink()
        r = self.vite()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual((dist / "index.html").read_text(), "remote assets")
        self.assertEqual([f.name for f in stale.parent.iterdir()], ["index.js"])
        self.assertEqual(list(self.web.glob(".browser-lane.*")), [])

    def test_vite_refuses_an_unsafe_destination_or_archive(self) -> None:
        dist = self.web / "dist"
        other = self.tmp / "other"
        other.mkdir()
        dist.symlink_to(other, target_is_directory=True)
        self.assertEqual(self.vite().returncode, 77)
        dist.unlink()
        dist.mkdir()
        saved = dist / "kept"
        saved.write_text("safe")
        self.git("add", "-f", "web/dist/kept")
        self.assertEqual(self.vite().returncode, 77)
        self.assertFalse(self.calls("boat"))
        self.git("rm", "--cached", "web/dist/kept")
        (self.web / "linked.build").touch()
        r = self.vite()
        self.assertEqual(r.returncode, 75, r.stderr)
        self.assertEqual(saved.read_text(), "safe")
        self.assertFalse((dist / "index.html").exists())
        self.assertEqual(list(other.iterdir()), [])

    def verbs(self) -> list[str]:
        return [c.split(" ", 1)[0] for c in self.calls("boat")]

    def member(self) -> dict[str, object]:
        members = self.pool_state()["members"]
        assert isinstance(members, dict)
        (only,) = members.values()
        assert isinstance(only, dict)
        return only

    def sandbox_home(self) -> Path:
        (home,) = self.log.glob("home-*")
        return home

    def npm(self, *args: str, **extra: str) -> subprocess.CompletedProcess[str]:
        env = self.lane_env(**extra)
        env["PATH"] += ":" + os.environ["PATH"]
        shell = self.tmp / ".local/bin/browser-lane"
        if not shell.exists():
            shell.parent.mkdir(parents=True, exist_ok=True)
            shell.symlink_to(DRAWBAR)
            with (self.tmp / ".config/drawbar/config.toml").open("a") as config:
                config.write('[lane.browser]\nrepos = ["OttoOps/drawbar"]\n')
        env["npm_config_script_shell"] = str(shell)
        env["npm_config_offline"] = "true"
        env["npm_config_update_notifier"] = "false"
        (self.web / "package.json").write_text(json.dumps({
            "name": "sample", "version": "1.0.0", "private": True,
            "scripts": {"e2e": "playwright test", "other": "printf '%s' 'playwright test'"},
        }))
        bin_dir = self.web / "node_modules" / ".bin"
        bin_dir.mkdir(parents=True, exist_ok=True)
        write_exe(bin_dir / "playwright", '#!/bin/sh\nprintf "local %s %s\\n" "$*" "${BROWSER_LANE_RUN:-}"\nexit 42\n')
        return subprocess.run(args, cwd=self.web, env=env, capture_output=True, text=True, check=False, timeout=60)

    @unittest.skipUnless(shutil.which("npm") and shutil.which("npx"), "needs npm and npx")
    def test_npm_and_npx_agent_tests_use_the_browser_lane(self) -> None:
        for cmd in [("npx", "playwright", "test"), ("npm", "exec", "--", "playwright", "test"),
                    ("npm", "run", "e2e", "--")]:
            with self.subTest(cmd=cmd):
                r = self.npm(*cmd, "a.spec.ts", "-g", "one & two", "--workers=2", T3CODE_THREAD_ID="agent")
                self.assertEqual(r.returncode, 0, r.stderr + r.stdout)
                self.assertIn("playwright ran playwright test a.spec.ts -g one & two --workers=2", r.stdout)
                self.assertNotIn("local test", r.stdout)
        self.assertEqual([d["decision"] for d in self.decisions()], ["offload"] * 3)

    @unittest.skipUnless(shutil.which("npm"), "needs npm")
    def test_managed_frontend_checks_and_builds_use_boat_and_dev_stays_here(self) -> None:
        (self.tmp / ".local").mkdir(mode=0o700, exist_ok=True)
        binary = self.tmp / ".local/opt/drawbar/drawbar"
        binary.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(DRAWBAR, binary)
        (binary.parent / "boat-only").touch(mode=0o600)
        shell = self.tmp / ".local/bin/browser-lane"
        shell.parent.mkdir(parents=True, exist_ok=True)
        shell.symlink_to(binary)
        with (self.tmp / ".config/drawbar/config.toml").open("a") as config:
            config.write('[lane.browser]\nrepos = ["OttoOps/drawbar"]\n')
        launcher = self.tmp / ".config/drawbar/npm-shell"
        shutil.copy2(self.lane / "npm-shell", launcher)
        env = self.lane_env(T3CODE_THREAD_ID="agent", npm_config_script_shell=str(launcher),
                            npm_config_offline="true", npm_config_update_notifier="false")
        env["PATH"] = f"{shell.parent}:{env['PATH']}:{os.environ['PATH']}"
        wrapped = "browser-lane -- sh -c 'npx playwright test && npx cypress run'"
        scripts = {"test": "vitest run", "build": "vite build", "dev": "vite", "preview": "vite preview",
                   "wrapped": wrapped, "outside": wrapped + " && cypress run",
                   "dev-mode": "vite --mode build", "preview-mode": "vite preview -m build",
                   "path": "./node_modules/.bin/playwright test", "test:watch": "vitest",
                   "typecheck": "tsc --noEmit -p tsconfig.json", "update": "playwright test -u",
                   "dev:vite": "vite", "shots": "playwright screenshot https://example.test shot.png",
                   "test:browser": "node scripts/test.js", "screenshots": "node scripts/capture.js",
                   "write": "tsc --build", "interactive": "playwright test --ui", "e2e": "playwright test",
                   "emit": "tsc --noEmit false", "mixed": "playwright test && cypress run",
                   "leading": "vite --mode build --logLevel silent build", "positional": "vite build -- --help",
                   "direct": "./node_modules/.bin/vite --logLevel silent build"}
        (self.web / "package.json").write_text(json.dumps({"name": "app", "scripts": scripts}))
        tools = self.web / "node_modules/.bin"
        tools.mkdir(parents=True, exist_ok=True)
        for name in ["vite", "vitest", "tsc", "playwright", "cypress"]:
            write_exe(tools / name, '#!/bin/sh\necho local "$@" >> "$FAKE_LOG/stub.calls"\nexit 42\n')

        def run(script: str, expected: int) -> None:
            result = subprocess.run(["npm", "run", script], env=env, cwd=self.web,
                                    capture_output=True, text=True, check=False, timeout=45)
            self.assertEqual(result.returncode, expected, (script, result.stderr, result.stdout))

        for script in ("dev", "dev:vite", "preview", "dev-mode", "preview-mode"):
            with self.subTest(script=script):
                run(script, 42)
        for script in ("update", "write", "interactive", "path", "test:watch", "shots", "test:browser", "screenshots"):
            run(script, 77)
        for script in ("emit", "mixed", "positional", "direct", "outside"):
            run(script, 77)
        self.assertFalse(self.calls("boat"))
        for script in ("test", "build", "typecheck", "e2e", "wrapped"):
            run(script, 0)
        self.assertEqual((self.web / "dist/index.html").read_text(), "remote assets")
        local_calls = ["local", "local", "local preview", "local --mode build", "local preview -m build"]
        self.assertEqual(self.calls("stub"), local_calls)
        self.assertIn("vitest run", self.calls("npx"))
        self.assertIn("tsc --noEmit -p tsconfig.json", self.calls("npx"))
        self.assertIn("playwright test --workers=4", self.calls("npx"))
        self.assertEqual(self.calls("npx")[-2:], ["playwright test", "cypress run"])
        self.assertEqual([d["decision"] for d in self.decisions()].count("offload"), 5)
        run("leading", 0)
        self.assertIn("vite --mode build --logLevel silent build", self.calls("npx"))
        for marker, status in [("fail.build", 1), ("empty.build", 75)]:
            (self.web / marker).touch()
            run("build", status)
            self.assertEqual((self.web / "dist/index.html").read_text(), "remote assets")
            (self.web / marker).unlink()

        def built() -> list[str]:
            self.assertEqual(list(self.web.glob(".browser-lane.*")), [])
            return sorted(p.relative_to(self.web / "dist").as_posix() for p in (self.web / "dist").rglob("*") if p.is_file())

        (self.web / "dist/removed.txt").write_text("old")
        (self.web / "asset.name").write_text("index-new.js")
        run("build", 0)
        self.assertEqual(built(), ["assets/index-new.js", "index.html"])
        write_exe(self.fake / "mv", '#!/bin/sh\nif [ "$1" = --help ]; then echo --exchange; exit 0; fi\nexit 1\n')
        (self.web / "asset.name").write_text("index-newer.js")
        run("build", 75)
        self.assertEqual(built(), ["assets/index-new.js", "index.html"])
        (self.fake / "mv").unlink()
        (self.web / "vite.config.ts").write_text("export default { build: { emptyOutDir: false } }\n")
        run("build", 0)
        self.assertEqual(built(), ["assets/index-new.js", "assets/index-newer.js", "index.html"])

        shell.unlink()
        run("e2e", 77)
        shell.symlink_to(tools / "playwright")
        run("e2e", 77)
        self.assertEqual(self.calls("stub"), local_calls)

    @unittest.skipUnless(shutil.which("npm"), "needs npm")
    def test_npm_preserves_unrelated_commands_and_local_playwright(self) -> None:
        r = self.npm("npm", "run", "other", CLAUDECODE="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue(r.stdout.endswith("playwright test"), r.stdout)
        for env in [{}, {"CODEX_THREAD_ID": "agent", "BROWSER_LANE_RUN": "local"}]:
            r = self.npm("npm", "run", "e2e", **env)
            self.assertEqual(r.returncode, 42, r.stderr)
            self.assertIn("local test", r.stdout)
        r = self.npm("npm", "run", "e2e", "--", "--list", CODEX_THREAD_ID="agent")
        self.assertEqual(r.returncode, 42, r.stderr)
        r = self.npm("npm", "run", "e2e", BROWSER_LANE="local", CLAUDECODE="1")
        self.assertEqual(r.returncode, 42, r.stderr)
        self.assertIn("local test --workers=4 local", r.stdout)
        self.assertEqual(self.decisions()[-1]["decision"], "local")
        self.git("remote", "set-url", "origin", "https://github.com/acme/unlisted.git")
        r = self.npm("npm", "run", "e2e", CLAUDECODE="1")
        self.assertEqual(r.returncode, 42, r.stderr)
        self.assertEqual(self.calls("boat"), [])

    @unittest.skipUnless(shutil.which("npm"), "needs npm")
    def test_npm_does_not_start_playwright_here_when_boat_is_unavailable(self) -> None:
        r = self.npm("npm", "run", "e2e", CLAUDECODE="1", FAKE_NO_GOLDEN="1")
        self.assertEqual(r.returncode, 75, r.stderr + r.stdout)
        self.assertNotIn("local test", r.stdout)

    def test_the_sandbox_gets_the_worktree_as_it_is_without_ignored_files_and_secrets(self) -> None:
        (self.web / "a.spec.ts").write_text("edited\n")
        (self.web / "new.spec.ts").write_text("untracked\n")
        (self.web / "gone.spec.ts").unlink()
        (self.web / "dist").mkdir()
        (self.web / "dist" / "app.js").write_text("built here\n")
        for name in (".env.local", "key.pem", "credentials.json"):
            (self.web / name).write_text("secret\n")
        self.git("add", "-f", "web/.env.local")
        before = (self.git("status", "--porcelain"), self.git("count-objects"))
        r = self.browser("--", "bash", "-c", 'ls -A | tr "\\n" " "; cat a.spec.ts; echo err >&2; exit 3')
        self.assertEqual(r.returncode, 3, r.stderr)
        self.assertEqual(sorted(r.stdout.splitlines()), ["a.spec.ts new.spec.ts node_modules package-lock.json edited", "err"])
        self.assertEqual((self.git("status", "--porcelain"), self.git("count-objects")), before)
        (new,) = [c for c in self.calls("boat") if c.startswith("new ")]
        self.assertIn("--from web-golden-ottoops--drawbar", new)
        self.assertIn("--type default", new)
        self.assertEqual(self.member()["status"], "free")
        (entry,) = self.decisions()
        self.assertEqual((entry["cmd"], entry["decision"], entry["repo"], entry["exit"]),
                         ("browser", "offload", "OttoOps/drawbar", 3))

    def test_a_tracked_secret_stays_here_whatever_the_checkout_or_environment_hides(self) -> None:
        for folder in ("docs", "web"):
            (self.repo / folder).mkdir(exist_ok=True)
            (self.repo / folder / ".env.local").write_text(f"secret of {folder}\n")
        (self.repo / "docs" / "guide.md").write_text("guide\n")
        self.git("add", "-f", ".")
        self.git("commit", "-q", "-m", "secrets")
        self.git("sparse-checkout", "set", "web")
        self.assertFalse((self.repo / "docs").exists())
        for env in ({}, {"GIT_LITERAL_PATHSPECS": "1"}):
            r = self.browser("--", "bash", "-c", "cd .. && git ls-files", **env)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertIn("docs/guide.md", r.stdout)
            self.assertNotIn(".env.local", r.stdout)

    def test_a_warm_sandbox_keeps_its_packages_and_no_old_files(self) -> None:
        r = self.browser("--", "bash", "-c", "mkdir dist; touch dist/old left.txt node_modules/kept")
        self.assertEqual(r.returncode, 0, r.stderr)
        r = self.browser("--", "bash", "-c", "ls -A . node_modules")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertNotIn("dist", r.stdout)
        self.assertNotIn("left.txt", r.stdout)
        self.assertIn("kept", r.stdout)
        self.assertEqual(self.verbs().count("new"), 1)
        self.assertEqual(self.calls("npm"), ["web ci --no-audit --no-fund --silent"])
        (self.web / "package-lock.json").write_text(LOCK + "\n")
        self.assertEqual(self.browser("--", "true").returncode, 0)
        self.assertEqual(len(self.calls("npm")), 2)
        self.assertEqual(self.calls("npx"), ["playwright install --with-deps chromium-headless-shell"] * 2)

    def test_a_playwright_test_without_workers_gets_the_lanes(self) -> None:
        self.set_config(browser_repos="OttoOps/drawbar", browser_workers="3")
        for args, want in [
            (["npx", "playwright", "test", "a.spec.ts"], "playwright test a.spec.ts --workers=3"),
            (["npx", "playwright", "test", "--workers", "1"], "playwright test --workers 1"),
            (["npx", "playwright", "test", "--workers=2"], "playwright test --workers=2"),
            (["npx", "playwright", "test", "-j2"], "playwright test -j2"),
            (["npx", "playwright", "show-report"], "playwright show-report"),
        ]:
            r = self.browser("--", *args)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertEqual(self.calls("npx")[-1], want)

    def test_out_copies_back_what_the_command_wrote_below_it(self) -> None:
        out = self.tmp / "shots dir"
        r = self.browser("--out", str(out), "--", "env", "SHOTS=@out/a b", "bash", "-c",
                         'mkdir -p "$SHOTS" "$1"; echo one > "$SHOTS/1.png"; echo two > "$1/2.png"; echo "$2"', "_", "@out", "me@outside")
        self.assertEqual((r.returncode, r.stdout), (0, "me@outside\n"), r.stderr)
        self.assertEqual((out / "a b" / "1.png").read_text(), "one\n")
        self.assertEqual((out / "2.png").read_text(), "two\n")
        r = self.browser("--out", str(self.tmp / "second"), "--", "true")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(list((self.tmp / "second").iterdir()), [])

    def test_a_read_only_output_directory_leaves_no_temporary_copy(self) -> None:
        shots, temp = self.tmp / "shots", self.tmp / "temp"
        temp.mkdir()
        r = self.browser("--out", str(shots), "--", "bash", "-c", "mkdir $0/ro; echo a > $0/ro/a.txt; chmod 555 $0/ro",
                         "@out", TMPDIR=str(temp))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual((shots / "ro").stat().st_mode & 0o777, 0o555)
        (shots / "ro").chmod(0o755)
        self.assertEqual((shots / "ro" / "a.txt").read_text(), "a\n")
        self.assertEqual(list(temp.glob("browser-lane.*")), [])

    def test_a_link_in_a_read_only_directory_does_not_stop_the_copy(self) -> None:
        shots = self.tmp / "shots"
        r = self.browser("--out", str(shots), "--", "bash", "-c",
                         "mkdir $0/ro; echo a > $0/ro/a.txt; ln -s a.txt $0/ro/b.txt; chmod 555 $0/ro", "@out")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("left 1 links out of", r.stderr)
        self.assertEqual([p.name for p in (shots / "ro").iterdir()], ["a.txt"])
        self.assertEqual((shots / "ro").stat().st_mode & 0o777, 0o555)

    def test_read_only_output_does_not_reach_the_next_run(self) -> None:
        r = self.browser("--", "bash", "-c", "mkdir -p $0/ro/deep; echo a > $0/ro/deep/a.txt; chmod 555 $0/ro/deep $0/ro", "@out")
        self.assertEqual(r.returncode, 0, r.stderr)
        r = self.browser("--out", str(self.tmp / "next"), "--", "true")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.verbs().count("new"), 1)
        self.assertEqual(list((self.tmp / "next").iterdir()), [])

    def test_a_read_only_directory_in_the_project_does_not_stop_the_next_run(self) -> None:
        r = self.browser("--", "bash", "-c", "mkdir -p test-results/ro; echo a > test-results/ro/a.txt; chmod 555 test-results/ro")
        self.assertEqual(r.returncode, 0, r.stderr)
        r = self.browser("--", "bash", "-c", "ls test-results")
        self.assertNotIn(r.returncode, (0, 75), r.stderr)
        self.assertEqual(self.verbs().count("new"), 1)

    def test_with_sends_a_directory_from_outside_the_worktree(self) -> None:
        kit = self.tmp / "my kit"
        kit.mkdir()
        for name in ("shoot.cjs", ".env", "key.pem"):
            (kit / name).write_text(f"{name}\n")
        r = self.browser("--with", str(kit), "--", "env", "KIT=@with", "bash", "-c",
                         'cat "$1"; ls -A "$KIT"; ls "$KIT/../node_modules"', "_", "@with/shoot.cjs")
        self.assertEqual((r.returncode, r.stdout), (0, "shoot.cjs\nshoot.cjs\nplaywright-core\n"), r.stderr)
        self.assertEqual(self.git("status", "--porcelain"), "")
        r = self.browser("--", "bash", "-c", 'ls -A "$1"', "_", "@with")
        self.assertEqual((r.returncode, r.stdout), (0, ""), r.stderr)

    def test_a_linked_node_modules_stays_here(self) -> None:
        (self.tmp / "shared").mkdir()
        (self.web / "node_modules").symlink_to(self.tmp / "shared")
        self.assertIn("node_modules", self.git("status", "--porcelain"))
        for _ in range(2):
            r = self.browser("--", "bash", "-c", "[ -d node_modules/playwright-core ] && [ ! -L node_modules ]")
            self.assertEqual(r.returncode, 0, r.stderr)

    def test_only_a_failed_run_brings_its_test_results_back(self) -> None:
        self.assertEqual(self.browser("--", "npx", "playwright", "test").returncode, 0)
        self.assertFalse((self.web / "test-results").exists())
        (self.web / "fail.spec.ts").write_text("fails\n")
        r = self.browser("--", "npx", "playwright", "test")
        self.assertEqual(r.returncode, 1, r.stderr)
        self.assertEqual((self.web / "test-results" / "trace.zip").read_text(), "trace\n")

    def test_a_run_whose_files_do_not_come_back_does_not_pass(self) -> None:
        r = self.browser("--out", str(self.tmp / "shots"), "--", "true", FAKE_COPY_LOST="~/.browser-lane/out")
        self.assertEqual(r.returncode, 75, r.stderr)
        self.assertIn("could not copy the output", r.stderr)
        self.assertNotIn("copied", r.stderr)
        self.assertEqual(self.verbs().count("delete"), 1)
        (self.web / "fail.spec.ts").write_text("fails\n")
        r = self.browser("--", "npx", "playwright", "test", FAKE_COPY_LOST="test-results")
        self.assertEqual(r.returncode, 1, r.stderr)
        self.assertIn("could not copy test-results/ back", r.stderr)
        self.assertEqual(self.verbs().count("delete"), 2)
        r = self.browser("--", "npx", "playwright", "test", FAKE_LIST_LOST="1")
        self.assertEqual(r.returncode, 1, r.stderr)
        self.assertIn("could not look for test-results/", r.stderr)
        self.assertEqual(self.verbs().count("delete"), 3)
        for n, change in enumerate(("rm -rf ../web", "mkdir test-results; chmod 0 ."), 4):
            r = self.browser("--", "bash", "-c", f"{change}; exit 6")
            self.assertEqual(r.returncode, 6, r.stderr)
            self.assertIn("could not look for test-results/", r.stderr)
            self.assertEqual(self.verbs().count("delete"), n)

    def test_linked_test_results_stay_in_the_sandbox(self) -> None:
        (self.web / "test-results").mkdir()
        (self.web / "test-results" / "trace.zip").write_text("mine\n")
        make = "mkdir ../real && echo trace > ../real/trace.zip && ln -s ../real test-results; exit 6"
        r = self.browser("--", "bash", "-c", make)
        self.assertEqual(r.returncode, 6, r.stderr)
        self.assertIn("could not copy test-results/ back", r.stderr)
        self.assertNotIn("copied", r.stderr)
        self.assertEqual((self.web / "test-results" / "trace.zip").read_text(), "mine\n")

    def test_a_link_never_leads_a_copy_out_of_its_directory(self) -> None:
        shots, elsewhere = self.tmp / "shots", self.tmp / "elsewhere"
        elsewhere.mkdir()
        r = self.browser("--out", str(shots), "--", "bash", "-c", f"echo a > $0/a.txt; ln -s {elsewhere} $0/shard-1", "@out")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("left 1 links out of", r.stderr)
        self.assertEqual([p.name for p in shots.iterdir()], ["a.txt"])
        r = self.browser("--out", str(shots), "--", "bash", "-c", f"rmdir $0; ln -s {elsewhere} $0", "@out")
        self.assertEqual(r.returncode, 75, r.stderr)
        self.assertIn("could not copy the output", r.stderr)

        (self.web / "fail.spec.ts").write_text("fails\n")
        (self.web / "test-results").mkdir()
        (self.web / "test-results" / "shard-1").symlink_to(elsewhere)
        r = self.browser("--shards", "2", "--", "npx", "playwright", "test")
        self.assertIn("did not bring test-results/ back", r.stdout)
        (shots / "shard-2").symlink_to(elsewhere)
        r = self.browser("--shards", "2", "--out", str(shots), "--", "npx", "playwright", "test")
        self.assertEqual(r.returncode, 2, r.stderr)
        self.assertEqual(list(elsewhere.iterdir()), [])

    def test_test_results_git_does_not_ignore_or_that_are_a_link_here_are_not_touched(self) -> None:
        results, kept = self.web / "test-results", self.tmp / "kept"
        results.mkdir()
        (results / "trace.zip").write_text("mine\n")
        (self.web / "fail.spec.ts").write_text("fails\n")

        def stays() -> None:
            r = self.browser("--", "npx", "playwright", "test")
            self.assertEqual(r.returncode, 1, r.stderr)
            self.assertIn("did not bring test-results/ back", r.stderr)
            self.assertEqual((results / "trace.zip").read_text(), "mine\n")

        ignored = (self.repo / ".gitignore").read_text()
        (self.repo / ".gitignore").write_text("node_modules/\n")
        stays()
        (self.repo / ".gitignore").write_text("node_modules/\nweb/test-results/x\n")
        stays()
        (self.repo / ".gitignore").write_text(ignored)
        self.git("add", "-f", "web/test-results/trace.zip")
        stays()
        self.git("rm", "-q", "--cached", "web/test-results/trace.zip")
        results.rename(kept)
        (self.repo / ".gitignore").write_text(ignored + "test-results\n")
        results.symlink_to(kept)
        stays()

    def test_a_repository_that_is_not_listed_stays_here(self) -> None:
        self.set_config(browser_repos="acme/other")
        r = self.browser("--", "true")
        self.assertEqual(r.returncode, 77, r.stderr)
        self.assertIn("lane.browser.repos", r.stderr)
        self.assertEqual(self.decisions()[-1]["decision"], "upload-refused")
        self.assertEqual(self.calls("boat"), [])

    def test_a_pool_failure_does_not_recommend_rebuilding_the_snapshot(self) -> None:
        (self.tmp / ".config/drawbar/config.toml").write_text("[pool]\ninvalid_setting = 1\n")
        r = self.browser("--", "true")
        self.assertEqual(r.returncode, 75, r.stderr)
        self.assertIn("could not list Boat snapshots", r.stderr)
        self.assertIn("invalid_setting", r.stderr)
        self.assertNotIn("browser-lane golden", r.stderr)
        self.assertFalse(self.calls("boat"))

    def test_no_snapshot_or_sandbox_exits_75(self) -> None:
        r = self.browser("--", "true", FAKE_NO_GOLDEN="1")
        self.assertEqual(r.returncode, 75, r.stderr)
        self.assertIn("browser-lane golden OttoOps/drawbar", r.stderr)
        self.assertNotIn("new", self.verbs())
        r = self.browser("--", "true", FAKE_NEW_ERROR="limit_reached")
        self.assertEqual(r.returncode, 75, r.stderr)
        self.assertIn("the pool has no sandbox", r.stderr)

    def test_boat_only_rejects_manual_and_nested_local_browser_runs(self) -> None:
        for request in [{"BROWSER_LANE": "local"}, {"BROWSER_LANE": "off"}, {"BROWSER_LANE_RUN": "local"}]:
            r = self.browser("--", "echo", "should not run", DRAWBAR_AGENT_POLICY="boat",
                             CODEX_THREAD_ID="thread", cwd=self.web, **request)
            self.assertEqual(r.returncode, 77, r.stderr)
            self.assertIn("owner", r.stderr)
            self.assertEqual(r.stdout, "")
            self.assertEqual(self.decisions()[-1]["decision"], "local-refused")
        self.assertEqual(self.calls("boat"), [])
        self.assertEqual(self.calls("systemd-run"), [])

    def test_local_browser_does_not_join_the_desktop_bus_outside_the_slice(self) -> None:
        r = self.browser("--", "printenv", "DBUS_SESSION_BUS_ADDRESS", BROWSER_LANE="local",
                         DBUS_SESSION_BUS_ADDRESS="unix:path=/run/example/bus")
        self.assertEqual((r.returncode, r.stdout), (0, "unix:path=/dev/null\n"), r.stderr)
        self.assertIn("--slice=cargo-lane.slice", self.calls("systemd-run")[-1])

    def test_local_runs_the_command_here_in_the_slice(self) -> None:
        self.set_config(browser_repos="", scope="off")
        r = self.browser("--", "bash", "-c", "echo $BROWSER_LANE_RUN; exit 4", BROWSER_LANE="local",
                         CARGO_LANE_SYSTEMD="")
        self.assertEqual((r.returncode, r.stdout), (4, "local\n"), r.stderr)
        self.assertEqual(self.calls("systemd-run"), [])
        self.set_config(scope="on")
        r = self.browser("--", "bash", "-c", "exit 4", BROWSER_LANE="off")
        self.assertEqual(r.returncode, 4, r.stderr)
        self.assertIn("--slice=cargo-lane.slice", self.calls("systemd-run")[-1])
        kit, out = self.tmp / "kit", self.tmp / "out dir"
        kit.mkdir()
        (kit / "a").write_text("kit\n")
        r = self.browser("--with", str(kit), "--out", str(out), "--", "env", "O=@out/b", "bash", "-c", 'cp "$1" "$O"', "_", "@with/a",
                         BROWSER_LANE="local")
        self.assertEqual((r.returncode, (out / "b").read_text()), (0, "kit\n"), r.stderr)
        write_exe(self.fake / "npx", '#!/usr/bin/env bash\necho "$*"\n')
        r = self.browser("--shards", "3", "--", "npx", "playwright", "test", BROWSER_LANE="local")
        self.assertEqual((r.returncode, r.stdout), (0, "playwright test --workers=4\n"), r.stderr)
        self.assertIn("running all of it once", r.stderr)
        self.assertEqual(self.calls("boat"), [])

    def test_a_run_inside_a_run_runs_the_command_itself(self) -> None:
        r = self.browser("--", "bash", "-c", "echo here; exit 5", BROWSER_LANE_RUN="local")
        self.assertEqual((r.returncode, r.stdout), (5, "here\n"), r.stderr)
        self.assertEqual(self.calls("boat"), [])

    def test_a_lost_sandbox_is_deleted_and_exits_75(self) -> None:
        r = self.browser("--", "true", FAKE_EXEC_LOST="1")
        self.assertEqual(r.returncode, 75, r.stderr)
        self.assertIn("connection lost", r.stderr)
        self.assertEqual(self.verbs().count("delete"), 1)

    def test_a_failed_install_deletes_the_sandbox_and_exits_75(self) -> None:
        (self.log / "npm.fails").touch()
        r = self.browser("--", "true")
        self.assertEqual(r.returncode, 75, r.stderr)
        self.assertIn("npm ci failed", r.stderr)
        self.assertEqual(self.verbs().count("delete"), 1)
        self.assertNotIn("exec", self.verbs())

    def test_a_sandbox_that_holds_a_login_gets_no_files(self) -> None:
        r = self.browser("--", "true", FAKE_LOGIN="ghp_fake")
        self.assertEqual(r.returncode, 75, r.stderr)
        self.assertIn("this sandbox holds GH_TOKEN", r.stderr)
        self.assertNotIn("ghp_fake", r.stderr)
        self.assertFalse((self.sandbox_home() / "drawbar").exists())
        self.assertEqual(self.verbs().count("delete"), 1)

    def test_a_warm_sandbox_someone_signed_in_to_gets_no_files(self) -> None:
        r = self.browser("--", "bash", "-c", "mkdir -p ~/.codex; echo {} > ~/.codex/auth.json")
        self.assertEqual(r.returncode, 0, r.stderr)
        r = self.browser("--", "true")
        self.assertEqual(r.returncode, 75, r.stderr)
        self.assertIn("this sandbox holds ~/.codex/auth.json", r.stderr)
        self.assertEqual(self.verbs().count("delete"), 1)

    def test_an_interrupt_deletes_the_sandbox(self) -> None:
        run = subprocess.Popen(["browser-lane", "--", "bash", "-c", "echo started; exec sleep 30"], cwd=self.web,
                               env=self.lane_env(), stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
        assert run.stdout is not None
        self.assertEqual(run.stdout.readline(), "started\n")
        began = time.monotonic()
        run.send_signal(signal.SIGTERM)
        self.assertEqual(run.wait(timeout=30), 130)
        run.stdout.close()
        self.assertLess(time.monotonic() - began, 15)
        self.assertEqual(self.verbs().count("delete"), 1)

    def test_a_process_an_earlier_run_left_is_stopped(self) -> None:
        r = self.browser("--", "bash", "-c", 'setsid sleep 60 >/dev/null 2>&1 & echo $! > "$1/pid"', "_", "@out")
        self.assertEqual(r.returncode, 0, r.stderr)
        pid = int((self.sandbox_home() / ".browser-lane" / "out" / "pid").read_text())
        os.kill(pid, 0)
        self.assertEqual(self.browser("--", "true").returncode, 0)
        with self.assertRaises(ProcessLookupError):
            os.kill(pid, 0)

    def test_shards_split_one_run_and_the_worst_exit_wins(self) -> None:
        r = self.browser("--shards", "3", "--", "npx", "playwright", "test")
        self.assertEqual(r.returncode, 1, r.stderr)
        shards = sorted(c for c in self.calls("npx") if c.startswith("playwright test"))
        self.assertEqual(shards, [f"playwright test --workers=4 --shard={i}/3" for i in (1, 2, 3)])
        for line in ("== shard 1/3, exit 0", "== shard 2/3, exit 1", "== shard 3/3, exit 0"):
            self.assertIn(line, r.stdout)
        self.assertGreater(r.stdout.index("== shard 1/3"), r.stdout.index("== shard 2/3"), "a slow shard holds back no other")
        self.assertTrue(r.stdout.endswith("== failed tests of all 3 shards\n    [desktop] › a.spec.ts:2:1 › breaks\n"), r.stdout)
        self.assertEqual(self.verbs().count("new"), 3)

    def test_each_shards_files_come_back_to_their_own_directory(self) -> None:
        (self.web / "fail.spec.ts").write_text("fails\n")
        out = self.tmp / "shots"
        r = self.browser("--shards", "2", "--out", str(out), "--", "env", "REPORT=@out/report", "npx", "playwright", "test")
        self.assertEqual(r.returncode, 1, r.stderr)
        for i in (1, 2):
            self.assertEqual((out / f"shard-{i}" / "report").read_text(), f"--shard={i}/2\n")
            self.assertEqual((self.web / "test-results" / f"shard-{i}" / "trace.zip").read_text(), f"--shard={i}/2\n")
        self.assertEqual(sorted(p.name for p in out.iterdir()), ["shard-1", "shard-2"])

    def test_bad_arguments_exit_2(self) -> None:
        for args in ([], ["--"], ["--shards", "0", "--", "true"], ["--shards", "2", "--", "true"], ["--out"], ["--with", "/nonexistent", "--", "true"],
                     ["--nope", "true"]):
            r = self.browser(*args)
            self.assertEqual(r.returncode, 2, (args, r.stderr))
        self.assertEqual(self.calls("boat"), [])
        r = self.browser("--help")
        self.assertEqual(r.returncode, 0)
        self.assertTrue(r.stdout.startswith("usage: browser-lane"))

    def test_golden_installs_the_playwright_projects_and_saves_the_snapshot(self) -> None:
        plain = self.repo / "docs"
        plain.mkdir()
        (plain / "package-lock.json").write_text('{"packages": {}}')
        self.git("add", ".")
        self.git("commit", "-q", "-m", "docs")
        self.set_config(browser_repos="OttoOps/drawbar", golden_repos="", snapshot_base="rust-base")
        r = subprocess.run(["cargo-lane", "golden"], cwd=self.repo, env=self.lane_env(), capture_output=True, text=True, check=False, timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual((self.log / "snapshots.saved").read_text(), "web-golden-ottoops--drawbar\n")
        self.assertEqual(self.calls("npm"), ["web ci --no-audit --no-fund --silent"])
        (new,) = [c for c in self.calls("boat") if c.startswith("new ")]
        self.assertIn("--no-env", new)
        self.assertIn("--from rust-base", new)
        home = self.sandbox_home()
        self.assertEqual((home / ".local/share/fonts/lane/Acme-Regular.ttf").read_text(), "font")
        self.assertIn("<string>Acme &amp; Sons</string>", (home / ".config/fontconfig/fonts.conf").read_text())
        self.assertEqual(self.verbs().count("delete"), 1)

    def test_vite_only_project_can_prepare_a_snapshot_without_installing_chromium(self) -> None:
        (self.web / "package-lock.json").write_text('{"packages":{"node_modules/vite":{}}}')
        self.git("commit", "-qam", "vite only")
        r = self.browser("golden", "OttoOps/drawbar")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual((self.log / "snapshots.saved").read_text(), "web-golden-ottoops--drawbar\n")
        r = self.vite()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("web ci --no-audit --no-fund --silent", self.calls("npm"))
        self.assertFalse(any(call.startswith("playwright install") for call in self.calls("npx")))

    def test_a_failed_golden_build_saves_nothing(self) -> None:
        (self.log / "npm.fails").touch()
        r = self.browser("golden", "OttoOps/drawbar")
        self.assertEqual(r.returncode, 1, r.stderr)
        self.assertFalse((self.log / "snapshots.saved").exists())
        self.assertEqual(self.verbs().count("delete"), 1)
        self.set_config(browser_repos="")
        self.assertEqual(self.browser("golden").returncode, 2)

    def private(self) -> None:
        """Makes the clone in the sandbox fail, as GitHub's does for a private repository without a login."""
        (self.sandbox / "gitconfig").write_text(
            f'[url "{self.tmp}/no-login/"]\n\tinsteadOf = https://github.com/\n[safe]\n\tdirectory = *\n'
        )

    def default_branch(self) -> str:
        """Makes the current commit the default branch that this checkout last fetched."""
        commit = self.git("rev-parse", "HEAD")
        self.git("update-ref", "refs/remotes/origin/trunk", commit)
        self.git("symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/trunk")
        return commit

    def saved(self) -> list[str]:
        path = self.log / "snapshots.saved"
        return path.read_text().splitlines() if path.exists() else []

    def in_sandbox(self, *args: str) -> str:
        return subprocess.run(["git", "-c", "safe.directory=*", *args], cwd=self.sandbox_home() / "drawbar",
                              capture_output=True, text=True, check=True).stdout.strip()

    def test_golden_of_a_private_repository_sends_the_default_branch_of_the_checkout(self) -> None:
        self.private()
        excluded = ("web/.env.local", "web/key.pem", "credentials.json")
        for name in excluded:
            (self.repo / name).write_text(f"stays here {name}\n")
        self.git("add", "-f", ".")
        self.git("commit", "-q", "-m", "trunk")
        commit = self.default_branch()
        blobs = [self.git("rev-parse", f"HEAD:{name}") for name in excluded]
        self.git("checkout", "-q", "-b", "feature")
        (self.web / "a.spec.ts").write_text("feature\n")
        self.git("commit", "-q", "-am", "feature")
        for name in ("untracked.spec.ts", ".env.local"):
            (self.web / name).write_text("here only\n")

        def state() -> tuple[str, ...]:
            return self.git("status", "--porcelain"), self.git("count-objects", "-v"), self.git("for-each-ref")

        before = state()
        r = self.browser("golden", "ottoops/Drawbar", TMPDIR=str(self.log))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.saved(), ["web-golden-ottoops--drawbar"])
        self.assertEqual(state(), before)
        self.assertEqual(list(self.log.glob("browser-lane.*")), [])
        self.assertEqual(self.calls("npm"), ["web ci --no-audit --no-fund --silent"])
        self.assertEqual(self.in_sandbox("log", "--all", "--format=%s"), f"browser-lane golden {commit}")
        self.assertEqual(self.in_sandbox("ls-files").splitlines(),
                         [".gitignore", "src/lib.rs", "web/a.spec.ts", "web/gone.spec.ts", "web/package-lock.json"])
        self.assertEqual((self.sandbox_home() / "drawbar/web/a.spec.ts").read_text(), "one\n")
        objects = self.in_sandbox("cat-file", "--batch-all-objects", "--batch-check=%(objectname) %(objecttype)")
        self.assertEqual(objects.count(" commit"), 1)
        for blob in blobs:
            self.assertNotIn(blob, objects)
        for login in (".config/gh/hosts.yml", ".git-credentials"):
            self.assertFalse((self.sandbox_home() / login).exists())

    def test_a_run_sends_only_what_differs_from_a_golden_of_the_checkout(self) -> None:
        self.private()
        (self.web / ".env.local").write_text("secret\n")
        self.git("add", "-f", ".")
        self.git("commit", "-q", "-m", "trunk")
        commit = self.default_branch()
        self.assertEqual(self.browser("golden", "OttoOps/drawbar").returncode, 0)
        golden = self.tmp / "golden"
        shutil.move(self.sandbox_home(), golden)
        (self.web / "a.spec.ts").write_text("edited\n")
        show = ("--", "bash", "-c", "git log --format=%s; git show --stat --format= | cat; ls -A")
        r = self.browser(*show, FAKE_GOLDEN=str(golden / "drawbar"))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(r.stdout.splitlines()[:2], ["browser-lane", f"browser-lane golden {commit}"])
        self.assertIn("1 file changed", r.stdout)
        self.assertNotIn(".env.local", r.stdout)

        self.browser("--", "true", FAKE_GOLDEN=str(golden / "drawbar"), FAKE_EXEC_LOST="1")
        shutil.rmtree(self.sandbox_home())
        mirror = self.tmp / "mirror"
        self.git("clone", "-q", "--bare", str(self.repo), str(mirror))
        self.git("commit", "-q", "--amend", "-m", "rewritten")
        self.default_branch()
        self.git("reflog", "expire", "--expire=now", "--all")
        self.git("gc", "-q", "--prune=now")
        r = self.browser(*show, FAKE_GOLDEN=str(golden / "drawbar"))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(r.stdout.splitlines()[0], "browser-lane")
        self.assertNotIn("golden", r.stdout)
        self.assertIn("a.spec.ts", r.stdout)

        self.git("config", "core.repositoryFormatVersion", "1")
        self.git("config", "extensions.partialClone", "mirror")
        self.git("config", "remote.mirror.url", mirror.as_uri())
        self.git("config", "remote.mirror.promisor", "true")
        objects = self.git("count-objects", "-v")
        self.browser("--", "true", FAKE_EXEC_LOST="1")
        shutil.rmtree(self.sandbox_home())
        r = self.browser(*show, FAKE_GOLDEN=str(golden / "drawbar"))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.git("count-objects", "-v"), objects)
        self.assertNotIn("golden", r.stdout)
        self.assertEqual(self.git("cat-file", "-t", commit), "commit")
        self.assertNotEqual(self.git("count-objects", "-v"), objects)

    def test_the_daily_golden_uses_the_checkout_of_the_last_run_while_it_is_still_that_repository(self) -> None:
        self.private()
        self.default_branch()
        self.set_config(browser_repos="acme/other OttoOps/drawbar", golden_repos="", scope="off")
        linked = self.tmp / "linked"
        self.git("worktree", "add", "-q", "-b", "feature", str(linked))
        self.assertEqual(self.browser("--", "true", cwd=linked / "web").returncode, 0)
        self.git("worktree", "remove", "--force", str(linked))

        def daily() -> subprocess.CompletedProcess[str]:
            return subprocess.run(["cargo-lane", "golden"], cwd=self.tmp, env=self.lane_env(),
                                  capture_output=True, text=True, check=False, timeout=60)

        r = daily()
        self.assertEqual(r.returncode, 1, r.stderr)
        self.assertIn("could not clone acme/other", r.stderr)
        self.assertEqual(self.saved(), ["web-golden-ottoops--drawbar"])

        self.git("remote", "set-url", "origin", "https://github.com/acme/moved.git")
        r = daily()
        self.assertIn("could not clone OttoOps/drawbar", r.stderr)
        self.git("remote", "set-url", "origin", "git@github.com:ottoops/drawbar.git")
        self.repo.rename(self.tmp / "elsewhere")
        r = daily()
        self.assertIn("could not clone OttoOps/drawbar", r.stderr)
        self.assertEqual(self.saved(), ["web-golden-ottoops--drawbar"])

    def test_golden_without_a_checkout_clones_from_github_or_names_the_fix(self) -> None:
        r = self.browser("golden", "OttoOps/drawbar", cwd=self.tmp)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.saved(), ["web-golden-ottoops--drawbar"])
        self.private()
        r = self.browser("golden", "OttoOps/drawbar", cwd=self.tmp)
        self.assertEqual(r.returncode, 1, r.stderr)
        self.assertIn("If it is private, run browser-lane golden OttoOps/drawbar in a checkout of it", r.stderr)
        self.assertEqual(self.saved(), ["web-golden-ottoops--drawbar"])
        self.assertEqual(self.verbs().count("new"), self.verbs().count("delete"))

    def test_golden_sends_no_file_of_an_origin_that_runs_would_refuse(self) -> None:
        self.private()
        self.default_branch()
        for repos in ("acme/other", "acme/other ottoops/Drawbar"):
            for name in ("OttoOps/drawbar", "ottoops/Drawbar"):
                with self.subTest(repos=repos, name=name):
                    self.set_config(browser_repos=repos, scope="off")
                    self.assertEqual(self.browser("--", "true").returncode, 77)
                    r = self.browser("golden", name)
                    self.assertEqual(r.returncode, 1, r.stderr)
                    self.assertIn("add OttoOps/drawbar to lane.browser.repos, then run browser-lane golden OttoOps/drawbar again", r.stderr)
                    self.assertEqual(list(self.log.glob("home-*/drawbar")), [])
                    self.assertFalse((self.state / "browser-checkouts").exists())

    def test_golden_sends_no_file_to_a_sandbox_that_holds_a_login(self) -> None:
        self.default_branch()
        r = self.browser("golden", "OttoOps/drawbar", FAKE_LOGIN="ghp_fake")
        self.assertEqual(r.returncode, 1, r.stderr)
        self.assertIn("this sandbox holds GH_TOKEN", r.stderr)
        self.assertFalse((self.sandbox_home() / "drawbar").exists())
        self.assertFalse((self.sandbox_home() / ".browser-lane/tree.bundle").exists())
        self.assertEqual((self.saved(), self.verbs().count("delete")), ([], 1))

    def test_golden_names_the_fix_for_a_checkout_without_a_default_branch(self) -> None:
        self.private()
        self.git("branch", "-m", "feature")
        r = self.browser("golden", "OttoOps/drawbar")
        self.assertEqual(r.returncode, 1, r.stderr)
        self.assertIn("If it is private, run git fetch origin and git remote set-head origin --auto in ", r.stderr)
        self.assertEqual(self.saved(), [])

    def test_golden_refuses_a_name_that_is_no_repository_before_it_starts_a_sandbox(self) -> None:
        for name in ("--hepl", "drawbar", "OttoOps/", "OttoOps/..", "OttoOps/drawbar/x", "OttoOps/draw bar"):
            r = self.browser("golden", name)
            self.assertEqual(r.returncode, 2, (name, r.stderr))
            self.assertIn(f"golden takes repositories as OWNER/REPO, not {name}", r.stderr)
        r = self.browser("golden", "--help")
        self.assertEqual((r.returncode, r.stdout[:19]), (0, "usage: browser-lane"))
        self.assertEqual(self.calls("boat"), [])


if __name__ == "__main__":
    unittest.main()
