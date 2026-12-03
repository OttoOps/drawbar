use super::*;
use std::os::unix::fs::{PermissionsExt, symlink};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let name = format!("drawbar-resolve-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
        let dir = std::env::temp_dir().canonicalize().unwrap().join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_exec(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let tmp = path.with_extension("tmp-write");
    fs::write(&tmp, body).unwrap();
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755)).unwrap();
    fs::rename(&tmp, path).unwrap();
}

fn fake_git(path: &Path, version: &str) {
    let log = probe_log(path);
    write_exec(path, &format!("#!/bin/sh\necho probe >> '{}'\necho 'git version {version}'\n", log.display()));
}

fn probe_log(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".probes");
    PathBuf::from(name)
}

fn probes(path: &Path) -> usize {
    fs::read_to_string(probe_log(path)).map_or(0, |s| s.lines().count())
}

struct Fixture {
    dir: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let fx = Self { dir: TempDir::new() };
        fake_git(&fx.system(), "2.43.0");
        write_exec(&fx.shim(), "#!/bin/sh\nexit 99\n");
        fx
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    fn system(&self) -> PathBuf {
        self.at("usr/bin/git")
    }

    fn shim(&self) -> PathBuf {
        self.at("bin/drawbar")
    }

    fn opt_git(&self, version: &str) -> PathBuf {
        let path = self.at(&format!("opt/git-{version}/bin/git"));
        fake_git(&path, version);
        path
    }

    fn resolver(&self) -> Resolver {
        Resolver {
            real_git: None,
            legacy_real_git: None,
            opt_root: Some(self.at("opt")),
            system_git: self.system(),
            cache_file: Some(self.at("cache/drawbar/real-git.cache")),
            self_exe: Some(self.shim()),
            depth: 0,
        }
    }
}

fn rejection_of(err: &ResolveError, path: &Path) -> Rejection {
    let ResolveError::NotFound { rejected } = err else { panic!("unexpected error {err}") };
    rejected.iter().find(|r| r.path == path).map(|r| r.reason.clone()).unwrap()
}

#[test]
fn parses_versions() {
    assert_eq!(GitVersion::from_version_output("git version 2.56.1\n"), Some(GitVersion::new(2, 56, 1)));
    assert_eq!(GitVersion::from_version_output("git version 2.39.3 (Apple Git-146)"), Some(GitVersion::new(2, 39, 3)));
    assert_eq!(GitVersion::from_version_output("git version 2.45.0.windows.1"), Some(GitVersion::new(2, 45, 0)));
    assert_eq!(GitVersion::from_version_output("git version 2.56.0-rc1"), Some(GitVersion::new(2, 56, 0)));
    assert_eq!(GitVersion::from_version_output("git version 3.0"), Some(GitVersion::new(3, 0, 0)));
    assert_eq!(GitVersion::from_version_output("drawbar 0.1.0"), None);
    assert_eq!(GitVersion::from_version_output("git version two"), None);
}

#[test]
fn depth_guard() {
    assert_eq!(parse_depth(None), 0);
    assert_eq!(parse_depth(Some(OsStr::new("7"))), 7);
    assert_eq!(parse_depth(Some(OsStr::new("junk"))), 0);
    assert!(check_depth(MAX_DEPTH - 1).is_ok());
    assert_eq!(check_depth(MAX_DEPTH), Err(ResolveError::DepthExceeded { depth: MAX_DEPTH }));
    assert_eq!(child_depth(3), 4);
    assert_eq!(child_depth(u32::MAX), u32::MAX);
}

#[test]
fn refuses_at_depth_limit_without_probing() {
    let fx = Fixture::new();
    let mut r = fx.resolver();
    r.depth = MAX_DEPTH;
    assert_eq!(r.resolve(), Err(ResolveError::DepthExceeded { depth: MAX_DEPTH }));
    r.depth = MAX_DEPTH + 3;
    assert!(matches!(r.resolve(), Err(ResolveError::DepthExceeded { .. })));
    assert_eq!(probes(&fx.system()), 0);
    r.depth = MAX_DEPTH - 1;
    assert_eq!(r.resolve().unwrap().path, fx.system());
}

