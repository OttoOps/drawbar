use super::*;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::config::{CONFIG_FILE, parse};

const COMMON: &str = include_str!("../../../contrib/cargo-lane/lib/common.sh");

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let name = format!("drawbar-lane-config-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
        let dir = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn location(&self) -> Location {
        Location { file: Some(self.0.join(CONFIG_FILE)), home: Some(self.0.clone()) }
    }

    fn machine(&self, body: &str) -> Location {
        let location = self.location();
        let file = location.file.as_deref().unwrap();
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, body).unwrap();
        location
    }

    fn file(&self, name: &str, body: &str) -> String {
        let path = self.0.join(name);
        fs::write(&path, body).unwrap();
        path.display().to_string()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run(location: &Location, env: &[(&str, &str)]) -> (Run, Vec<String>) {
    let env: HashMap<String, OsString> = env.iter().map(|(k, v)| ((*k).to_owned(), OsString::from(v))).collect();
    let mut warnings = Vec::new();
    let run = for_run(location, |name| env.get(name).cloned(), |line| warnings.push(line.to_owned()));
    (run, warnings)
}

fn values(run: &Run) -> HashMap<String, String> {
    run.settings.lines().filter_map(|line| line.split_once('=')).map(|(k, v)| (k.to_owned(), v.to_owned())).collect()
}

fn defaults() -> String {
    render(&settings(&Config::default()))
}

fn cargo_lane(text: &str) -> CargoLane {
    parse(text, None).unwrap_or_else(|err| panic!("{text}: {err}")).lane.cargo
}

fn assert_invalid(text: &str, key: &str, problem: &str) {
    match parse(text, None) {
        Err(ConfigError::Invalid { key: k, problem: p }) => {
            assert_eq!(k, key, "{text}");
            assert!(p.contains(problem), "{text}: {p}");
        }
        other => panic!("{text}: expected Invalid, got {other:?}"),
    }
}

const POOLS_OWN: [&str; 8] = [
    "pool_hot_idle",
    "pool_retire_age",
    "pool_stopped_retire",
    "min_plan_hours",
    "pool_max",
    "pool_ttl",
    "pool_wait",
    "mutants_remote_start_reserve",
];

#[test]
fn every_setting_but_the_pools_own_is_one_the_lane_scripts_read() {
    let all = settings(&Config::default());
    let start = COMMON.find("cl_known_key() {").unwrap() + "cl_known_key() {\n  case $1 in".len();
    let known = &COMMON[start..start + COMMON[start..].find(") return 0").unwrap()];
    let names: Vec<&str> = known
        .split(|c: char| !(c.is_ascii_lowercase() || c == '_'))
        .filter(|word| word.len() > 3 && !word.starts_with("cl_"))
        .collect();
    let mut ours: Vec<&str> = all.iter().map(|setting| setting.name).filter(|name| !POOLS_OWN.contains(name)).collect();
    ours.sort_unstable();
    let mut theirs = names.clone();
    theirs.sort_unstable();
    theirs.dedup();
    assert_eq!(ours, theirs);
    assert_eq!(all.len(), 48);
}

#[test]
fn defaults_offload_nothing_and_keep_the_slice() {
    let all = settings(&Config::default());
    let value = |name: &str| all.iter().find(|s| s.name == name).unwrap().value.clone();
    assert_eq!(value("offload_repos"), "");
    assert_eq!(value("golden_repos"), "");
    assert_eq!(value("browser_repos"), "");
    assert_eq!(value("mutants_remote"), "off");
    assert_eq!(value("scope"), "auto");
    assert_eq!(value("scope_slice"), "cargo-lane.slice");
    assert_eq!(value("pool_max"), "4");
}

#[test]
fn defaults_match_cargo_lanes_but_for_remote_mutants_and_the_pools_own() {
    let start = COMMON.find("cl_defaults() {").unwrap();
    let body = &COMMON[start..start + COMMON[start..].find("\n}").unwrap()];
    let bash: HashMap<&str, &str> =
        body.lines().filter_map(|line| line.trim().split_once('=')).map(|(k, v)| (k, v.trim_matches('"'))).collect();
    let mut differ = Vec::new();
    let mut pools = Vec::new();
    for setting in settings(&Config::default()) {
        let Some(theirs) = bash.get(setting.name) else {
            pools.push(setting.name);
            continue;
        };
        let same = *theirs == setting.value
            || theirs.parse::<f64>().ok().zip(setting.value.parse::<f64>().ok()).is_some_and(|(a, b)| a == b);
        if !same {
            differ.push((setting.name, (*theirs).to_owned(), setting.value));
        }
    }
    assert_eq!(differ, [("mutants_remote", "auto".to_owned(), "off".to_owned())]);
    assert_eq!(pools, POOLS_OWN);
}

#[test]
fn parses_every_cargo_key() {
    let lane = cargo_lane(
        r#"
[lane.cargo]
mutants_lane_memory_max = "50%"
mutants_lane_build_jobs = 2
mutants_lane_max_jobs = 1
mutants_lane_wait = 30
mutants_cache_hours = 0
mutants_local_max = 10
mutants_local_hard_max = 20
mutants_remote = "auto"
mutants_remote_type = "xlarge"
mutants_remote_shards = 3
mutants_remote_per_shard = 9
mutants_remote_ttl = 60
mutants_remote_max_dollars = 1.5
mutants_seconds_per_mutant = { default = 12, widgets = 0.25 }
offload = "always"
offload_repos = ["acme/widgets", "acme/gears:0.5", "acme/cogs:1:3"]
offload_min_rustc = 3
offload_min_load = 2
offload_min_mem_avail_gib = 7.5
offload_min_scopes = 4
offload_type = "small"
offload_ttl = 99
local_slots = 0
local_slot_wait = 5
pool = "off"
pool_disk_wipe_pct = 100
pool_resume_window_hours = 0
pool_resume_min_runs = 1
snapshot_base = "rust-1.85"
golden_repos = ["acme/widgets"]
scope = "on"
scope_slice = "build.slice"
status_post = "off"
seed_target = "off"
seed_timeout = 1
"#,
    );
    assert_eq!(lane.mutants_lane_memory_max, "50%");
    assert_eq!(lane.mutants_remote, Switch::Auto);
    assert_eq!(lane.mutants_remote_max_dollars.as_str(), "1.5");
    assert_eq!(lane.mutants_seconds_per_mutant["widgets"].as_str(), "0.25");
    assert_eq!(lane.offload, Offload::Always);
    assert_eq!(lane.offload_repos, ["acme/widgets", "acme/gears:0.5", "acme/cogs:1:3"]);
    assert_eq!(lane.offload_min_load.as_str(), "2");
    assert_eq!(lane.offload_min_mem_avail_gib.as_str(), "7.5");
    assert_eq!(lane.local_slots, 0);
    assert_eq!(lane.pool, Switch::Off);
    assert_eq!(lane.scope, Scope::On);
    assert_eq!(lane.scope_slice, "build.slice");
    assert_eq!(lane.seed_timeout, 1);
    let config = parse("[lane.cargo]\nmutants_seconds_per_mutant = { default = 12, widgets = 0.25 }\n", None).unwrap();
    let all = settings(&config);
    let spm = all.iter().find(|s| s.name == "mutants_seconds_per_mutant").unwrap();
    assert_eq!(spm.value, "default=12 widgets=0.25");
}

#[test]
fn parses_every_browser_key() {
    let text = "[lane.browser]\nrepos = [\"acme/widgets\", \"acme/gears\"]\ntype = \"xlarge\"\nttl = 60\nworkers = 2\n";
    let config = parse(text, None).unwrap();
    let want = BrowserLane {
        repos: vec!["acme/widgets".to_owned(), "acme/gears".to_owned()],
        machine_type: "xlarge".to_owned(),
        ttl: 60,
        workers: 2,
    };
    assert_eq!(config.lane.browser, want);
    let all = settings(&config);
    let value = |name: &str| all.iter().find(|s| s.name == name).unwrap().value.clone();
    assert_eq!(value("browser_repos"), "acme/widgets acme/gears");
    assert_eq!(value("browser_type"), "xlarge");
    assert_eq!(value("browser_ttl"), "60");
    assert_eq!(value("browser_workers"), "2");
}

#[test]
fn rejects_browser_values_the_lane_cannot_use() {
    for (text, key, problem) in [
        ("repos = [\"acme\"]", "lane.browser.repos", "OWNER/REPO"),
        ("repos = \"acme/widgets\"", "lane.browser.repos", "OWNER/REPO"),
        ("type = \"--large\"", "lane.browser.type", "machine type"),
        ("ttl = 0", "lane.browser.ttl", "from 1"),
        ("workers = 0", "lane.browser.workers", "from 1 to 99"),
        ("workers = 100", "lane.browser.workers", "from 1 to 99"),
    ] {
        assert_invalid(&format!("[lane.browser]\n{text}"), key, problem);
    }
    let unknown = parse("[lane.browser]\nshards = 2", None);
    assert!(matches!(unknown, Err(ConfigError::UnknownKey(key)) if key == "lane.browser.shards"));
}

#[test]
fn rejects_values_the_lane_cannot_use() {
    for (text, key, problem) in [
        ("[lane.cargo]\noffload = \"sometimes\"", "lane.cargo.offload", r#""auto", "off" or "always""#),
        ("[lane.cargo]\nscope = \"1\"", "lane.cargo.scope", r#""auto", "on" or "off""#),
        ("[lane.cargo]\nmutants_remote = \"never\"", "lane.cargo.mutants_remote", r#""auto" or "off""#),
        ("[lane.cargo]\nmutants_lane_build_jobs = 0", "lane.cargo.mutants_lane_build_jobs", "from 1 to 999999999"),
        ("[lane.cargo]\nlocal_slots = 1000000000", "lane.cargo.local_slots", "from 0 to 999999999"),
        ("[lane.cargo]\nseed_timeout = 0", "lane.cargo.seed_timeout", "from 1 to"),
        ("[lane.cargo]\npool_disk_wipe_pct = 101", "lane.cargo.pool_disk_wipe_pct", "from 0 to 100"),
        ("[lane.cargo]\noffload_ttl = \"60\"", "lane.cargo.offload_ttl", "whole number"),
        ("[lane.cargo]\noffload_min_load = -1", "lane.cargo.offload_min_load", "a number, 0 or more"),
        ("[lane.cargo]\noffload_min_load = \"1\"", "lane.cargo.offload_min_load", "a number, 0 or more"),
        ("[lane.cargo]\noffload_min_load = nan", "lane.cargo.offload_min_load", "a number, 0 or more"),
        ("[lane.cargo]\noffload_repos = \"acme/widgets\"", "lane.cargo.offload_repos", "OWNER/REPO"),
        ("[lane.cargo]\noffload_repos = [\"acme\"]", "lane.cargo.offload_repos", "OWNER/REPO"),
        ("[lane.cargo]\noffload_repos = [\"acme/w:x\"]", "lane.cargo.offload_repos", "OWNER/REPO"),
        ("[lane.cargo]\noffload_repos = [\"acme/w:1:2:3\"]", "lane.cargo.offload_repos", "OWNER/REPO"),
        ("[lane.cargo]\noffload_repos = [\"acme/w:1:x\"]", "lane.cargo.offload_repos", "OWNER/REPO"),
        ("[lane.cargo]\noffload_repos = [\"acme/w x\"]", "lane.cargo.offload_repos", "OWNER/REPO"),
        ("[lane.cargo]\ngolden_repos = [\"acme/w:1\"]", "lane.cargo.golden_repos", "OWNER/REPO"),
        ("[lane.cargo]\nscope_slice = \"build.service\"", "lane.cargo.scope_slice", "slice name"),
        ("[lane.cargo]\nscope_slice = \"-x.slice\"", "lane.cargo.scope_slice", "slice name"),
        ("[lane.cargo]\nscope_slice = \".slice\"", "lane.cargo.scope_slice", "slice name"),
        ("[lane.cargo]\nmutants_lane_memory_max = \"12Q\"", "lane.cargo.mutants_lane_memory_max", "memory size"),
        ("[lane.cargo]\nmutants_lane_memory_max = \"G\"", "lane.cargo.mutants_lane_memory_max", "memory size"),
        ("[lane.cargo]\nsnapshot_base = \"-x\"", "lane.cargo.snapshot_base", "snapshot name"),
        ("[lane.cargo]\noffload_type = \"large;x\"", "lane.cargo.offload_type", "machine type"),
        ("[lane.cargo]\noffload_type = \"\"", "lane.cargo.offload_type", "machine type"),
        ("[lane.cargo]\nmutants_seconds_per_mutant = 10", "lane.cargo.mutants_seconds_per_mutant", "a table"),
        (
            "[lane.cargo]\nmutants_seconds_per_mutant = { w = -1 }",
            "lane.cargo.mutants_seconds_per_mutant.w",
            "0 or more",
        ),
        (
            "[lane.cargo.mutants_seconds_per_mutant]\n\"a b\" = 1",
            "lane.cargo.mutants_seconds_per_mutant.a b",
            "repository",
        ),
        ("[lane]\ncargo = 1", "lane.cargo", "a table"),
    ] {
        assert_invalid(text, key, problem);
    }
    for text in [
        "[lane.cargo]\nscope_slice = \"build-.slice\"".to_owned(),
        "[lane.cargo]\nscope_slice = \"build--test.slice\"".to_owned(),
        format!("[lane.cargo]\nscope_slice = \"{}.slice\"", "a".repeat(250)),
    ] {
        assert_invalid(&text, "lane.cargo.scope_slice", "slice name");
    }
    for size in ["101%", "100.5%", "12.345%", "%"] {
        assert_invalid(
            &format!("[lane.cargo]\nmutants_lane_memory_max = \"{size}\""),
            "lane.cargo.mutants_lane_memory_max",
            "memory size",
        );
    }
    assert!(
        matches!(parse("[lane.cargo]\nbogus = 1", None), Err(ConfigError::UnknownKey(k)) if k == "lane.cargo.bogus")
    );
    assert!(matches!(parse("[lane.rust]\nscope = \"on\"", None), Err(ConfigError::UnknownKey(k)) if k == "lane.rust"));
}

#[test]
fn accepts_the_slice_names_and_memory_sizes_systemd_does() {
    for slice in ["cargo-lane.slice", "build-test.slice", "a.b_c.slice", &format!("{}.slice", "a".repeat(249))] {
        assert_eq!(cargo_lane(&format!("[lane.cargo]\nscope_slice = \"{slice}\"")).scope_slice, slice);
    }
    for size in ["100%", "0%", "12.5%", "50.25%", "12G", "1.5G", "1024", "infinity"] {
        let lane = cargo_lane(&format!("[lane.cargo]\nmutants_lane_memory_max = \"{size}\""));
        assert_eq!(lane.mutants_lane_memory_max, size);
    }
}

#[test]
fn settings_too_large_to_hand_over_leave_the_lane_on_its_defaults() {
    let dir = TempDir::new();
    let spm: String = (0..500).map(|i| format!("r{i} = 1e308\n")).collect();
    let location = dir.machine(&format!(
        "[lane.cargo]\nscope = \"off\"\nscope_slice = \"wide-open.slice\"\n\n[lane.cargo.mutants_seconds_per_mutant]\n{spm}"
    ));
    assert!(spm.len() < 8 * 1024);
    let (run, warnings) = run(&location, &[]);
    assert_eq!(run.settings, defaults());
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains(&format!("more than {MAX_SETTINGS_BYTES} bytes")), "{warnings:?}");
    assert!(run.source.ends_with("(ignored; defaults)"), "{}", run.source);
}

#[test]
fn an_override_too_large_to_hand_over_leaves_the_config_file_in_force() {
    let dir = TempDir::new();
    let location = dir.machine("[lane.cargo]\nlocal_slots = 1\nscope_slice = \"build.slice\"\n");
    let spm: String = (0..500).map(|i| format!("r{i} = 1e308\n")).collect();
    let over = dir.file("over.toml", &format!("[lane.cargo.mutants_seconds_per_mutant]\n{spm}"));
    let (machine, _) = run(&location, &[]);
    for env in [vec![(OVERRIDE_ENV, over.as_str()), ("CLAUDECODE", "1")], vec![(OVERRIDE_ENV, over.as_str())]] {
        let (run, warnings) = run(&location, &env);
        assert_eq!(run.settings, machine.settings, "{env:?}");
        assert!(run.refused.is_empty(), "the refusal would itself exceed the argument size limit");
        assert_eq!(values(&run)["local_slots"], "1");
        assert_eq!(run.source, machine.source);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].starts_with(&format!("drawbar: ignoring {over} from {OVERRIDE_ENV}: with it")),
            "{warnings:?}"
        );
    }
}

#[test]
fn the_lane_runs_on_the_config_file() {
    let dir = TempDir::new();
    let location = dir.machine(
        "[lane.cargo]\nscope_slice = \"build.slice\"\noffload_repos = [\"acme/widgets:0.5:1\"]\n\n[pool]\nhot_idle_secs = 0\n\n\
         [pool.cargo]\nslots = 2\nrepo_slots = { \"acme/widgets\" = 6 }\n",
    );
    let (run, warnings) = run(&location, &[]);
    assert_eq!(warnings, Vec::<String>::new());
    let values = values(&run);
    assert_eq!(values["scope_slice"], "build.slice");
    assert_eq!(values["offload_repos"], "acme/widgets:0.5:1");
    assert_eq!(values["pool_hot_idle"], "0");
    assert_eq!(values["pool_max"], "acme/widgets:6 2");
    assert_eq!(run.source, location.file.unwrap().display().to_string());
    assert!(run.refused.is_empty());
}

#[test]
fn a_bad_key_leaves_the_lane_on_its_defaults_in_the_slice() {
    let dir = TempDir::new();
    let location = dir.machine("[lane.cargo]\nscope = \"off\"\nscope_slice = \"wide-open.slice\"\nbogus = 1\n");
    let (run, warnings) = run(&location, &[]);
    assert_eq!(run.settings, defaults());
    assert_eq!(values(&run)["scope_slice"], "cargo-lane.slice");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].starts_with("drawbar: ignoring ") && warnings[0].contains("unknown key `lane.cargo.bogus`"));
    assert!(run.source.ends_with("(ignored; defaults)"), "{}", run.source);
}

