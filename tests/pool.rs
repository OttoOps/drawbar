#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

const DRAWBAR: &str = env!("CARGO_BIN_EXE_drawbar");

const FAKE_BOAT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/pool-boat.sh");

struct Env {
    root: PathBuf,
}

impl Env {
    fn new(config: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let name = format!("drawbar-pool-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
        let root = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        for dir in ["home", "bin", "boat", "config", "config/drawbar", "state"] {
            fs::create_dir_all(root.join(dir)).unwrap();
            fs::set_permissions(root.join(dir), fs::Permissions::from_mode(0o755)).unwrap();
        }
        let boat = root.join("bin/boat");
        std::os::unix::fs::symlink(FAKE_BOAT, &boat).unwrap();
        let env = Self { root };
        let body = format!("[pool]\nboat = \"{}\"\n{config}", boat.display());
        fs::write(env.root.join("config/drawbar/config.toml"), body).unwrap();
        env
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(DRAWBAR);
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.at("home"))
            .env("XDG_CONFIG_HOME", self.at("config"))
            .env("XDG_STATE_HOME", self.at("state"))
            .env("FAKE_BOAT_DIR", self.at("boat"))
            .arg("pool")
            .args(args)
            .stdin(Stdio::null());
        cmd
    }

    fn pool(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn json(&self, args: &[&str]) -> (i32, Value) {
        let out = self.pool(args);
        let text = String::from_utf8_lossy(&out.stdout);
        let value = serde_json::from_str(text.trim())
            .unwrap_or_else(|_| panic!("{args:?}: not JSON: {text}\nstderr: {}", String::from_utf8_lossy(&out.stderr)));
        (out.status.code().unwrap_or(-1), value)
    }

    fn ok(&self, args: &[&str]) -> Value {
        let (code, value) = self.json(args);
        assert_eq!(code, 0, "{args:?}: {value}");
        value
    }

    fn starts_left(&self, n: u64) {
        fs::write(self.at("boat/starts_left"), n.to_string()).unwrap();
    }

    fn used(&self) -> u64 {
        fs::read_to_string(self.at("boat/used")).map_or(0, |s| s.trim().parse().unwrap())
    }

    fn boxes(&self) -> Vec<(String, String, String)> {
        let mut out: Vec<_> = fs::read_dir(self.at("boat/boxes"))
            .map(|dir| {
                dir.map(|e| {
                    let e = e.unwrap();
                    let read = |f: &str| fs::read_to_string(e.path().join(f)).unwrap().trim().to_owned();
                    (e.file_name().into_string().unwrap(), read("name"), read("state"))
                })
                .collect()
            })
            .unwrap_or_default();
        out.sort();
        out
    }

    fn set(&self, id: &str, field: &str, value: &str) {
        fs::write(self.at(&format!("boat/boxes/{id}/{field}")), format!("{value}\n")).unwrap();
    }

    fn add_box(&self, id: &str, name: &str, state: &str, stopped: &str) {
        let dir = self.at(&format!("boat/boxes/{id}"));
        fs::create_dir_all(&dir).unwrap();
        for (field, value) in [
            ("name", name),
            ("state", state),
            ("created", "2026-12-01T00:00:00Z"),
            ("stopped", stopped),
            ("touched", "1796000000"),
            ("ttl", "7200"),
        ] {
            fs::write(dir.join(field), format!("{value}\n")).unwrap();
        }
    }

    fn calls(&self, verb: &str) -> Vec<String> {
        fs::read_to_string(self.at("boat/calls"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.split(' ').next() == Some(verb))
            .map(str::to_owned)
            .collect()
    }

    fn status(&self) -> Value {
        let out = self.pool(&["status", "--json"]);
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

const QUICK: &str = "[pool.agent]\nwait_secs = 0\n[pool.cargo]\nwait_secs = 0\n";

fn cargo(repo: &str) -> Vec<&str> {
    vec!["acquire", "cargo", "--repo", repo, "--from", "golden-widgets"]
}

fn class_may_start(status: &Value, class: &str) -> bool {
    status["classes"].as_array().unwrap().iter().find(|c| c["class"] == class).unwrap()["mayStart"].as_bool().unwrap()
}

struct Sleeper(Child);

impl Sleeper {
    fn new() -> Self {
        Self(Command::new("/bin/sleep").arg("60").spawn().unwrap())
    }

    fn pid(&self) -> String {
        self.0.id().to_string()
    }

    fn end(mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Drop for Sleeper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn invalid_settings_do_not_start_a_different_pool() {
    let env = Env::new("[pool.agent]\nmax_running=1\n[lane.browser]\nworkres=2\n");
    let (code, why) = env.json(&["acquire", "agent"]);
    assert_eq!(code, 75, "{why}");
    assert!(why["error"].as_str().unwrap().contains("workres"), "{why}");
    assert_eq!(env.used(), 0);
    let shim = env.at("bin/shim/boat");
    fs::create_dir_all(shim.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(DRAWBAR, &shim).unwrap();
    let out = Command::new(shim)
        .env_clear()
        .env("HOME", env.at("home"))
        .env("XDG_CONFIG_HOME", env.at("config"))
        .env("FAKE_BOAT_DIR", env.at("boat"))
        .env("PATH", format!("{}:/usr/bin:/bin", env.at("bin").display()))
        .arg("new")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(75), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("workres"));
    assert_eq!(env.used(), 0);
}

#[test]
fn the_plan_reserve_blocks_a_warm_extension_without_spending_a_start() {
    let env = Env::new(QUICK);
    let agent = env.ok(&["acquire", "agent", "--", "--type", "large"]);
    let rust = env.ok(&cargo("acme/widgets"));
    for lease in [agent, rust] {
        env.ok(&["release", lease["id"].as_str().unwrap()]);
    }
    fs::write(env.at("boat/plan"), r#"{"vmHoursRemaining":39.9}"#).unwrap();
    for args in [vec!["acquire", "agent", "--", "--type", "large"], cargo("acme/widgets")] {
        let (code, why) = env.json(&args);
        assert_eq!(code, 75, "{args:?}: {why}");
        assert!(why["error"].as_str().unwrap().contains("min_plan_hours"), "{why}");
    }
    assert!(env.calls("extend").is_empty());
    assert_eq!(env.used(), 2);
    let status = env.status();
    assert!(!class_may_start(&status, "agent"));
    assert_eq!(status["plan"]["minPlanHours"], 40);
    assert!(status["plan"]["hoursCommitted"].as_f64().unwrap() > 4.0);
    fs::write(env.at("boat/plan"), r#"{"vmHoursRemaining":500}"#).unwrap();
    assert_eq!(env.ok(&cargo("acme/widgets"))["via"], "running");
    assert_eq!(env.used(), 2);
}

#[test]
fn the_plan_reserve_counts_outstanding_runtime_across_classes() {
    let env = Env::new(QUICK);
    fs::write(env.at("boat/plan"), r#"{"vmHoursRemaining":46}"#).unwrap();
    let first = env.ok(&cargo("acme/widgets"));
    let (code, why) = env.json(&["acquire", "agent", "--ttl", "7200", "--", "--type", "large"]);
    assert_eq!(code, 75, "{why}");
    assert!(why["error"].as_str().unwrap().contains("min_plan_hours"), "{why}");
    assert_eq!(env.used(), 1);
    env.ok(&["release", first["id"].as_str().unwrap()]);
    assert_eq!(env.ok(&cargo("acme/widgets"))["via"], "running");
    assert_eq!(env.used(), 1);
}

#[test]
fn existing_cargo_slots_without_a_known_size_cost_the_largest_rate() {
    for state in ["running", "stopped"] {
        let env = Env::new(&format!("{QUICK}type = \"small\"\nttl_secs = 3600\n"));
        let lease = env.ok(&cargo("acme/widgets"));
        let id = lease["id"].as_str().unwrap();
        env.ok(&["release", id]);
        env.set(id, "state", state);
        let path = env.at("state/drawbar/pool/pool.json");
        let mut data: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let member = data["members"][id].as_object_mut().unwrap();
        assert_eq!(member.remove("budgetHalves").unwrap(), 1);
        member.remove("budgetUntil");
        fs::write(&path, data.to_string()).unwrap();
        fs::write(env.at("boat/plan"), r#"{"vmHoursRemaining":41}"#).unwrap();
        if state == "running" {
            assert!(env.status()["plan"]["hoursCommitted"].as_f64().unwrap() > 5.9);
        }
        let (code, why) = env.json(&cargo("acme/widgets"));
        assert_eq!(code, 75, "{state}: {why}");
        assert!(why["error"].as_str().unwrap().contains("min_plan_hours"), "{why}");
        assert!(env.calls("extend").is_empty() && env.calls("resume").is_empty());
        fs::write(env.at("boat/plan"), r#"{"vmHoursRemaining":48}"#).unwrap();
        assert_eq!(env.ok(&cargo("acme/widgets"))["id"], id);
        let data: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(data["members"][id]["budgetHalves"], 12);
    }
}

#[test]
fn a_lost_create_response_keeps_the_runtime_reserved() {
    let env = Env::new(QUICK);
    fs::write(env.at("boat/plan"), r#"{"vmHoursRemaining":46}"#).unwrap();
    fs::write(env.at("boat/new_lost"), "").unwrap();
    assert_eq!(env.json(&cargo("acme/widgets")).0, 75);
    assert_eq!(env.boxes().len(), 1);
    fs::remove_file(env.at("boat/new_lost")).unwrap();
    let status = env.status();
    assert!(status["plan"]["hoursCommitted"].as_f64().unwrap() > 3.9, "{status}");
    let (code, why) = env.json(&cargo("acme/another"));
    assert_eq!(code, 75, "{why}");
    assert!(why["error"].as_str().unwrap().contains("min_plan_hours"), "{why}");
    assert_eq!(env.used(), 1);
}

#[test]
fn simultaneous_acquires_cannot_spend_the_same_included_hours() {
    let env = Env::new(QUICK);
    fs::write(env.at("boat/plan"), r#"{"vmHoursRemaining":46}"#).unwrap();
    let children: Vec<_> = (0..6)
        .map(|i| {
            env.command(&cargo(&format!("acme/repo-{i}")))
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let mut granted = 0;
    for child in children {
        let out = child.wait_with_output().unwrap();
        match out.status.code() {
            Some(0) => granted += 1,
            Some(75) => assert!(String::from_utf8_lossy(&out.stdout).contains("min_plan_hours"), "{out:?}"),
            _ => panic!("{out:?}"),
        }
    }
    assert_eq!(granted, 1);
    assert_eq!(env.used(), 1);
}

#[test]
fn an_expensive_one_shot_cannot_cross_the_plan_floor() {
    let env = Env::new(QUICK);
    fs::write(env.at("boat/plan"), r#"{"vmHoursRemaining":43}"#).unwrap();
    let (code, why) = env.json(&[
        "acquire",
        "oneshot",
        "--name",
        "cargo-lane-run-widgets-12-1",
        "--from",
        "base",
        "--type",
        "xlarge",
        "--ttl",
        "3600",
    ]);
    assert_eq!(code, 75, "{why}");
    assert!(why["error"].as_str().unwrap().contains("min_plan_hours"), "{why}");
    assert_eq!(env.used(), 0);
    assert!(env.calls("new").is_empty());
}

#[test]
fn agent_and_cargo_acquires_draw_on_one_start_count_with_class_reserves() {
    let env = Env::new(QUICK);
    env.starts_left(152);

    let first = env.ok(&["acquire", "agent", "--", "--type", "large"]);
    assert_eq!(
        (first["class"].as_str(), first["via"].as_str(), first["start"].as_bool()),
        (Some("agent"), Some("created"), Some(true))
    );
    assert!(first["name"].as_str().unwrap().starts_with("pool-any-"), "{first}");
    let second = env.ok(&["acquire", "agent", "--", "--type", "small"]);
    assert_eq!(second["via"], "created");
    assert_eq!(env.used(), 2);

    let (code, refused) = env.json(&["acquire", "agent", "--", "--type", "xlarge"]);
    assert_eq!(code, 75, "{refused}");
    let why = refused["error"].as_str().unwrap();
    assert!(why.contains("150 boat starts are left today") && why.contains("the agent class"), "{why}");
    assert_eq!(refused["retry"], false);
    assert_eq!(env.used(), 2);

    let status = env.status();
    assert!(
        !class_may_start(&status, "agent") && class_may_start(&status, "cargo") && !class_may_start(&status, "mutants")
    );

    let slot = env.ok(&cargo("acme/widgets"));
    assert_eq!(
        (slot["class"].as_str(), slot["via"].as_str(), slot["start"].as_bool()),
        (Some("cargo"), Some("created"), Some(true))
    );
    assert_eq!(
        (slot["name"].as_str(), slot["slot"].as_str(), slot["repo"].as_str()),
        (Some("pool-cargo-acme--widgets-01"), Some("01"), Some("acme/widgets"))
    );
    assert_eq!(slot["from"], "golden-widgets");
    assert_eq!(slot["hydrated"], false);
    assert_eq!(env.used(), 3);
    let create = env.calls("new").pop().unwrap();
    assert!(
        create.contains(
            "--from golden-widgets --type large --ttl 7200 --no-env --name pool-cargo-acme--widgets-01 --json"
        ),
        "{create}"
    );

    let status = env.status();
    assert_eq!(status["starts"]["dayUsed"], 3);
    assert_eq!(status["starts"]["dayRemaining"], 149);
    assert_eq!(status["members"].as_array().unwrap().len(), 3);
    assert_eq!(status["inFlight"], 0);
}

#[test]
fn an_agents_environment_values_reach_boat_and_nothing_else() {
    let env = Env::new(QUICK);
    let got = env.ok(&["acquire", "agent", "--", "--env", "TOKEN=s3cret", "--type", "large"]);
    assert!(env.calls("new").iter().any(|c| c.contains("--env TOKEN=s3cret")), "{:?}", env.calls("new"));
    assert_eq!(got["options"], "env=TOKEN type=large");
    let spelled = env.ok(&["acquire", "agent", "--", "--environment", "KEY=s3cret", "-eOTHER=s3cret"]);
    assert_eq!(spelled["options"], "env=OTHER environment=KEY");
    let state = fs::read_to_string(env.at("state/drawbar/pool/pool.json")).unwrap();
    let status = env.pool(&["status"]);
    for (what, text) in [
        ("acquire", got.to_string()),
        ("acquire --environment", spelled.to_string()),
        ("the state file", state),
        ("status", String::from_utf8_lossy(&status.stdout).into_owned()),
        ("status --json", env.status().to_string()),
    ] {
        assert!(!text.contains("s3cret"), "{what} holds the value: {text}");
    }
}

#[test]
fn a_released_sandbox_is_handed_out_again_without_a_start() {
    let env = Env::new(QUICK);
    let first = env.ok(&["acquire", "agent", "--ttl", "600", "--", "--type", "large", "--name", "mine"]);
    let id = first["id"].as_str().unwrap().to_owned();
    assert!(first["leaseUntil"].as_u64().is_some());

    let (code, busy) = env.json(&["acquire", "agent", "--", "--type", "large"]);
    assert_eq!(code, 0, "{busy}");
    assert_ne!(busy["id"], first["id"], "a leased sandbox was handed out twice");
    assert_eq!(env.used(), 2);

    let released = env.ok(&["release", &id]);
    assert_eq!(released["released"], id.as_str());
    let again = env.ok(&["acquire", "agent", "--", "--type", "large", "--json"]);
    assert_eq!(
        (again["id"].as_str(), again["via"].as_str(), again["start"].as_bool()),
        (Some(id.as_str()), Some("running"), Some(false))
    );
    assert_eq!(env.used(), 2);
    assert!(env.calls("extend").iter().any(|c| c.starts_with(&format!("extend {id} --ttl "))));

    let (code, gone) = env.json(&["release", "bx_nope"]);
    assert_eq!(code, 1);
    assert!(gone["error"].as_str().unwrap().contains("no pool sandbox or batch is named bx_nope"));
}

#[test]
fn a_lease_token_ends_its_own_lease_and_no_later_one() {
    let env = Env::new(QUICK);
    let first = env.ok(&["acquire", "agent", "--", "--type", "large"]);
    let (id, old) = (first["id"].as_str().unwrap().to_owned(), first["lease"].as_str().unwrap().to_owned());
    assert!(old.starts_with("lease-"), "{first}");
    assert_eq!(env.ok(&["release", &old])["released"], id.as_str());

    let second = env.ok(&["acquire", "agent", "--", "--type", "large"]);
    assert_eq!(second["id"], id.as_str());
    assert_ne!(second["lease"], first["lease"]);
    let late = env.ok(&["release", &old, "--retire"]);
    assert_eq!((late["released"].clone(), late["lease"].as_str()), (Value::Null, Some(old.as_str())), "{late}");
    assert!(env.calls("delete").is_empty());
    let other = env.ok(&["acquire", "agent", "--", "--type", "large"]);
    assert_ne!(other["id"], id.as_str(), "the late release ended the second lease");
}

#[test]
fn an_argument_that_is_not_utf8_is_refused_without_echoing_it() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let env = Env::new(QUICK);
    let out =
        env.command(&["acquire", "agent", "--", "--env"]).arg(OsStr::from_bytes(b"TOKEN=s3cret\xff")).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("not UTF-8") && !stderr.contains("s3cret"), "{stderr}");
    assert!(env.calls("new").is_empty());
}

#[test]
fn an_agent_lease_never_passes_the_configured_maximum() {
    let env = Env::new("[pool.agent]\nwait_secs = 0\nlease_max_secs = 60\n");
    let got = env.ok(&["acquire", "agent", "--ttl", "600", "--", "--type", "large"]);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    assert!(got["leaseUntil"].as_u64().unwrap() <= now + 60, "{got}");
}

#[test]
fn two_owners_repositories_of_one_name_keep_their_own_slots() {
    let env = Env::new(QUICK);
    let mine = env.ok(&cargo("acme/widgets"));
    env.ok(&["release", mine["id"].as_str().unwrap()]);
    let theirs = env.ok(&cargo("other/widgets"));
    assert_eq!(
        (theirs["name"].as_str(), theirs["via"].as_str(), theirs["repo"].as_str()),
        (Some("pool-cargo-other--widgets-01"), Some("created"), Some("other/widgets"))
    );
    assert!(env.calls("delete").is_empty(), "{:?}", env.calls("delete"));
    let again = env.ok(&cargo("Acme/Widgets"));
    assert_eq!((again["id"].as_str(), again["via"].as_str()), (mine["id"].as_str(), Some("running")));
    assert_eq!(again["repo"], "acme/widgets");

    let one = Env::new("[pool.cargo]\nwait_secs = 0\nslots = 1\n");
    let dashed = one.ok(&cargo("acme/foo-bar"));
    let other = one.ok(&cargo("acme-foo/bar"));
    assert_ne!(dashed["name"], other["name"]);
    assert_eq!((dashed["via"].as_str(), other["via"].as_str()), (Some("created"), Some("created")));
}

#[test]
fn a_cargo_slot_is_held_until_its_holder_exits() {
    let env = Env::new(QUICK);
    let holder = Sleeper::new();
    let pid = holder.pid();
    let mut args = cargo("acme/widgets");
    args.extend(["--holder-pid", &pid]);
    let held = env.ok(&args);
    assert_eq!(held["holderPid"].as_u64().map(|p| p.to_string()).as_deref(), Some(pid.as_str()));
    assert_eq!(held["leaseUntil"], Value::Null);

    let other = env.ok(&cargo("acme/widgets"));
    assert_eq!(other["name"], "pool-cargo-acme--widgets-02");
    env.ok(&["release", "pool-cargo-acme--widgets-02"]);

    holder.end();
    let mut first = cargo("acme/widgets");
    first.extend(["--avoid-slot", "pool-cargo-acme--widgets-02"]);
    let reused = env.ok(&first);
    assert_eq!(
        (reused["name"].as_str(), reused["via"].as_str(), reused["start"].as_bool()),
        (Some("pool-cargo-acme--widgets-01"), Some("running"), Some(false))
    );
    assert_eq!(env.used(), 2);
    let id = reused["id"].as_str().unwrap();
    assert!(
        env.calls("extend").iter().any(|c| c.starts_with(&format!("extend {id} --ttl 7200"))),
        "{:?}",
        env.calls("extend")
    );
}

#[test]
fn a_slow_create_is_not_counted_as_waiting() {
    let env = Env::new(QUICK);
    fs::write(env.at("boat/new_sleep"), "2").unwrap();
    let slot = env.ok(&cargo("acme/widgets"));
    assert_eq!((slot["via"].as_str(), slot["waited"].as_u64()), (Some("created"), Some(0)), "{slot}");
}

#[test]
fn a_retry_never_gets_the_slot_it_avoids() {
    let env = Env::new("[pool.cargo]\nwait_secs = 0\nslots = 2\n");
    let mut avoid_first = cargo("acme/widgets");
    avoid_first.extend(["--avoid-slot", "pool-cargo-acme--widgets-01"]);
    let got = env.ok(&avoid_first);
    assert_eq!((got["name"].as_str(), got["via"].as_str()), (Some("pool-cargo-acme--widgets-02"), Some("created")));

    let one = Env::new("[pool.cargo]\nwait_secs = 0\nslots = 1\n");
    let (code, refused) = one.json(&avoid_first);
    assert_eq!(code, 75, "{refused}");
    assert!(one.calls("new").is_empty(), "{:?}", one.calls("new"));
}

#[test]
fn a_slot_deleted_for_a_lost_snapshot_is_created_again() {
    let env = Env::new("[pool.cargo]\nwait_secs = 0\nslots = 1\n");
    let slot = env.ok(&cargo("acme/widgets"));
    let id = slot["id"].as_str().unwrap().to_owned();
    env.ok(&["release", &id]);
    env.set(&id, "state", "stopped");
    fs::write(env.at("boat/resume_fails"), "{\"error\":\"snapshot_data_expired\"}\n").unwrap();
    let again = env.ok(&cargo("acme/widgets"));
    assert_eq!((again["name"].as_str(), again["via"].as_str()), (Some("pool-cargo-acme--widgets-01"), Some("created")));
    assert_ne!(again["id"], id.as_str());
    assert!(env.calls("delete").iter().any(|c| c.starts_with(&format!("delete {id} "))));
}

#[test]
fn a_running_slot_boat_cannot_extend_is_deleted_and_named_for_the_retry() {
    let env = Env::new("[pool.cargo]\nwait_secs = 0\nslots = 2\n");
    let slot = env.ok(&cargo("acme/widgets"));
    let id = slot["id"].as_str().unwrap().to_owned();
    env.ok(&["release", &id]);
    fs::write(env.at("boat/extend_fails"), "").unwrap();
    let (code, failed) = env.json(&cargo("acme/widgets"));
    assert_eq!(code, 75, "{failed}");
    assert_eq!((failed["retry"].as_bool(), failed["sandbox"].as_str()), (Some(true), Some(id.as_str())), "{failed}");
    assert_eq!(failed["slot"], "pool-cargo-acme--widgets-01");
    assert!(env.calls("delete").iter().any(|c| c.starts_with(&format!("delete {id} "))));
    assert!(env.boxes().is_empty());

    fs::remove_file(env.at("boat/extend_fails")).unwrap();
    let mut retry = cargo("acme/widgets");
    retry.extend(["--avoid-id", &id, "--avoid-slot", "pool-cargo-acme--widgets-01"]);
    let again = env.ok(&retry);
    assert_eq!((again["name"].as_str(), again["via"].as_str()), (Some("pool-cargo-acme--widgets-02"), Some("created")));
}

#[test]
fn a_failed_create_boat_could_not_delete_is_left_for_the_reaper() {
    let env = Env::new(QUICK);
    fs::write(env.at("boat/new_partial"), "").unwrap();
    fs::write(env.at("boat/delete_fails"), "").unwrap();
    let (code, failed) = env.json(&cargo("acme/widgets"));
    assert_eq!(code, 75, "{failed}");
    assert_eq!(failed["sandbox"], "bx_1");
    let status = env.status();
    let member = &status["members"][0];
    assert_eq!((member["id"].as_str(), member["retire"].as_bool()), (Some("bx_1"), Some(true)), "{status}");

    fs::remove_file(env.at("boat/new_partial")).unwrap();
    fs::remove_file(env.at("boat/delete_fails")).unwrap();
    thread::sleep(Duration::from_millis(1100));
    let out = env.pool(&["reap"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("deleted pool-cargo-acme--widgets-01 (bx_1): marked for deletion"), "{text}");
    assert!(env.boxes().is_empty());
}

fn resized_cargo_pool(old: &str, new: &str) -> (Env, String) {
    let env = Env::new(&format!("{QUICK}slots = 1\nttl_secs = 3600\ntype = \"{old}\"\n"));
    let first = env.ok(&cargo("acme/widgets"));
    let id = first["id"].as_str().unwrap();
    env.ok(&["release", id]);
    env.set(id, "state", "stopped");
    let config = env.at("config/drawbar/config.toml");
    let original = fs::read_to_string(&config).unwrap();
    fs::write(config, original.replace(&format!("\"{old}\""), &format!("\"{new}\""))).unwrap();
    (env, id.to_owned())
}

#[test]
fn a_cargo_replacement_must_fit_at_the_new_rate_before_deletion() {
    for (old, new, fits) in [("small", "large", false), ("large", "small", true)] {
        let (env, id) = resized_cargo_pool(old, new);
        fs::write(env.at("boat/plan"), r#"{"vmHoursRemaining":41}"#).unwrap();
        let mut args = cargo("acme/widgets");
        args.push("--prefer-create");
        let (code, result) = env.json(&args);
        if fits {
            assert_eq!(code, 0, "{result}");
            assert_eq!(result["via"], "created");
            assert_ne!(result["id"], id);
            assert_eq!(env.calls("delete").len(), 1);
            assert!(env.calls("new").last().unwrap().contains("--type small"));
        } else {
            assert_eq!(code, 75, "{result}");
            assert!(result["error"].as_str().unwrap().contains("min_plan_hours"), "{result}");
            assert!(env.calls("delete").is_empty());
            assert_eq!(env.used(), 1);
            args.pop();
            assert_eq!(env.ok(&args)["id"], id);
        }
    }
}

#[test]
fn a_failed_cargo_replacement_keeps_the_old_rate_and_drops_the_pending_charge() {
    let (env, id) = resized_cargo_pool("small", "large");
    fs::write(env.at("boat/delete_fails"), "").unwrap();
    let mut args = cargo("acme/widgets");
    args.push("--prefer-create");
    let resumed = env.ok(&args);
    assert_eq!(resumed["via"], "resumed");
    assert_eq!(resumed["id"], id);
    assert_eq!(env.calls("delete").len(), 1);
    assert_eq!(env.calls("new").len(), 1);
    let status = env.status();
    assert_eq!(status["members"].as_array().unwrap().len(), 1);
    assert!((0.49..=0.5).contains(&status["plan"]["hoursCommitted"].as_f64().unwrap()), "{status}");
}

fn hold_replacement_at_delete(env: &Env, holder: Option<&str>) -> Child {
    fs::write(env.at("boat/hold_delete"), "").unwrap();
    let mut args = cargo("acme/widgets");
    args.push("--prefer-create");
    if let Some(pid) = holder {
        args.extend(["--holder-pid", pid]);
    }
    let mut child = env.command(&args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !env.at("boat/deleting").exists() {
        assert!(Instant::now() < deadline && child.try_wait().unwrap().is_none(), "never reached delete");
        thread::sleep(Duration::from_millis(20));
    }
    child
}

#[test]
fn a_cargo_replacement_stops_if_the_holder_exits_during_deletion() {
    let (env, _) = resized_cargo_pool("small", "large");
    let holder = Sleeper::new();
    let pid = holder.pid();
    let child = hold_replacement_at_delete(&env, Some(&pid));
    holder.end();
    fs::remove_file(env.at("boat/hold_delete")).unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(75), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains(&format!("process {pid} exited")));
    assert_eq!(env.calls("new").len(), 1);
    let status = env.status();
    assert_eq!(status["plan"]["hoursCommitted"], 0.0, "{status}");
    assert_eq!(status["inFlight"], 0);
}

#[test]
fn cancelling_a_cargo_delete_releases_the_undispatched_replacement() {
    for keep in [true, false] {
        let (env, id) = resized_cargo_pool("small", "large");
        fs::write(env.at("boat/plan"), r#"{"vmHoursRemaining":42}"#).unwrap();
        if keep {
            fs::write(env.at("boat/delete_fails"), "").unwrap();
        }
        let mut child = hold_replacement_at_delete(&env, None);
        let during = env.status();
        child.kill().unwrap();
        child.wait().unwrap();
        fs::remove_file(env.at("boat/hold_delete")).unwrap();
        assert_eq!(during["plan"]["hoursCommitted"], 2.0);
        let after = env.status();
        assert_eq!(after["plan"]["hoursCommitted"], 0.0, "{after}");
        assert_eq!(after["inFlight"], 0);
        assert_eq!(env.calls("new").len(), 1);
        if !keep {
            env.ok(&["reap", "--json"]);
            thread::sleep(Duration::from_millis(1100));
        }
        let next = env.ok(&cargo("acme/widgets"));
        assert_eq!(next["via"], if keep { "resumed" } else { "created" });
        assert_eq!(next["id"] == id, keep);
    }
}

#[test]
fn a_lost_reply_after_a_cargo_replacement_keeps_the_new_charge() {
    let (env, _) = resized_cargo_pool("small", "large");
    fs::write(env.at("boat/new_lost"), "").unwrap();
    let mut args = cargo("acme/widgets");
    args.push("--prefer-create");
    assert_eq!(env.json(&args).0, 75);
    assert_eq!(env.calls("new").len(), 2);
    let status = env.status();
    assert!(status["plan"]["hoursCommitted"].as_f64().unwrap() >= 2.0, "{status}");
}

#[test]
fn a_stopped_slot_is_resumed_unless_a_create_is_preferred() {
    let env = Env::new(QUICK);
    let slot = env.ok(&cargo("acme/widgets"));
    let id = slot["id"].as_str().unwrap().to_owned();
    env.ok(&["release", &id]);
    env.set(&id, "state", "stopped");

    let mut prefer = cargo("acme/widgets");
    prefer.push("--prefer-create");
    let created = env.ok(&prefer);
    assert_eq!(
        (created["name"].as_str(), created["via"].as_str()),
        (Some("pool-cargo-acme--widgets-02"), Some("created"))
    );
    env.ok(&["release", "pool-cargo-acme--widgets-02"]);
    env.set(created["id"].as_str().unwrap(), "state", "stopped");

    let resumed = env.ok(&cargo("acme/widgets"));
    assert_eq!((resumed["via"].as_str(), resumed["start"].as_bool()), (Some("resumed"), Some(true)));
    assert!(env.calls("resume").iter().any(|c| c.contains("--ttl 7200")));
    assert_eq!(env.used(), 3);
}

#[test]
fn boat_failures_say_whether_another_sandbox_may_serve_a_retry() {
    let env = Env::new(QUICK);
    fs::write(env.at("boat/new_fails"), "{\"error\":\"disk_failure\"}\n").unwrap();
    let (code, failed) = env.json(&cargo("acme/widgets"));
    assert_eq!(code, 75, "{failed}");
    assert_eq!((failed["retry"].as_bool(), failed["slot"].as_str()), (Some(true), Some("pool-cargo-acme--widgets-01")));
    assert!(failed["error"].as_str().unwrap().contains("boat new failed: disk_failure"));

    fs::write(env.at("boat/new_fails"), "{\"error\":\"rate_limited\"}\n").unwrap();
    let (code, soft) = env.json(&cargo("acme/widgets"));
    assert_eq!(code, 75);
    assert_eq!(soft["retry"], false, "{soft}");
    assert!(env.status()["members"].as_array().unwrap().is_empty(), "a failed create left a member behind");
}

#[test]
fn running_agent_sandboxes_add_up_to_the_size_limit() {
    let env = Env::new("[pool.agent]\nwait_secs = 0\nmax_running_size = 4\n");
    let holder = Sleeper::new();
    let acquire = |size: &str| env.json(&["acquire", "agent", "--holder-pid", &holder.pid(), "--", "--type", size]);
    assert_eq!(acquire("large").0, 0);
    let (code, first) = acquire("default");
    assert_eq!(code, 0, "{first}");
    assert_eq!(acquire("small").0, 0);
    let (code, full) = acquire("default");
    assert_eq!(code, 75, "{full}");
    assert!(full["error"].as_str().unwrap().contains("in use add up to 3.5 of size 4"), "{full}");
    assert_eq!(acquire("small").0, 0);
    let agents = &env.status()["agents"];
    assert_eq!((agents["running"].as_u64(), agents["size"].as_f64()), (Some(4), Some(4.0)), "{agents}");

    env.ok(&["release", first["id"].as_str().unwrap()]);
    let (code, large) = acquire("large");
    assert_eq!(code, 75, "{large}");
    assert!(env.calls("stop").is_empty(), "stopped a sandbox without making enough room");
    let (code, small) = acquire("small");
    assert_eq!((code, small["via"].as_str()), (0, Some("created")), "{small}");
    assert_eq!(env.calls("stop"), [format!("stop {} --json", first["id"].as_str().unwrap())]);

    let (code, never) = acquire("xlarge");
    assert_eq!(code, 77, "{never}");
    assert!(never["error"].as_str().unwrap().contains("counts as 6, over pool.agent.max_running_size=4"), "{never}");
    holder.end();
}

#[test]
fn running_limits_follow_the_starts_boat_has_left() {
    let env = Env::new(
        "[pool.agent]\nwait_secs = 0\nmax_running = 4\nmax_running_size = 8\n[pool.agent.groups.browser]\nmax_held = 2\n",
    );
    let left = |n: u64| fs::write(env.at("boat/hour"), format!("{{\"limit\":100,\"remaining\":{n}}}")).unwrap();
    let holder = Sleeper::new();
    let acquire = |group: &str, size: &str| {
        env.json(&["acquire", "agent", "--group", group, "--holder-pid", &holder.pid(), "--", "--type", size])
    };
    left(25);
    let (code, first) = acquire("browser", "default");
    assert_eq!(code, 0, "{first}");
    let (code, group) = acquire("browser", "default");
    assert_eq!(code, 75, "{group}");
    assert!(
        group["error"].as_str().unwrap().contains("only 1 of 2 sandboxes of the browser group may run now"),
        "{group}"
    );
    let (code, size) = acquire("other", "xlarge");
    assert_eq!(code, 75, "{size}");
    assert!(size["error"].as_str().unwrap().contains("only size 4 of 8 may run now"), "{size}");
    assert_eq!(acquire("other", "default").0, 0);
    let (code, third) = acquire("other", "small");
    assert_eq!(code, 75, "{third}");
    let why = "only 2 of 4 agent sandboxes may run now, because 25 of boat's 100 starts this hour are left";
    assert!(third["error"].as_str().unwrap().contains(why), "{third}");
    assert_eq!(env.status()["agents"]["eased"]["share"], 0.5);

    env.ok(&["release", first["lease"].as_str().unwrap()]);
    let (code, warm) = acquire("browser", "default");
    assert_eq!((code, warm["via"].as_str()), (0, Some("running")), "{warm}");
    left(60);
    assert_eq!(acquire("other", "small").0, 0);
    assert!(env.status()["agents"]["eased"].is_null());
    holder.end();
}

#[test]
fn limits_and_idle_time_grow_while_plan_hours_would_be_left_over() {
    let env =
        Env::new("hot_idle_secs = 1\n[pool.agent]\nwait_secs = 0\nmax_running = 1\nmax_members = 1\nmax_growth = 10\n");
    let plan = |left: u64| {
        let plan = format!("{{\"vmHours\":100,\"vmHoursRemaining\":{left},\"periodEnd\":\"2099-01-01T00:00:00Z\"}}");
        fs::write(env.at("boat/plan"), plan).unwrap();
    };
    fs::write(env.at("boat/hour"), "{\"limit\":100,\"remaining\":90}").unwrap();
    fs::write(env.at("boat/day_limit"), "500").unwrap();
    let holder = Sleeper::new();
    let acquire = || env.json(&["acquire", "agent", "--holder-pid", &holder.pid(), "--", "--type", "default"]);

    plan(100);
    assert_eq!(acquire().0, 0);
    let (code, full) = acquire();
    assert_eq!(code, 75, "{full}");
    plan(390);
    assert!(env.pool(&["reap"]).status.success());
    assert_eq!(env.status()["agents"]["maxRunning"], 3, "{}", env.status()["agents"]);
    let (_, second) = acquire();
    plan(100);
    let (code, full) = acquire();
    assert_eq!(code, 75, "{full}");
    assert_eq!(env.status()["agents"]["maxRunning"], 1);
    plan(390);
    assert!(env.pool(&["reap"]).status.success());
    assert_eq!(acquire().0, 0);
    let (code, full) = acquire();
    assert_eq!(code, 75, "{full}");

    env.ok(&["release", second["lease"].as_str().unwrap()]);
    thread::sleep(Duration::from_millis(1100));
    assert!(env.pool(&["reap"]).status.success());
    assert!(env.calls("stop").is_empty(), "the reaper stopped a sandbox before its idle time grew to an end");
    fs::write(env.at("boat/hour"), "{\"limit\":100,\"remaining\":40}").unwrap();
    thread::sleep(Duration::from_millis(1100));
    assert!(env.pool(&["reap"]).status.success());
    assert_eq!(env.calls("stop").len(), 1);
    let agents = &env.status()["agents"];
    assert_eq!((agents["grown"].as_u64(), agents["maxRunning"].as_u64()), (Some(100), Some(1)), "{agents}");
    holder.end();
}

#[test]
fn a_size_only_grown_limits_allow_does_not_start_once_they_shrink() {
    let env = Env::new("[pool.agent]\nwait_secs = 0\nmax_running_size = 4\nmax_growth = 2\n");
    let plan = |left: u64| {
        let plan = format!("{{\"vmHours\":100,\"vmHoursRemaining\":{left},\"periodEnd\":\"2099-01-01T00:00:00Z\"}}");
        fs::write(env.at("boat/plan"), plan).unwrap();
    };
    fs::write(env.at("boat/hour"), "{\"limit\":100,\"remaining\":90}").unwrap();
    fs::write(env.at("boat/day_limit"), "500").unwrap();
    let holder = Sleeper::new();
    let acquire = || env.json(&["acquire", "agent", "--holder-pid", &holder.pid(), "--", "--type", "xlarge"]);

    plan(200);
    assert!(env.pool(&["reap"]).status.success());
    plan(100);
    let (code, full) = acquire();
    assert_eq!(code, 75, "{full}");
    assert!(env.calls("new").is_empty());
    plan(200);
    assert!(env.pool(&["reap"]).status.success());
    assert_eq!(acquire().0, 0);
    holder.end();
}

#[test]
fn a_group_holds_and_starts_no_more_than_its_own_limits() {
    let env = Env::new(
        "[pool.agent]\nwait_secs = 0\n[pool.agent.groups.browser]\nmax_held = 2\nstart_reserve = 300\nhour_reserve = 60\n",
    );
    let holder = Sleeper::new();
    let acquire = |group: &[&str], size: &str| {
        let mut args = vec!["acquire", "agent"];
        args.extend(group);
        let pid = holder.pid();
        args.extend(["--holder-pid", &pid, "--", "--type", size]);
        env.json(&args)
    };
    let browser: &[&str] = &["--group", "browser"];
    let (code, first) = acquire(browser, "default");
    assert_eq!(code, 0, "{first}");
    assert_eq!(acquire(browser, "default").0, 0);
    let (code, full) = acquire(browser, "default");
    assert_eq!(code, 75, "{full}");
    assert!(full["error"].as_str().unwrap().contains("browser group holds its limit of 2"), "{full}");
    assert_eq!(acquire(&[], "default").0, 0);
    let status = env.status();
    assert_eq!(status["agents"]["groups"]["browser"], serde_json::json!({ "held": 2, "maxHeld": 2 }));
    assert_eq!(status["members"].as_array().unwrap().iter().filter(|m| m["group"] == "browser").count(), 2);

    env.ok(&["release", first["lease"].as_str().unwrap()]);
    assert_eq!(env.status()["agents"]["groups"]["browser"]["held"], 1);
    env.starts_left(303);
    let (code, short) = acquire(browser, "large");
    assert_eq!(code, 75, "{short}");
    assert!(
        short["error"].as_str().unwrap().contains("the browser group starts a sandbox only while more than 300"),
        "{short}"
    );
    assert_eq!(env.status()["agents"]["groups"]["browser"]["held"], 1, "a refused start still counts");
    let (code, warm) = acquire(browser, "default");
    assert_eq!((code, warm["via"].as_str()), (0, Some("running")), "{warm}");
    assert_eq!(acquire(&[], "large").0, 0);
    let bad = env.pool(&["acquire", "agent", "--group", "a b"]);
    assert_eq!(bad.status.code(), Some(2));
    holder.end();
}

#[test]
fn a_mutants_batch_counts_every_start_first_and_yields_to_a_waiting_agent() {
    let env = Env::new("[pool.agent]\nmax_running = 1\nwait_secs = 30\n");
    env.starts_left(300);
    let (code, short) = env.json(&["acquire", "mutants", "--count", "11"]);
    assert_eq!(code, 75);
    assert!(short["error"].as_str().unwrap().contains("this minute"), "{short}");
    fs::write(env.at("boat/minute"), "100").unwrap();
    let (code, refused) = env.json(&["acquire", "mutants", "--count", "60"]);
    assert_eq!(code, 75);
    assert!(refused["error"].as_str().unwrap().contains("more than 250 remain, and needs 60"), "{refused}");

    let batch = env.ok(&["acquire", "mutants", "--count", "50"]);
    let token = batch["token"].as_str().unwrap().to_owned();
    assert_eq!(env.status()["inFlight"], 50);
    let (code, after) = env.json(&["acquire", "mutants", "--count", "1"]);
    assert_eq!(code, 75, "{after}");
    env.ok(&["release", &token]);
    assert_eq!(env.status()["inFlight"], 0);

    let holder = Sleeper::new();
    env.ok(&["acquire", "agent", "--holder-pid", &holder.pid(), "--", "--type", "large"]);
    let mut waiter = env
        .command(&["acquire", "agent", "--wait", "30", "--", "--type", "small"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while env.status()["waiting"] != 1 {
        assert!(Instant::now() < deadline, "the second agent never waited");
        thread::sleep(Duration::from_millis(100));
    }
    let (code, yielded) = env.json(&["acquire", "mutants", "--count", "1"]);
    assert_eq!(code, 75);
    assert!(yielded["error"].as_str().unwrap().contains("an agent is waiting"), "{yielded}");
    let _ = waiter.kill();
    let _ = waiter.wait();
    holder.end();
}

#[test]
fn one_reap_stops_then_retires_both_classes() {
    let env = Env::new(
        "hot_idle_secs = 0\nstopped_retire_secs = 0\n[pool.agent]\nwait_secs = 0\n[pool.cargo]\nwait_secs = 0\n",
    );
    let agent = env.ok(&["acquire", "agent", "--", "--type", "large"]);
    let slot = env.ok(&cargo("acme/widgets"));
    let (agent_id, slot_id) = (agent["id"].as_str().unwrap().to_owned(), slot["id"].as_str().unwrap().to_owned());

    let held = env.pool(&["reap"]);
    assert!(held.status.success());
    assert!(env.boxes().iter().all(|(_, _, state)| state == "running"), "a leased sandbox was stopped");

    env.ok(&["release", &agent_id]);
    env.ok(&["release", &slot_id]);
    thread::sleep(Duration::from_millis(1100));
    let reaped = env.pool(&["reap", "--json"]);
    assert!(reaped.status.success(), "{}", String::from_utf8_lossy(&reaped.stderr));
    let decisions: Value = serde_json::from_slice(&reaped.stdout).unwrap();
    let stops: Vec<&str> = decisions["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["decision"] == "stop")
        .map(|d| d["id"].as_str().unwrap())
        .collect();
    assert_eq!(stops.len(), 2, "{decisions}");
    assert!(stops.contains(&agent_id.as_str()) && stops.contains(&slot_id.as_str()));
    assert!(env.boxes().iter().all(|(_, _, state)| state == "stopped"));

    thread::sleep(Duration::from_millis(1100));
    let retired = env.pool(&["reap"]);
    assert!(retired.status.success());
    let text = String::from_utf8_lossy(&retired.stdout);
    assert!(text.contains(&format!("deleted {} ({agent_id}): stopped", agent["name"].as_str().unwrap())), "{text}");
    assert!(text.contains(&format!("deleted pool-cargo-acme--widgets-01 ({slot_id}): stopped")), "{text}");
    assert!(env.boxes().is_empty());
    assert!(env.status()["members"].as_array().unwrap().is_empty());
}

#[test]
fn the_reaper_retires_stopped_sandboxes_it_does_not_know_and_leaves_the_rest() {
    let env = Env::new(QUICK);
    let old = "2026-12-01T00:10:00Z";
    env.add_box("bx_orphan_slot", "pool-cargo-widgets-07", "stopped", old);
    env.add_box("bx_orphan_agent", "pool-any-0123abcd-01", "stopped", old);
    env.add_box("bx_one_shot", "cargo-lane-run-widgets-1796000000-4242", "stopped", old);
    env.add_box("bx_running", "pool-cargo-widgets-08", "running", "");
    env.add_box("bx_foreign", "golden-widgets", "stopped", old);
    let out = env.pool(&["reap"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let left: Vec<String> = env.boxes().into_iter().map(|(id, _, _)| id).collect();
    assert_eq!(left, ["bx_foreign", "bx_running"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("deleted pool-cargo-widgets-07 (bx_orphan_slot): created"), "{text}");
    assert!(text.contains("deleted cargo-lane-run-widgets-1796000000-4242 (bx_one_shot): stopped"), "{text}");
}

#[test]
fn the_reaper_forgets_what_boat_no_longer_lists() {
    let env = Env::new(QUICK);
    let slot = env.ok(&cargo("acme/widgets"));
    let id = slot["id"].as_str().unwrap();
    env.ok(&["release", id]);
    fs::remove_dir_all(env.at(&format!("boat/boxes/{id}"))).unwrap();
    thread::sleep(Duration::from_millis(1100));
    let out = env.pool(&["reap"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains(&format!(
            "forgot pool-cargo-acme--widgets-01 ({id}): boat no longer lists it under its pool name"
        )),
        "{text}"
    );
    assert!(env.status()["members"].as_array().unwrap().is_empty());
}

#[test]
fn a_slot_renamed_outside_the_pool_is_forgotten_and_left_alone() {
    let env = Env::new(QUICK);
    let slot = env.ok(&cargo("acme/widgets"));
    let id = slot["id"].as_str().unwrap().to_owned();
    env.ok(&["release", &id]);
    env.set(&id, "name", "kept-by-hand");
    thread::sleep(Duration::from_millis(1100));

    let next = env.ok(&cargo("acme/widgets"));
    assert_ne!(next["id"].as_str(), Some(id.as_str()), "{next}");
    assert_eq!((next["name"].as_str(), next["via"].as_str()), (Some("pool-cargo-acme--widgets-01"), Some("created")));
    assert!(env.calls("extend").iter().all(|c| !c.contains(&id)), "{:?}", env.calls("extend"));
    assert!(env.calls("delete").is_empty(), "{:?}", env.calls("delete"));
    let members = env.status()["members"].as_array().unwrap().clone();
    assert!(members.iter().all(|m| m["id"].as_str() != Some(id.as_str())), "{members:?}");
    assert!(env.boxes().iter().any(|(b, name, _)| *b == id && name == "kept-by-hand"), "{:?}", env.boxes());
}

#[test]
fn a_cargo_wait_ends_when_its_holder_exits() {
    let env = Env::new("[pool.cargo]\nslots = 1\n");
    let first = Sleeper::new();
    let mut held = cargo("acme/widgets");
    let first_pid = first.pid();
    held.extend(["--holder-pid", &first_pid]);
    env.ok(&held);
    let used = env.used();

    let waiter = Sleeper::new();
    let pid = waiter.pid();
    let mut args = cargo("acme/widgets");
    args.extend(["--wait", "60", "--holder-pid", &pid]);
    let acquire = env.command(&args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while env.status()["waiting"] != 1 {
        assert!(Instant::now() < deadline, "the acquire never waited");
        thread::sleep(Duration::from_millis(100));
    }
    let began = Instant::now();
    waiter.end();
    first.end();
    let out = acquire.wait_with_output().unwrap();
    assert!(began.elapsed() < Duration::from_secs(15), "the wait outlived its holder by {:?}", began.elapsed());
    let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(75), "{answer}");
    assert!(answer["error"].as_str().unwrap().contains(&format!("process {pid} exited")), "{answer}");
    assert_eq!(env.used(), used);
    assert!(env.calls("extend").is_empty(), "{:?}", env.calls("extend"));
    assert_eq!(env.status()["waiting"], 0);
}

#[test]
fn refuses_what_the_pool_never_serves_and_bad_usage() {
    let env = Env::new(QUICK);
    let (code, refused) = env.json(&["acquire", "agent", "--", "--count", "3"]);
    assert_eq!(code, 77);
    assert!(refused["error"].as_str().unwrap().contains("`boat new --count` is not served"), "{refused}");
    for flag in [&["--org", "acme"][..], &["--personal"], &["--api-url=https://boat.example"]] {
        let mut args = vec!["acquire", "agent", "--"];
        args.extend(flag);
        let (code, refused) = env.json(&args);
        assert_eq!(code, 77, "{flag:?}: {refused}");
    }
    assert_eq!(env.pool(&["acquire", "pets"]).status.code(), Some(2));
    assert_eq!(env.pool(&["frobnicate"]).status.code(), Some(2));
    assert!(env.pool(&["--help"]).status.success());
    let none = Env::new("[pool.cargo]\nwait_secs = 0\nrepo_slots = { \"acme/widgets\" = 0 }\n");
    let (code, refused) = none.json(&cargo("acme/widgets"));
    assert_eq!(code, 77, "{refused}");
    assert!(refused["error"].as_str().unwrap().contains("no pool slots"), "{refused}");
    assert!(env.calls("new").is_empty() && none.calls("new").is_empty());
}

#[test]
fn a_broken_pool_config_fails_before_using_any_defaults() {
    let env = Env::new("[pool.cargo]\nstart_reserve = \"none\"\n");
    env.starts_left(100);
    fs::write(
        env.at("config/drawbar/config.toml"),
        format!("[pool]\nboat = \"{}\"\nstart_reserve = 0\n", env.at("bin/boat").display()),
    )
    .unwrap();
    let out = env.pool(&["acquire", "agent", "--wait", "0", "--", "--type", "large"]);
    assert_eq!(out.status.code(), Some(75));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("Fix the config") && stderr.contains("unknown key `pool.start_reserve`"), "{stderr}");
    assert!(env.calls("new").is_empty());
}

#[test]
fn a_dead_acquire_leaves_no_claim_behind() {
    let env = Env::new(QUICK);
    let state = env.at("state/drawbar/pool");
    fs::create_dir_all(&state).unwrap();
    for dir in [env.at("state/drawbar"), state.clone()] {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let dead = {
        let mut child = Command::new("/bin/sh").args(["-c", "exit 0"]).spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        pid
    };
    let record = format!(
        r#"{{"version":1,"members":{{"pending-pool-cargo-acme--widgets-01":{{"name":"pool-cargo-acme--widgets-01","class":"cargo","slug":"acme/widgets","slot":1,"status":"starting","running":false,"created":1,"released":1,"since":{now},"retire":false,"holder":{{"pid":{dead},"start":1}}}}}},"starts":[{{"token":"t","class":"cargo","count":5,"holder":{{"pid":{dead},"start":1}},"at":{now}}}],"waiters":[]}}"#,
        now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(),
    );
    fs::write(state.join("pool.json"), record).unwrap();
    let slot = env.ok(&cargo("acme/widgets"));
    assert_eq!(slot["name"], "pool-cargo-acme--widgets-01");
    assert_eq!(env.status()["inFlight"], 0);
    assert_eq!(Path::new(&state.join("pool.json")).metadata().unwrap().permissions().mode() & 0o777, 0o600);
}

fn oneshot<'a>(name: &'a str, extra: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec!["acquire", "oneshot", "--name", name, "--from", "golden-widgets", "--ttl", "3600"];
    args.extend_from_slice(extra);
    args
}

#[test]
fn a_one_shot_sandbox_is_new_each_time_counts_as_cargo_and_is_deleted_when_released() {
    let env = Env::new(QUICK);
    env.starts_left(61);
    let run = env.ok(&oneshot("cargo-lane-run-widgets-1796378400-42", &["--type", "xlarge"]));
    assert_eq!(
        (run["class"].as_str(), run["via"].as_str(), run["start"].as_bool()),
        (Some("oneshot"), Some("created"), Some(true))
    );
    let create = env.calls("new").pop().unwrap();
    assert!(
        create.contains(
            "--from golden-widgets --type xlarge --ttl 3600 --no-env --name cargo-lane-run-widgets-1796378400-42 --json"
        ),
        "{create}"
    );
    let (code, same) = env.json(&oneshot("cargo-lane-run-widgets-1796378400-42", &[]));
    assert_eq!(code, 77, "{same}");
    let (code, spent) = env.json(&oneshot("cargo-lane-run-widgets-1796378400-43", &[]));
    assert_eq!(code, 75, "{spent}");
    assert!(spent["error"].as_str().unwrap().contains("the cargo class"), "{spent}");

    let lease = run["lease"].as_str().unwrap();
    let (code, refused) = env.json(&["note", lease, "--manifest", &"a".repeat(64)]);
    assert_eq!(code, 1, "{refused}");
    let released = env.ok(&["release", lease]);
    assert_eq!((released["class"].as_str(), released["retired"].as_bool()), (Some("oneshot"), Some(true)));
    assert!(env.boxes().is_empty(), "{:?}", env.boxes());
    assert_eq!(env.ok(&["release", lease])["released"], Value::Null);
}

#[test]
fn a_one_shot_create_boat_refuses_is_named_for_a_retry_whatever_its_error() {
    let env = Env::new(QUICK);
    fs::write(env.at("boat/new_fails"), "{\"error\":\"no_ready_machine\"}\n").unwrap();
    let (code, failed) = env.json(&oneshot("cargo-lane-run-widgets-1796378400-44", &[]));
    assert_eq!(code, 75, "{failed}");
    assert_eq!(failed["retry"], true, "{failed}");
    assert_eq!(failed["slot"], "cargo-lane-run-widgets-1796378400-44");
    assert!(failed["error"].as_str().unwrap().contains("boat new failed: no_ready_machine"), "{failed}");
    assert_eq!(env.status()["members"].as_array().map(Vec::len), Some(0));
}

#[test]
fn a_one_shot_sandbox_whose_holder_exits_while_boat_starts_it_is_deleted_at_once() {
    let env = Env::new(QUICK);
    fs::write(env.at("boat/new_sleep"), "2").unwrap();
    let holder = Sleeper::new();
    let pid = holder.pid();
    let acquire = env
        .command(&oneshot("cargo-lane-mutants-widgets-1796378400-45-0", &["--holder-pid", &pid]))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    thread::sleep(Duration::from_millis(500));
    holder.end();
    let out = acquire.wait_with_output().unwrap();
    let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(75), "{answer}");
    assert!(answer["error"].as_str().unwrap().contains(&format!("process {pid} exited")), "{answer}");
    assert!(env.boxes().is_empty(), "{:?}", env.boxes());
    assert_eq!(env.status()["members"].as_array().map(Vec::len), Some(0));
}

#[test]
fn a_one_shot_sandbox_whose_holder_exits_is_deleted_by_the_reaper() {
    let env = Env::new(QUICK);
    let holder = Sleeper::new();
    let got = env.ok(&oneshot("cargo-lane-mutants-widgets-1796378400-42-0", &["--holder-pid", &holder.pid()]));
    let id = got["id"].as_str().unwrap().to_owned();
    assert!(env.pool(&["reap"]).status.success());
    assert_eq!(env.boxes().len(), 1, "a held one-shot sandbox was reaped");
    holder.end();
    assert!(env.pool(&["reap"]).status.success());
    thread::sleep(Duration::from_millis(1100));
    assert!(env.pool(&["reap"]).status.success());
    assert!(env.boxes().iter().all(|(box_id, ..)| *box_id != id), "{:?}", env.boxes());
}

#[test]
fn shards_draw_on_their_batch_and_each_leaves_the_count_when_boat_answers() {
    let env = Env::new(QUICK);
    env.starts_left(300);
    let batch = env.ok(&["acquire", "mutants", "--count", "2"]);
    let token = batch["token"].as_str().unwrap().to_owned();
    assert_eq!(env.status()["inFlight"], 2);
    for k in ["0", "1"] {
        let name = format!("cargo-lane-mutants-widgets-1796378400-42-{k}");
        env.ok(&oneshot(&name, &["--batch", &token]));
    }
    assert_eq!(env.status()["inFlight"], 0, "a shard's start stayed counted after boat answered");
    assert_eq!(env.used(), 2);
    let (code, third) = env.json(&oneshot("cargo-lane-mutants-widgets-1796378400-42-2", &["--batch", &token]));
    assert_eq!(code, 75, "{third}");
    assert!(third["error"].as_str().unwrap().contains("started every sandbox it counted"), "{third}");
    let ended = env.ok(&["release", &token]);
    assert_eq!(ended["class"], "mutants");
    let (code, gone) = env.json(&oneshot("cargo-lane-mutants-widgets-1796378400-42-3", &["--batch", &token]));
    assert_eq!(code, 75, "{gone}");
    assert!(gone["error"].as_str().unwrap().contains("no mutants batch"), "{gone}");
    assert_eq!(env.used(), 2);
}

#[test]
fn a_golden_build_is_stopped_saved_and_deleted() {
    let env = Env::new(QUICK);
    let got = env.ok(&oneshot("cargo-lane-golden-widgets-1796378400-42", &[]));
    let lease = got["lease"].as_str().unwrap();
    let saved = env.ok(&["release", lease, "--snapshot", "golden-widgets"]);
    assert_eq!((saved["snapshot"].as_str(), saved["retired"].as_bool()), (Some("golden-widgets"), Some(true)));
    assert_eq!(fs::read_to_string(env.at("boat/snapshots")).unwrap(), "golden-widgets\n");
    assert!(env.boxes().is_empty());

    fs::write(env.at("boat/snapshot_fails"), "").unwrap();
    let got = env.ok(&oneshot("cargo-lane-golden-widgets-1796378400-43", &[]));
    let (code, failed) = env.json(&["release", got["lease"].as_str().unwrap(), "--snapshot", "golden-widgets"]);
    assert_eq!(code, 1, "{failed}");
    assert!(failed["error"].as_str().unwrap().contains("boat snapshot failed"), "{failed}");
    assert!(env.boxes().is_empty(), "a failed snapshot left its sandbox");

    let slot = env.ok(&cargo("acme/widgets"));
    let (code, refused) = env.json(&["release", slot["lease"].as_str().unwrap(), "--snapshot", "golden-widgets"]);
    assert_eq!(code, 1, "{refused}");
    assert!(refused["error"].as_str().unwrap().contains("not a one-shot sandbox"), "{refused}");
}

#[test]
fn snapshots_are_listed_with_the_pools_boat_config() {
    let env = Env::new("");
    let home = env.at("pool-boat");
    fs::create_dir(&home).unwrap();
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
    let config = env.at("config/drawbar/config.toml");
    let body = fs::read_to_string(&config).unwrap() + &format!("boat_config_home = \"{}\"\n", home.display());
    fs::write(&config, body).unwrap();
    fs::write(env.at("boat/snapshots"), "golden-widgets\n").unwrap();

    fs::write(env.at("boat/snapshots_home"), env.at("config").display().to_string()).unwrap();
    let (code, refused) = env.json(&["snapshots"]);
    assert_eq!(code, 75, "{refused}");
    assert!(refused["error"].as_str().unwrap().contains("boat snapshots failed: forbidden"), "{refused}");

    fs::write(env.at("boat/snapshots_home"), home.display().to_string()).unwrap();
    assert_eq!(env.ok(&["snapshots"]), serde_json::json!({ "snapshots": ["rust-base", "golden-widgets"] }));
    assert_eq!(env.pool(&["snapshots", "--json"]).status.code(), Some(2));
}

#[test]
fn a_slot_keeps_the_manifest_its_last_sync_noted_and_takes_the_lanes_ttl() {
    let env = Env::new(QUICK);
    let slot = env.ok(&[&cargo("acme/widgets")[..], &["--ttl", "3600"]].concat());
    assert!(env.calls("new").pop().unwrap().contains("--ttl 3600 --no-env"), "{:?}", env.calls("new"));
    assert_eq!(slot["manifest"], Value::Null);
    let lease = slot["lease"].as_str().unwrap();
    let digest = "0123456789abcdef".repeat(4);
    env.ok(&["note", lease, "--manifest", &digest]);
    assert_eq!(env.pool(&["note", lease, "--manifest", "ABC"]).status.code(), Some(2));
    env.ok(&["release", lease]);
    let (code, late) = env.json(&["note", lease, "--manifest", &digest]);
    assert_eq!(code, 1, "{late}");

    let again = env.ok(&[&cargo("acme/widgets")[..], &["--ttl", "1800"]].concat());
    assert_eq!((again["via"].as_str(), again["manifest"].as_str()), (Some("running"), Some(digest.as_str())));
    assert!(env.calls("extend").pop().unwrap().contains("--ttl 1800"), "{:?}", env.calls("extend"));
}
