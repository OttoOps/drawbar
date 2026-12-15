//! The `key` of drawbard's event-log records: a short id for a request's [`Key`], so the log shows
//! which requests were equivalent without holding anything they carried, with one id for each of the
//! key's parts and one for each of its environment variables, so the log also shows which part of
//! two keys differs. See ADR 0035.
//!
//! An id is HMAC-SHA-256 over an unambiguous encoding of what it names, cut to its first 8 bytes and
//! written as 16 hex digits. Its secret is 32 random bytes read when drawbard starts and kept only in
//! its memory, so equal keys get one id for the whole life of a daemon, a restart gives them a new
//! one, and without the secret no guess at an argument, environment value or path can be checked
//! against the log.

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::Key;
use super::share::{RepoKey, Upstream};

/// How many bytes of the MAC an id keeps.
const ID_BYTES: usize = 8;
const BLOCK: usize = 64;
/// The longest environment variable name a record shows as it is.
pub const MAX_NAME: usize = 64;

/// How one part of a key is written into an encoding.
type Write = fn(&mut Vec<u8>, &Key);

/// The key's parts, each with its name in the log and how it is encoded. The key's own encoding is
/// every part's in this order.
const PARTS: [(&str, Write); 7] = [
    ("git", |out, key| path(out, &key.git)),
    ("cwd", |out, key| path(out, &key.cwd)),
    ("args", |out, key| {
        count(out, key.args.len());
        for arg in &key.args {
            bytes(out, arg.as_encoded_bytes());
        }
    }),
    ("env", |out, key| {
        count(out, key.env.len());
        for (name, value) in &key.env {
            bytes(out, name.as_encoded_bytes());
            bytes(out, value.as_encoded_bytes());
        }
    }),
    ("umask", |out, key| out.extend(key.umask.to_be_bytes())),
    ("wait", |out, key| match key.wait_secs {
        None => out.push(0),
        Some(secs) => {
            out.push(1);
            out.extend(secs.to_be_bytes());
        }
    }),
    ("cwd_id", |out, key| match key.cwd_id {
        None => out.push(0),
        Some((dev, ino)) => {
            out.push(1);
            out.extend(dev.to_be_bytes());
            out.extend(ino.to_be_bytes());
        }
    }),
];

/// The secret drawbard derives every id of one run from.
pub struct KeyIds {
    secret: [u8; 32],
}

impl KeyIds {
    /// Ids under a secret read from `/dev/urandom`.
    ///
    /// # Errors
    ///
    /// When `/dev/urandom` cannot be read.
    pub fn random() -> io::Result<Self> {
        let mut secret = [0; 32];
        File::open("/dev/urandom")?.read_exact(&mut secret)?;
        Ok(Self { secret })
    }

    /// The id of `key`.
    #[must_use]
    pub fn of(&self, key: &Key) -> String {
        let mut out = Vec::new();
        bytes(&mut out, b"key");
        out.extend(encode(key));
        self.id(&out)
    }

    /// The id of a repository key, which never equals the id of any [`Key`].
    #[must_use]
    pub fn of_repository(&self, key: &RepoKey) -> String {
        let mut out = Vec::new();
        bytes(&mut out, b"repository_key");
        path(&mut out, &key.git);
        count(&mut out, key.args.len());
        for arg in &key.args {
            bytes(&mut out, arg.as_encoded_bytes());
        }
        count(&mut out, key.env.len());
        for (name, value) in &key.env {
            bytes(&mut out, name.as_encoded_bytes());
            bytes(&mut out, value.as_encoded_bytes());
        }
        out.extend(key.umask.to_be_bytes());
        match key.wait_secs {
            None => out.push(0),
            Some(secs) => {
                out.push(1);
                out.extend(secs.to_be_bytes());
            }
        }
        out.extend(key.repo.0.to_be_bytes());
        out.extend(key.repo.1.to_be_bytes());
        out.extend(key.config);
        encode_upstream(&mut out, key.upstream.as_ref());
        self.id(&out)
    }