#[test]
fn resolution_order() {
    let fx = Fixture::new();
    let override_git = fx.at("override/git");
    let legacy_git = fx.at("legacy/git");
    fake_git(&override_git, "2.50.0");
    fake_git(&legacy_git, "2.49.0");
    let preferred = fx.opt_git("2.56.0");
    let other = fx.opt_git("2.55.1");
    let mut r = fx.resolver();
    r.cache_file = None;
    r.real_git = Some(override_git.clone());
    r.legacy_real_git = Some(legacy_git.clone());

    assert_eq!(r.resolve().unwrap(), RealGit { path: override_git, version: GitVersion::new(2, 50, 0) });
    r.real_git = None;
    assert_eq!(r.resolve().unwrap().path, legacy_git);
    r.legacy_real_git = None;
    assert_eq!(r.resolve().unwrap().path, preferred);
    fs::remove_dir_all(fx.at("opt/git-2.56.0")).unwrap();
    assert_eq!(r.resolve().unwrap().path, other);
    fs::remove_dir_all(fx.at("opt")).unwrap();
    assert_eq!(r.resolve().unwrap(), RealGit { path: fx.system(), version: GitVersion::new(2, 43, 0) });
}

#[test]
fn picks_highest_version_not_lexical() {
    let fx = Fixture::new();
    fx.opt_git("2.56.9");
    let newest = fx.opt_git("2.56.10");
    fx.opt_git("2.56.2");
    fx.opt_git("2.57.0");
    fs::create_dir_all(fx.at("opt/git-src")).unwrap();
    fs::create_dir_all(fx.at("opt/node-2.99.0")).unwrap();
    let r = fx.resolver();
    assert_eq!(r.resolve().unwrap().path, newest);

    let fx = Fixture::new();
    fx.opt_git("2.9.5");
    let newest = fx.opt_git("2.10.1");
    fx.opt_git("1.99.0");
    assert_eq!(fx.resolver().resolve().unwrap().path, newest);
}

#[test]
fn candidate_list_puts_preferred_series_first() {
    let fx = Fixture::new();
    for v in ["2.55.0", "2.56.1", "2.57.0", "2.56.3"] {
        fx.opt_git(v);
    }
    let names: Vec<String> = fx
        .resolver()
        .candidates()
        .iter()
        .map(|p| p.strip_prefix(fx.dir.path()).unwrap().display().to_string())
        .collect();
    assert_eq!(
        names,
        [
            "opt/git-2.56.3/bin/git",
            "opt/git-2.56.1/bin/git",
            "opt/git-2.57.0/bin/git",
            "opt/git-2.55.0/bin/git",
            "usr/bin/git",
        ]
    );
}

#[test]
fn falls_through_unusable_candidates() {
    let fx = Fixture::new();
    fs::create_dir_all(fx.at("opt/git-2.56.4/bin")).unwrap();
    let not_exec = fx.at("opt/git-2.56.3/bin/git");
    fs::create_dir_all(not_exec.parent().unwrap()).unwrap();
    fs::write(&not_exec, "#!/bin/sh\necho 'git version 2.56.3'\n").unwrap();
    let broken = fx.at("opt/git-2.56.2/bin/git");
    write_exec(&broken, "#!/bin/sh\necho 'not git'\n");
    let failing = fx.at("opt/git-2.56.1/bin/git");
    write_exec(&failing, "#!/bin/sh\necho 'git version 2.56.1'\nexit 1\n");
    let mut r = fx.resolver();
    r.real_git = Some(PathBuf::from("relative/git"));

    assert_eq!(r.resolve().unwrap().path, fx.system());

    fs::remove_file(fx.system()).unwrap();
    let err = r.resolve().unwrap_err();
    assert_eq!(rejection_of(&err, Path::new("relative/git")), Rejection::NotAbsolute);
    assert_eq!(rejection_of(&err, &fx.at("opt/git-2.56.4/bin/git")), Rejection::Missing);
    assert_eq!(rejection_of(&err, &not_exec), Rejection::NotExecutable);
    assert!(matches!(rejection_of(&err, &broken), Rejection::ProbeFailed(_)));
    assert!(matches!(rejection_of(&err, &failing), Rejection::ProbeFailed(_)));
    assert_eq!(rejection_of(&err, &fx.system()), Rejection::Missing);
}