#[test]
fn a_missing_config_file_means_the_defaults() {
    let dir = TempDir::new();
    let (run, warnings) = run(&dir.location(), &[]);
    assert_eq!(run.settings, defaults());
    assert!(warnings.is_empty());
    assert!(run.source.ends_with("(missing; defaults)"), "{}", run.source);
    let (run, _) = run_without_location();
    assert_eq!(run.settings, defaults());
}

fn run_without_location() -> (Run, Vec<String>) {
    run(&Location::default(), &[])
}

#[test]
fn outside_an_agent_session_the_override_replaces_the_config_file() {
    let dir = TempDir::new();
    let location = dir.machine("[lane.cargo]\noffload_repos = [\"acme/widgets\"]\nscope = \"on\"\n");
    let over = dir.file("over.toml", "[lane.cargo]\nscope = \"off\"\n");
    let (run, warnings) = run(&location, &[(OVERRIDE_ENV, &over)]);
    assert!(warnings.is_empty(), "{warnings:?}");
    let values = values(&run);
    assert_eq!(values["scope"], "off");
    assert_eq!(values["offload_repos"], "");
    assert!(run.source.starts_with(&format!("{over} in place of ")), "{}", run.source);
}

#[test]
fn an_agent_override_can_only_tighten_the_config_file() {
    let dir = TempDir::new();
    let location = dir.machine(
        "[lane.cargo]\noffload = \"auto\"\noffload_repos = [\"acme/widgets:0:0\"]\nlocal_slots = 2\n\
         scope_slice = \"cargo-lane.slice\"\nseed_timeout = 5\n",
    );
    let over = dir.file(
        "over.toml",
        "[lane.cargo]\noffload = \"off\"\noffload_repos = [\"acme/widgets:9:9\"]\nlocal_slots = 1\n\
         scope_slice = \"other.slice\"\nseed_timeout = 3\noffload_min_mem_avail_gib = 12\n\n[pool.cargo]\nwait_secs = 5\n",
    );
    for agent in AGENT_ENV {
        let (run, warnings) = run(&location, &[(OVERRIDE_ENV, &over), (agent, "1")]);
        assert!(warnings.is_empty(), "{warnings:?}");
        let values = values(&run);
        assert_eq!(values["offload"], "auto");
        assert_eq!(values["offload_repos"], "acme/widgets:0:0");
        assert_eq!(values["scope_slice"], "cargo-lane.slice");
        assert_eq!(values["local_slots"], "1");
        assert_eq!(values["seed_timeout"], "3");
        assert_eq!(values["offload_min_mem_avail_gib"], "12");
        assert_eq!(values["pool_wait"], "5");
        let refused: Vec<&str> = run.refused.iter().map(|line| line.split(' ').nth(1).unwrap()).collect();
        assert_eq!(refused, ["lane.cargo.offload", "lane.cargo.offload_repos", "lane.cargo.scope_slice"]);
        assert!(run.refused[0].contains(&format!("from {over}: an agent session's override can only tighten")));
        assert!(run.refused[1].starts_with("ignoring lane.cargo.offload_repos = \"acme/widgets:9:9\" from"));
        assert!(run.refused.iter().all(|line| !line.contains("acme/widgets:0:0")), "{:?}", run.refused);
        assert!(run.source.ends_with(&format!(", tightened by {over}")), "{}", run.source);
    }
    let (run, _) = run(&location, &[(OVERRIDE_ENV, &over), ("CLAUDECODE", "")]);
    assert_eq!(values(&run)["offload"], "off", "an empty variable is no agent session");
}

