//! The `key` of drawbard's event-log records: a short id for a request's [`Key`], so the log shows
//! which requests were equivalent without holding anything they carried.
//!
//! The id is HMAC-SHA-256 over an unambiguous encoding of the key, cut to its first 8 bytes and
//! written as 16 hex digits. Its secret is 32 random bytes read when drawbard starts and kept only in
//! its memory, so equal keys get one id for the whole life of a daemon, a restart gives them a new
//! one, and without the secret no guess at an argument, environment value or path can be checked
//! against the log.

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use sha2::{Digest, Sha256};

use super::Key;

/// How many bytes of the MAC an id keeps.
const ID_BYTES: usize = 8;
const BLOCK: usize = 64;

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
        hmac(&self.secret, &encode(key))[..ID_BYTES].iter().map(|b| format!("{b:02x}")).collect()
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

/// `key` as bytes that differ whenever two keys differ: every field in order, each variable-length
/// part behind its length. Paths are written as their components, which is how [`Path`] compares
/// them, so equal keys always encode alike.
fn encode(key: &Key) -> Vec<u8> {
    let mut out = Vec::new();
    path(&mut out, &key.git);
    path(&mut out, &key.cwd);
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
    match key.cwd_id {
        None => out.push(0),
        Some((dev, ino)) => {
            out.push(1);
            out.extend(dev.to_be_bytes());
            out.extend(ino.to_be_bytes());
        }
    }
    out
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

    #[test]
    fn another_secret_gives_another_id() {
        let other = KeyIds { secret: [8; 32] };
        assert_ne!(other.of(&key()), ids().of(&key()));
        assert_ne!(KeyIds::random().unwrap().of(&key()), KeyIds::random().unwrap().of(&key()));
    }
}
