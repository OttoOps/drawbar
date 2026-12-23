#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::sleep;
use std::time::Duration;

use serde_json::Value;

const DRAWBAR: &str = env!("CARGO_BIN_EXE_drawbar");

const FAKE_BOAT: &str = r#"#!/bin/sh
D=$FAKE_BOAT_DIR
printf '%s\n' "$*" >> "$D/calls"
printf '%s|%s\n' "$1" "${XDG_CONFIG_HOME:-unset}" >> "$D/homes"
mkdir -p "$D/boxes"
stamp() { date -u -d "@$1" +%Y-%m-%dT%H:%M:%SZ; }
now=$(date +%s)
box_json() {
  b=$D/boxes/$1
  printf '{"id":"%s","name":"%s","state":"%s","hydrated":true,"createdAt":"%s","stoppedAt":null,"archiveAfter":"%s","ttlSeconds":%s}' \
    "$1" "$(cat "$b/name")" "$(cat "$b/state")" "$(stamp "$now")" "$(stamp $(( now + $(cat "$b/ttl") )))" "$(cat "$b/ttl")"
}
find_box() {
  [ -d "$D/boxes/$1" ] && { printf '%s' "$1"; return; }
  for b in "$D"/boxes/*; do [ "$(cat "$b/name" 2>/dev/null)" = "$1" ] && { printf '%s' "${b##*/}"; return; }; done
}
arg_after() {
  want=$1; shift
  while [ $# -gt 0 ]; do [ "$1" = "$want" ] && { printf '%s' "$2"; return; }; shift; done
}
spend() { echo $(( $(cat "$D/used" 2>/dev/null || echo 0) + 1 )) > "$D/used"; }
case $1 in
  limits)
    used=$(cat "$D/used" 2>/dev/null || echo 0)
    printf '{"canStart":true,"startWindowFull":null,"planIncluded":{"vmHoursRemaining":500},"starts":{"day":{"used":%s,"remaining":%s},"hour":{"remaining":100},"minute":{"remaining":10}}}\n' "$used" $((500 - used)) ;;
  list)
    printf '{"sandboxes":['
    sep=""
    for b in "$D"/boxes/*; do
      [ -d "$b" ] || continue
      printf '%s' "$sep"; box_json "${b##*/}"; sep=","
    done
    printf ']}\n' ;;
  info)
    id=$(find_box "$2")
    [ -n "$id" ] || { echo '{"error":"not_found"}'; exit 1; }
    printf '{"sandbox":'; box_json "$id"; printf '}\n' ;;
  new)
    spend
    seq=$(( $(cat "$D/seq" 2>/dev/null || echo 0) + 1 )); echo $seq > "$D/seq"
    id=bx_$seq
    mkdir -p "$D/boxes/$id"
    arg_after --name "$@" > "$D/boxes/$id/name"
    echo running > "$D/boxes/$id/state"
    ttl=$(arg_after --ttl "$@"); echo "${ttl:-3600}" > "$D/boxes/$id/ttl"
    printf '{"event":"created","id":"%s"}\n{"event":"ready","id":"%s"}\n' "$id" "$id" ;;
  extend) [ -d "$D/boxes/$2" ] || exit 1 ;;
  stop)
    [ -d "$D/boxes/$2" ] || exit 1
    echo stopped > "$D/boxes/$2/state" ;;
  delete)
    [ -d "$D/boxes/$2" ] || exit 1
    rm -r "$D/boxes/$2" ;;
  exec|push)
    case $*:$1 in *"rm -rf"*:exec) [ ! -e "$D/clear_fails" ] || { echo '{"error":"read_only"}'; exit 4; } ;; esac
    i=0
    while [ -e "$D/hold" ] && [ $i -lt 600 ]; do sleep 0.05; i=$((i + 1)); done
    exit "$(cat "$D/exec_code" 2>/dev/null || echo 0)" ;;
  *) exit 2 ;;
esac
"#;

struct Env {
    root: PathBuf,
}

