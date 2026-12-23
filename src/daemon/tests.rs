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
        took: None,
        shared: None,
        failure: None,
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
    let out = capture(&mut cmd, 0o022, true, Duration::ZERO).unwrap();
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
            "core.fsmonitor=",
            "fetch",
            "--prune",
            "origin"
        ])
    );
}

#[test]
fn every_reason_has_a_name_in_the_log_and_no_path_reaches_it() {
    let too_much = format!("the fetch wrote more than {MAX_OUTPUT} bytes of output");
    let reasons = [
        "the git path is not absolute",
        "the working directory is not absolute",
        "the command is not a git fetch",
        "the fetch reads its standard input",
        "another user could replace the working directory: other users can write to /srv/acme",
        "cannot read the request: frame of 9 bytes is over 4",
        "the git path is the drawbar shim, not the real git",
        "the working directory is no longer the caller's",
        "cannot resolve /srv/acme/widgets/.git: No such file or directory",
        "git cannot name the repository",
        "git cannot read the config",
        "cannot run git: No such file or directory",
        "the repository changed while drawbard waited for its lease",
        &too_much,
        NO_OUTCOME,
    ];
    let codes: Vec<_> = reasons.iter().map(|reason| reason_code(reason)).collect();
    assert_eq!(codes, REASONS.map(|(_, code)| code));
    assert_eq!(reason_code("/srv/acme is something new"), "other");
    let (_, record) = refused("another user could replace the working directory: /srv/acme".to_owned());
    assert!(!record.unwrap().to_string().contains("/srv/acme"));
}

#[test]
fn an_answer_the_caller_never_got_is_logged_as_a_fallback() {
    let served = events::record(SRC, "joined", serde_json::json!({ "repo": "/srv/acme.git", "exit": 0 }));
    assert_eq!(undelivered(served.clone(), true), served);
    let lost = undelivered(served, false);
    assert_eq!(
        (lost["event"].as_str(), lost["reason"].as_str(), lost["repo"].as_str()),
        (Some("fallback"), Some("undelivered"), Some("/srv/acme.git"))
    );
    let refusal = events::record(SRC, "refused", serde_json::json!({ "reason": "not-a-fetch" }));
    assert_eq!(undelivered(refusal.clone(), false), refusal);
}