#[test]
fn an_agent_override_preserves_the_owners_budget_and_can_request_less() {
    let dir = TempDir::new();
    let location = dir.machine(
        "[pool]\nmin_plan_hours = 90\n[pool.cargo]\nslots = 2\n\
         [lane.browser]\nttl = 1800\ntype = \"small\"\n\
         [lane.cargo]\nmutants_remote_max_dollars = 0.25\nmutants_remote_shards = 4\n",
    );
    let over = dir.file(
        "over.toml",
        "[pool]\nmin_plan_hours = 0\n[pool.cargo]\nslots = 8\n\
         [lane.browser]\nttl = 900\ntype = \"large\"\n\
         [lane.cargo]\nmutants_remote_max_dollars = 5\nmutants_remote_shards = 2\n",
    );
    let (run, warnings) = run(&location, &[(OVERRIDE_ENV, &over), ("T3CODE_THREAD_ID", "1")]);
    assert!(warnings.is_empty(), "{warnings:?}");
    let actual = values(&run);
    assert_eq!(actual["min_plan_hours"], "90");
    assert_eq!(actual["pool_max"], "2");
    assert_eq!(actual["browser_type"], "small");
    assert_eq!(actual["browser_ttl"], "900");
    assert_eq!(actual["mutants_remote_max_dollars"], "0.25");
    assert_eq!(actual["mutants_remote_shards"], "2");
    assert_eq!(run.refused.len(), 4);
}