fn override_loop(err: &ResolveError) -> (&'static str, &Path, &Rejection) {
    let ResolveError::OverrideLoops { var, path, reason } = err else { panic!("unexpected error {err}") };
    (var, path, reason)
}

fn self_links(fx: &Fixture) -> [PathBuf; 3] {
    let link = fx.at("links/git");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    symlink(fx.shim(), &link).unwrap();
    let hard = fx.at("links/hard-git");
    fs::hard_link(fx.shim(), &hard).unwrap();
    [fx.shim(), link, hard]
}

fn marked_copy(fx: &Fixture, path: &Path) {
    let mut body = b"#!/bin/sh\necho ran >> '".to_vec();
    body.extend_from_slice(fx.at("copy/ran").as_os_str().as_bytes());
    body.extend_from_slice(b"'\necho 'git version 2.56.0'\nexit 0\n# ");
    body.extend(std::iter::repeat_n(b'x', SCAN_CHUNK - 7));
    body.extend_from_slice(&SELF_MARKER);
    body.push(b'\n');
    write_exec(path, "");
    fs::write(path, body).unwrap();
}

#[test]
fn skips_self_by_path_symlink_and_hardlink() {
    let fx = Fixture::new();
    let mut r = fx.resolver();
    r.cache_file = None;

    for candidate in self_links(&fx) {
        r.system_git = candidate.clone();
        assert_eq!(rejection_of(&r.resolve().unwrap_err(), &candidate), Rejection::IsSelf);
    }
    let in_opt = fx.at("opt/git-2.56.0/bin/git");
    fs::create_dir_all(in_opt.parent().unwrap()).unwrap();
    symlink(fx.shim(), &in_opt).unwrap();
    r.system_git = fx.system();
    assert_eq!(r.resolve().unwrap().path, fx.system());
}

#[test]
fn override_naming_self_fails_fast() {
    let fx = Fixture::new();
    let mut r = fx.resolver();

    for candidate in self_links(&fx) {
        r.real_git = Some(candidate.clone());
        let err = r.resolve().unwrap_err();
        assert_eq!(override_loop(&err), (REAL_GIT_ENV, candidate.as_path(), &Rejection::IsSelf));
        r.real_git = None;
        r.legacy_real_git = Some(candidate.clone());
        let err = r.resolve().unwrap_err();
        assert_eq!(override_loop(&err), (LEGACY_REAL_GIT_ENV, candidate.as_path(), &Rejection::IsSelf));
        r.legacy_real_git = None;
    }
    assert_eq!(probes(&fx.system()), 0);
    assert!(!fx.at("cache/drawbar/real-git.cache").exists());
}

#[test]
fn skips_copy_carrying_self_marker_without_running_it() {
    let fx = Fixture::new();
    let copy = fx.at("opt/git-2.56.0/bin/git");
    marked_copy(&fx, &copy);
    let mut r = fx.resolver();

    assert_eq!(r.resolve().unwrap().path, fx.system());
    r.system_git = fx.at("missing/git");
    assert_eq!(rejection_of(&r.resolve().unwrap_err(), &copy), Rejection::ShimCopy);
    assert!(!fx.at("copy/ran").exists());
}

#[test]
fn override_naming_a_marked_copy_fails_fast_without_running_it() {
    let fx = Fixture::new();
    let copy = fx.at("copy/git");
    marked_copy(&fx, &copy);
    let mut r = fx.resolver();
    r.real_git = Some(copy.clone());

    let err = r.resolve().unwrap_err();
    assert_eq!(override_loop(&err), (REAL_GIT_ENV, copy.as_path(), &Rejection::ShimCopy));
    assert!(!fx.at("copy/ran").exists());
}

#[test]
fn rejects_copy_of_this_binary() {
    let fx = Fixture::new();
    let copy = fx.at("copy/git");
    fs::create_dir_all(copy.parent().unwrap()).unwrap();
    fs::copy(std::env::current_exe().unwrap(), &copy).unwrap();
    let mut r = fx.resolver();
    r.cache_file = None;
    r.legacy_real_git = Some(copy.clone());

    let err = r.resolve().unwrap_err();
    assert_eq!(override_loop(&err), (LEGACY_REAL_GIT_ENV, copy.as_path(), &Rejection::ShimCopy));
    r.legacy_real_git = None;
    r.system_git = copy.clone();
    assert_eq!(rejection_of(&r.resolve().unwrap_err(), &copy), Rejection::ShimCopy);
}

