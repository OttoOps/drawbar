use super::*;
use std::sync::Barrier;
use std::sync::atomic::{AtomicUsize, Ordering};

fn outcome(code: i32, stderr: &str) -> Result<Outcome, String> {
    let view = View { fetch_head: PathBuf::new(), config: [0; 32], head: None };
    Ok(Outcome {
        status: Status::Exited(code),
        stdout: Vec::new(),
        stderr: stderr.as_bytes().to_vec(),
        start: Some(view.clone()),
        state: Some(State { view, written: None }),
    })
}

fn always(_: &Outcome) -> bool {
    true
}

/// Runs `callers` threads that all ask `table` to fetch `key_of(i)` at once, each fetch taking
/// `hold`; returns how many fetches ran and each caller's outcome and joined flag.
fn race(
    table: &Table<u32>,
    callers: u32,
    key_of: impl Fn(u32) -> u32 + Sync,
    hold: Duration,
) -> (usize, Vec<(Arc<Outcome>, bool)>) {
    let runs = AtomicUsize::new(0);
    let barrier = Barrier::new(callers as usize);
    let results = thread::scope(|scope| {
        let handles: Vec<_> = (0..callers)
            .map(|i| {
                let (runs, barrier, key_of) = (&runs, &barrier, &key_of);
                scope.spawn(move || {
                    barrier.wait();
                    let (result, joined) = table.run(key_of(i), always, always, || {
                        let n = runs.fetch_add(1, Ordering::SeqCst);
                        thread::sleep(hold);
                        outcome(0, &format!("fetch {n} for key {}\n", key_of(i)))
                    });
                    (result.unwrap(), joined)
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    (runs.into_inner(), results)
}

#[test]
fn equivalent_callers_share_one_fetch_and_its_outcome() {
    let table = Table::new(Duration::ZERO);
    let (runs, results) = race(&table, 16, |_| 7, Duration::from_millis(300));
    assert_eq!(runs, 1);
    assert_eq!(results.iter().filter(|(_, joined)| !joined).count(), 1);
    assert!(results.iter().all(|(o, _)| o.stderr == b"fetch 0 for key 7\n"), "{results:?}");
}

#[test]
fn different_keys_fetch_separately() {
    let table = Table::new(Duration::ZERO);
    let (runs, results) = race(&table, 8, |i| i % 2, Duration::from_millis(300));
    assert_eq!(runs, 2);
    for (outcome, _) in &results {
        let text = String::from_utf8_lossy(&outcome.stderr).into_owned();
        assert!(text.ends_with("for key 0\n") || text.ends_with("for key 1\n"), "{text}");
    }
}

#[test]
fn without_a_ttl_a_finished_fetch_answers_no_one() {
    let table = Table::new(Duration::ZERO);
    assert!(!table.run(1, always, always, || outcome(0, "first")).1);
    let (result, joined) = table.run(1, always, always, || outcome(0, "second"));
    assert!(!joined);
    assert_eq!(result.unwrap().stderr, b"second");
    assert!(lock(&table.slots).is_empty());
}

#[test]
fn a_ttl_reuses_only_recent_current_successes() {
    let table = Table::new(Duration::from_millis(300));
    table.run(1, always, always, || outcome(0, "ok")).0.unwrap();
    let (result, joined) = table.run(1, always, always, || unreachable!());
    assert!(joined);
    assert_eq!(result.unwrap().stderr, b"ok");
    let (result, joined) = table.run(1, |_| false, always, || outcome(0, "changed"));
    assert!(!joined);
    assert_eq!(result.unwrap().stderr, b"changed");
    thread::sleep(Duration::from_millis(350));
    assert!(!table.run(1, always, always, || outcome(0, "fresh")).1);

    table.run(2, always, always, || outcome(128, "fatal")).0.unwrap();
    let (result, joined) = table.run(2, always, always, || outcome(0, "retried"));
    assert!(!joined);
    assert_eq!(result.unwrap().stderr, b"retried");

    let unknown = || outcome(0, "no state").map(|o| Outcome { state: None, ..o });
    table.run(3, always, always, unknown).0.unwrap();
    assert!(!table.run(3, always, always, || outcome(0, "again")).1);
}

#[test]
fn refusals_reach_joiners_and_are_never_kept() {
    let table = Table::new(Duration::from_secs(60));
    let (result, joined) = table.run(1, always, always, || Err("cannot run git".to_owned()));
    assert_eq!((result, joined), (Err("cannot run git".to_owned()), false));
    assert!(lock(&table.slots).is_empty());
}

#[test]
fn joiners_of_a_runner_that_panics_get_no_outcome() {
    let table = Table::new(Duration::from_secs(60));
    let started = Barrier::new(2);
    thread::scope(|scope| {
        let leader = scope.spawn(|| {
            table.run(1, always, always, || {
                started.wait();
                thread::sleep(Duration::from_millis(200));
                panic!("runner failed");
            })
        });
        started.wait();
        let (result, joined) = table.run(1, always, always, || unreachable!());
        assert!(joined);
        assert_eq!(result, Err(NO_OUTCOME.to_owned()));
        assert!(leader.join().is_err());
    });
    assert!(lock(&table.slots).is_empty());
    assert!(!table.run(1, always, always, || outcome(0, "after")).1);
}

#[test]
fn the_key_is_the_request_with_its_environment_sorted_without_shell_bookkeeping() {
    let env = |pairs: &[(&str, &str)]| pairs.iter().map(|(n, v)| (OsString::from(n), OsString::from(v))).collect();
    let request = |dir: &str, pairs: &[(&str, &str)]| Request {
        git: PathBuf::from("/usr/bin/git"),
        cwd: PathBuf::from(dir),
        umask: 0o022,
        args: vec![OsString::from("fetch")],
        env: env(pairs),
        wait_secs: None,
        cwd_id: None,
    };
    let a = Key::of(&request("/srv/acme", &[("PWD", "/a"), ("HOME", "/home/acme"), ("_", "/x"), ("SHLVL", "2")]));
    let b = Key::of(&request("/srv/acme", &[("HOME", "/home/acme"), ("OLDPWD", "/b"), ("PWD", "/c")]));
    assert_eq!(a, b);
    assert_eq!(a.env, env(&[("HOME", "/home/acme")]));
    assert_ne!(a, Key::of(&request("/srv/acme/sub", &[("HOME", "/home/acme")])));
    assert_ne!(a, Key::of(&request("/srv/acme", &[("HOME", "/home/acme"), ("GIT_SSH_COMMAND", "ssh")])));
    let base = request("/srv/acme", &[("HOME", "/home/acme")]);
    assert_ne!(a, Key::of(&Request { wait_secs: Some(5), ..base.clone() }));
    assert_ne!(a, Key::of(&Request { cwd_id: Some((1, 2)), ..base }));
}

#[test]
fn a_lease_wait_polls_and_gives_up_on_time() {
    let dir = std::env::temp_dir().join(format!("drawbar-daemon-lease-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(lease::LOCK_FILE);
    let held = acquire(&path, Duration::ZERO).unwrap();
    let started = Instant::now();
    assert!(matches!(acquire(&path, Duration::from_millis(200)), Err(AcquireError::TimedOut)));
    assert!(started.elapsed() >= Duration::from_millis(200));
    let release = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        drop(held);
    });
    drop(acquire(&path, Duration::from_secs(10)).unwrap());
    release.join().unwrap();
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_joiner_that_finds_the_repository_changed_runs_its_own_fetch() {
    let table = Table::new(Duration::ZERO);
    let started = Barrier::new(2);
    let runs = AtomicUsize::new(0);
    thread::scope(|scope| {
        scope.spawn(|| {
            table.run(1, always, always, || {
                started.wait();
                thread::sleep(Duration::from_millis(200));
                outcome(0, "first")
            })
        });
        started.wait();
        let (result, joined) = table.run(
            1,
            always,
            |_| false,
            || {
                runs.fetch_add(1, Ordering::SeqCst);
                outcome(0, "own")
            },
        );
        assert!(!joined);
        assert_eq!(result.unwrap().stderr, b"own");
    });
    assert_eq!(runs.into_inner(), 1);
}

#[test]
fn a_result_that_expires_while_it_is_checked_is_not_reused() {
    let table = Table::new(Duration::from_millis(200));
    table.run(1, always, always, || outcome(0, "old")).0.unwrap();
    let slow = |_: &Outcome| {
        thread::sleep(Duration::from_millis(300));
        true
    };
    let (result, joined) = table.run(1, slow, always, || outcome(0, "new"));
    assert!(!joined);
    assert_eq!(result.unwrap().stderr, b"new");
}

#[test]
fn git_gets_the_last_value_of_each_name() {
    let env = |pairs: &[(&str, &str)]| -> Vec<(OsString, OsString)> {
        pairs.iter().map(|(n, v)| (OsString::from(n), OsString::from(v))).collect()
    };
    assert_eq!(git_env(&env(&[("B", "1"), ("A", "x"), ("B", "2"), ("OLDPWD", "/o")])), env(&[("A", "x"), ("B", "2")]));
    assert_ne!(git_env(&env(&[("A", "1"), ("A", "2")])), git_env(&env(&[("A", "2"), ("A", "1")])));
}

#[test]
fn fetches_that_read_standard_input_are_refused() {
    let request = |args: &[&str]| Request {
        git: PathBuf::from("/usr/bin/git"),
        cwd: PathBuf::from("/srv/acme"),
        umask: 0o022,
        args: args.iter().map(OsString::from).collect(),
        env: Vec::new(),
        wait_secs: None,
        cwd_id: None,
    };
    assert!(check(&request(&["fetch", "origin"])).is_ok());
    assert!(check(&request(&["-c", "a.b=c", "fetch", "origin", "--", "--stdin"])).is_ok());
    for stdin in ["--stdin", "--stdi", "--std"] {
        let reason = check(&request(&["fetch", "origin", stdin])).unwrap_err();
        assert!(reason.contains("standard input"), "{reason}");
    }
}

#[test]
fn an_unbounded_lease_wait_takes_a_free_lease() {
    let dir = std::env::temp_dir().join(format!("drawbar-daemon-unbounded-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    drop(acquire(&dir.join(lease::LOCK_FILE), Duration::MAX).unwrap());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn output_left_open_by_a_background_process_stops_being_awaited() {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "echo done; sleep 5 &"]);
    let started = Instant::now();
    let out = capture(&mut cmd, 0o022, true).unwrap();
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    assert!(out.status.success());
    assert_eq!(out.stdout, b"done\n");
}

#[test]
fn a_fetch_runs_with_detaching_and_fsmonitor_off_after_the_callers_own_config() {
    let args = |words: &[&str]| words.iter().map(OsString::from).collect::<Vec<_>>();
    let caller = args(&["-C", "sub", "-c", "maintenance.autoDetach=true", "fetch", "--prune", "origin"]);
    assert_eq!(
        fetch_args(&caller),
        args(&[
            "-C",
            "sub",
            "-c",
            "maintenance.autoDetach=true",
            "-c",
            "maintenance.autoDetach=false",
            "-c",
            "gc.autoDetach=false",
            "-c",
            "core.fsmonitor=false",
            "fetch",
            "--prune",
            "origin"
        ])
    );
}