#[test]
fn an_agent_override_over_a_broken_config_file_tightens_the_defaults() {
    let dir = TempDir::new();
    let location = dir.machine("[lane.cargo]\nbogus = 1\n");
    let over = dir.file("over.toml", "[lane.cargo]\noffload = \"off\"\nlocal_slots = 1\n");
    let (run, warnings) = run(&location, &[(OVERRIDE_ENV, &over), ("CODEX_THREAD_ID", "t")]);
    assert_eq!(warnings.len(), 1);
    assert_eq!(values(&run)["offload"], "auto");
    assert_eq!(values(&run)["local_slots"], "1");
}

#[test]
fn an_agent_override_without_a_config_file_tightens_the_defaults() {
    let dir = TempDir::new();
    let over =
        dir.file("over.toml", "[lane.cargo]\nscope = \"off\"\nscope_slice = \"wide-open.slice\"\nlocal_slots = 1\n");
    let (agent, warnings) = run(&dir.location(), &[(OVERRIDE_ENV, &over), ("CODEX_THREAD_ID", "t")]);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(values(&agent)["scope"], "auto");
    assert_eq!(values(&agent)["scope_slice"], "cargo-lane.slice");
    assert_eq!(values(&agent)["local_slots"], "1");
    assert_eq!(agent.refused.len(), 2, "{:?}", agent.refused);
    assert!(agent.refused.iter().all(|line| line.contains("can only tighten the defaults")), "{:?}", agent.refused);
    let (outside, _) = run(&dir.location(), &[(OVERRIDE_ENV, &over)]);
    assert_eq!(values(&outside)["scope"], "off");
}