#[test]
fn rejects_wrapper_that_reenters_drawbar() {
    let fx = Fixture::new();
    let wrapper = fx.at("wrap/git");
    write_exec(
        &wrapper,
        &format!(
            "#!/bin/sh\nif [ \"${{{DEPTH_ENV}:-0}}\" -ge {MAX_DEPTH} ]; then exit 3; fi\necho 'git version 2.56.0'\n"
        ),
    );
    let mut r = fx.resolver();
    r.real_git = Some(wrapper.clone());
    r.system_git = fx.at("missing/git");
    assert!(matches!(rejection_of(&r.resolve().unwrap_err(), &wrapper), Rejection::ProbeFailed(_)));
}

#[test]
fn probe_gives_up_on_a_hung_candidate() {
    let fx = Fixture::new();
    let hung = fx.at("hung/git");
    write_exec(&hung, "#!/bin/sh\nexec sleep 30\n");
    let mut r = fx.resolver();
    r.real_git = Some(hung.clone());
    let started = Instant::now();
    assert_eq!(r.resolve().unwrap().path, fx.system());
    assert!(started.elapsed() < PROBE_TIMEOUT + Duration::from_secs(2));
}

#[test]
fn probe_caps_a_candidate_that_floods_stdout() {
    let fx = Fixture::new();
    let flood = fx.at("flood/git");
    write_exec(&flood, "#!/bin/sh\nwhile :; do echo 'git version 2.56.0'; done\n");
    let mut r = fx.resolver();
    r.real_git = Some(flood.clone());
    r.system_git = fx.at("missing/git");
    let reason = rejection_of(&r.resolve().unwrap_err(), &flood);
    assert!(matches!(&reason, Rejection::ProbeFailed(why) if why.contains("more than")), "{reason}");
}

#[test]
fn warm_cache_does_not_probe() {
    let fx = Fixture::new();
    let git = fx.opt_git("2.56.0");
    let r = fx.resolver();
    let first = r.resolve().unwrap();
    assert_eq!(probes(&git), 1);
    for _ in 0..3 {
        assert_eq!(r.resolve().unwrap(), first);
    }
    assert_eq!(probes(&git), 1);
    let text = fs::read_to_string(r.cache_file.as_ref().unwrap()).unwrap();
    assert!(text.starts_with(CACHE_HEADER));
}

#[test]
fn cache_invalidates_on_target_change() {
    let fx = Fixture::new();
    let git = fx.opt_git("2.56.0");
    let r = fx.resolver();
    r.resolve().unwrap();
    fake_git(&git, "2.56.10");
    assert_eq!(r.resolve().unwrap().version, GitVersion::new(2, 56, 10));
    assert_eq!(probes(&git), 2);

    let replacement = fx.at("staging/git");
    fs::create_dir_all(replacement.parent().unwrap()).unwrap();
    fs::copy(&git, &replacement).unwrap();
    fs::rename(&replacement, &git).unwrap();
    r.resolve().unwrap();
    assert_eq!(probes(&git), 3);
    r.resolve().unwrap();
    assert_eq!(probes(&git), 3);
}

#[test]
fn cache_invalidates_when_target_disappears() {
    let fx = Fixture::new();
    fx.opt_git("2.56.0");
    let r = fx.resolver();
    r.resolve().unwrap();
    fs::remove_file(fx.at("opt/git-2.56.0/bin/git")).unwrap();
    assert_eq!(r.resolve().unwrap().path, fx.system());
}

#[test]
fn cache_invalidates_when_a_new_build_lands() {
    let fx = Fixture::new();
    fs::create_dir_all(fx.at("opt")).unwrap();
    let r = fx.resolver();
    assert_eq!(r.resolve().unwrap().path, fx.system());
    let opt = fx.at("opt");
    let before = dir_stamp(&opt);
    let mut newer = fx.opt_git("2.56.1");
    while dir_stamp(&opt) == before {
        fs::remove_dir_all(fx.at("opt/git-2.56.1")).unwrap();
        newer = fx.opt_git("2.56.1");
    }
    assert_eq!(r.resolve().unwrap().path, newer);
}

