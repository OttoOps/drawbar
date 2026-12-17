use super::*;
use crate::config::lane::{render, settings};
use crate::config::parse;

const EXAMPLE: &str = include_str!("../../../contrib/cargo-lane/config.example");

fn converted(old: &str, current: Option<&str>) -> Conversion {
    convert(old, current, None).unwrap_or_else(|err| panic!("{err}"))
}

fn what(conversion: &Conversion, name: &str) -> What {
    conversion.reports.iter().find(|report| report.name == name).unwrap_or_else(|| panic!("{name}")).what.clone()
}

fn value(text: &str, name: &str) -> String {
    let config = parse(text, None).unwrap_or_else(|err| panic!("{err}\n{text}"));
    settings(&config).into_iter().find(|setting| setting.name == name).unwrap().value
}

#[test]
fn the_example_config_moves_whole_and_means_the_same() {
    let conversion = converted(EXAMPLE, None);
    let text = conversion.text.clone().unwrap();
    assert!(conversion.reports.iter().all(|report| matches!(report.what, What::Moved(_))), "{:?}", conversion.reports);
    assert_eq!(conversion.reports.len(), 44);
    assert!(text.starts_with("[lane.cargo]\n"), "{text}");
    for (name, want) in [
        ("offload_repos", "OttoOps/inspan:0:0 OttoOps/drawbar:1.0:2"),
        ("golden_repos", "OttoOps/drawbar OttoOps/inspan"),
        ("mutants_remote", "auto"),
        ("mutants_remote_max_dollars", "0.5"),
        ("mutants_seconds_per_mutant", "default=10 drawbar=6.5 inspan=45 t3-codemode=45"),
        ("offload_min_load", "1.25"),
        ("pool_max", "OttoOps/drawbar:8 OttoOps/inspan:12 4"),
        ("pool_start_reserve", "60"),
        ("mutants_remote_start_reserve", "250"),
        ("min_plan_hours", "40"),
        ("scope_slice", "cargo-lane.slice"),
    ] {
        assert_eq!(value(&text, name), want, "{name}");
    }
    assert_eq!(what(&conversion, "pool_max"), What::Moved(vec!["pool.cargo.repo_slots"]));
    assert_eq!(what(&conversion, "pool_hot_idle"), What::Moved(vec!["pool.hot_idle_secs"]));
}

#[test]
fn keys_go_under_existing_headers_and_the_file_keeps_its_lines() {
    let current = "# mine\n[lane]\nenabled = true # on\n\n[lane.cargo] # the lane\nscope = \"on\"\n\n[pool]\nboat = \"/opt/boat\"\n";
    let conversion = converted("scope=off\nlocal_slots=1\npool_hot_idle=9\npool_wait=7\n", Some(current));
    let text = conversion.text.unwrap();
    assert_eq!(
        text,
        "# mine\n[lane]\nenabled = true # on\n\n[lane.cargo] # the lane\nlocal_slots = 1\nscope = \"on\"\n\n[pool]\n\
         hot_idle_secs = 9\nboat = \"/opt/boat\"\n\n[pool.cargo]\nwait_secs = 7\n"
    );
    assert_eq!(what(&conversion_of(current), "scope"), What::Kept("lane.cargo.scope"));
}

fn conversion_of(current: &str) -> Conversion {
    converted("scope=off\n", Some(current))
}

#[test]
fn a_file_without_a_final_newline_gets_one_before_new_lines() {
    let text = converted("local_slots=1\n", Some("[lane]\nenabled = true")).text.unwrap();
    assert_eq!(text, "[lane]\nenabled = true\n\n[lane.cargo]\nlocal_slots = 1\n");
}