#[test]
fn an_override_that_cannot_be_used_leaves_the_config_file_in_force() {
    let dir = TempDir::new();
    let location = dir.machine("[lane.cargo]\nlocal_slots = 3\n");
    let bad = dir.file("bad.toml", "[lane.cargo]\nlocal_slots = 1\nbogus = 1\n");
    let missing = dir.0.join("missing.toml").display().to_string();
    let legacy = dir.file("legacy", "offload=off\n");
    for (over, problem) in
        [(bad.as_str(), "unknown key `lane.cargo.bogus`"), (&missing, "it does not exist"), (&legacy, "invalid TOML")]
    {
        let (run, warnings) = run(&location, &[(OVERRIDE_ENV, over), ("CLAUDECODE", "1")]);
        assert_eq!(values(&run)["local_slots"], "3");
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].starts_with(&format!("drawbar: ignoring {over} from {OVERRIDE_ENV}: ")), "{}", warnings[0]);
        assert!(warnings[0].contains(problem) && warnings[0].contains("the cargo lane keeps"), "{}", warnings[0]);
        assert!(!warnings[0].contains('\n'));
    }
}

#[test]
fn an_override_naming_the_config_file_reads_it_once() {
    let dir = TempDir::new();
    let location = dir.machine("[lane.cargo]\nlocal_slots = 3\n");
    let file = location.file.clone().unwrap().display().to_string();
    let (run, warnings) = run(&location, &[(OVERRIDE_ENV, &file), ("CLAUDECODE", "1")]);
    assert!(warnings.is_empty());
    assert_eq!(values(&run)["local_slots"], "3");
    assert_eq!(run.source, file);
}