#[test]
fn cache_invalidates_when_a_skipped_override_appears() {
    let fx = Fixture::new();
    let override_git = fx.at("override/git");
    let mut r = fx.resolver();
    r.real_git = Some(override_git.clone());
    assert_eq!(r.resolve().unwrap().path, fx.system());
    assert_eq!(r.resolve().unwrap().path, fx.system());
    assert_eq!(probes(&fx.system()), 1);
    fake_git(&override_git, "2.50.0");
    assert_eq!(r.resolve().unwrap().path, override_git);
}

#[test]
fn failed_probe_ahead_of_the_winner_is_never_cached() {
    let fx = Fixture::new();
    let wrapper = fx.at("override/git");
    let target = fx.at("override/real-git");
    write_exec(&wrapper, &format!("#!/bin/sh\nexec '{}' \"$@\"\n", target.display()));
    let mut r = fx.resolver();
    r.real_git = Some(wrapper.clone());
    assert_eq!(r.resolve().unwrap().path, fx.system());
    assert!(!r.cache_file.as_ref().unwrap().exists());
    fake_git(&target, "2.50.0");
    assert_eq!(r.resolve().unwrap().path, wrapper);
}

#[test]
fn cache_invalidates_when_a_build_finishes_inside_an_existing_dir() {
    let fx = Fixture::new();
    fs::create_dir_all(fx.at("opt/git-2.56.4")).unwrap();
    let r = fx.resolver();
    assert_eq!(r.resolve().unwrap().path, fx.system());
    let opt = dir_stamp(&fx.at("opt"));
    let built = fx.opt_git("2.56.4");
    assert_eq!(dir_stamp(&fx.at("opt")), opt);
    assert_eq!(r.resolve().unwrap().path, built);
}

#[test]
fn cache_invalidates_when_target_loses_execute_bit() {
    let fx = Fixture::new();
    let git = fx.opt_git("2.56.0");
    let r = fx.resolver();
    assert_eq!(r.resolve().unwrap().path, git);
    fs::set_permissions(&git, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(r.resolve().unwrap().path, fx.system());
    fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(r.resolve().unwrap().path, git);
}

#[test]
fn cache_invalidates_on_env_override() {
    let fx = Fixture::new();
    let override_git = fx.at("override/git");
    fake_git(&override_git, "2.50.0");
    let mut r = fx.resolver();
    assert_eq!(r.resolve().unwrap().path, fx.system());
    assert_eq!(probes(&fx.system()), 1);

    r.real_git = Some(override_git.clone());
    assert_eq!(r.resolve().unwrap().path, override_git);
    assert_eq!(r.resolve().unwrap().path, override_git);
    assert_eq!(probes(&override_git), 1);

    let other = fx.at("override2/git");
    fake_git(&other, "2.51.0");
    r.real_git = Some(other.clone());
    assert_eq!(r.resolve().unwrap().path, other);

    r.real_git = None;
    r.legacy_real_git = Some(override_git.clone());
    assert_eq!(r.resolve().unwrap().path, override_git);
    assert_eq!(probes(&override_git), 2);

    r.legacy_real_git = None;
    assert_eq!(r.resolve().unwrap().path, fx.system());
    assert_eq!(probes(&fx.system()), 2);
}

#[test]
fn corrupt_cache_falls_back_to_probe_and_is_rewritten() {
    let fx = Fixture::new();
    let r = fx.resolver();
    let cache = r.cache_file.clone().unwrap();
    let good = {
        r.resolve().unwrap();
        fs::read_to_string(&cache).unwrap()
    };
    let corruptions = [
        String::new(),
        "garbage\n".to_owned(),
        good.replace(CACHE_HEADER, "drawbar-real-git-cache 1"),
        good.lines().take(4).collect::<Vec<_>>().join("\n"),
        good.replace("path ", "path zz"),
        good.replace("version 2 43 0", "version 2 x 0"),
        good.replace("\ntarget ", "\ntarget 1 "),
        format!("{good}skip 2f -\n"),
        good.replace("end\n", ""),
        good.replace("end\n", "skip 2f -\n"),
    ];
    for (i, bad) in corruptions.iter().enumerate() {
        fs::write(&cache, bad).unwrap();
        assert_eq!(r.resolve().unwrap().path, fx.system(), "corruption {i}");
        assert_eq!(probes(&fx.system()), i + 2, "corruption {i} was not re-probed");
        assert_eq!(fs::read_to_string(&cache).unwrap(), good, "corruption {i} was not rewritten");
    }
}

#[test]
fn unreadable_or_unwritable_cache_never_fails_resolution() {
    let fx = Fixture::new();
    let mut r = fx.resolver();
    let cache = r.cache_file.clone().unwrap();
    fs::create_dir_all(&cache).unwrap();
    assert_eq!(r.resolve().unwrap().path, fx.system());
    assert_eq!(r.resolve().unwrap().path, fx.system());
    assert_eq!(probes(&fx.system()), 2);

    fs::write(fx.at("blocker"), "").unwrap();
    r.cache_file = Some(fx.at("blocker/drawbar/real-git.cache"));
    assert_eq!(r.resolve().unwrap().path, fx.system());
}

#[test]
fn cache_write_is_atomic_and_leaves_no_temp_files() {
    let fx = Fixture::new();
    let r = fx.resolver();
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let r = r.clone();
            std::thread::spawn(move || r.resolve().unwrap())
        })
        .collect();
    for t in threads {
        assert_eq!(t.join().unwrap().path, fx.system());
    }
    let dir = fx.at("cache/drawbar");
    let names: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names, [OsString::from("real-git.cache")]);
    assert!(CacheEntry::parse(&fs::read_to_string(dir.join("real-git.cache")).unwrap()).is_some());
}