#[test]
fn old_lines_read_as_cargo_lane_read_them() {
    let old = "# comment\n  offload = \"always\" # forced\nlocal_slots=1\nlocal_slots=3\n\nbogus=1\ngolden_repos=\nseed_timeout=0\nscope=1\nmutants_lane_wait=08\nr\u{0}=\nsnapshot_base=base=\noffload_ttl=5";
    let conversion = converted(old, None);
    let text = conversion.text.clone().unwrap();
    assert_eq!(value(&text, "offload"), "always");
    assert_eq!(value(&text, "local_slots"), "3");
    assert_eq!(value(&text, "golden_repos"), "");
    assert_eq!(value(&text, "scope"), "on");
    assert_eq!(value(&text, "mutants_lane_wait"), "8");
    assert_eq!(value(&text, "snapshot_base"), "base");
    assert_eq!(value(&text, "offload_ttl"), "3600");
    assert_eq!(what(&conversion, "bogus"), What::Unknown);
    assert_eq!(what(&conversion, "offload_ttl"), What::Unread);
    assert!(matches!(what(&conversion, "seed_timeout"), What::Invalid(why) if why.contains("so the default stays")));
    let names: Vec<&str> = conversion.reports.iter().map(|report| report.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "offload",
            "local_slots",
            "bogus",
            "golden_repos",
            "seed_timeout",
            "scope",
            "mutants_lane_wait",
            "r\u{0}",
            "snapshot_base",
            "offload_ttl"
        ]
    );
}

#[test]
fn values_drawbar_would_refuse_stay_behind_with_the_reason() {
    let conversion = converted(
        "offload=sometimes\npool_ttl=\npool_max=acme/w:x\nmutants_seconds_per_mutant=default\noffload_min_load=1e3\n\
         pool_retire_age=99999999999999999999\npool_max=\n",
        None,
    );
    assert_eq!(conversion.text, None);
    for (name, why) in [
        ("offload", "`lane.cargo.offload` must be \"auto\", \"off\" or \"always\", not \"sometimes\""),
        ("pool_ttl", "cargo-lane used its default in place of ``"),
        ("mutants_seconds_per_mutant", "`default` is not NAME=SECONDS"),
        ("offload_min_load", "`lane.cargo.offload_min_load` must be a number"),
        ("pool_retire_age", "in place of `99999999999999999999`, since it needs a whole number of at least 1"),
        ("pool_max", "it names no slot count"),
    ] {
        assert!(
            matches!(what(&conversion, name), What::Invalid(text) if text.contains(why)),
            "{name}: {:?}",
            what(&conversion, name)
        );
    }
    let conversion = converted("pool_max=acme/w:x\n", None);
    assert!(
        matches!(what(&conversion, "pool_max"), What::Invalid(text) if text.contains("`acme/w:x` has no whole number"))
    );
    let conversion = converted("pool_max=acme/w:100\n", None);
    assert!(matches!(what(&conversion, "pool_max"), What::Invalid(text) if text.contains("from 0 to 99")));
}

#[test]
fn numbers_cargo_lane_replaced_with_its_default_stay_behind() {
    let conversion = converted(
        "pool_retire_age=0\npool_stopped_retire=0\nseed_timeout=0\npool_resume_min_runs=x\npool_hot_idle=0\n\
         pool_ttl=0090\n",
        None,
    );
    for name in ["pool_retire_age", "pool_stopped_retire", "seed_timeout", "pool_resume_min_runs"] {
        assert!(
            matches!(what(&conversion, name), What::Invalid(text) if text.contains("so the default stays")),
            "{name}: {:?}",
            what(&conversion, name)
        );
    }
    let text = conversion.text.unwrap();
    assert_eq!(value(&text, "pool_hot_idle"), "0");
    assert_eq!(value(&text, "pool_ttl"), "90");
    assert_eq!(value(&text, "pool_retire_age"), value("", "pool_retire_age"));
}

#[test]
fn pool_max_splits_into_slots_and_repo_slots() {
    let conversion = converted("pool_max=acme/widgets:6 3 acme/widgets:9 acme/gears:0\n", None);
    let text = conversion.text.unwrap();
    assert_eq!(text, "[pool.cargo]\nslots = 3\nrepo_slots = { \"acme/gears\" = 0, \"acme/widgets\" = 6 }\n");
    assert_eq!(value(&text, "pool_max"), "acme/gears:0 acme/widgets:6 3");
}

#[test]
fn repositories_named_twice_in_different_case_stay_behind() {
    let conversion = converted("pool_max=acme/widget:6 Acme/Widget:0 3\nscope=off\n", None);
    assert!(
        matches!(what(&conversion, "pool_max"), What::Invalid(text) if text.contains("`acme/widget` and `Acme/Widget` name the same repository")),
        "{:?}",
        conversion.reports
    );
    assert!(!conversion.text.unwrap().contains("pool"));
}

