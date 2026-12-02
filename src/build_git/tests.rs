use super::*;

fn parse(args: &[&str]) -> Result<Options, String> {
    Options::parse(args.iter().map(OsString::from))
}

#[test]
fn defaults_build_the_pinned_version_with_four_jobs() {
    let options = parse(&[]).unwrap();
    assert_eq!(options.source, Source::Download("2.56.1".to_owned()));
    assert_eq!(options.jobs.get(), 4);
    assert_eq!(options.min_free_ram, 4 << 30);
    assert!(pinned("git-2.56.1.tar.xz").is_some());
}

#[test]
fn parses_every_option() {
    let digest = "AB".repeat(32);
    let options = parse(&["--version", "2.56.0", "--sha256", &digest, "-j", "8", "--min-free-ram=512M"]).unwrap();
    assert_eq!(options.source, Source::Download("2.56.0".to_owned()));
    assert_eq!(options.sha256, Some("ab".repeat(32)));
    assert_eq!(options.jobs.get(), 8);
    assert_eq!(options.min_free_ram, 512 << 20);

    let options = parse(&["--tarball=/src/git-2.56.1.tar.gz", "--jobs=2"]).unwrap();
    assert_eq!(options.source, Source::Tarball("/src/git-2.56.1.tar.gz".into()));
    assert_eq!(options.jobs.get(), 2);
    assert!(parse(&["--help"]).unwrap().help);
}

#[test]
fn rejects_bad_arguments() {
    for args in [
        &["--version", "2.56.1", "--tarball", "git-2.56.1.tar.xz"][..],
        &["--version", "../2.56"],
        &["--version"],
        &["--jobs", "0"],
        &["--jobs", "four"],
        &["--sha256", "abc"],
        &["--min-free-ram", "4X"],
        &["--tarball="],
        &["--frobnicate"],
        &["extra"],
    ] {
        assert!(parse(args).is_err(), "{args:?}");
    }
}

#[test]
fn parses_sizes_in_binary_units() {
    assert_eq!(parse_size("0"), Some(0));
    assert_eq!(parse_size("1024"), Some(1024));
    assert_eq!(parse_size("4G"), Some(4 << 30));
    assert_eq!(parse_size("4GiB"), Some(4 << 30));
    assert_eq!(parse_size("4gb"), Some(4 << 30));
    assert_eq!(parse_size("512m"), Some(512 << 20));
    assert_eq!(parse_size("2T"), Some(2 << 40));
    assert_eq!(parse_size("16K"), Some(16 << 10));
    assert_eq!(parse_size(""), None);
    assert_eq!(parse_size("G"), None);
    assert_eq!(parse_size("1.5G"), None);
    assert_eq!(parse_size("-1G"), None);
    assert_eq!(parse_size("99999999999T"), None);
}

#[test]
fn reads_mem_available() {
    let meminfo = "MemTotal:       32768000 kB\nMemFree:         1000 kB\nMemAvailable:    8388608 kB\n";
    assert_eq!(mem_available(meminfo), Some(8 << 30));
    assert_eq!(mem_available("MemTotal: 1 kB\n"), None);
    assert_eq!(mem_available("MemAvailable: lots\n"), None);
}

#[test]
fn accepts_only_release_versions() {
    for good in ["2.56.1", "2.56", "2.56.0.rc1", "2.48.1.1"] {
        assert!(valid_version(good), "{good}");
    }
    for bad in ["", "2", "2.56.1.2.3", "2.56.x", "v2.56.1", "2.56.1.rc", "2..56", "2.56/../x", "2.56.1-rc1"] {
        assert!(!valid_version(bad), "{bad}");
    }
}

#[test]
fn reads_the_version_from_a_tarball_name() {
    assert_eq!(tarball_version("git-2.56.1.tar.xz"), Some("2.56.1"));
    assert_eq!(tarball_version("git-2.56.0.rc2.tar.gz"), Some("2.56.0.rc2"));
    assert_eq!(tarball_version("git-2.56.1.tar.bz2"), None);
    assert_eq!(tarball_version("git-2.56.1.zip"), None);
    assert_eq!(tarball_version("git-manpages-2.56.1.tar.xz"), None);
}

#[test]
fn pins_well_formed_digests() {
    for (name, digest) in PINNED {
        assert!(tarball_version(name).is_some(), "{name}");
        assert_eq!(parse_digest(OsStr::new(digest)).as_deref(), Some(*digest), "{name}");
    }
}

#[test]
fn hashes_files_with_sha256() {
    let path = std::env::temp_dir().join(format!("drawbar-sha256-{}", std::process::id()));
    fs::write(&path, b"abc").unwrap();
    let digest = sha256_file(&path);
    fs::remove_file(&path).unwrap();
    assert_eq!(digest.unwrap(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
}

#[test]
fn reports_missing_helpers() {
    let prefix = std::env::temp_dir().join(format!("drawbar-helpers-{}", std::process::id()));
    let git_core = prefix.join("libexec/git-core");
    fs::create_dir_all(&git_core).unwrap();
    assert_eq!(missing_helpers(&prefix), HELPERS.to_vec());
    fs::write(git_core.join("git-fsmonitor--daemon"), b"").unwrap();
    assert_eq!(missing_helpers(&prefix), vec!["git-remote-https"]);
    fs::write(git_core.join("git-remote-https"), b"").unwrap();
    let missing = missing_helpers(&prefix);
    fs::remove_dir_all(&prefix).unwrap();
    assert!(missing.is_empty());
}
