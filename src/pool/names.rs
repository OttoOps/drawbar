//! The names the pool gives sandboxes in boat, which the reaper also reads to find the ones the
//! state does not know.

/// Prefix of an agent sandbox: `pool-any-<shape>-<NN>`.
pub const AGENT_PREFIX: &str = "pool-any-";
/// Prefix of a cargo-lane slot: `pool-cargo-<owner>--<repo>-<NN>`, as [`cargo_repo`] writes it.
pub const CARGO_PREFIX: &str = "pool-cargo-";
/// Prefixes of the sandboxes cargo-lane creates for one run, one mutants shard or one golden
/// build: `<prefix><repo>-<secs>-<pid>`, and a shard's number after that.
pub const ONE_SHOT_PREFIXES: [&str; 3] = ["cargo-lane-run-", "cargo-lane-mutants-", "cargo-lane-golden-"];

/// What a sandbox's name says about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Named {
    /// An agent sandbox of a shape.
    Agent {
        /// The shape's id.
        shape: String,
        /// Its number within the shape.
        number: u32,
    },
    /// A cargo-lane slot.
    Cargo {
        /// What the name holds of the repository: [`cargo_repo`] of its slug, or the repository
        /// alone in a name cargo-lane's own pool gave.
        repo: String,
        /// The slot's number.
        slot: u32,
    },
    /// A sandbox cargo-lane created for one run, one mutants shard or one golden build.
    OneShot,
}

/// The name of agent sandbox `number` of `shape`.
#[must_use]
pub fn agent(shape: &str, number: u32) -> String {
    format!("{AGENT_PREFIX}{shape}-{number:02}")
}

/// The name of slot `slot` of the repository `slug` names.
#[must_use]
pub fn cargo(slug: &str, slot: u32) -> String {
    format!("{CARGO_PREFIX}{}-{slot:02}", cargo_repo(slug))
}

/// What a slot's name holds of `OWNER/REPO`, which GitHub matches without case: the slug in
/// lowercase, with `-` starting an escape (`--` for `/`, `-d` for `-`, `-p` for `.`, `-u` for `_`,
/// `-xHH` for any other byte), so no two slugs share a name: `acme/foo-bar` is `acme--foo-dbar`
/// and `acme-foo/bar` is `acme-dfoo--bar`.
#[must_use]
pub fn cargo_repo(slug: &str) -> String {
    slug.to_ascii_lowercase()
        .bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'0'..=b'9' => char::from(b).to_string(),
            b'/' => "--".to_owned(),
            b'-' => "-d".to_owned(),
            b'.' => "-p".to_owned(),
            b'_' => "-u".to_owned(),
            other => format!("-x{other:02x}"),
        })
        .collect()
}

/// Whether `s` is a plain name: letters, digits, `.`, `_` and `-` only, and not `.` or `..`.
#[must_use]
pub fn plain(s: &str) -> bool {
    !s.is_empty() && s != "." && s != ".." && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// What `name` says, or `None` when the pool did not make it.
#[must_use]
pub fn parse(name: &str) -> Option<Named> {
    let numbered = |rest: &str| {
        let (head, number) = rest.rsplit_once('-')?;
        let ok = number.len() >= 2 && number.bytes().all(|b| b.is_ascii_digit());
        ok.then(|| Some((head.to_owned(), number.parse::<u32>().ok()?)))?
    };
    if let Some(rest) = name.strip_prefix(CARGO_PREFIX) {
        let (repo, slot) = numbered(rest)?;
        return plain(&repo).then_some(Named::Cargo { repo, slot });
    }
    if let Some(rest) = name.strip_prefix(AGENT_PREFIX) {
        let (shape, number) = numbered(rest)?;
        return plain(&shape).then_some(Named::Agent { shape, number });
    }
    let rest = ONE_SHOT_PREFIXES.iter().find_map(|prefix| name.strip_prefix(prefix))?;
    let mut parts = rest.rsplitn(3, '-');
    let (pid, secs, repo) = (parts.next()?, parts.next()?, parts.next()?);
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    (digits(pid) && digits(secs) && plain(repo)).then_some(Named::OneShot)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        assert_eq!(cargo("acme/widgets", 3), "pool-cargo-acme--widgets-03");
        assert_eq!(cargo("acme/foo-bar", 1), "pool-cargo-acme--foo-dbar-01");
        assert_eq!(cargo("acme-foo/bar", 1), "pool-cargo-acme-dfoo--bar-01");
        assert_eq!(cargo("Acme/Widgets", 1), cargo("acme/widgets", 1));
        assert_eq!(parse(&cargo("acme/widgets", 3)), Some(Named::Cargo { repo: "acme--widgets".into(), slot: 3 }));
        assert_eq!(parse("pool-cargo-widgets-03"), Some(Named::Cargo { repo: "widgets".into(), slot: 3 }));
        assert_eq!(parse("pool-cargo-my-widgets-112"), Some(Named::Cargo { repo: "my-widgets".into(), slot: 112 }));
        assert_eq!(agent("abcd1234", 1), "pool-any-abcd1234-01");
        assert_eq!(parse("pool-any-abcd1234-01"), Some(Named::Agent { shape: "abcd1234".into(), number: 1 }));
        assert_eq!(parse("cargo-lane-run-widgets-1796378400-4242"), Some(Named::OneShot));
        assert_eq!(parse("cargo-lane-mutants-widgets-1796378400-4242-3"), Some(Named::OneShot));
        assert_eq!(parse("cargo-lane-golden-widgets-1796378400-4242"), Some(Named::OneShot));
    }

    fn decode(encoded: &str) -> String {
        let mut out = String::new();
        let mut chars = encoded.chars();
        while let Some(c) = chars.next() {
            if c != '-' {
                out.push(c);
                continue;
            }
            match chars.next().unwrap() {
                '-' => out.push('/'),
                'd' => out.push('-'),
                'p' => out.push('.'),
                'u' => out.push('_'),
                'x' => {
                    let hex: String = chars.by_ref().take(2).collect();
                    out.push(char::from(u8::from_str_radix(&hex, 16).unwrap()));
                }
                other => panic!("no escape -{other}"),
            }
        }
        out
    }

    #[test]
    fn slot_names_decode_to_one_slug_each() {
        for slug in [
            "acme/widgets",
            "acme/foo-bar",
            "acme-foo/bar",
            "a-/b",
            "a/-b",
            "a.b/c_d",
            "a_b/c.d",
            "abcdefghij-klmnopqrst/uvwxyzabcdef",
            "abcdefghij/klmnopqrst-uvwxyzabcdef",
            "a+b/c",
        ] {
            let encoded = cargo_repo(slug);
            assert!(encoded.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'), "{encoded}");
            assert_eq!(decode(&encoded), slug, "{encoded}");
        }
    }

    #[test]
    fn other_names_are_not_the_pools() {
        for name in [
            "",
            "pool-cargo-widgets-3",
            "pool-cargo--01",
            "pool-cargo-..-01",
            "pool-cargo-wid/gets-01",
            "pool-any-abcd-x1",
            "golden-widgets",
            "cargo-lane-run-widgets-17963784x0-4242",
            "cargo-lane-run--1-2",
            "cargo-lane-golden-widgets-1796378400",
            "cargo-lane-other-widgets-1796378400-4242",
            "my-sandbox",
        ] {
            assert_eq!(parse(name), None, "{name:?}");
        }
    }
}
