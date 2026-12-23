use super::*;
use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};

const HOME: &str = "/home/acme";

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let name = format!("drawbar-config-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
        let dir = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn location(&self) -> Location {
        Location { file: Some(self.0.join(CONFIG_FILE)), home: Some(PathBuf::from(HOME)) }
    }

    fn write(&self, body: impl AsRef<[u8]>) -> Location {
        let location = self.location();
        let file = location.file.as_deref().unwrap();
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, body).unwrap();
        location
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn load_warning(location: &Location) -> (Config, Vec<String>) {
    let mut lines = Vec::new();
    let config = load_at(location, |line| lines.push(line.to_owned()));
    (config, lines)
}

fn parse_err(text: &str) -> ConfigError {
    parse(text, Some(Path::new(HOME))).expect_err(text)
}

fn assert_invalid(text: &str, key: &str, problem: &str) {
    match parse_err(text) {
        ConfigError::Invalid { key: k, problem: p } => {
            assert_eq!(k, key, "{text}");
            assert!(p.contains(problem), "{text}: {p}");
        }
        other => panic!("{text}: expected Invalid, got {other:?}"),
    }
    let dir = TempDir::new();
    let (config, lines) = load_warning(&dir.write(text));
    assert_eq!(config, Config::default(), "{text}");
    assert!(
        lines.len() == 1 && lines[0].contains(&format!("`{key}` must be")) && lines[0].contains(problem),
        "{text}: {lines:?}"
    );
}

#[test]
fn defaults_match_the_documented_values() {
    let config = Config::default();
    assert_eq!(config.fsmonitor.mode, FsmonitorMode::Auto);
    assert_eq!(config.fsmonitor.min_tracked_files, 3000);
    assert_eq!(config.fsmonitor.idle_hours, 12);
    assert!(config.fsmonitor.include.is_empty());
    assert!(config.fsmonitor.exclude.is_empty());
    assert_eq!(config.lease.timeout_secs, 120);
    assert_eq!(config.lease.fetch_stall_secs, 60);
    assert!(config.lease.suppress_auto_gc);
    assert_eq!(config.drawbard.coalesce_ttl_secs, 0);
    assert!(!config.drawbard.share_worktrees);
    assert!(config.drawbard.key_ignore_env.is_empty());
    assert!(config.worktree.roots.is_none());
    assert!(config.lane.enabled);
}

#[test]
fn the_documented_defaults_are_the_defaults() {
    let docs = include_str!("../../docs/src/configuration.md");
    let block = docs.split("```toml\n").nth(1).and_then(|rest| rest.split("```").next()).unwrap();
    assert_eq!(parse(block, Some(Path::new(HOME))).unwrap(), Config::default());
}

#[test]
fn missing_file_yields_defaults_without_a_warning() {
    let dir = TempDir::new();
    let (config, lines) = load_warning(&dir.location());
    assert_eq!(config, Config::default());
    assert!(lines.is_empty(), "{lines:?}");
}

#[test]
fn no_config_location_yields_defaults_without_a_warning() {
    let (config, lines) = load_warning(&Location::default());
    assert_eq!(config, Config::default());
    assert!(lines.is_empty(), "{lines:?}");
}

#[test]
fn empty_file_yields_defaults() {
    let dir = TempDir::new();
    let (config, lines) = load_warning(&dir.write(""));
    assert_eq!(config, Config::default());
    assert!(lines.is_empty(), "{lines:?}");
}

#[test]
fn parses_every_key() {
    let dir = TempDir::new();
    let location = dir.write(
        r#"
        # every key drawbar reads
        [fsmonitor]
        mode = "always"
        min_tracked_files = 500
        include = ["/srv/acme/widgets", "~//src/acme/gadgets", "~"]
        exclude = [
            "/srv/acme/scratch",
        ]
        idle_hours = 3

        [lease]
        timeout_secs = 30
        suppress_auto_gc = false
        fetch_stall_secs = 90

        [drawbard]
        coalesce_ttl_secs = 2
        share_worktrees = true
        key_ignore_env = ["CLAUDE*", "AI_AGENT"]

        [worktree]
        roots = ["/srv/acme/widgets", "~/src/acme/gadgets"]

        [lane]
        enabled = false
        "#,
    );
    let (config, lines) = load_warning(&location);
    assert!(lines.is_empty(), "{lines:?}");
    assert_eq!(
        config,
        Config {
            fsmonitor: Fsmonitor {
                mode: FsmonitorMode::Always,
                min_tracked_files: 500,
                include: vec![
                    PathBuf::from("/srv/acme/widgets"),
                    PathBuf::from("/home/acme/src/acme/gadgets"),
                    PathBuf::from(HOME),
                ],
                exclude: vec![PathBuf::from("/srv/acme/scratch")],
                idle_hours: 3,
            },
            lease: Lease { timeout_secs: 30, suppress_auto_gc: false, fetch_stall_secs: 90 },
            drawbard: Drawbard {
                coalesce_ttl_secs: 2,
                share_worktrees: true,
                key_ignore_env: vec!["CLAUDE*".to_owned(), "AI_AGENT".to_owned()],
            },
            worktree: Worktree {
                roots: Some(vec![PathBuf::from("/srv/acme/widgets"), PathBuf::from("/home/acme/src/acme/gadgets")]),
            },
            pool: pool::Pool::default(),
            lane: Lane { enabled: false, ..Lane::default() },
        }
    );
}

#[test]
fn parses_every_pool_key() {
    let config = parse(
        r#"
        [pool]
        enabled = false
        boat = "~/opt/boat/bin/boat"
        boat_config_home = "~/.local/share/acme/boat"
        hot_idle_secs = 60
        retire_age_secs = 3600
        stopped_retire_secs = 300
        min_plan_hours = 0

        [pool.agent]
        start_reserve = 120
        hour_reserve = 20
        max_running = 6
        max_running_size = 8
        ease_below = 40
        max_growth = 3
        max_members = 10
        lease_secs = 1200
        lease_max_secs = 7200
        lease_idle_secs = 900
        wait_secs = 30

        [pool.agent.groups.browser]
        max_held = 4
        start_reserve = 200
        hour_reserve = 60

        [pool.agent.groups.shots]

        [pool.cargo]
        start_reserve = 40
        slots = 2
        repo_slots = { "acme/widgets" = 12, "acme/gadgets" = 0 }
        ttl_secs = 3600
        wait_secs = 0
        type = "xlarge"

        [pool.mutants]
        start_reserve = 300
        "#,
        Some(Path::new(HOME)),
    )
    .unwrap();
    let pool = config.pool;
    assert!(!pool.enabled);
    assert_eq!(pool.boat, Some(PathBuf::from("/home/acme/opt/boat/bin/boat")));
    assert_eq!(pool.boat_config_home, Some(PathBuf::from("/home/acme/.local/share/acme/boat")));
    assert_eq!(
        (pool.hot_idle_secs, pool.retire_age_secs, pool.stopped_retire_secs, pool.min_plan_hours),
        (60, 3600, 300, 0)
    );
    assert_eq!(
        pool.agent,
        pool::AgentClass {
            start_reserve: 120,
            hour_reserve: 20,
            max_running: 6,
            max_running_size: Some(8),
            ease_below: 40,
            max_growth: 3,
            max_members: 10,
            lease_secs: 1200,
            lease_max_secs: 7200,
            lease_idle_secs: 900,
            wait_secs: 30,
            groups: [
                (
                    "browser".to_owned(),
                    pool::AgentGroup { max_held: Some(4), start_reserve: Some(200), hour_reserve: Some(60) }
                ),
                ("shots".to_owned(), pool::AgentGroup::default()),
            ]
            .into(),
        }
    );
    assert_eq!(
        (pool.cargo.start_reserve, pool.cargo.slots, pool.cargo.ttl_secs, pool.cargo.wait_secs),
        (40, 2, 3600, 0)
    );
    assert_eq!(pool.cargo.machine_type, "xlarge");
    assert_eq!(pool.cargo.slots_for("acme/widgets"), 12);
    assert_eq!(pool.cargo.slots_for("Acme/Widgets"), 12);
    assert_eq!(pool.cargo.slots_for("acme/gadgets"), 0);
    assert_eq!(pool.cargo.slots_for("acme/other"), 2);
    assert_eq!(pool.mutants.start_reserve, 300);
}

#[test]
fn pool_defaults_keep_todays_reserves_and_retirement() {
    let pool = Config::default().pool;
    assert!(pool.enabled);
    assert_eq!((pool.boat, pool.boat_config_home), (None, None));
    assert_eq!((pool.cargo.start_reserve, pool.agent.start_reserve, pool.mutants.start_reserve), (60, 150, 250));
    assert_eq!((pool.hot_idle_secs, pool.retire_age_secs, pool.stopped_retire_secs), (180, 86_400, 600));
    assert_eq!((pool.cargo.slots, pool.cargo.ttl_secs, pool.cargo.wait_secs), (4, 7200, 600));
    assert_eq!((pool.agent.max_running, pool.agent.max_members, pool.agent.wait_secs), (12, 24, 900));
    assert_eq!((pool.agent.max_running_size, pool.agent.hour_reserve, pool.agent.groups.len()), (None, 0, 0));
    assert_eq!((pool.agent.ease_below, pool.agent.max_growth), (50, 1));
}

#[test]
fn bad_pool_values_warn_once_and_yield_defaults() {
    assert_invalid("pool.boat = \"boat\"", "pool.boat", "absolute path");
    assert_invalid("pool.boat_config_home = \"cfg\"", "pool.boat_config_home", "absolute path");
    assert_invalid("pool.enabled = \"yes\"", "pool.enabled", "true or false");
    assert_invalid("pool.agent.max_running = 0", "pool.agent.max_running", "1 or more");
    assert_invalid("pool.agent.max_running_size = 0", "pool.agent.max_running_size", "1 or more");
    assert_invalid("pool.agent.max_growth = 0", "pool.agent.max_growth", "from 1 to 10");
    assert_invalid("pool.agent.ease_below = 101", "pool.agent.ease_below", "from 0 to 100");
    assert_invalid("pool.agent.groups.web.max_held = 0", "pool.agent.groups.web.max_held", "1 or more");
    assert_invalid("pool.agent.groups.\"a b\" = {}", "pool.agent.groups.a b", "must be named with");
    assert_invalid("pool.cargo.slots = 100", "pool.cargo.slots", "from 0 to 99");
    assert_invalid("pool.cargo.type = \"x l\"", "pool.cargo.type", "machine type");
    assert_invalid(
        "pool.cargo.repo_slots = { \"acme/widgets\" = -1 }",
        "pool.cargo.repo_slots.acme/widgets",
        "from 0 to 99",
    );
    assert_invalid("pool.mutants.start_reserve = \"many\"", "pool.mutants.start_reserve", "whole number");
    assert!(matches!(
        parse_err("pool.cargo.repo_slots = { widgets = 2 }"),
        ConfigError::Invalid { key, .. } if key == "pool.cargo.repo_slots.widgets"
    ));
    assert!(
        matches!(parse_err("pool.cargo.repo_slots = 2"), ConfigError::Invalid { key, .. } if key == "pool.cargo.repo_slots")
    );
}

#[test]
fn an_empty_roots_list_is_set_not_unset() {
    assert_eq!(parse("worktree.roots = []", None).unwrap().worktree.roots, Some(Vec::new()));
    assert_eq!(parse("[worktree]", None).unwrap().worktree.roots, None);
}

#[test]
fn parses_each_mode() {
    for (text, mode) in
        [("auto", FsmonitorMode::Auto), ("always", FsmonitorMode::Always), ("never", FsmonitorMode::Never)]
    {
        let config = parse(&format!("fsmonitor.mode = {text:?}"), None).unwrap();
        assert_eq!(config.fsmonitor.mode, mode);
    }
}

#[test]
fn unset_keys_keep_their_defaults() {
    let config = parse("lease = { timeout_secs = 0 }\nfsmonitor.min_tracked_files = 0", None).unwrap();
    assert_eq!(config.lease, Lease { timeout_secs: 0, ..Lease::default() });
    assert_eq!(config.fsmonitor, Fsmonitor { min_tracked_files: 0, ..Fsmonitor::default() });
}

#[test]
fn malformed_toml_warns_once_and_yields_defaults() {
    let dir = TempDir::new();
    let location = dir.write("[fsmonitor]\nmode = \"always\"\nmin_tracked_files = \n");
    let (config, lines) = load_warning(&location);
    assert_eq!(config, Config::default());
    assert_eq!(lines.len(), 1, "{lines:?}");
    let line = &lines[0];
    assert!(!line.contains('\n'), "{line:?}");
    assert!(line.starts_with("drawbar: ignoring "), "{line}");
    assert!(line.contains(&location.file.unwrap().display().to_string()), "{line}");
    assert!(line.contains("invalid TOML at line 3, column"), "{line}");
    assert!(line.ends_with("fix or remove the file (using defaults)"), "{line}");
}

#[test]
fn malformed_toml_reports_where() {
    for text in ["[fsmonitor", "mode = auto", "a = 1\na = 2", "[lease]\n[lease]", "x = \"unterminated"] {
        assert!(matches!(parse_err(text), ConfigError::Syntax { line: Some(_), column: Some(_), .. }), "{text}");
    }
}

#[test]
fn bad_values_warn_once_and_yield_defaults() {
    let dir = TempDir::new();
    let location = dir.write("[lease]\ntimeout_secs = 30\n[fsmonitor]\nmode = \"sometimes\"\n");
    let (config, lines) = load_warning(&location);
    assert_eq!(config, Config::default());
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].contains(r#"`fsmonitor.mode` must be "auto", "always" or "never", not "sometimes""#),
        "{}",
        lines[0]
    );
}