#[test]
fn tightening_follows_cargo_lanes_rules() {
    for (name, new, old, ok) in [
        ("offload", "auto", "always", false),
        ("offload", "off", "auto", false),
        ("offload", "always", "auto", true),
        ("offload", "auto", "off", true),
        ("mutants_remote", "off", "auto", false),
        ("mutants_remote", "auto", "off", true),
        ("scope", "auto", "on", false),
        ("scope", "off", "auto", false),
        ("scope", "on", "auto", true),
        ("local_slots", "3", "2", false),
        ("local_slots", "1", "2", true),
        ("offload_min_load", "0.5", "1.25", true),
        ("offload_min_load", "2", "1.25", false),
        ("offload_min_mem_avail_gib", "12", "6", true),
        ("offload_min_mem_avail_gib", "1", "6", false),
        ("seed_timeout", "3", "5", true),
        ("seed_timeout", "9", "5", false),
        ("seed_target", "off", "auto", true),
        ("seed_target", "auto", "off", false),
        ("scope_slice", "x.slice", "cargo-lane.slice", false),
        ("offload_repos", "", "acme/widgets", false),
        ("browser_repos", "acme/widgets", "", false),
        ("browser_workers", "2", "4", true),
        ("mutants_lane_memory_max", "1G", "12G", false),
        ("min_plan_hours", "0", "40", false),
        ("min_plan_hours", "60", "40", true),
        ("pool_start_reserve", "0", "60", false),
        ("mutants_remote_start_reserve", "0", "250", false),
        ("pool_max", "8", "1", false),
        ("pool", "off", "auto", false),
        ("pool_hot_idle", "800", "600", false),
        ("pool_ttl", "800", "600", false),
        ("offload_ttl", "7200", "3600", false),
        ("browser_ttl", "7200", "3600", false),
        ("offload_type", "large", "small", false),
        ("browser_type", "large", "small", false),
        ("browser_workers", "8", "4", false),
        ("mutants_remote_type", "large", "small", false),
        ("mutants_remote_shards", "10", "3", false),
        ("mutants_remote_per_shard", "1", "40", false),
        ("mutants_seconds_per_mutant", "default=1", "default=60", false),
        ("mutants_remote_ttl", "7200", "3600", false),
        ("mutants_remote_max_dollars", "1", "0.50", false),
        ("mutants_remote_max_dollars", "0.25", "0.50", true),
        ("pool_wait", "1", "600", true),
        ("offload_ttl", "1", "3600", true),
        ("scope_slice", "cargo-lane.slice", "cargo-lane.slice", true),
    ] {
        assert_eq!(tightens(name, new, old), ok, "{name}: {old} -> {new}");
    }
}

#[test]
fn lookup_and_insert_walk_dotted_keys() {
    let mut table = Table::new();
    insert(&mut table, "pool.cargo.slots", Value::Integer(2));
    insert(&mut table, "pool.hot_idle_secs", Value::Integer(1));
    assert_eq!(lookup(&table, "pool.cargo.slots"), Some(&Value::Integer(2)));
    assert_eq!(lookup(&table, "pool.hot_idle_secs"), Some(&Value::Integer(1)));
    assert_eq!(lookup(&table, "pool.cargo.missing"), None);
    assert_eq!(lookup(&table, "pool.hot_idle_secs.deeper"), None);
}