    /// The ids of the parts a repository key adds to `parts`: `config` and `upstream`.
    #[must_use]
    pub fn repository_parts(&self, key: &RepoKey) -> [(&'static str, String); 2] {
        let mut config = Vec::new();
        bytes(&mut config, b"config");
        config.extend(key.config);
        let mut upstream = Vec::new();
        bytes(&mut upstream, b"upstream");
        encode_upstream(&mut upstream, key.upstream.as_ref());
        [("config", self.id(&config)), ("upstream", self.id(&upstream))]
    }

    /// The event-log fields that name `key`: `key`, its id; `parts`, the id of each of its parts;
    /// and `env_vars`, each of its environment variables by name, mapped to the id of the name and
    /// its value.
    #[must_use]
    pub fn fields(&self, key: &Key) -> Map<String, Value> {
        let parts: Map<_, _> = PARTS
            .iter()
            .map(|(name, write)| {
                let mut out = Vec::new();
                bytes(&mut out, name.as_bytes());
                write(&mut out, key);
                ((*name).to_owned(), json!(self.id(&out)))
            })
            .collect();
        let env_vars: Map<_, _> = key
            .env
            .iter()
            .map(|(name, value)| {
                let mut out = Vec::new();
                bytes(&mut out, b"env_var");
                bytes(&mut out, name.as_encoded_bytes());
                bytes(&mut out, value.as_encoded_bytes());
                (self.name(name), json!(self.id(&out)))
            })
            .collect();
        let mut fields = Map::new();
        fields.insert("key".into(), json!(self.of(key)));
        fields.insert("parts".into(), Value::Object(parts));
        fields.insert("env_vars".into(), Value::Object(env_vars));
        fields
    }

    /// How the log shows an environment variable's `name`: as it is when it is [`MAX_NAME`] bytes
    /// or fewer of ASCII letters, digits and `_`, else as `#` and the id of the name.
    fn name(&self, name: &OsStr) -> String {
        let bytes = name.as_encoded_bytes();
        let plain = !bytes.is_empty() && bytes.len() <= MAX_NAME;
        if plain && bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_') {
            return name.to_string_lossy().into_owned();
        }
        let mut out = Vec::new();
        self::bytes(&mut out, b"env_name");
        self::bytes(&mut out, bytes);
        format!("#{}", self.id(&out))
    }

    fn id(&self, message: &[u8]) -> String {
        hmac(&self.secret, message)[..ID_BYTES].iter().map(|b| format!("{b:02x}")).collect()
    }
}

/// HMAC-SHA-256 (RFC 2104) of `message` under `secret`, which is at most one block long.
fn hmac(secret: &[u8], message: &[u8]) -> [u8; 32] {
    assert!(secret.len() <= BLOCK);
    let (mut inner, mut outer) = ([0x36; BLOCK], [0x5c; BLOCK]);
    for (i, byte) in secret.iter().enumerate() {
        inner[i] ^= byte;
        outer[i] ^= byte;
    }
    let inner = Sha256::new().chain_update(inner).chain_update(message).finalize();
    Sha256::new().chain_update(outer).chain_update(inner).finalize().into()
}

/// `key` as bytes that differ whenever two keys differ: every part in order, each variable-length
/// piece behind its length. Paths are written as their components, which is how [`Path`] compares
/// them, so equal keys always encode alike.
fn encode(key: &Key) -> Vec<u8> {
    let mut out = Vec::new();
    for (_, write) in PARTS {
        write(&mut out, key);
    }
    out
}

fn encode_upstream(out: &mut Vec<u8>, upstream: Option<&Upstream>) {
    match upstream {
        None => out.push(0),
        Some((remotes, merges)) => {
            out.push(1);
            for values in [remotes, merges] {
                count(out, values.len());
                for value in values {
                    bytes(out, value);
                }
            }
        }
    }
}

fn path(out: &mut Vec<u8>, path: &Path) {
    let parts: Vec<_> = path.components().collect();
    count(out, parts.len());
    for part in parts {
        bytes(out, part.as_os_str().as_encoded_bytes());
    }
}

fn count(out: &mut Vec<u8>, n: usize) {
    out.extend((n as u64).to_be_bytes());
}