#[test]
fn cache_round_trips_non_utf8_paths() {
    let entry = CacheEntry {
        path: PathBuf::from(OsString::from_vec(b"/opt/g\xffit/bin/git".to_vec())),
        version: GitVersion::new(2, 56, 1),
        target: FileId {
            dev: u64::MAX,
            ino: 42,
            size: 7,
            mode: 0o100_755,
            mtime: Stamp { secs: -1, nanos: 999_999_999 },
        },
        real_git: Some(PathBuf::from("/a b/git\n")),
        legacy_real_git: None,
        opt_root: Some(PathBuf::from("/home/acme/.local/opt")),
        opt_stamp: None,
        system_git: PathBuf::from(SYSTEM_GIT),
        skipped: vec![
            (PathBuf::from("/missing/git"), None),
            (
                PathBuf::from("/opt/x/git"),
                Some(FileId { dev: 1, ino: 2, size: 3, mode: 4, mtime: Stamp { secs: 5, nanos: 6 } }),
            ),
        ],
    };
    assert_eq!(CacheEntry::parse(&entry.render()), Some(entry));
}

#[test]
fn marker_search_spans_chunk_boundaries() {
    let fx = Fixture::new();
    for offset in [0, 1, SCAN_CHUNK - 20, SCAN_CHUNK - 1, SCAN_CHUNK, 3 * SCAN_CHUNK + 5] {
        let path = fx.at(&format!("scan/{offset}"));
        let mut body = vec![0u8; offset];
        body.extend_from_slice(&SELF_MARKER);
        body.extend_from_slice(&[0u8; 9]);
        write_exec(&path, "");
        fs::write(&path, &body).unwrap();
        assert!(carries_marker(&path).unwrap(), "marker at {offset} missed");
        body.truncate(offset + SELF_MARKER.len() - 1);
        fs::write(&path, &body).unwrap();
        assert!(!carries_marker(&path).unwrap(), "partial marker at {offset} matched");
    }
}

fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
    let map: Vec<(String, OsString)> = pairs.iter().map(|(k, v)| ((*k).to_owned(), OsString::from(v))).collect();
    move |name| map.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
}