impl Env {
    fn new(config: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let name = format!("drawbar-boat-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
        let root = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&root);
        for dir in ["home/.local/bin", "opt/boat/bin", "boat", "config/drawbar", "state", "work", "credential"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        set_modes(&root);
        fs::set_permissions(root.join("credential"), fs::Permissions::from_mode(0o700)).unwrap();
        let boat = root.join("opt/boat/bin/boat");
        fs::write(&boat, FAKE_BOAT).unwrap();
        fs::set_permissions(&boat, fs::Permissions::from_mode(0o755)).unwrap();
        symlink(DRAWBAR, root.join("home/.local/bin/boat")).unwrap();
        let body = format!(
            "[pool]\nboat = \"{}\"\nboat_config_home = \"{}\"\n{config}",
            boat.display(),
            root.join("credential").display()
        );
        fs::write(root.join("config/drawbar/config.toml"), body).unwrap();
        Self { root }
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn command(&self, program: impl AsRef<std::ffi::OsStr>, agent: &str) -> Command {
        let mut cmd = Command::new(program);
        cmd.env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", self.at("home/.local/bin").display()))
            .env("HOME", self.at("home"))
            .env("XDG_CONFIG_HOME", self.at("config"))
            .env("XDG_STATE_HOME", self.at("state"))
            .env("FAKE_BOAT_DIR", self.at("boat"))
            .current_dir(self.at("work"))
            .stdin(Stdio::null());
        if !agent.is_empty() {
            cmd.env("T3CODE_THREAD_ID", agent);
        }
        cmd
    }

    fn boat(&self, agent: &str, args: &[&str]) -> Output {
        self.command(self.at("home/.local/bin/boat"), agent).args(args).output().unwrap()
    }

    fn ok(&self, agent: &str, args: &[&str]) -> String {
        let out = self.boat(agent, args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// Starts `boat` with `args` and returns once its command reached the real boat's `exec`,
    /// where it runs until `boat/hold` is removed.
    fn held(&self, agent: &str, args: &[&str]) -> Child {
        fs::write(self.at("boat/hold"), "").unwrap();
        let child = self
            .command(self.at("home/.local/bin/boat"), agent)
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        for _ in 0..200 {
            if self.calls().iter().any(|c| c.starts_with("exec")) {
                break;
            }
            sleep(Duration::from_millis(25));
        }
        child
    }

    fn pool(&self, args: &[&str]) -> Output {
        self.command(DRAWBAR, "").arg("pool").args(args).output().unwrap()
    }

    fn member(&self, id: &str) -> Value {
        let state: Value = serde_json::from_slice(&fs::read(self.at("state/drawbar/pool/pool.json")).unwrap()).unwrap();
        state["members"][id].clone()
    }

    fn calls(&self) -> Vec<String> {
        fs::read_to_string(self.at("boat/calls")).unwrap_or_default().lines().map(str::to_owned).collect()
    }

    fn homes(&self, verb: &str) -> Vec<String> {
        fs::read_to_string(self.at("boat/homes"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.strip_prefix(&format!("{verb}|")).map(str::to_owned))
            .collect()
    }

    fn add_box(&self, id: &str, name: &str) {
        let dir = self.at(&format!("boat/boxes/{id}"));
        fs::create_dir_all(&dir).unwrap();
        for (field, value) in [("name", name), ("state", "running"), ("ttl", "3600")] {
            fs::write(dir.join(field), format!("{value}\n")).unwrap();
        }
    }

    fn state_of(&self, id: &str) -> String {
        fs::read_to_string(self.at(&format!("boat/boxes/{id}/state"))).unwrap().trim().to_owned()
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn set_modes(dir: &std::path::Path) {
    fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            set_modes(&path);
        }
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn a_naive_new_draws_from_the_pool_with_the_pools_credential_and_delete_hands_it_back() {
    let env = Env::new("");
    let out = env.boat("agent-a", &["new", "--type", "large"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "bx_1\n");
    assert!(stderr(&out).contains("started a new pool sandbox: bx_1 pool-any-"), "{}", stderr(&out));
    let new = env.calls().into_iter().find(|c| c.starts_with("new ")).unwrap();
    assert!(new.starts_with("new --type large --ttl ") && new.contains("--name pool-any-"), "{new}");
    assert_eq!(env.homes("new"), [env.at("credential").display().to_string()]);
    assert_eq!(env.member("bx_1")["status"], "leased");

    let out = env.boat("agent-a", &["delete", "bx_1"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "bx_1 handed back to the pool\n");
    assert!(stderr(&out).contains("Nothing is deleted"), "{}", stderr(&out));
    assert_eq!(env.state_of("bx_1"), "running");
    assert!(!env.calls().iter().any(|c| c.starts_with("delete ") || c.starts_with("stop ")));
    assert_eq!(env.member("bx_1")["status"], "free");

    let json = env.ok("agent-b", &["--json", "new", "--type", "large"]);
    let lines: Vec<Value> = json.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!((lines[0]["event"].as_str(), lines[1]["event"].as_str()), (Some("created"), Some("ready")));
    assert_eq!(lines[1]["id"], "bx_1");
    assert_eq!(lines[1]["pool"]["note"], "reused a running pool sandbox");
    assert_eq!(fs::read_to_string(env.at("boat/used")).unwrap().trim(), "1");
}

#[test]
fn a_late_delete_never_takes_the_lease_another_agent_holds_now() {
    let env = Env::new("");
    assert_eq!(env.ok("agent-a", &["new"]), "bx_1\n");
    assert!(env.pool(&["release", "bx_1"]).status.success());
    assert_eq!(env.ok("agent-b", &["new"]), "bx_1\n");

    let out = env.boat("agent-a", &["delete", "bx_1"]);
    assert!(out.status.success(), "{out:?}");
    assert!(stderr(&out).contains("hold no lease on now"), "{}", stderr(&out));
    assert_eq!(env.member("bx_1")["status"], "leased");

    let out = env.boat("agent-b", &["stop", "--json", "bx_1"]);
    let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!((answer["event"].as_str(), answer["pooled"].as_bool()), (Some("stopped"), Some(true)));
    assert_eq!(env.member("bx_1")["status"], "free");
}

#[test]
fn billing_key_and_admin_commands_exit_77_without_reaching_boat() {
    let env = Env::new("");
    env.add_box("bx_7", "pool-cargo-acme--widgets-01");
    env.add_box("bx_8", "cargo-lane-run-widgets-1-2");
    for args in [
        &["api-key", "create"][..],
        &["login"],
        &["billing", "topup"],
        &["wallet", "add"],
        &["org", "switch", "acme"],
        &["key", "init"],
        &["webhook", "add"],
        &["snapshot", "delete", "golden-widgets"],
        &["new", "--count", "3"],
        &["new", "--host"],
        &["--org", "acme", "new"],
        &["run", "--personal", "--", "ls"],
        &["delete", "cargo-lane-run-widgets-1-2"],
        &["stop"],
        &["delete", "--org", "acme", "bx_7"],
        &["--api-url", "https://boat.acme.test", "stop", "bx_7"],
        &["delete", "--label", "team=acme"],
        &["delete", "--status", "running"],
        &["stop", "--status", "st_1", "--org", "acme"],
    ] {
        let out = env.boat("agent-a", args);
        assert_eq!(out.status.code(), Some(77), "{args:?}: {out:?}");
        assert!(stderr(&out).contains("not available to agents"), "{args:?}: {}", stderr(&out));
    }
    let calls = env.calls();
    assert!(calls.iter().all(|c| c.starts_with("info ")), "{calls:?}");
    assert_eq!(env.state_of("bx_8"), "running");

    for args in [&["api-key", "list"][..], &["billing"], &["--help"], &["login", "--help"]] {
        assert_eq!(env.boat("agent-a", args).status.code(), Some(2), "{args:?}");
    }
    assert!(env.calls().contains(&"api-key list".to_owned()));
    env.boat("agent-a", &["stop", "--status", "st_1"]);
    assert!(env.calls().contains(&"stop --status st_1".to_owned()));
    assert_eq!(env.boat("agent-a", &["delete", "bx_7", "bx_8"]).status.code(), Some(2));
    assert_eq!((env.state_of("bx_7"), env.state_of("bx_8")), ("running".to_owned(), "running".to_owned()));
}

#[test]
fn a_new_that_waits_says_so_and_gives_up_with_75() {
    let env = Env::new("[pool.agent]\nmax_running = 1\nmax_members = 1\nwait_secs = 1\n");
    assert_eq!(env.ok("agent-a", &["new", "--type", "large"]), "bx_1\n");
    let out = env.boat("agent-b", &["new", "--type", "small"]);
    assert_eq!(out.status.code(), Some(75), "{out:?}");
    let said = stderr(&out);
    assert!(said.contains("waiting for a sandbox: all 1 pool sandboxes are in use"), "{said}");
    assert!(said.contains("no sandbox came free in 1 s"), "{said}");
    assert!(out.stdout.is_empty());
}

#[test]
fn run_holds_a_pool_sandbox_for_the_command_and_hands_it_back() {
    let env = Env::new("");
    fs::write(env.at("boat/exec_code"), "3").unwrap();
    let out = env.boat("agent-a", &["run", "--type", "large", "--timeout", "60", "--", "make", "test"]);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let calls = env.calls();
    assert!(calls.contains(&"exec bx_1 --timeout 60 -- make test".to_owned()), "{calls:?}");
    assert_eq!(env.homes("exec"), [env.at("credential").display().to_string()]);
    assert_eq!(env.member("bx_1")["status"], "free");
    assert_eq!(env.state_of("bx_1"), "running");
}

#[test]
fn other_commands_reach_the_real_boat_in_the_callers_environment_by_the_callers_names() {
    let env = Env::new("");
    assert_eq!(env.ok("agent-a", &["new", "--name", "build"]), "bx_1\n");
    let caller = env.at("config").display().to_string();

    assert_eq!(env.boat("agent-a", &["exec", "--cwd", "build", "build", "--", "ls", "build"]).status.code(), Some(0));
    assert_eq!(env.boat("agent-b", &["exec", "build", "--", "ls"]).status.code(), Some(0));
    assert_eq!(env.boat("agent-a", &["scp", "build:out.txt", "."]).status.code(), Some(2));
    let calls = env.calls();
    assert!(calls.contains(&"exec --cwd build bx_1 -- ls build".to_owned()), "{calls:?}");
    assert!(calls.contains(&"exec build -- ls".to_owned()), "{calls:?}");
    assert!(calls.contains(&"scp bx_1:out.txt .".to_owned()), "{calls:?}");
    assert_eq!(env.homes("exec"), [caller.clone(), caller]);
    assert!(env.member("bx_1")["lastActive"].is_u64());
    assert_eq!(env.member("bx_1")["users"].as_array().map(Vec::len), Some(1));

    for args in [
        &["resume", "build"][..],
        &["extend", "build", "--ttl", "36000"],
        &["extend", "--ttl=36000", "bx_1"],
        &["extend", "--", "bx_1"],
        &["extend", "--ttl", "3600", "--", "bx_1"],
    ] {
        let out = env.boat("agent-a", args);
        assert_eq!(out.status.code(), Some(77), "{args:?}: {out:?}");
    }
    assert!(!env.calls().iter().any(|c| c.starts_with("extend")), "{:?}", env.calls());
    env.add_box("bx_9", "mine");
    assert_eq!(env.boat("agent-a", &["extend", "bx_9", "--ttl", "60"]).status.code(), Some(0));
    let out = env.boat("agent-b", &["recover", "bx_1"]);
    assert_eq!(out.status.code(), Some(77), "{out:?}");
    assert_eq!(env.boat("agent-a", &["recover", "build"]).status.code(), Some(2));
    assert!(env.calls().contains(&"recover bx_1".to_owned()));
    let out = env.boat("agent-a", &["list", "--json"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("\"bx_1\""), "{out:?}");
}

#[test]
fn a_sandbox_outside_the_pool_is_stopped_never_deleted() {
    let env = Env::new("");
    env.add_box("bx_9", "mine");
    let out = env.boat("agent-a", &["delete", "mine", "--yes"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "mine stopped\n");
    assert!(stderr(&out).contains("stopped, not deleted"), "{}", stderr(&out));
    assert_eq!(env.state_of("bx_9"), "stopped");
    assert!(env.calls().contains(&"stop bx_9 --json".to_owned()));
}

#[test]
fn a_lane_scripts_boat_calls_go_through_the_pool_like_any_agents() {
    let env = Env::new("");
    let acquire = |args: &[&str]| -> Value {
        let out = env.pool(args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let slot = acquire(&["acquire", "cargo", "--repo", "acme/widgets", "--from", "golden-widgets"]);
    let once = acquire(&["acquire", "oneshot", "--name", "cargo-lane-run-widgets-1-2", "--from", "golden-widgets"]);
    let lease = slot["lease"].as_str().unwrap().to_owned();
    let (slot, once) = (slot["id"].as_str().unwrap(), once["id"].as_str().unwrap());
    let lane = env.at("opt/cargo-lane/bin/boat-cargo");
    fs::create_dir_all(lane.parent().unwrap()).unwrap();
    fs::write(
        &lane,
        "#!/bin/sh\ntimeout 30 boat exec \"$1\" -- true || exit 1\nboat stop \"$1\"; echo \"stop $?\"\n\
         boat delete \"$2\" --yes; echo \"delete $?\"\nboat new --type large --json >/dev/null; echo \"new $?\"\n",
    )
    .unwrap();
    fs::set_permissions(&lane, fs::Permissions::from_mode(0o755)).unwrap();

    let out = env.command("/bin/sh", "agent-a").arg(&lane).args([slot, once]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "stop 77\ndelete 77\nnew 0\n");
    assert_eq!(env.homes("exec"), [env.at("config").display().to_string()]);
    assert_eq!((env.state_of(slot), env.state_of(once)), ("running".to_owned(), "running".to_owned()));
    let calls = env.calls();
    assert!(!calls.iter().any(|c| c.starts_with("stop") || c.starts_with("delete")), "{calls:?}");
    let created = calls.iter().filter(|c| c.starts_with("new ")).collect::<Vec<_>>();
    assert_eq!(created.len(), 3, "{calls:?}");
    assert!(created[2].contains("--name pool-any-"), "{calls:?}");
    let released = acquire(&["release", &lease]);
    assert_eq!(released["retired"], false, "{released}");
    assert_eq!(
        (env.member(slot)["status"].as_str(), env.member(slot)["retire"].as_bool()),
        (Some("free"), Some(false))
    );
}

#[test]
fn a_no_env_sandbox_is_never_handed_out_twice() {
    let env = Env::new("");
    assert_eq!(env.ok("agent-a", &["new", "--no-env"]), "bx_1\n");
    let out = env.boat("agent-a", &["delete", "bx_1"]);
    assert!(stderr(&out).contains("the pool deletes it rather than hand it out again"), "{}", stderr(&out));
    assert_eq!(env.member("bx_1")["retire"], true);
    assert_eq!(env.ok("agent-b", &["new", "--no-env"]), "bx_2\n");
}

#[test]
fn a_free_no_env_sandbox_an_older_drawbar_left_is_not_handed_out() {
    let env = Env::new("");
    assert_eq!(env.ok("agent-a", &["new", "--no-env"]), "bx_1\n");
    env.ok("agent-a", &["delete", "bx_1"]);
    let file = env.at("state/drawbar/pool/pool.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    state["members"]["bx_1"]["retire"] = false.into();
    fs::write(&file, state.to_string()).unwrap();
    assert_eq!(env.ok("agent-b", &["new", "--no-env"]), "bx_2\n");
    assert_eq!(env.member("bx_1")["retire"], true);
}

#[test]
fn a_boat_run_keeps_its_sandbox_until_its_command_ends() {
    let env = Env::new("");
    let mut run = env.held("agent-a", &["run", "--", "make"]);
    let out = env.boat("agent-a", &["delete", "bx_1"]);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "bx_1 is still in a boat run\n", "{out:?}");
    assert!(out.status.success(), "{out:?}");
    sleep(Duration::from_millis(1100));
    fs::write(env.at("boat/boxes/bx_1/state"), "stopped\n").unwrap();
    assert!(env.pool(&["reap"]).status.success());
    assert_eq!(env.member("bx_1")["status"], "leased");
    assert_eq!(env.ok("agent-b", &["new"]), "bx_2\n");

    fs::remove_file(env.at("boat/hold")).unwrap();
    assert!(run.wait().unwrap().success());
    let member = env.member("bx_1");
    assert_eq!((&member["status"], &member["retire"]), (&"free".into(), &false.into()));
}

#[test]
fn a_sandbox_whose_boat_run_was_killed_is_never_handed_out_again() {
    let env = Env::new("");
    let mut run = env.held("agent-a", &["run", "--", "make"]);
    run.kill().unwrap();
    run.wait().unwrap();
    assert_eq!(env.ok("agent-b", &["new"]), "bx_2\n");
    let member = env.member("bx_1");
    assert_eq!((&member["status"], &member["retire"]), (&"free".into(), &true.into()));
    fs::remove_file(env.at("boat/hold")).unwrap();
}

#[test]
fn run_stops_when_the_push_destination_cannot_be_cleared() {
    let env = Env::new("");
    fs::create_dir_all(env.at("work/src")).unwrap();
    let run = ["run", "--push", "src", "--", "make"];
    assert!(env.boat("agent-a", &run).status.success());
    assert_eq!(env.calls().iter().filter(|c| c.starts_with("push ")).count(), 1);

    fs::write(env.at("boat/clear_fails"), "").unwrap();
    let out = env.boat("agent-a", &run);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(stderr(&out).contains("could not remove src from the sandbox"), "{}", stderr(&out));
    assert!(stderr(&out).contains("read_only"), "{}", stderr(&out));
    let calls = env.calls();
    assert_eq!(calls.iter().filter(|c| c.starts_with("push ")).count(), 1, "{calls:?}");
    assert_eq!(calls.iter().filter(|c| c.ends_with("-- make")).count(), 1, "{calls:?}");
    assert_eq!(env.member("bx_1")["status"], "free");
}

#[test]
fn a_pool_sandbox_this_state_does_not_know_is_left_alone() {
    let env = Env::new("");
    env.add_box("bx_9", "pool-any-abcd1234-01");
    for command in ["stop", "delete"] {
        let out = env.boat("agent-a", &[command, "bx_9"]);
        assert!(out.status.success(), "{out:?}");
        assert!(stderr(&out).contains("hold no lease on now"), "{}", stderr(&out));
    }
    assert_eq!(env.state_of("bx_9"), "running");
}

#[test]
fn a_config_that_names_the_shim_as_the_real_boat_fails_instead_of_running_itself() {
    let env = Env::new("");
    let shim = env.at("home/.local/bin/boat");
    fs::write(env.at("config/drawbar/config.toml"), format!("[pool]\nboat = \"{}\"\n", shim.display())).unwrap();
    let out = env.boat("agent-a", &["list"]);
    assert_eq!(out.status.code(), Some(75), "{out:?}");
    assert!(stderr(&out).contains("which is drawbar's boat shim"), "{}", stderr(&out));
}

#[test]
fn an_unreadable_pool_state_refuses_what_could_take_a_pool_sandbox() {
    let env = Env::new("");
    assert_eq!(env.ok("agent-a", &["new"]), "bx_1\n");
    fs::write(env.at("state/drawbar/pool/pool.json"), "{").unwrap();
    for args in [
        &["resume", "bx_1"][..],
        &["recover", "bx_1"],
        &["extend", "bx_1", "--ttl", "60"],
        &["exec", "bx_1", "--", "make"],
        &["scp", "bx_1:out.txt", "."],
        &["files", "get", "bx_1", "out.txt"],
    ] {
        let out = env.boat("agent-a", args);
        assert_eq!(out.status.code(), Some(75), "{args:?}: {out:?}");
        assert!(stderr(&out).contains("cannot tell whether"), "{}", stderr(&out));
    }
    let calls = env.calls();
    assert!(
        !calls.iter().any(|c| ["resume", "recover", "extend", "exec", "scp", "files"].iter().any(|v| c.starts_with(v)))
    );
    assert_eq!(env.boat("agent-a", &["list"]).status.code(), Some(0));
}

#[test]
fn a_command_in_a_pool_sandbox_waits_for_its_lease_to_be_recorded() {
    let env = Env::new("");
    assert_eq!(env.ok("agent-a", &["new"]), "bx_1\n");
    let dir = env.at("state/drawbar/pool");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
    let out = env.boat("agent-a", &["exec", "bx_1", "--", "make"]);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(out.status.code(), Some(75), "{out:?}");
    assert!(stderr(&out).contains("cannot record boat exec on pool sandbox bx_1"), "{}", stderr(&out));
    assert!(!env.calls().iter().any(|c| c.starts_with("exec")));
}

#[test]
fn the_reaper_keeps_the_lease_of_a_stopped_sandbox_while_a_command_runs_in_it() {
    let env = Env::new("");
    assert_eq!(env.ok("agent-a", &["new"]), "bx_1\n");
    sleep(Duration::from_millis(1100));
    let mut exec = env.held("agent-a", &["exec", "bx_1", "--", "make"]);
    fs::write(env.at("boat/boxes/bx_1/state"), "stopped\n").unwrap();
    let out = env.pool(&["reap"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(env.member("bx_1")["status"], "leased");

    fs::remove_file(env.at("boat/hold")).unwrap();
    assert!(exec.wait().unwrap().success());
    assert!(env.pool(&["reap"]).status.success());
    assert_eq!(env.member("bx_1")["status"], "free");
}

#[test]
fn a_sandbox_handed_back_under_a_running_command_is_never_handed_out_again() {
    let env = Env::new("");
    assert_eq!(env.ok("agent-a", &["new"]), "bx_1\n");
    let mut exec = env.held("agent-a", &["exec", "bx_1", "--", "make"]);
    let out = env.boat("agent-a", &["delete", "bx_1"]);
    assert!(out.status.success(), "{out:?}");
    assert!(stderr(&out).contains("still runs a command"), "{}", stderr(&out));
    assert_eq!(env.ok("agent-b", &["new"]), "bx_2\n");
    fs::remove_file(env.at("boat/hold")).unwrap();
    assert!(exec.wait().unwrap().success());
    assert_eq!(env.member("bx_1")["retire"], true);
}

#[test]
fn a_credential_directory_others_can_write_stops_only_the_calls_that_need_it() {
    let env = Env::new("");
    fs::set_permissions(env.at("credential"), fs::Permissions::from_mode(0o777)).unwrap();
    let run = env.boat("agent-a", &["run", "--", "ls"]);
    for out in [run, env.boat("agent-a", &["new"]), env.boat("agent-a", &["delete", "bx_1"])] {
        assert_eq!(out.status.code(), Some(75), "{out:?}");
        assert!(stderr(&out).contains("others can write it"), "{}", stderr(&out));
    }
    assert!(env.calls().is_empty());
    assert_eq!(env.boat("agent-a", &["login"]).status.code(), Some(77));
    assert_eq!(env.boat("agent-a", &["list"]).status.code(), Some(0));
    assert_eq!(env.homes("list"), [env.at("config").display().to_string()]);
}