fn bytes(out: &mut Vec<u8>, part: &[u8]) {
    count(out, part.len());
    out.extend(part);
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::PathBuf;

    use super::*;

    fn key() -> Key {
        Key {
            git: PathBuf::from("/usr/bin/git"),
            cwd: PathBuf::from("/home/acme/clone"),
            args: vec!["fetch".into(), "origin".into()],
            env: vec![("GIT_ASKPASS_TOKEN".into(), "hunter2".into()), ("PATH".into(), "/usr/bin".into())],
            umask: 0o022,
            wait_secs: None,
            cwd_id: Some((1, 2)),
        }
    }

    fn ids() -> KeyIds {
        KeyIds { secret: [7; 32] }
    }

    #[test]
    fn hmac_matches_rfc_4231() {
        let mac = hmac(b"Jefe", b"what do ya want for nothing?");
        let hex: String = mac.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
    }

    #[test]
    fn equal_keys_share_an_id_of_16_hex_digits() {
        let id = ids().of(&key());
        assert_eq!(id, ids().of(&key()));
        assert_eq!(id.len(), 16);
        assert!(id.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()), "{id}");
        let mut trailing = key();
        trailing.cwd = PathBuf::from("/home/acme//clone/");
        assert_eq!(trailing, key());
        assert_eq!(ids().of(&trailing), id);
    }

    #[test]
    fn keys_that_differ_get_different_ids() {
        let changes: [fn(&mut Key); 10] = [
            |k| k.git = PathBuf::from("/usr/local/bin/git"),
            |k| k.cwd = PathBuf::from("/home/acme/wt"),
            |k| k.cwd = PathBuf::from("/home/acm/eclone"),
            |k| k.args.push("main".into()),
            |k| k.args = vec!["fetchorigin".into()],
            |k| k.env[0].1 = OsString::from("hunter3"),
            |k| k.env.push(("GIT_SSH_COMMAND".into(), "ssh".into())),
            |k| k.umask = 0o077,
            |k| k.wait_secs = Some(0),
            |k| k.cwd_id = Some((1, 3)),
        ];
        let mut seen = vec![ids().of(&key())];
        for change in changes {
            let mut changed = key();
            change(&mut changed);
            let id = ids().of(&changed);
            assert!(!seen.contains(&id), "{changed:?}");
            seen.push(id);
        }
        let mut moved = key();
        moved.env = vec![("GIT_ASKPASS_TOKENhunter2".into(), "".into()), ("PATH".into(), "/usr/bin".into())];
        assert_ne!(ids().of(&moved), ids().of(&key()));
    }

    fn part(fields: &Map<String, Value>, name: &str) -> String {
        fields["parts"][name].as_str().unwrap().to_owned()
    }

    #[test]
    fn each_part_has_an_id_that_changes_only_with_that_part() {
        let base = ids().fields(&key());
        let names: Vec<_> = PARTS.iter().map(|(name, _)| *name).collect();
        assert_eq!(base["parts"].as_object().unwrap().len(), names.len());
        type Change = fn(&mut Key);
        let changes: [(&str, Change); 7] = [
            ("git", |k| k.git = PathBuf::from("/usr/local/bin/git")),
            ("cwd", |k| k.cwd = PathBuf::from("/home/acme/wt")),
            ("args", |k| k.args.push("main".into())),
            ("env", |k| k.env[1].1 = OsString::from("/bin")),
            ("umask", |k| k.umask = 0o077),
            ("wait", |k| k.wait_secs = Some(0)),
            ("cwd_id", |k| k.cwd_id = Some((1, 3))),
        ];
        for (changed_part, change) in changes {
            let mut changed = key();
            change(&mut changed);
            let got = ids().fields(&changed);
            assert_ne!(got["key"], base["key"], "{changed_part}");
            for name in &names {
                assert_eq!(part(&got, name) == part(&base, name), *name != changed_part, "{changed_part} {name}");
            }
        }
        let ids_seen: std::collections::BTreeSet<_> = names.iter().map(|name| part(&base, name)).collect();
        assert_eq!(ids_seen.len(), names.len(), "{base:?}");
        assert_eq!(base["key"], json!(ids().of(&key())));
    }

    #[test]
    fn each_variable_is_named_with_an_id_of_its_value_and_no_value() {
        let base = ids().fields(&key());
        let vars = base["env_vars"].as_object().unwrap();
        assert_eq!(vars.keys().collect::<Vec<_>>(), ["GIT_ASKPASS_TOKEN", "PATH"]);
        let mut other = key();
        other.env[0].1 = OsString::from("hunter3");
        let got = ids().fields(&other);
        assert_ne!(got["env_vars"]["GIT_ASKPASS_TOKEN"], vars["GIT_ASKPASS_TOKEN"]);
        assert_eq!(got["env_vars"]["PATH"], vars["PATH"]);
        let text = serde_json::to_string(&base).unwrap();
        for secret in ["hunter2", "/usr/bin", "/home/acme", "fetch", "origin"] {
            assert!(!text.contains(secret), "{text}");
        }
    }

    #[test]
    fn a_name_that_is_not_a_plain_identifier_is_shown_as_an_id() {
        let mut odd = key();
        let long = "A".repeat(MAX_NAME + 1);
        odd.env = vec![
            ("token hunter2".into(), "x".into()),
            (long.clone().into(), "x".into()),
            ("A".repeat(MAX_NAME).into(), "x".into()),
        ];
        let got = ids().fields(&odd);
        let names: Vec<_> = got["env_vars"].as_object().unwrap().keys().cloned().collect();
        assert!(names.contains(&"A".repeat(MAX_NAME)), "{names:?}");
        let hidden: Vec<_> = names.iter().filter(|name| name.starts_with('#')).collect();
        assert_eq!(hidden.len(), 2, "{names:?}");
        assert!(hidden.iter().all(|name| name.len() == 17), "{names:?}");
        let text = serde_json::to_string(&got).unwrap();
        assert!(!text.contains("hunter2") && !text.contains(&long), "{text}");
    }

    #[test]
    fn every_variable_is_named_however_many_there_are() {
        let mut many = key();
        many.env = (0..1000).map(|i| (format!("V{i:04}").into(), "x".into())).collect();
        let got = ids().fields(&many);
        let vars = got["env_vars"].as_object().unwrap();
        assert_eq!(vars.len(), 1000);
        assert!(vars.contains_key("V0000") && vars.contains_key("V0999"));
    }

    #[test]
    fn ids_of_different_things_never_share_an_encoding() {
        let mut bare = key();
        bare.env = vec![];
        let fields = ids().fields(&bare);
        let mut seen: Vec<String> = fields["parts"].as_object().unwrap().values().map(|v| v.to_string()).collect();
        seen.push(fields["key"].to_string());
        let mut untagged = Vec::new();
        for (_, write) in PARTS {
            write(&mut untagged, &bare);
        }
        seen.push(format!("\"{}\"", ids().id(&untagged)));
        let distinct: std::collections::BTreeSet<_> = seen.iter().collect();
        assert_eq!(distinct.len(), seen.len(), "{seen:?}");
    }

    fn repository_key() -> RepoKey {
        let base = key();
        RepoKey {
            git: base.git,
            args: base.args,
            env: base.env,
            umask: base.umask,
            wait_secs: base.wait_secs,
            repo: (1, 2),
            config: [3; 32],
            upstream: Some((vec![b"origin".to_vec()], vec![b"refs/heads/main".to_vec()])),
        }
    }

    #[test]
    fn repository_keys_get_their_own_ids_that_change_with_every_part() {
        let id = ids().of_repository(&repository_key());
        assert_eq!(id, ids().of_repository(&repository_key()));
        assert_ne!(id, ids().of(&key()));
        let changes: [fn(&mut RepoKey); 11] = [
            |k| k.git = PathBuf::from("/usr/local/bin/git"),
            |k| k.args.push("main".into()),
            |k| k.env[0].1 = OsString::from("hunter3"),
            |k| k.umask = 0o077,
            |k| k.wait_secs = Some(0),
            |k| k.repo = (1, 3),
            |k| k.config[0] = 4,
            |k| k.upstream = Some((vec![], vec![b"refs/heads/main".to_vec()])),
            |k| k.upstream = Some((vec![b"origin".to_vec()], vec![b"refs/heads/mai".to_vec(), b"n".to_vec()])),
            |k| k.upstream = Some((vec![], vec![])),
            |k| k.upstream = None,
        ];
        let mut seen = vec![id];
        for change in changes {
            let mut changed = repository_key();
            change(&mut changed);
            let id = ids().of_repository(&changed);
            assert!(!seen.contains(&id), "{changed:?}");
            seen.push(id);
        }
    }

    #[test]
    fn repository_parts_identify_config_and_upstream_independently() {
        let base = repository_key();
        let [(_, base_config), (_, base_upstream)] = ids().repository_parts(&base);
        for id in [&base_config, &base_upstream] {
            assert_eq!(id.len(), 16);
            assert!(id.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()), "{id}");
        }
        assert_ne!(base_config, base_upstream);
        assert_ne!(base_config, ids().of_repository(&base));
        assert_ne!(base_upstream, ids().of_repository(&base));

        let mut diff_config = base.clone();
        diff_config.config[0] = 9;
        let [(_, c_id), (_, u_id)] = ids().repository_parts(&diff_config);
        assert_ne!(c_id, base_config);
        assert_eq!(u_id, base_upstream);

        let mut seen_upstreams = vec![base_upstream];
        for upstream in [
            Some((vec![b"origin".to_vec()], vec![b"refs/heads/feat".to_vec()])),
            Some((vec![b"origin".to_vec()], vec![b"refs/heads/mai".to_vec(), b"n".to_vec()])),
            Some((vec![], vec![])),
            None,
        ] {
            let mut diff_upstream = base.clone();
            diff_upstream.upstream = upstream;
            let [(_, c_id), (_, u_id)] = ids().repository_parts(&diff_upstream);
            assert_eq!(c_id, base_config);
            assert!(!seen_upstreams.contains(&u_id), "{diff_upstream:?}");
            seen_upstreams.push(u_id);
        }

        let other = KeyIds { secret: [8; 32] };
        let [(_, other_config), (_, other_upstream)] = other.repository_parts(&base);
        assert_ne!(other_config, base_config);
        assert_ne!(other_upstream, seen_upstreams[0]);
    }

    #[test]
    fn another_secret_gives_another_id() {
        let other = KeyIds { secret: [8; 32] };
        assert_ne!(other.of(&key()), ids().of(&key()));
        assert_ne!(KeyIds::random().unwrap().of(&key()), KeyIds::random().unwrap().of(&key()));
    }
}