#[test]
fn rejects_an_unknown_mode() {
    for text in [r#""sometimes""#, r#""AUTO""#, r#""""#, "true", "1"] {
        assert_invalid(&format!("fsmonitor.mode = {text}"), "fsmonitor.mode", r#"must be "auto", "always" or "never""#);
    }
}

#[test]
fn rejects_negative_or_non_integer_numbers() {
    for key in
        ["fsmonitor.min_tracked_files", "fsmonitor.idle_hours", "lease.timeout_secs", "drawbard.coalesce_ttl_secs"]
    {
        for (value, shown) in [
            ("-1", "not -1"),
            ("1.5", "not 1.5"),
            ("3e3", "not 3000.0"),
            (r#""3000""#, r#"not "3000""#),
            ("true", "not true"),
            ("[3000]", "not an array"),
        ] {
            assert_invalid(&format!("{key} = {value}"), key, &format!("must be a whole number, 0 or more, {shown}"));
        }
    }
}

#[test]
fn rejects_wrong_types() {
    let cases = [
        ("fsmonitor = 1", "fsmonitor", "must be a table, not 1"),
        ("lease = \"short\"", "lease", r#"must be a table, not "short""#),
        ("drawbard = 2", "drawbard", "must be a table, not 2"),
        ("fsmonitor = [1]", "fsmonitor", "must be a table, not an array"),
        ("fsmonitor.include = \"/srv/acme\"", "fsmonitor.include", r#"not "/srv/acme""#),
        ("fsmonitor.include = [1]", "fsmonitor.include", "not 1"),
        ("fsmonitor.exclude = [{ path = \"/srv\" }]", "fsmonitor.exclude", "not a table"),
        ("fsmonitor.include = [\"relative/repo\"]", "fsmonitor.include", r#"not "relative/repo""#),
        ("fsmonitor.include = [\"\"]", "fsmonitor.include", r#"not """#),
        ("fsmonitor.exclude = [\"~acme/repo\"]", "fsmonitor.exclude", r#"not "~acme/repo""#),
        ("lease.suppress_auto_gc = \"yes\"", "lease.suppress_auto_gc", r#"must be true or false, not "yes""#),
        ("lease.suppress_auto_gc = 0", "lease.suppress_auto_gc", "not 0"),
        ("lease.timeout_secs = 1979-05-27", "lease.timeout_secs", "not 1979-05-27"),
        ("worktree = 1", "worktree", "must be a table, not 1"),
        ("worktree.roots = \"/srv/acme\"", "worktree.roots", r#"not "/srv/acme""#),
        ("worktree.roots = [\"relative/repo\"]", "worktree.roots", r#"not "relative/repo""#),
        ("drawbard.share_worktrees = 1", "drawbard.share_worktrees", "must be true or false, not 1"),
        ("lane = true", "lane", "must be a table, not true"),
        ("lane.enabled = \"no\"", "lane.enabled", r#"must be true or false, not "no""#),
        ("drawbard.key_ignore_env = \"CLAUDE*\"", "drawbard.key_ignore_env", r#"not "CLAUDE*""#),
        ("drawbard.key_ignore_env = [1]", "drawbard.key_ignore_env", "not 1"),
        ("drawbard.key_ignore_env = [\"\"]", "drawbard.key_ignore_env", r#"not """#),
        ("drawbard.key_ignore_env = [\"*\"]", "drawbard.key_ignore_env", r#"not "*""#),
        ("drawbard.key_ignore_env = [\"A*B\"]", "drawbard.key_ignore_env", r#"not "A*B""#),
        ("drawbard.key_ignore_env = [\"A=B\"]", "drawbard.key_ignore_env", r#"not "A=B""#),
    ];
    for (text, key, problem) in cases {
        assert_invalid(text, key, problem);
    }
}

#[test]
fn home_paths_need_a_home() {
    assert!(matches!(
        parse("fsmonitor.include = [\"~/src/acme\"]", None),
        Err(ConfigError::Invalid { key, .. }) if key == "fsmonitor.include"
    ));
}

#[test]
fn rejects_unknown_keys() {
    for (text, key) in [
        ("fsmonitor.min_tracked_file = 10", "fsmonitor.min_tracked_file"),
        ("lease.timeout = 10", "lease.timeout"),
        ("drawbard.ttl = 2", "drawbard.ttl"),
        ("worktree.root = []", "worktree.root"),
        ("pool.reserve = 10", "pool.reserve"),
        ("pool.cargo.max = 10", "pool.cargo.max"),
        ("[pool.lane]\nx = 1", "pool.lane"),
        ("lane.enable = false", "lane.enable"),
        ("[maintenance]\nenabled = true", "maintenance"),
        ("mode = \"auto\"", "mode"),
    ] {
        assert!(matches!(parse_err(text), ConfigError::UnknownKey(k) if k == key), "{text}");
    }
}

#[test]
fn unreadable_files_warn_and_yield_defaults() {
    let dir = TempDir::new();
    let location = dir.location();
    let file = location.file.as_deref().unwrap();
    fs::create_dir_all(file).unwrap();
    let (config, lines) = load_warning(&location);
    assert_eq!(config, Config::default());
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("cannot read it: not a regular file"), "{}", lines[0]);
}

#[test]
fn non_utf8_and_oversized_files_warn_and_yield_defaults() {
    let dir = TempDir::new();
    let (config, lines) = load_warning(&dir.write(b"fsmonitor.mode = \"\xff\"\n"));
    assert_eq!(config, Config::default());
    assert!(lines.len() == 1 && lines[0].contains("not UTF-8"), "{lines:?}");

    let big = format!("# {}\n", "x".repeat(usize::try_from(MAX_CONFIG_BYTES).unwrap()));
    let (config, lines) = load_warning(&dir.write(big));
    assert_eq!(config, Config::default());
    assert!(lines.len() == 1 && lines[0].contains("larger than 65536 bytes"), "{lines:?}");
}

#[test]
fn warning_escapes_newlines_in_the_path() {
    let line = warning(Path::new("/srv/acme\nx/config.toml"), &ConfigError::UnknownKey("a".into()));
    assert!(!line.contains('\n'), "{line:?}");
    assert!(line.contains("/srv/acme\\nx/config.toml: unknown key `a`"), "{line}");
}

#[test]
fn location_prefers_absolute_xdg_config_home() {
    let lookup = |vars: &'static [(&'static str, &'static str)]| {
        Location::from_lookup(move |name| vars.iter().find(|(k, _)| *k == name).map(|(_, v)| OsString::from(*v)))
    };
    let xdg = lookup(&[("HOME", HOME), ("XDG_CONFIG_HOME", "/srv/xdg")]);
    assert_eq!(xdg.file, Some(PathBuf::from("/srv/xdg/drawbar/config.toml")));
    assert_eq!(xdg.home, Some(PathBuf::from(HOME)));
    for vars in [
        &[("HOME", HOME)][..],
        &[("HOME", HOME), ("XDG_CONFIG_HOME", "")],
        &[("HOME", HOME), ("XDG_CONFIG_HOME", "rel")],
    ] {
        assert_eq!(lookup(vars).file, Some(PathBuf::from("/home/acme/.config/drawbar/config.toml")), "{vars:?}");
    }
    assert_eq!(lookup(&[("HOME", "relative")]), Location::default());
    assert_eq!(lookup(&[]), Location::default());
}