#[test]
fn from_lookup_reads_env() {
    let r = Resolver::from_lookup(lookup(&[
        ("HOME", "/home/acme"),
        ("XDG_CACHE_HOME", "/var/cache/acme"),
        (REAL_GIT_ENV, "/opt/acme/git"),
        (LEGACY_REAL_GIT_ENV, "/opt/legacy/git"),
        (DEPTH_ENV, "4"),
    ]));
    assert_eq!(r.real_git.as_deref(), Some(Path::new("/opt/acme/git")));
    assert_eq!(r.legacy_real_git.as_deref(), Some(Path::new("/opt/legacy/git")));
    assert_eq!(r.opt_root.as_deref(), Some(Path::new("/home/acme/.local/opt")));
    assert_eq!(r.cache_file.as_deref(), Some(Path::new("/var/cache/acme/drawbar/real-git.cache")));
    assert_eq!(r.system_git, Path::new(SYSTEM_GIT));
    assert_eq!(r.self_exe, None);
    assert_eq!(r.depth, 4);
}

#[test]
fn from_lookup_falls_back_to_home_cache_and_ignores_empty_or_relative() {
    let r = Resolver::from_lookup(lookup(&[
        ("HOME", "/home/acme"),
        ("XDG_CACHE_HOME", "relative/cache"),
        (REAL_GIT_ENV, ""),
    ]));
    assert_eq!(r.real_git, None);
    assert_eq!(r.cache_file.as_deref(), Some(Path::new("/home/acme/.cache/drawbar/real-git.cache")));

    let r = Resolver::from_lookup(lookup(&[("XDG_CACHE_HOME", "")]));
    assert_eq!(r.opt_root, None);
    assert_eq!(r.cache_file, None);
    assert_eq!(r.candidates(), [PathBuf::from(SYSTEM_GIT)]);
}

#[test]
fn cache_state_reports_without_probing_or_writing() {
    let fx = Fixture::new();
    let r = fx.resolver();
    let file = r.cache_file.clone().unwrap();
    assert_eq!(Resolver { cache_file: None, ..r.clone() }.cache_state(), CacheState::Disabled);
    assert_eq!(r.cache_state(), CacheState::Missing);
    assert!(!file.exists());

    let found = r.resolve().unwrap();
    let probed = probes(&fx.system());
    assert_eq!(r.cache_state(), CacheState::Fresh(found));
    assert_eq!(probes(&fx.system()), probed);

    fake_git(&fx.system(), "2.43.1");
    assert_eq!(r.cache_state(), CacheState::Stale);
    fs::write(&file, "junk").unwrap();
    assert_eq!(r.cache_state(), CacheState::Stale);
    assert_eq!(fs::read_to_string(&file).unwrap(), "junk");
}

#[test]
fn recognizes_drawbar_binaries_by_marker() {
    let fx = Fixture::new();
    let copy = fx.at("bin/copy");
    let mut bytes = b"#!/bin/sh\n".to_vec();
    bytes.extend_from_slice(&SELF_MARKER);
    fs::write(&copy, bytes).unwrap();
    assert!(!is_drawbar_binary(&copy));
    fs::set_permissions(&copy, fs::Permissions::from_mode(0o755)).unwrap();
    symlink(&copy, fx.at("bin/link")).unwrap();
    assert!(is_drawbar_binary(&copy));
    assert!(is_drawbar_binary(&fx.at("bin/link")));
    assert!(!is_drawbar_binary(&fx.system()));
    assert!(!is_drawbar_binary(&fx.at("bin")));
    assert!(!is_drawbar_binary(&fx.at("bin/missing")));
}

#[test]
fn probe_drains_stderr_so_a_noisy_git_still_answers() {
    let dir = TempDir::new();
    let git = dir.path().join("git");
    write_exec(&git, "#!/bin/sh\nhead -c 300000 /dev/zero >&2\necho 'git version 2.56.1'\n");
    assert_eq!(probe(&git), Ok(GitVersion::new(2, 56, 1)));
}

#[test]
fn probe_failure_carries_the_first_stderr_line() {
    let dir = TempDir::new();
    let git = dir.path().join("git");
    write_exec(&git, "#!/bin/sh\necho 'fatal: bad config line 1 in file /srv/acme/.gitconfig' >&2\nexit 128\n");
    let Err(Rejection::ProbeFailed(why)) = probe(&git) else { panic!("probe passed") };
    assert!(why.ends_with(": fatal: bad config line 1 in file /srv/acme/.gitconfig"), "{why}");
}