#[test]
fn a_move_past_the_size_limit_stops_it() {
    let filler = |n: usize| format!("# {}\n", "x".repeat(n));
    let limit = usize::try_from(MAX_CONFIG_BYTES).unwrap();
    let current = filler(limit - 3);
    assert_eq!(current.len(), limit);
    assert!(matches!(convert("local_slots=1\n", Some(&current), None), Err(ConfigError::TooLarge)));
    let current = filler(limit - 64);
    let text = converted("local_slots=1\n", Some(&current)).text.unwrap();
    assert!(text.len() <= limit);
}

#[test]
fn a_broken_new_file_stops_the_move() {
    assert!(matches!(convert("scope=off\n", Some("[lane.cargo]\nbogus = 1\n"), None), Err(ConfigError::UnknownKey(_))));
    assert!(matches!(convert("scope=off\n", Some("[lane"), None), Err(ConfigError::Syntax { .. })));
}

#[test]
fn a_table_in_another_form_leaves_its_keys_to_move_by_hand() {
    let current = "lane = { cargo = { scope = \"on\" } }\n";
    let conversion = converted("local_slots=1\nscope=off\n", Some(current));
    assert_eq!(conversion.text, None);
    assert_eq!(
        what(&conversion, "local_slots"),
        What::ByHand(vec![("lane.cargo".to_owned(), "local_slots = 1".to_owned())])
    );
    assert_eq!(what(&conversion, "scope"), What::Kept("lane.cargo.scope"));
}

#[test]
fn a_header_inside_a_string_fails_the_check_and_writes_nothing() {
    let current =
        "[worktree]\nroots = []\n\n# note = \"\"\"\n[drawbard]\nkey_ignore_env = [\"\"\"\n[lane.cargo]\n\"\"\"]\n";
    let conversion = converted("local_slots=1\n", Some(current));
    assert_eq!(conversion.text, None);
    assert_eq!(
        what(&conversion, "local_slots"),
        What::ByHand(vec![("lane.cargo".to_owned(), "local_slots = 1".to_owned())])
    );
}

#[test]
fn nothing_to_move_writes_nothing() {
    assert_eq!(converted("# empty\n", None).text, None);
    assert_eq!(converted("", Some("[lane]\n")).text, None);
    let conversion = converted("scope=on\n", Some("[lane.cargo]\nscope = \"off\"\n"));
    assert_eq!(conversion.text, None);
    assert_eq!(conversion.reports.len(), 1);
}

#[test]
fn headers_are_read_as_toml_reads_them() {
    let keys = |line: &str| header(line).map(|keys| keys.join("."));
    assert_eq!(keys("[lane.cargo]\n").as_deref(), Some("lane.cargo"));
    assert_eq!(keys("  [ lane . cargo ]  # lane\n").as_deref(), Some("lane.cargo"));
    assert_eq!(keys("[\"lane\".'cargo']").as_deref(), Some("lane.cargo"));
    for line in ["[[lane.cargo]]", "[lane.cargo] x", "[lane..cargo]", "[\"la\\\"ne\"]", "lane = 1", "[lane", "[]"] {
        assert_eq!(keys(line), None, "{line}");
    }
}

#[test]
fn values_are_written_as_toml_that_reads_back() {
    let mut table = Table::new();
    table.insert("a b".to_owned(), Value::Float(1.0));
    table.insert("c".to_owned(), Value::Float(1e300));
    for value in [
        Value::String("q\"b\\n\n\t\r\u{1}é".to_owned()),
        Value::Float(0.5),
        Value::Float(6.0),
        Value::Integer(-3),
        Value::Boolean(true),
        Value::Array(vec![Value::String("x".to_owned()), Value::Integer(1)]),
        Value::Table(table),
        Value::Table(Table::new()),
    ] {
        let text = format!("v = {}\n", toml_value(&value));
        let back: Table = text.parse().unwrap_or_else(|err| panic!("{text}: {err}"));
        assert_eq!(back["v"], value, "{text}");
    }
    assert_eq!(toml_key("plain_key-1"), "plain_key-1");
    assert_eq!(toml_key("acme/widgets"), "\"acme/widgets\"");
    assert_eq!(toml_key(""), "\"\"");
}

#[test]
fn moved_keys_change_only_what_the_old_file_set() {
    let text = converted("local_slots=1\n", None).text.unwrap();
    let config = parse(&text, None).unwrap();
    let mut want = Config::default();
    want.lane.cargo.local_slots = 1;
    assert_eq!(render(&settings(&config)), render(&settings(&want)));
}
