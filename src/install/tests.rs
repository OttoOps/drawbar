use super::*;

fn parse(args: &[&str]) -> Result<Options, String> {
    Options::parse(args.iter().map(OsString::from))
}

#[test]
fn parses_install_flags() {
    assert_eq!(parse(&[]).unwrap(), Options::default());
    let options = parse(&["--force", "--adopt-legacy", "-h"]).unwrap();
    assert!(options.force && options.adopt_legacy && options.help);
    for bad in [&["--forc"][..], &["--force=yes"], &["git"]] {
        assert!(parse(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn parses_uninstall_flags() {
    let parse = |args: &[&str]| parse_uninstall(args.iter().map(OsString::from));
    assert_eq!(parse(&[]), Ok(false));
    assert_eq!(parse(&["--help"]), Ok(true));
    assert!(parse(&["--force"]).is_err());
}

#[test]
fn global_config_follows_gits_choice() {
    let root =
        std::env::temp_dir().canonicalize().unwrap().join(format!("drawbar-install-unit-{}", std::process::id()));
    let home = root.join("home");
    let xdg = root.join("xdg");
    fs::create_dir_all(xdg.join("git")).unwrap();
    fs::create_dir_all(&home).unwrap();
    let lookup = |pairs: &'static [(&'static str, &'static str)], xdg: &Path| {
        let xdg = xdg.as_os_str().to_owned();
        move |name: &str| {
            if name == "XDG_CONFIG_HOME" {
                return Some(xdg.clone());
            }
            pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| OsString::from(v))
        }
    };

    assert_eq!(global_config(lookup(&[], &xdg), &home).unwrap(), home.join(".gitconfig"));
    fs::write(xdg.join("git/config"), "").unwrap();
    assert_eq!(global_config(lookup(&[], &xdg), &home).unwrap(), xdg.join("git/config"));
    fs::write(home.join(".gitconfig"), "").unwrap();
    assert_eq!(global_config(lookup(&[], &xdg), &home).unwrap(), home.join(".gitconfig"));
    assert_eq!(
        global_config(lookup(&[("GIT_CONFIG_GLOBAL", "/etc/acme/gitconfig")], &xdg), &home).unwrap(),
        PathBuf::from("/etc/acme/gitconfig")
    );
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn marker_round_trips() {
    for (created, newline) in [(true, false), (false, true), (false, false), (true, true)] {
        let marker = Marker { config: PathBuf::from("/home/acme/.gitconfig"), created, newline };
        assert_eq!(Marker::parse(&marker.render()), Some(marker));
    }
    let odd = Marker { config: PathBuf::from(OsString::from_vec(b"/home/caf\xff/a\nb".to_vec())), ..marker() };
    assert_eq!(Marker::parse(&odd.render()), Some(odd));
}

#[test]
fn rejects_bad_markers() {
    for raw in [
        &b""[..],
        b"drawbar-gitconfig 2\ncreated newline\n/x",
        b"drawbar-gitconfig 1\nmade newline\n/x",
        b"drawbar-gitconfig 1\ncreated newline\nrelative/path",
        b"drawbar-gitconfig 1\ncreated newline",
    ] {
        assert_eq!(Marker::parse(raw), None, "{:?}", String::from_utf8_lossy(raw));
    }
}

fn marker() -> Marker {
    Marker { config: PathBuf::from("/home/acme/.gitconfig"), created: false, newline: false }
}

#[test]
fn strips_only_a_trailing_block() {
    let block = std::str::from_utf8(REF_FORMAT_BLOCK).unwrap();
    let plain = format!("[user]\n\tname = Acme\n{block}");
    assert_eq!(strip_block(plain.as_bytes(), &marker()), Some(&b"[user]\n\tname = Acme\n"[..]));

    let newline = Marker { newline: true, ..marker() };
    let joined = format!("[user]\n\tname = Acme\n{block}");
    assert_eq!(strip_block(joined.as_bytes(), &newline), Some(&b"[user]\n\tname = Acme"[..]));

    let extended = format!("{block}\tdefaultBranch = main\n");
    assert_eq!(strip_block(extended.as_bytes(), &marker()), None);
}