fn group_writable(name: &str) -> (PathBuf, PathBuf) {
    let base = std::env::temp_dir().canonicalize().unwrap();
    let dir = base.join(format!("drawbar-daemon-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let cwd = dir.join("worktree");
    fs::create_dir_all(&cwd).unwrap();
    fs::set_permissions(&dir, Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&cwd, Permissions::from_mode(0o775)).unwrap();
    (dir, cwd)
}

fn refused_as_not_private(reason: &str, at: &str) {
    assert_eq!(reason_code(reason), "cwd-not-private", "{reason}");
    assert!(reason.ends_with(at), "{reason}");
}

#[test]
#[cfg(any(target_os = "linux", target_os = "android"))]
fn a_working_directory_only_my_private_group_can_write_is_served() {
    let (dir, cwd) = group_writable("private");
    fs::set_permissions(&dir, Permissions::from_mode(0o775)).unwrap();
    let gid = fs::metadata(&cwd).unwrap().gid();
    assert_eq!(only_mine(&cwd, || Some(gid)), Ok(()));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_working_directory_a_shared_group_can_write_is_refused() {
    let (dir, cwd) = group_writable("shared");
    let gid = fs::metadata(&cwd).unwrap().gid();
    for private in [None, Some(gid.wrapping_add(1))] {
        refused_as_not_private(&only_mine(&cwd, || private).unwrap_err(), "/worktree");
    }
    fs::set_permissions(&cwd, Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&dir, Permissions::from_mode(0o775)).unwrap();
    let parent = dir.file_name().unwrap().to_str().unwrap();
    refused_as_not_private(&only_mine(&cwd, || None).unwrap_err(), parent);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
#[cfg(any(target_os = "linux", target_os = "android"))]
fn a_working_directory_with_an_acl_entry_is_refused_even_in_my_private_group() {
    let (dir, cwd) = group_writable("acl");
    let gid = fs::metadata(&cwd).unwrap().gid();
    let named = format!("u:{}:rwx", rustix::process::geteuid().as_raw());
    let set = Command::new("setfacl").args(["-m", &named]).arg(&cwd).status();
    if !set.is_ok_and(|status| status.success()) {
        eprintln!("skipped: setfacl is not available here");
        fs::remove_dir_all(&dir).unwrap();
        return;
    }
    refused_as_not_private(&only_mine(&cwd, || Some(gid)).unwrap_err(), "/worktree");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
#[cfg(any(target_os = "linux", target_os = "android"))]
fn a_working_directory_another_user_owns_is_refused() {
    let me = rustix::process::geteuid().as_raw();
    let theirs = fs::read_dir("/proc").unwrap().filter_map(Result::ok).map(|entry| entry.path()).find(|path| {
        path.file_name().and_then(OsStr::to_str).is_some_and(|name| name.bytes().all(|b| b.is_ascii_digit()))
            && fs::symlink_metadata(path).is_ok_and(|meta| meta.uid() != 0 && meta.uid() != me)
    });
    let Some(theirs) = theirs else {
        eprintln!("skipped: no process of another user is visible here");
        return;
    };
    let gid = rustix::process::getegid().as_raw();
    let reason = only_mine(&theirs, || Some(gid)).unwrap_err();
    assert_eq!(reason_code(&reason), "cwd-not-private", "{reason}");
    assert!(reason.ends_with(&format!("{} belongs to another user", theirs.display())), "{reason}");
}

#[test]
#[cfg(any(target_os = "linux", target_os = "android"))]
fn a_git_the_daemon_starts_runs_in_the_pinned_directory_after_a_swap() {
    let (dir, cwd) = group_writable("pinned");
    let meta = fs::metadata(&cwd).unwrap();
    let request = Request {
        git: PathBuf::from("/bin/sh"),
        cwd: cwd.clone(),
        umask: 0o022,
        args: Vec::new(),
        env: Vec::new(),
        wait_secs: None,
        cwd_id: Some((meta.dev(), meta.ino())),
    };
    let pinned = pin_cwd(&request).unwrap();
    let moved = dir.join("moved");
    fs::rename(&cwd, &moved).unwrap();
    fs::create_dir(&cwd).unwrap();
    let output =
        command(&Request { cwd: pinned.path.clone(), ..request.clone() }).args(["-c", "pwd -P"]).output().unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, format!("{}\n", moved.display()).into_bytes());
    fs::write(pinned.path.join("lock"), "").unwrap();
    assert!(moved.join("lock").exists());
    assert!(!cwd.join("lock").exists());
    assert_eq!(pin_cwd(&request).err().as_deref(), Some("the working directory is no longer the caller's"));
    drop(pinned);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_private_group_is_asked_only_for_a_directory_only_its_group_can_write() {
    let (dir, cwd) = group_writable("asked");
    fs::set_permissions(&cwd, Permissions::from_mode(0o755)).unwrap();
    let never = || -> Option<u32> { panic!("asked for the private group") };
    assert_eq!(only_mine(&cwd, never), Ok(()));
    assert!(only_mine(&dir.join("missing"), never).is_err());
    fs::set_permissions(&dir, Permissions::from_mode(0o1775)).unwrap();
    assert_eq!(only_mine(&cwd, never), Ok(()));
    fs::set_permissions(&dir, Permissions::from_mode(0o777)).unwrap();
    assert!(only_mine(&cwd, never).is_err());
    fs::set_permissions(&dir, Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&cwd, Permissions::from_mode(0o775)).unwrap();
    let asked = std::cell::Cell::new(0);
    let _ = only_mine(&cwd, || {
        asked.set(asked.get() + 1);
        None
    });
    assert_eq!(asked.get(), 1);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_written_fetch_head_keeps_its_file_and_a_new_one_gets_the_callers_umask() {
    use std::os::unix::fs::symlink;
    let dir = std::env::temp_dir().canonicalize().unwrap().join(format!("drawbar-daemon-fh-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let init = Command::new("/usr/bin/git").args(["init", "-q"]).arg(&dir).env("GIT_CONFIG_NOSYSTEM", "1").status();
    assert!(init.unwrap().success());
    let request = Request {
        git: PathBuf::from("/usr/bin/git"),
        cwd: dir.clone(),
        umask: 0o027,
        args: vec![OsString::from("fetch")],
        env: vec![(OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1"))],
        wait_secs: None,
        cwd_id: None,
    };
    let fetch_head = dir.join(".git/FETCH_HEAD");
    write_fetch_head(request.umask, &fetch_head_path(&request).unwrap(), b"new\n").unwrap();
    assert_eq!(fs::read(&fetch_head).unwrap(), b"new\n");
    assert_eq!(fs::metadata(&fetch_head).unwrap().mode() & 0o777, 0o640);

    let target = dir.join("elsewhere");
    fs::write(&target, "a much longer old FETCH_HEAD\n").unwrap();
    fs::set_permissions(&target, Permissions::from_mode(0o604)).unwrap();
    let inode = fs::metadata(&target).unwrap().ino();
    fs::remove_file(&fetch_head).unwrap();
    symlink(&target, &fetch_head).unwrap();
    write_fetch_head(request.umask, &fetch_head_path(&request).unwrap(), b"short\n").unwrap();
    assert!(fs::symlink_metadata(&fetch_head).unwrap().file_type().is_symlink());
    assert_eq!(fs::read(&target).unwrap(), b"short\n");
    let meta = fs::metadata(&target).unwrap();
    assert_eq!((meta.ino(), meta.mode() & 0o777), (inode, 0o604));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_fetch_head_over_the_limit_is_not_kept() {
    let dir = std::env::temp_dir().join(format!("drawbar-daemon-kept-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("FETCH_HEAD");
    let limit = usize::try_from(MAX_FETCH_HEAD).unwrap();
    fs::write(&path, vec![b'x'; limit]).unwrap();
    assert_eq!(read_kept(&path).map(|bytes| bytes.len()), Some(limit));
    fs::write(&path, vec![b'x'; limit + 1]).unwrap();
    assert_eq!(read_kept(&path), None);
    assert_eq!(read_kept(&dir.join("missing")), None);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn failed_records_log_error_and_redacted_stderr_for_fetch_joined_reused_and_fallback() {
    let raw_stderr = b"fatal: Authentication failed for 'https://user:token@host/acme/widgets.git/'\n";
    let took = Some(Took {
        repo: PathBuf::from("/srv/acme.git"),
        lease_wait: Duration::from_millis(5),
        limit: Duration::from_secs(120),
        ran: Ok(Duration::from_millis(42)),
    });
    let failed = Outcome {
        status: Status::Exited(128),
        stdout: Vec::new(),
        stderr: raw_stderr.to_vec(),
        start: None,
        state: None,
        took: took.clone(),
        shared: None,
        failure: Some(Failure::from_stderr(raw_stderr)),
    };
    let expected_stderr = "fatal: Authentication failed for 'https://host/acme/widgets.git/'";

    for (served, event) in
        [(Served::Ran { waiters: 2 }, "fetch"), (Served::Joined, "joined"), (Served::Reused, "reused")]
    {
        let record = served_record(&failed, served);
        assert_eq!(record["event"], event, "{record}");
        assert_eq!(record["exit"], 128, "{record}");
        assert_eq!(record["error"], "auth", "{record}");
        assert_eq!(record["stderr"], expected_stderr, "{record}");
        assert!(!record.to_string().contains("user:token"), "{record}");
    }

    // Fallback when git ran but output exceeded MAX_OUTPUT copies error and stderr from `ran`.
    let ran_only = Outcome { stderr: Vec::new(), ..failed.clone() };
    let (_, fallback) = respond(
        Err(format!("the fetch wrote more than {MAX_OUTPUT} bytes of output")),
        Served::Ran { waiters: 1 },
        Some(ran_only),
        false,
    );
    assert_eq!(fallback["event"], "fallback", "{fallback}");
    assert_eq!(fallback["reason"], "output-too-large", "{fallback}");
    assert_eq!(fallback["exit"], 128, "{fallback}");
    assert_eq!(fallback["error"], "auth", "{fallback}");
    assert_eq!(fallback["stderr"], expected_stderr, "{fallback}");

    // Undelivered failed fetch keeps error and stderr on its fallback record.
    let undelivered_record = undelivered(served_record(&failed, Served::Ran { waiters: 1 }), false);
    assert_eq!(undelivered_record["event"], "fallback", "{undelivered_record}");
    assert_eq!(undelivered_record["reason"], "undelivered", "{undelivered_record}");
    assert_eq!(undelivered_record["error"], "auth", "{undelivered_record}");
    assert_eq!(undelivered_record["stderr"], expected_stderr, "{undelivered_record}");

    // Signaled fetch with no fatal/error line logs signal and error: "other" with no stderr.
    let signaled = Outcome {
        status: Status::Signaled(9),
        stderr: Vec::new(),
        failure: Some(Failure::from_stderr(b"")),
        ..failed.clone()
    };
    let sig_record = served_record(&signaled, Served::Ran { waiters: 1 });
    assert_eq!(sig_record["signal"], 9, "{sig_record}");
    assert_eq!(sig_record["error"], "other", "{sig_record}");
    assert!(sig_record.get("stderr").is_none(), "{sig_record}");

    // Exit 0 records never carry error or stderr.
    let ok = Outcome {
        status: Status::Exited(0),
        stderr: b"fatal: should not be logged on exit 0\n".to_vec(),
        failure: None,
        ..failed
    };
    for served in [Served::Ran { waiters: 1 }, Served::Joined, Served::Reused] {
        let record = served_record(&ok, served);
        assert_eq!(record["exit"], 0, "{record}");
        assert!(record.get("error").is_none(), "{record}");
        assert!(record.get("stderr").is_none(), "{record}");
    }

    // Lease records (and joiners of a lease timeout) never carry git error or stderr.
    let lease_timeout = Outcome {
        status: Status::Exited(i32::from(lease::TIMED_OUT)),
        stdout: Vec::new(),
        stderr: b"drawbar: gave up after 1s waiting for /srv/acme.git/drawbar-lease.lock\n".to_vec(),
        start: None,
        state: None,
        took: Some(Took {
            repo: PathBuf::from("/srv/acme.git"),
            lease_wait: Duration::from_secs(1),
            limit: Duration::from_secs(1),
            ran: Err("timed-out"),
        }),
        shared: None,
        failure: None,
    };
    for served in [Served::Ran { waiters: 2 }, Served::Joined] {
        let record = served_record(&lease_timeout, served);
        assert_eq!(record["exit"], 75, "{record}");
        assert!(record.get("error").is_none(), "{record}");
        assert!(record.get("stderr").is_none(), "{record}");
    }
}
